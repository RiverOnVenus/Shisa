use futures_channel::oneshot;
use shisa_core::dbus::WindowLockReport;
use shisa_core::error::{ErrorCode, ShisaError, ShisaResult};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;

pub(super) enum Action {
    LockAll,
    LockAllWithReply(oneshot::Sender<ShisaResult<WindowLockReport>>),
    /// A caller needs the report for this check, not only the notification.
    VerifyLockReport(oneshot::Sender<WindowLockReport>),
    Unlock(RestoreRequest),
    /// The last window of a protected app closed. The agent drops its window
    /// permission while keeping its ticket.
    AppWindowClosed(String),
    HiddenWindows((u64, u64), HashMap<String, u32>),
    OpenSettings,
    OpenRestore,
}

/// Bound the work that session-bus clients can leave waiting behind a slow
/// ticket read or authentication prompt. KWin reports, tray actions, and the
/// session-bus methods share one budget, and the untrusted methods may not
/// take the slots reserved for the other two.
pub(super) const ACTION_QUEUE_CAPACITY: usize = 64;
/// Slots the untrusted session-bus methods cannot occupy, so a tray click or
/// a KWin close report still reaches the action loop during a flood.
pub(super) const TRUSTED_ACTION_RESERVE: usize = 8;

#[derive(Default)]
pub(super) struct QueueState {
    pub(super) pending: usize,
    // A lock invalidates restores still waiting behind a password prompt.
    generation: u64,
    restores: HashSet<String>,
}

impl QueueState {
    pub(super) fn invalidate_restores(&mut self) {
        self.generation += 1;
        self.restores.clear();
    }
}

#[derive(Clone)]
pub(super) struct ActionSender {
    tx: SyncSender<Action>,
    queued: Arc<Mutex<QueueState>>,
    limit: usize,
}

impl ActionSender {
    pub(super) fn new(
        tx: SyncSender<Action>,
        queued: Arc<Mutex<QueueState>>,
        limit: usize,
    ) -> Self {
        Self { tx, queued, limit }
    }

    pub(super) fn queue_restore(&self, app: String) -> ShisaResult<()> {
        let generation = {
            let mut queue = self.queued.lock().unwrap();
            if !queue.restores.insert(app.clone()) {
                return Ok(());
            }
            queue.generation
        };
        self.send(Action::Unlock(RestoreRequest {
            app,
            generation,
            queue: self.queued.clone(),
        }))
    }

    pub(super) fn send(&self, action: Action) -> ShisaResult<()> {
        // The check and the claim happen under one lock, so an untrusted
        // flood cannot race past its limit and take a reserved slot. The
        // channel's own bound is the hard cap.
        {
            let mut queued = self.queued.lock().unwrap();
            if queued.pending >= self.limit {
                return Err(ShisaError::from_code(
                    ErrorCode::TooManyPendingWindowActions,
                ));
            }
            queued.pending += 1;
        }
        match self.tx.try_send(action) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.queued.lock().unwrap().pending -= 1;
                Err(ShisaError::from_code(
                    ErrorCode::TooManyPendingWindowActions,
                ))
            }
            Err(TrySendError::Disconnected(_)) => {
                self.queued.lock().unwrap().pending -= 1;
                Err(ShisaError::new(
                    ErrorCode::WorkerFailed,
                    "window action loop stopped",
                ))
            }
        }
    }
}

pub(super) struct RestoreRequest {
    pub(super) app: String,
    generation: u64,
    queue: Arc<Mutex<QueueState>>,
}

impl RestoreRequest {
    pub(super) fn is_current(&self) -> bool {
        self.generation == self.queue.lock().unwrap().generation
    }
}

impl Drop for RestoreRequest {
    fn drop(&mut self) {
        let mut queue = self.queue.lock().unwrap();
        if self.generation == queue.generation {
            queue.restores.remove(&self.app);
        }
    }
}

