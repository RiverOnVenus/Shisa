//! Priority mailbox and restore generation gate for the session agent.
//!
//! Untrusted session-bus callers (`RestoreWindow`, `VerifyLockReport`,
//! `LockAll`) enter a bounded low-priority lane whose saturation never blocks
//! or evicts trusted tray actions, KWin window reports, daemon signals, or
//! worker completions (BP-39, BP-40).

use futures_channel::oneshot;
use shisa_core::dbus::WindowLockReport;
use shisa_core::error::{ErrorCode, ShisaError, ShisaResult};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

/// Total external action budget kept aligned with documented bounds.
pub(crate) const ACTION_QUEUE_CAPACITY: usize = 64;
/// Minimum headroom reserved exclusively for trusted inputs over untrusted
/// session-bus callers.
pub(crate) const TRUSTED_ACTION_RESERVE: usize = 8;
/// Maximum queued items accepted from untrusted session-bus callers.
pub(crate) const UNTRUSTED_QUEUE_CAPACITY: usize = ACTION_QUEUE_CAPACITY - TRUSTED_ACTION_RESERVE;

pub(crate) enum Action {
    LockAll,
    LockAllWithReply(oneshot::Sender<ShisaResult<WindowLockReport>>),
    /// A caller needs the report for this check, not only the notification.
    VerifyLockReport(oneshot::Sender<WindowLockReport>),
    Unlock(RestoreRequest),
    /// Focus moved to a window of `app`.
    WindowFocused(String),
    /// Focus left a window of `app`.
    WindowUnfocused(String),
    /// The last window of a protected app closed. The agent drops its window
    /// permission while keeping its ticket.
    AppWindowClosed(String),
    HiddenWindows((u64, u64), HashMap<String, u32>),
    MediaWindows((u64, u64), Vec<(u32, String)>),
    DolphinActivity(u32),
    OpenSettings,
    OpenRestore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActionLane {
    Trusted,
    Untrusted,
}

#[derive(Default)]
struct RestoreGateState {
    /// Incremented on every lock so restores waiting behind a polkit prompt
    /// or sitting in the queue cannot commit after the lock (BP-60).
    generation: u64,
    active: HashSet<String>,
}

/// Shared lock-generation and per-app coalescing gate for window restores.
/// Held only for nanosecond map operations, never across D-Bus or I/O.
#[derive(Clone, Default)]
pub(crate) struct RestoreGate {
    state: Arc<Mutex<RestoreGateState>>,
}

impl RestoreGate {
    pub(crate) fn invalidate(&self) -> u64 {
        let mut state = self.state.lock().unwrap();
        state.generation = state.generation.wrapping_add(1);
        state.active.clear();
        state.generation
    }

    pub(crate) fn generation(&self) -> u64 {
        self.state.lock().unwrap().generation
    }

    /// Claim an in-flight restore slot for `app`, returning `None` when a
    /// restore for the same app is already queued or running.
    pub(crate) fn try_begin(&self, app: String) -> Option<RestoreRequest> {
        let mut state = self.state.lock().unwrap();
        if !state.active.insert(app.clone()) {
            return None;
        }
        let generation = state.generation;
        Some(RestoreRequest {
            app,
            generation,
            gate: self.clone(),
        })
    }
}

pub(crate) struct RestoreRequest {
    pub(crate) app: String,
    pub(crate) generation: u64,
    gate: RestoreGate,
}

impl RestoreRequest {
    pub(crate) fn is_current(&self) -> bool {
        self.generation == self.gate.generation()
    }
}

impl Drop for RestoreRequest {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock().unwrap();
        if self.generation == state.generation {
            state.active.remove(&self.app);
        }
    }
}

struct MailboxQueues<I> {
    internal: VecDeque<I>,
    trusted: VecDeque<Action>,
    untrusted: VecDeque<Action>,
    closed: bool,
}

impl<I> Default for MailboxQueues<I> {
    fn default() -> Self {
        Self {
            internal: VecDeque::new(),
            trusted: VecDeque::new(),
            untrusted: VecDeque::new(),
            closed: false,
        }
    }
}

pub(crate) enum RecvItem<I> {
    Internal(I),
    Action(Action),
    Timeout,
    Closed,
}

/// Three-lane priority mailbox shared between ingress producers, background
/// workers, and the single-owner coordinator loop.
pub(crate) struct Mailbox<I> {
    queues: Mutex<MailboxQueues<I>>,
    wake: Condvar,
    restore_gate: RestoreGate,
}

impl<I> Default for Mailbox<I> {
    fn default() -> Self {
        Self {
            queues: Mutex::default(),
            wake: Condvar::new(),
            restore_gate: RestoreGate::default(),
        }
    }
}

impl<I> Mailbox<I> {
    pub(crate) fn restore_gate(&self) -> &RestoreGate {
        &self.restore_gate
    }

