//! Bounded blocking worker pool and pending-authentication wait table.

use futures_channel::oneshot;
use shisa_core::error::{ErrorCode, ShisaError, ShisaResult};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

pub(super) struct Waiter {
    uid: u32,
    result: oneshot::Sender<ShisaResult<()>>,
}

pub(super) type Waiting = Arc<Mutex<HashMap<u64, Waiter>>>;

/// Authentication requests that may be queued or waiting for an answer.
/// Enforcing this before an event is queued keeps a local account from
/// growing the root daemon's wait table and event queue without bound.
pub const MAX_WAITING_AUTH: usize = 32;
pub const MAX_WAITING_AUTH_PER_USER: usize = 4;

pub(super) fn register_waiter(
    waiting: &Waiting,
    id: u64,
    uid: u32,
    result: oneshot::Sender<ShisaResult<()>>,
) -> bool {
    let mut state = waiting.lock().unwrap();
    let mine = state.values().filter(|waiter| waiter.uid == uid).count();
    if state.len() >= MAX_WAITING_AUTH || mine >= MAX_WAITING_AUTH_PER_USER {
        return false;
    }
    state.insert(id, Waiter { uid, result });
    true
}

pub(super) fn take_waiter(waiting: &Waiting, id: u64) -> Option<oneshot::Sender<ShisaResult<()>>> {
    waiting
        .lock()
        .unwrap()
        .remove(&id)
        .map(|waiter| waiter.result)
}

/// Cap on threads doing desktop scans for D-Bus calls. The calls are cheap
/// and user-triggered, but without a cap any local user could queue them and
/// grow the root process without bound.
const MAX_WORKERS: usize = 8;
const MAX_WORKERS_PER_UID: usize = 2;

#[derive(Default)]
pub(super) struct Limits {
    total: usize,
    per_uid: HashMap<u32, usize>,
}

type Job = Box<dyn FnOnce() + Send + 'static>;

#[derive(Default)]
struct PoolState {
    queue: VecDeque<Job>,
    threads: usize,
    idle: usize,
    closed: bool,
}

/// Reusable worker pool bounded by `MAX_WORKERS`. Workers are spawned on
/// demand and park on a condition variable between tasks.
pub(super) struct WorkerPool {
    state: Mutex<PoolState>,
    wake: Condvar,
}

impl Default for WorkerPool {
    fn default() -> Self {
        Self {
            state: Mutex::new(PoolState::default()),
            wake: Condvar::new(),
        }
    }
}

impl WorkerPool {
    pub(super) fn run(self: &Arc<Self>, job: Job) -> ShisaResult<()> {
        let spawn = {
            let mut state = self.state.lock().unwrap();
            if state.closed {
                return Err(ShisaError::new(
                    ErrorCode::WorkerFailed,
                    "worker pool closed",
                ));
            }
            state.queue.push_back(job);
            if state.queue.len() > state.idle && state.threads < MAX_WORKERS {
                state.threads += 1;
                true
            } else {
                false
            }
        };
        if spawn {
            let pool = Arc::clone(self);
            if let Err(e) = thread::Builder::new()
                .name("dbus-work".into())
                .spawn(move || {
                    loop {
                        let next = {
                            let mut state = pool.state.lock().unwrap();
                            loop {
                                if let Some(task) = state.queue.pop_front() {
                                    break Some(task);
                                }
                                if state.closed {
                                    state.threads -= 1;
                                    break None;
                                }
                                state.idle += 1;
                                state = pool.wake.wait(state).unwrap();
                                state.idle -= 1;
                            }
                        };
                        match next {
                            Some(task) => task(),
                            None => return,
                        }
                    }
                })
            {
                let mut state = self.state.lock().unwrap();
                state.threads -= 1;
                state.queue.pop_back();
                return Err(ShisaError::new(
                    ErrorCode::WorkerFailed,
                    format!("worker: {e}"),
                ));
            }
        }
        self.wake.notify_one();
        Ok(())
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        self.wake.notify_all();
    }
}

/// One occupied worker slot, released on drop.
pub(super) struct Slot {
    limits: Arc<Mutex<Limits>>,
    uid: u32,
}

impl Slot {
    pub(super) fn acquire(limits: Arc<Mutex<Limits>>, uid: u32) -> Option<Self> {
        let mut state = limits.lock().unwrap();
        if state.total >= MAX_WORKERS
            || state.per_uid.get(&uid).copied().unwrap_or(0) >= MAX_WORKERS_PER_UID
        {
            return None;
        }
        state.total += 1;
        *state.per_uid.entry(uid).or_insert(0) += 1;
        drop(state);
        Some(Slot { limits, uid })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut state = self.limits.lock().unwrap();
        state.total -= 1;
        if let Some(count) = state.per_uid.get_mut(&self.uid) {
            *count -= 1;
            if *count == 0 {
                state.per_uid.remove(&self.uid);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_slots_are_capped() {
        let limits = Arc::new(Mutex::new(Limits::default()));
        let a = Slot::acquire(limits.clone(), 1).unwrap();
        let b = Slot::acquire(limits.clone(), 1).unwrap();
        assert!(Slot::acquire(limits.clone(), 1).is_none());
        let other = Slot::acquire(limits.clone(), 2).unwrap();
        drop(a);
        let c = Slot::acquire(limits.clone(), 1).unwrap();
        drop((b, c, other));
        let state = limits.lock().unwrap();
        assert_eq!(state.total, 0);
        assert!(state.per_uid.is_empty());
    }

    #[test]
    fn authentication_waits_are_capped_before_they_are_queued() {
        let per_user: Waiting = Arc::default();
        for id in 0..MAX_WAITING_AUTH_PER_USER as u64 {
            let (tx, _rx) = oneshot::channel();
            assert!(register_waiter(&per_user, id, 7, tx));
        }
        let (tx, _rx) = oneshot::channel();
        assert!(!register_waiter(&per_user, 10, 7, tx));

        let waiting: Waiting = Arc::default();
        for id in 0..MAX_WAITING_AUTH as u64 {
            let uid = (id as u32) / MAX_WAITING_AUTH_PER_USER as u32;
            let (tx, _rx) = oneshot::channel();
            assert!(register_waiter(&waiting, id, uid, tx));
        }

        let (tx, _receiver) = oneshot::channel();
        assert!(!register_waiter(&waiting, 100, 0, tx));

        let removed = take_waiter(&waiting, 0).expect("first request");
        drop(removed);
        assert!(take_waiter(&waiting, 0).is_none());
        let (tx, _rx) = oneshot::channel();
        assert!(register_waiter(&waiting, 101, 0, tx));
    }
}