pub(super) fn dispatch_actions(
    rx: Receiver<Action>,
    queued: &Mutex<QueueState>,
    mut restore: impl FnMut(&RestoreRequest) + Send,
    mut perform: impl FnMut(Action),
) {
    thread::scope(|scope| {
        let (send, requests) = mpsc::sync_channel::<RestoreRequest>(ACTION_QUEUE_CAPACITY);
        thread::Builder::new()
            .name("restore".into())
            .spawn_scoped(scope, move || {
                for request in requests {
                    queued.lock().unwrap().pending -= 1;
                    if request.is_current() {
                        restore(&request);
                    }
                }
            })
            .expect("restore thread");
        for action in rx {
            if let Action::Unlock(request) = action {
                // The shared admission limit includes both queues until work starts.
                send.try_send(request)
                    .expect("restore queue exceeded the shared limit");
                continue;
            }
            {
                let mut queue = queued.lock().unwrap();
                queue.pending -= 1;
                if matches!(action, Action::LockAll | Action::LockAllWithReply(_)) {
                    queue.invalidate_restores();
                }
            }
            perform(action);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn senders() -> (ActionSender, ActionSender, Receiver<Action>) {
        let (send, requests) = mpsc::sync_channel(ACTION_QUEUE_CAPACITY);
        let queued = Arc::<Mutex<QueueState>>::default();
        let trusted = ActionSender::new(send.clone(), queued.clone(), ACTION_QUEUE_CAPACITY);
        let bus = ActionSender::new(send, queued, ACTION_QUEUE_CAPACITY - TRUSTED_ACTION_RESERVE);
        (trusted, bus, requests)
    }

    #[test]
    fn rejected_restores_release_their_pending_entry() {
        let (trusted, mut bus, requests) = senders();
        bus.limit = 1;
        bus.send(Action::OpenSettings).unwrap();
        assert!(bus.queue_restore("chat".into()).is_err());
        trusted.queue_restore("chat".into()).unwrap();
        assert!(matches!(requests.try_recv(), Ok(Action::OpenSettings)));
        assert!(matches!(requests.try_recv(), Ok(Action::Unlock(_))));
    }

    #[test]
    fn restores_for_one_app_coalesce_until_the_worker_finishes() {
        let (trusted, bus, requests) = senders();
        trusted.queue_restore("app".into()).unwrap();
        bus.queue_restore("app".into()).unwrap();

        let Action::Unlock(active) = requests.try_recv().unwrap() else {
            panic!("expected an unlock request");
        };
        assert_eq!(active.app, "app");
        trusted.queue_restore("app".into()).unwrap();
        assert!(requests.try_recv().is_err());

        bus.queue_restore("other.app".into()).unwrap();
        assert!(
            matches!(requests.try_recv(), Ok(Action::Unlock(other)) if other.app == "other.app")
        );
        drop(active);
        bus.queue_restore("app".into()).unwrap();
        assert!(matches!(requests.try_recv(), Ok(Action::Unlock(retry)) if retry.app == "app"));
    }

    #[test]
    fn locking_during_authentication_cancels_active_and_queued_restores() {
        let (trusted, bus, requests) = senders();
        let queued = bus.queued.clone();
        let (started, attempted) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (locked, done) = mpsc::channel();
        let timeout = Duration::from_secs(5);
        std::thread::scope(|scope| {
            let release = release;
            let worker = scope.spawn(|| {
                let mut first = true;
                dispatch_actions(
                    requests,
                    &queued,
                    move |request| {
                        started.send(request.app.clone()).unwrap();
                        if first {
                            first = false;
                            wait.recv_timeout(timeout).unwrap();
                            assert!(!request.is_current());
                        } else {
                            assert!(request.is_current());
                        }
                    },
                    |action| {
                        assert!(matches!(action, Action::LockAll));
                        locked.send(()).unwrap();
                    },
                )
            });
            bus.queue_restore("chat".into()).unwrap();
            assert_eq!(attempted.recv_timeout(timeout).unwrap(), "chat");
            bus.queue_restore("mail".into()).unwrap();
            trusted.send(Action::LockAll).unwrap();
            done.recv_timeout(timeout).unwrap();
            assert_eq!(queued.lock().unwrap().pending, 1);
            bus.queue_restore("chat".into()).unwrap();
            release.send(()).unwrap();
            assert_eq!(attempted.recv_timeout(timeout).unwrap(), "chat");
            drop(trusted);
            drop(bus);
            worker.join().unwrap();
            assert_eq!(queued.lock().unwrap().pending, 0);
        });
    }
}