    pub(crate) fn send_internal(&self, item: I) -> bool {
        let mut queues = self.queues.lock().unwrap();
        if queues.closed {
            return false;
        }
        queues.internal.push_back(item);
        self.wake.notify_one();
        true
    }

    pub(crate) fn try_send_action(
        &self,
        lane: ActionLane,
        limit: usize,
        action: Action,
    ) -> ShisaResult<()> {
        let mut queues = self.queues.lock().unwrap();
        if queues.closed {
            return Err(ShisaError::new(
                ErrorCode::WorkerFailed,
                "window action loop stopped",
            ));
        }
        let target = match lane {
            ActionLane::Trusted => &mut queues.trusted,
            ActionLane::Untrusted => &mut queues.untrusted,
        };
        if target.len() >= limit {
            return Err(ShisaError::from_code(
                ErrorCode::TooManyPendingWindowActions,
            ));
        }
        target.push_back(action);
        self.wake.notify_one();
        Ok(())
    }

    /// Pop the highest-priority item immediately available without blocking:
    /// `internal` first, then `trusted`, then `untrusted`.
    pub(crate) fn try_recv(&self) -> Option<RecvItem<I>> {
        let mut queues = self.queues.lock().unwrap();
        Self::pop_next(&mut queues)
    }

    /// Wait until an item arrives, `deadline` elapses, or the mailbox closes.
    pub(crate) fn recv_until(&self, deadline: Option<Instant>) -> RecvItem<I> {
        let mut queues = self.queues.lock().unwrap();
        loop {
            if let Some(item) = Self::pop_next(&mut queues) {
                return item;
            }
            if queues.closed {
                return RecvItem::Closed;
            }
            match deadline {
                Some(until) => {
                    let now = Instant::now();
                    if now >= until {
                        return RecvItem::Timeout;
                    }
                    let (guard, result) = self.wake.wait_timeout(queues, until - now).unwrap();
                    queues = guard;
                    if result.timed_out() {
                        if let Some(item) = Self::pop_next(&mut queues) {
                            return item;
                        }
                        if queues.closed {
                            return RecvItem::Closed;
                        }
                        return RecvItem::Timeout;
                    }
                }
                None => {
                    queues = self.wake.wait(queues).unwrap();
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn close(&self) {
        let mut queues = self.queues.lock().unwrap();
        queues.closed = true;
        self.wake.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn pending_actions(&self) -> usize {
        let queues = self.queues.lock().unwrap();
        queues.trusted.len() + queues.untrusted.len()
    }

    fn pop_next(queues: &mut MailboxQueues<I>) -> Option<RecvItem<I>> {
        if let Some(item) = queues.internal.pop_front() {
            return Some(RecvItem::Internal(item));
        }
        if let Some(action) = queues.trusted.pop_front() {
            return Some(RecvItem::Action(action));
        }
        queues.untrusted.pop_front().map(RecvItem::Action)
    }
}

/// Sender handle for external actions (tray, KWin, session-bus clients).
/// Type-erases the internal coordinator event type so `TrayView` and
/// `WindowService` stay decoupled from internal worker completions.
#[derive(Clone)]
pub(crate) struct ActionSender {
    inner: Arc<dyn ActionSink>,
    lane: ActionLane,
    limit: usize,
    restore_gate: RestoreGate,
}

trait ActionSink: Send + Sync {
    fn try_send(&self, lane: ActionLane, limit: usize, action: Action) -> ShisaResult<()>;
}

impl<I: Send + 'static> ActionSink for Mailbox<I> {
    fn try_send(&self, lane: ActionLane, limit: usize, action: Action) -> ShisaResult<()> {
        self.try_send_action(lane, limit, action)
    }
}

impl ActionSender {
    pub(crate) fn trusted<I: Send + 'static>(mailbox: &Arc<Mailbox<I>>) -> Self {
        Self::with_limit(mailbox, ActionLane::Trusted, ACTION_QUEUE_CAPACITY)
    }

    pub(crate) fn untrusted<I: Send + 'static>(mailbox: &Arc<Mailbox<I>>) -> Self {
        Self::with_limit(mailbox, ActionLane::Untrusted, UNTRUSTED_QUEUE_CAPACITY)
    }

    pub(crate) fn with_limit<I: Send + 'static>(
        mailbox: &Arc<Mailbox<I>>,
        lane: ActionLane,
        limit: usize,
    ) -> Self {
        Self {
            inner: Arc::clone(mailbox) as Arc<dyn ActionSink>,
            lane,
            limit,
            restore_gate: mailbox.restore_gate().clone(),
        }
    }

    pub(crate) fn queue_restore(&self, app: String) -> ShisaResult<()> {
        let Some(request) = self.restore_gate.try_begin(app) else {
            return Ok(());
        };
        // If `send` fails (e.g. lane full), `request` drops immediately and
        // releases the app from `restore_gate.active`.
        self.send(Action::Unlock(request))
    }

    pub(crate) fn send(&self, action: Action) -> ShisaResult<()> {
        self.inner.try_send(self.lane, self.limit, action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn mailboxes() -> (Arc<Mailbox<()>>, ActionSender, ActionSender) {
        let mailbox = Arc::new(Mailbox::<()>::default());
        let trusted = ActionSender::trusted(&mailbox);
        let untrusted = ActionSender::untrusted(&mailbox);
        (mailbox, trusted, untrusted)
    }

    #[test]
    fn rejected_restores_release_their_pending_entry() {
        let (mailbox, trusted, mut bus) = mailboxes();
        bus.limit = 1;
        bus.send(Action::OpenSettings).unwrap();
        assert!(bus.queue_restore("chat".into()).is_err());
        trusted.queue_restore("chat".into()).unwrap();
        // Trusted lane dequeues ahead of untrusted lane.
        assert!(matches!(
            mailbox.try_recv(),
            Some(RecvItem::Action(Action::Unlock(req))) if req.app == "chat"
        ));
        assert!(matches!(
            mailbox.try_recv(),
            Some(RecvItem::Action(Action::OpenSettings))
        ));
    }

    #[test]
    fn restores_for_one_app_coalesce_until_the_worker_finishes() {
        let (mailbox, trusted, bus) = mailboxes();
        trusted.queue_restore("app".into()).unwrap();
        bus.queue_restore("app".into()).unwrap();

        let Some(RecvItem::Action(Action::Unlock(active))) = mailbox.try_recv() else {
            panic!("expected an unlock request");
        };
        assert_eq!(active.app, "app");
        trusted.queue_restore("app".into()).unwrap();
        assert!(mailbox.try_recv().is_none());

        bus.queue_restore("other.app".into()).unwrap();
        assert!(matches!(
            mailbox.try_recv(),
            Some(RecvItem::Action(Action::Unlock(other))) if other.app == "other.app"
        ));
        drop(active);
        bus.queue_restore("app".into()).unwrap();
        assert!(matches!(
            mailbox.try_recv(),
            Some(RecvItem::Action(Action::Unlock(retry))) if retry.app == "app"
        ));
    }

    #[test]
    fn trusted_lane_preempts_flooded_untrusted_lane() {
        let (mailbox, trusted, bus) = mailboxes();
        for _ in 0..UNTRUSTED_QUEUE_CAPACITY {
            bus.send(Action::OpenRestore).unwrap();
        }
        assert_eq!(
            bus.send(Action::OpenRestore).unwrap_err().code,
            ErrorCode::TooManyPendingWindowActions
        );
        trusted.send(Action::LockAll).unwrap();
        trusted
            .send(Action::AppWindowClosed("chat".into()))
            .unwrap();

        assert!(matches!(
            mailbox.try_recv(),
            Some(RecvItem::Action(Action::LockAll))
        ));
        assert!(matches!(
            mailbox.try_recv(),
            Some(RecvItem::Action(Action::AppWindowClosed(app))) if app == "chat"
        ));
        assert!(matches!(
            mailbox.try_recv(),
            Some(RecvItem::Action(Action::OpenRestore))
        ));
    }

    #[test]
    fn locking_during_authentication_cancels_active_and_queued_restores() {
        let (mailbox, trusted, bus) = mailboxes();
        let (started, attempted) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (locked, done) = mpsc::channel();
        let timeout = Duration::from_secs(5);
        std::thread::scope(|scope| {
            let release = release;
            let (restore_tx, restore_rx) = mpsc::sync_channel::<RestoreRequest>(64);
            let restore_worker = scope.spawn(move || {
                let mut first = true;
                for request in restore_rx {
                    if !request.is_current() {
                        continue;
                    }
                    started.send(request.app.clone()).unwrap();
                    if first {
                        first = false;
                        wait.recv_timeout(timeout).unwrap();
                        assert!(!request.is_current());
                    } else {
                        assert!(request.is_current());
                    }
                }
            });
            let mailbox_loop = mailbox.clone();
            let coordinator = scope.spawn(move || {
                loop {
                    match mailbox_loop.recv_until(None) {
                        RecvItem::Action(Action::Unlock(req)) => {
                            restore_tx.try_send(req).unwrap();
                        }
                        RecvItem::Action(Action::LockAll) => {
                            mailbox_loop.restore_gate().invalidate();
                            locked.send(()).unwrap();
                        }
                        RecvItem::Closed => break,
                        _ => {}
                    }
                }
            });

            bus.queue_restore("chat".into()).unwrap();
            assert_eq!(attempted.recv_timeout(timeout).unwrap(), "chat");
            bus.queue_restore("mail".into()).unwrap();
            trusted.send(Action::LockAll).unwrap();
            done.recv_timeout(timeout).unwrap();
            bus.queue_restore("chat".into()).unwrap();
            release.send(()).unwrap();
            assert_eq!(attempted.recv_timeout(timeout).unwrap(), "chat");
            mailbox.close();
            coordinator.join().unwrap();
            restore_worker.join().unwrap();
            assert_eq!(mailbox.pending_actions(), 0);
        });
    }
}
