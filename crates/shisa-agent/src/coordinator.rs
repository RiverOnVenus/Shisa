//! Single-owner session coordinator for `shisa-agent`.
//!
//! All core session state (daemon online flag, protected/allowed lists,
//! hidden windows, ticket accounting, refusal summary, language preference,
//! focus-loss relock timers, faillock notification cooldown, and one-time
//! notification hints) is mutated serially by [`CoordinatorState`].
//!
//! External blocking I/O runs on dedicated bounded workers and reports results
//! back tagged with a monotonic `seq` and `lock_epoch`, allowing stale or
//! out-of-order completions to be dropped without holding locks across I/O
//! (BP-12..BP-17, BP-45, BP-46, BP-60).

use crate::actions::{Action, RestoreGate, RestoreRequest};
use crate::lock_ops::{NOTIFY_PROBLEM_TIMEOUT_MS, RELOCK_HINT_MAX_ATTEMPTS};
use crate::privacy::{PrivacyEvent, SessionSnapshot};
use crate::tray_state::{
    FaillockNotifier, LOCKED_ICON, LockRefusalSummary, TicketCounts, TicketPoll, TraySnapshot,
    apply_state_change_map, needs_ticket_poll, publish_ticket_state_fields, text, ticketed_counts,
};
use crate::window;
use futures_channel::oneshot;
use shisa_core::dbus::{AgentSnapshot, AppStatus, BUS_NAME, FaillockInfo, WindowLockReport};
use shisa_core::error::ShisaResult;
use shisa_core::i18n::Language;
use shisa_core::notifications;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Retry interval while the daemon's ticket state has not yet been confirmed.
const UNCONFIRMED_TICKET_RETRY: Duration = Duration::from_secs(2);
/// Low-frequency fallback check while windows are hidden or tickets remain
/// active (also refreshes `RefusalsSinceLock` for already-running apps).
const ACTIVE_TICKET_FALLBACK: Duration = Duration::from_secs(10);
/// Fallback check interval when a daemon snapshot reports `next_ticket_expiry_ms == 0`.
const UNKNOWN_EXPIRY_FALLBACK: Duration = Duration::from_secs(5);
/// Small margin added to `next_ticket_expiry_ms` so the wakeup occurs strictly
/// after the daemon's ticket deadline instead of spinning early.
const EXPIRY_WAKE_MARGIN: Duration = Duration::from_millis(50);

/// Internal events delivered into the coordinator's highest-priority lane from
/// system-bus ingress, `ui.toml` watcher, and background workers.
pub(crate) enum InternalEvent {
    DaemonOnline,
    DaemonOffline,
    FoldersChanged,
    GlobalLocked,
    StateChanged {
        app: String,
        unlocked: bool,
    },
    LaunchRefused {
        app: String,
    },
    SessionUnlocked,
    LanguageChanged(Language),
    RefreshCompleted {
        seq: u64,
        lock_epoch: u64,
        apps: Option<Vec<AppStatus>>,
        has_folders: Option<bool>,
        refusals: Option<LockRefusalSummary>,
        snapshot: Option<AgentSnapshot>,
        reapply: bool,
        check_clipboard_on_lock: bool,
    },
    HiddenTicketsCompleted {
        seq: u64,
        lock_epoch: u64,
        version: (u64, u64),
        counts: HashMap<String, u32>,
        ticketed: Option<TicketCounts>,
    },
    TicketPollCompleted {
        seq: u64,
        lock_epoch: u64,
        poll: TicketPoll,
        refusals: Option<LockRefusalSummary>,
        next_ticket_expiry_ms: Option<i64>,
    },
    RefusalsReadCompleted {
        seq: u64,
        lock_epoch: u64,
        refusals: Option<LockRefusalSummary>,
        reset_on_error: bool,
    },
    RestoreAuthorized {
        app: String,
        generation: u64,
    },
    RestoreFailed,
    RestoreSnapshotCompleted {
        seq: u64,
        lock_epoch: u64,
        generation: u64,
        app: String,
        snapshot: Option<AgentSnapshot>,
    },
    RestoreWindowResult {
        confirmed: bool,
    },
    HideCompleted {
        hint_relock: bool,
        hidden: bool,
    },
    RelockHintNotDelivered,
    LockOutcome {
        summary: String,
        consumed_unknown_dnd: bool,
    },
    NotificationCoverage {
        seq: u64,
        coverage: notifications::Coverage,
    },
    FaillockStatusRead {
        info: FaillockInfo,
    },
    FolderUnlockFailed,
    SettingsOpened {
        should_raise: bool,
    },
}

/// Side effects emitted by [`CoordinatorState`] for execution on bounded
/// background workers. The coordinator itself performs zero blocking I/O.
pub(crate) enum Effect {
    Refresh {
        lock_epoch: u64,
        reapply: bool,
        check_clipboard_on_lock: bool,
        reset_refusals_on_error: bool,
    },
    PollTickets {
        lock_epoch: u64,
        hidden: HashMap<String, u32>,
    },
    ReadTicketsForHidden {
        lock_epoch: u64,
        version: (u64, u64),
        counts: HashMap<String, u32>,
    },
    ReadRefusals {
        lock_epoch: u64,
        reset_on_error: bool,
    },
    FetchRestoreSnapshot {
        lock_epoch: u64,
        generation: u64,
        app: String,
    },
    HideApp {
        app: String,
        from_window_close: bool,
        hint_relock: bool,
    },
    CheckFaillock,
    WindowSync {
        seq: u64,
        protected: Vec<String>,
        allowed: Vec<String>,
        reapply: bool,
    },
    WindowRestore {
        seq: u64,
        protected: Vec<String>,
        allowed: Vec<String>,
        app: String,
    },
    WindowActivate {
        app: String,
    },
    WindowReapply,
    ReconcilePrivacy(SessionSnapshot),
    DispatchPrivacyEvent(PrivacyEvent),
    StartRestore(RestoreRequest),
    LockAll {
        reply: Option<oneshot::Sender<ShisaResult<WindowLockReport>>>,
        language: Language,
        coverage: notifications::Coverage,
        dnd_hinted: bool,
    },
    VerifyLock {
        reply: oneshot::Sender<WindowLockReport>,
        language: Language,
        coverage: notifications::Coverage,
        dnd_hinted: bool,
    },
    SendRelockHint {
        language: Language,
    },
    Notify {
        message: String,
        timeout_ms: i32,
        icon: &'static str,
    },
    OpenSettings {
        restore: bool,
    },
}

/// Pure, single-owner state machine for the session agent.
pub(crate) struct CoordinatorState {
    pub(crate) daemon_online: bool,
    pub(crate) lock_epoch: u64,
    pub(crate) applied_policy_seq: u64,
    pub(crate) applied_ticket_seq: u64,
    pub(crate) applied_refusal_seq: u64,
    pub(crate) applied_coverage_seq: u64,
    pub(crate) protected_count: usize,
    pub(crate) protected_apps: Vec<String>,
    pub(crate) window_allowed: Vec<String>,
    pub(crate) notification_hiding: Vec<(String, bool)>,
    pub(crate) clear_clipboard_on_lock: bool,
    pub(crate) disable_recent_files: bool,
    pub(crate) has_folders: bool,
    pub(crate) hidden_windows: ((u64, u64), HashMap<String, u32>),
    pub(crate) ticketed: Option<TicketCounts>,
    pub(crate) ticket_grants: HashMap<String, Instant>,
    pub(crate) last_ticket_expiry_ms: i64,
    pub(crate) ticket_expiry_deadline: Option<Instant>,
    pub(crate) next_ticket_fallback: Option<Instant>,
    pub(crate) refusals: LockRefusalSummary,
    pub(crate) language: Language,
    pub(crate) last_lock: Option<String>,
    pub(crate) notification_coverage: notifications::Coverage,
    pub(crate) dnd_hinted: bool,
    pub(crate) relock_hinted: bool,
    pub(crate) relock_hint_attempts: u8,
    pub(crate) tracker: window::Tracker,
    pub(crate) faillock_notifier: FaillockNotifier,
    pub(crate) reapply_deadlines: Vec<Instant>,
    pub(crate) activate_deadlines: Vec<(Instant, String)>,
}

impl CoordinatorState {
    pub(crate) fn new(language: Language) -> Self {
        Self {
            daemon_online: false,
            lock_epoch: 0,
            applied_policy_seq: 0,
            applied_ticket_seq: 0,
            applied_refusal_seq: 0,
            applied_coverage_seq: 0,
            protected_count: 0,
            protected_apps: Vec::new(),
            window_allowed: Vec::new(),
            notification_hiding: Vec::new(),
            clear_clipboard_on_lock: false,
            disable_recent_files: false,
            has_folders: false,
            hidden_windows: Default::default(),
            ticketed: None,
            ticket_grants: HashMap::new(),
            last_ticket_expiry_ms: -1,
            ticket_expiry_deadline: None,
            next_ticket_fallback: None,
            refusals: LockRefusalSummary::default(),
            language,
            last_lock: None,
            notification_coverage: notifications::Coverage::Unconfirmed,
            dnd_hinted: false,
            relock_hinted: false,
            relock_hint_attempts: 0,
            tracker: window::Tracker::default(),
            faillock_notifier: FaillockNotifier::default(),
            reapply_deadlines: Vec::new(),
            activate_deadlines: Vec::new(),
        }
    }

    pub(crate) fn session_snapshot(&self, seq: u64) -> SessionSnapshot {
        let hidden_window_count = self
            .hidden_windows
            .1
            .values()
            .map(|&count| u64::from(count))
            .sum();
        SessionSnapshot {
            seq,
            daemon_online: self.daemon_online,
            protected_apps: self.protected_apps.clone(),
            window_allowed: self.window_allowed.clone(),
            notification_hiding: self.notification_hiding.clone(),
            clear_clipboard_on_lock: self.clear_clipboard_on_lock,
            disable_recent_files: self.disable_recent_files,
            has_folders: self.has_folders,
            hidden_window_count,
        }
    }

    pub(crate) fn tray_snapshot(&self) -> TraySnapshot {
        TraySnapshot {
            protected_count: self.protected_count,
            has_folders: self.has_folders,
            hidden_windows: self.hidden_windows.clone(),
            ticketed: self.ticketed,
            last_lock: self.last_lock.clone(),
            refusals: self.refusals.clone(),
            offline: !self.daemon_online,
            ticket_grants: self.ticket_grants.clone(),
            language: self.language,
        }
    }

    /// Earliest timer deadline across focus-loss relock, exact ticket expiry,
    /// grant-hold expiration, session-unlock reapply, and settings activation.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let mut earliest = self.tracker.next_deadline();
        let consider = |slot: &mut Option<Instant>, candidate: Instant| {
            *slot = Some(match *slot {
                Some(current) => current.min(candidate),
                None => candidate,
            });
        };
        if self.daemon_online && needs_ticket_poll(&self.hidden_windows.1, self.ticketed) {
            if let Some(deadline) = self.ticket_expiry_deadline {
                consider(&mut earliest, deadline);
            }
            if let Some(deadline) = self.next_ticket_fallback {
                consider(&mut earliest, deadline);
            }
        }
        if let Some(&deadline) = self.ticket_grants.values().min() {
            consider(&mut earliest, deadline);
        }
        if let Some(&deadline) = self.reapply_deadlines.iter().min() {
            consider(&mut earliest, deadline);
        }
        if let Some((deadline, _)) = self
            .activate_deadlines
            .iter()
            .min_by_key(|(deadline, _)| *deadline)
        {
            consider(&mut earliest, *deadline);
        }
        earliest
    }

    fn reschedule_ticket_check(&mut self, now: Instant) {
        if !self.daemon_online {
            self.ticket_expiry_deadline = None;
            self.next_ticket_fallback = None;
            return;
        }
        if !needs_ticket_poll(&self.hidden_windows.1, self.ticketed) {
            self.ticket_expiry_deadline = None;
            self.next_ticket_fallback = None;
            return;
        }
        let fallback = if self.ticketed.is_none() {
            UNCONFIRMED_TICKET_RETRY
        } else if self.last_ticket_expiry_ms == 0 {
            UNKNOWN_EXPIRY_FALLBACK
        } else {
            ACTIVE_TICKET_FALLBACK
        };
        self.next_ticket_fallback = Some(now + fallback);
    }

    fn update_expiry_from_snapshot(&mut self, next_ticket_expiry_ms: i64, now: Instant) {
        self.last_ticket_expiry_ms = next_ticket_expiry_ms;
        self.ticket_expiry_deadline = if next_ticket_expiry_ms > 0 {
            Some(now + Duration::from_millis(next_ticket_expiry_ms as u64) + EXPIRY_WAKE_MARGIN)
        } else {
            None
        };
    }

    fn apply_policy_snapshot(
        &mut self,
        seq: u64,
        snapshot: AgentSnapshot,
        now: Instant,
    ) -> (Vec<String>, Vec<String>) {
        self.applied_policy_seq = seq;
        self.protected_apps = snapshot.protected_apps.clone();
        self.window_allowed = snapshot.window_allowed.clone();
        self.notification_hiding = snapshot.notification_hiding;
        self.clear_clipboard_on_lock = snapshot.clear_clipboard_on_lock;
        self.disable_recent_files = snapshot.disable_recent_files;
        self.tracker.relock = snapshot.relock_seconds.into_iter().collect();
        self.tracker.retain_allowed(&self.window_allowed);
        self.update_expiry_from_snapshot(snapshot.next_ticket_expiry_ms, now);
        self.reschedule_ticket_check(now);
        (snapshot.protected_apps, snapshot.window_allowed)
    }

    /// Process all timers that have reached `now`.
    pub(crate) fn on_tick(&mut self, now: Instant, effects: &mut Vec<Effect>) -> bool {
        let mut tray_dirty = false;

        // 1. Focus-loss relock timers (replaces the 250ms relock polling thread).
        let due = self.tracker.take_due(now);
        for app in due {
            if self.tracker.may_relock(&app) {
                effects.push(Effect::HideApp {
                    app,
                    from_window_close: false,
                    hint_relock: true,
                });
            }
        }

        // 2. Expired ticket-grant holds (BP-14).
        let before_grants = self.ticket_grants.len();
        self.ticket_grants.retain(|_, until| now < *until);
        if self.ticket_grants.len() != before_grants {
            tray_dirty = true;
            if self.daemon_online && needs_ticket_poll(&self.hidden_windows.1, self.ticketed) {
                effects.push(Effect::PollTickets {
                    lock_epoch: self.lock_epoch,
                    hidden: self.hidden_windows.1.clone(),
                });
            }
        }

        // 3. Exact ticket expiry or fallback ticket check.
        if self.daemon_online && needs_ticket_poll(&self.hidden_windows.1, self.ticketed) {
            let expiry_due = self
                .ticket_expiry_deadline
                .is_some_and(|deadline| now >= deadline);
            let fallback_due = self
                .next_ticket_fallback
                .is_some_and(|deadline| now >= deadline);
            if expiry_due || fallback_due {
                if expiry_due {
                    self.ticket_expiry_deadline = None;
                }
                self.reschedule_ticket_check(now);
                effects.push(Effect::PollTickets {
                    lock_epoch: self.lock_epoch,
                    hidden: self.hidden_windows.1.clone(),
                });
            }
        }

        // 4. Delayed session-unlock KWin reapplications.
        let mut fire_reapply = false;
        self.reapply_deadlines.retain(|deadline| {
            if now >= *deadline {
                fire_reapply = true;
                false
            } else {
                true
            }
        });
        if fire_reapply {
            effects.push(Effect::Refresh {
                lock_epoch: self.lock_epoch,
                reapply: true,
                check_clipboard_on_lock: false,
                reset_refusals_on_error: false,
            });
        }

        // 5. Delayed settings window activation retries.
        let mut due_activations = Vec::new();
        self.activate_deadlines.retain(|(deadline, app)| {
            if now >= *deadline {
                due_activations.push(app.clone());
                false
            } else {
                true
            }
        });
        for app in due_activations {
            effects.push(Effect::WindowActivate { app });
        }

        tray_dirty
    }

    pub(crate) fn on_action(
        &mut self,
        action: Action,
        restore_gate: &RestoreGate,
        now: Instant,
        effects: &mut Vec<Effect>,
    ) -> bool {
        match action {
            Action::LockAll => {
                restore_gate.invalidate();
                self.lock_epoch = self.lock_epoch.wrapping_add(1);
                self.ticket_grants.clear();
                effects.push(Effect::LockAll {
                    reply: None,
                    language: self.language,
                    coverage: self.notification_coverage,
                    dnd_hinted: self.dnd_hinted,
                });
                true
            }
            Action::LockAllWithReply(reply) => {
                restore_gate.invalidate();
                self.lock_epoch = self.lock_epoch.wrapping_add(1);
                self.ticket_grants.clear();
                effects.push(Effect::LockAll {
                    reply: Some(reply),
                    language: self.language,
                    coverage: self.notification_coverage,
                    dnd_hinted: self.dnd_hinted,
                });
                true
            }
            Action::VerifyLockReport(reply) => {
                effects.push(Effect::VerifyLock {
                    reply,
                    language: self.language,
                    coverage: self.notification_coverage,
                    dnd_hinted: self.dnd_hinted,
                });
                false
            }
            Action::Unlock(request) => {
                if request.is_current() {
                    effects.push(Effect::StartRestore(request));
                }
                false
            }
            Action::WindowFocused(app) => {
                self.tracker.on_focused(&app);
                false
            }
            Action::WindowUnfocused(app) => {
                self.tracker.on_unfocused(&app, now);
                // Immediate preset (`delay == 1`) is due at `now`.
                self.on_tick(now, effects)
            }
            Action::AppWindowClosed(app) => {
                effects.push(Effect::HideApp {
                    app,
                    from_window_close: true,
                    hint_relock: false,
                });
                false
            }
            Action::HiddenWindows(version, counts) => {
                if version <= self.hidden_windows.0 {
                    return false;
                }
                // Keep existing `ticketed` until the daemon read returns so the
                // tray transitions atomically without flashing unconfirmed blue
                // (BP-12, BP-15).
                effects.push(Effect::ReadTicketsForHidden {
                    lock_epoch: self.lock_epoch,
                    version,
                    counts,
                });
                false
            }
            Action::MediaWindows(version, windows) => {
                effects.push(Effect::DispatchPrivacyEvent(
                    PrivacyEvent::WindowPidsReported { version, windows },
                ));
                false
            }
            Action::DolphinActivity(pid) => {
                effects.push(Effect::DispatchPrivacyEvent(
                    PrivacyEvent::DolphinActivity { pid },
                ));
                false
            }
            Action::OpenSettings => {
                effects.push(Effect::OpenSettings { restore: false });
                false
            }
            Action::OpenRestore => {
                effects.push(Effect::OpenSettings { restore: true });
                false
            }
        }
    }

    pub(crate) fn on_internal(
        &mut self,
        event: InternalEvent,
        restore_gate: &RestoreGate,
        now: Instant,
        effects: &mut Vec<Effect>,
    ) -> bool {
        match event {
            InternalEvent::DaemonOnline => {
                let reconnected = !self.daemon_online;
                self.daemon_online = true;
                if reconnected {
                    self.lock_epoch = self.lock_epoch.wrapping_add(1);
                    self.reschedule_ticket_check(now);
                }
                effects.push(Effect::Refresh {
                    lock_epoch: self.lock_epoch,
                    reapply: false,
                    check_clipboard_on_lock: false,
                    reset_refusals_on_error: false,
                });
                reconnected
            }
            InternalEvent::DaemonOffline => {
                if !self.daemon_online {
                    return false;
                }
                self.daemon_online = false;
                self.lock_epoch = self.lock_epoch.wrapping_add(1);
                self.refusals = LockRefusalSummary::default();
                self.ticket_expiry_deadline = None;
                self.next_ticket_fallback = None;
                effects.push(Effect::ReconcilePrivacy(
                    self.session_snapshot(self.applied_policy_seq),
                ));
                true
            }
            InternalEvent::FoldersChanged => {
                effects.push(Effect::DispatchPrivacyEvent(PrivacyEvent::FoldersChanged));
                effects.push(Effect::Refresh {
                    lock_epoch: self.lock_epoch,
                    reapply: false,
                    check_clipboard_on_lock: false,
                    reset_refusals_on_error: false,
                });
                false
            }
            InternalEvent::GlobalLocked => {
                restore_gate.invalidate();
                self.lock_epoch = self.lock_epoch.wrapping_add(1);
                self.ticket_grants.clear();
                self.ticket_expiry_deadline = None;
                effects.push(Effect::Refresh {
                    lock_epoch: self.lock_epoch,
                    reapply: false,
                    check_clipboard_on_lock: true,
                    reset_refusals_on_error: true,
                });
                true
            }
            InternalEvent::StateChanged { app, unlocked } => {
                apply_state_change_map(
                    &self.hidden_windows.1,
                    &mut self.ticket_grants,
                    &app,
                    unlocked,
                    now,
                );
                effects.push(Effect::Refresh {
                    lock_epoch: self.lock_epoch,
                    reapply: false,
                    check_clipboard_on_lock: false,
                    reset_refusals_on_error: false,
                });
                true
            }
            InternalEvent::LaunchRefused { app } => {
                effects.push(Effect::DispatchPrivacyEvent(PrivacyEvent::LaunchRefused {
                    app,
                }));
                effects.push(Effect::ReadRefusals {
                    lock_epoch: self.lock_epoch,
                    reset_on_error: false,
                });
                effects.push(Effect::CheckFaillock);
                false
            }
            InternalEvent::SessionUnlocked => {
                self.reapply_deadlines
                    .push(now + Duration::from_millis(300));
                self.reapply_deadlines
                    .push(now + Duration::from_millis(1200));
                false
            }
            InternalEvent::LanguageChanged(language) => {
                if self.language == language {
                    return false;
                }
                self.language = language;
                true
            }
            InternalEvent::RefreshCompleted {
                seq,
                lock_epoch,
                apps,
                has_folders,
                refusals,
                snapshot,
                reapply,
                check_clipboard_on_lock,
            } => {
                if lock_epoch < self.lock_epoch {
                    return false;
                }
                let mut tray_dirty = false;
                if let Some(apps) = apps
                    && seq >= self.applied_ticket_seq
                {
                    self.applied_ticket_seq = seq;
                    let counts = ticketed_counts(&apps, &self.hidden_windows.1);
                    self.protected_count = apps.len();
                    if let Some(has_folders) = has_folders {
                        self.has_folders = has_folders;
                    }
                    publish_ticket_state_fields(
                        &mut self.ticketed,
                        &mut self.ticket_grants,
                        Some(counts),
                        now,
                    );
                    self.reschedule_ticket_check(now);
                    tray_dirty = true;
                }
                if let Some(refusals) = refusals
                    && seq >= self.applied_refusal_seq
                {
                    self.applied_refusal_seq = seq;
                    if self.refusals != refusals {
                        self.refusals = refusals;
                        tray_dirty = true;
                    }
                }
                if let Some(snapshot) = snapshot {
                    if seq >= self.applied_policy_seq {
                        let (protected, allowed) = self.apply_policy_snapshot(seq, snapshot, now);
                        effects.push(Effect::WindowSync {
                            seq,
                            protected,
                            allowed,
                            reapply,
                        });
                        effects.push(Effect::ReconcilePrivacy(self.session_snapshot(seq)));
                    } else if reapply {
                        effects.push(Effect::WindowReapply);
                    }
                    if check_clipboard_on_lock {
                        effects.push(Effect::DispatchPrivacyEvent(PrivacyEvent::GlobalLocked));
                    }
                } else if reapply {
                    effects.push(Effect::WindowReapply);
                }
                tray_dirty
            }
            InternalEvent::HiddenTicketsCompleted {
                seq,
                lock_epoch,
                version,
                counts,
                ticketed,
            } => {
                if version <= self.hidden_windows.0 {
                    return false;
                }
                self.ticket_grants
                    .retain(|app, until| now < *until && counts.contains_key(app));
                self.hidden_windows = (version, counts);
                if lock_epoch == self.lock_epoch && seq >= self.applied_ticket_seq {
                    self.applied_ticket_seq = seq;
                    publish_ticket_state_fields(
                        &mut self.ticketed,
                        &mut self.ticket_grants,
                        ticketed,
                        now,
                    );
                } else if self.daemon_online
                    && needs_ticket_poll(&self.hidden_windows.1, self.ticketed)
                {
                    effects.push(Effect::PollTickets {
                        lock_epoch: self.lock_epoch,
                        hidden: self.hidden_windows.1.clone(),
                    });
                }
                self.reschedule_ticket_check(now);
                true
            }
            InternalEvent::TicketPollCompleted {
                seq,
                lock_epoch,
                poll,
                refusals,
                next_ticket_expiry_ms,
            } => {
                if !self.daemon_online
                    || lock_epoch < self.lock_epoch
                    || seq < self.applied_ticket_seq
                {
                    return false;
                }
                let mut tray_dirty = false;
                self.applied_ticket_seq = seq;
                match poll {
                    TicketPoll::Skip => {}
                    TicketPoll::Confirmed(counts) => {
                        let prev = self.ticketed;
                        publish_ticket_state_fields(
                            &mut self.ticketed,
                            &mut self.ticket_grants,
                            Some(counts),
                            now,
                        );
                        tray_dirty |= self.ticketed != prev;
                        if let Some(expiry_ms) = next_ticket_expiry_ms {
                            self.update_expiry_from_snapshot(expiry_ms, now);
                        } else if counts.total == 0 {
                            self.update_expiry_from_snapshot(-1, now);
                        }
                    }
                    TicketPoll::Unconfirmed => {
                        let prev = self.ticketed;
                        publish_ticket_state_fields(
                            &mut self.ticketed,
                            &mut self.ticket_grants,
                            None,
                            now,
                        );
                        tray_dirty |= self.ticketed != prev;
                    }
                }
                if let Some(refusals) = refusals
                    && seq >= self.applied_refusal_seq
                {
                    self.applied_refusal_seq = seq;
                    if self.refusals != refusals {
                        self.refusals = refusals;
                        tray_dirty = true;
                    }
                }
                self.reschedule_ticket_check(now);
                tray_dirty
            }
            InternalEvent::RefusalsReadCompleted {
                seq,
                lock_epoch,
                refusals,
                reset_on_error,
            } => {
                if lock_epoch < self.lock_epoch || seq < self.applied_refusal_seq {
                    return false;
                }
                let next = match refusals {
                    Some(summary) => summary,
                    None if reset_on_error => LockRefusalSummary::default(),
                    None => return false,
                };
                self.applied_refusal_seq = seq;
                if self.refusals == next {
                    return false;
                }
                self.refusals = next;
                true
            }
            InternalEvent::RestoreAuthorized { app, generation } => {
                if generation != restore_gate.generation() {
                    return false;
                }
                effects.push(Effect::FetchRestoreSnapshot {
                    lock_epoch: self.lock_epoch,
                    generation,
                    app,
                });
                false
            }
            InternalEvent::RestoreFailed | InternalEvent::FolderUnlockFailed => {
                effects.push(Effect::CheckFaillock);
                false
            }
            InternalEvent::RestoreSnapshotCompleted {
                seq,
                lock_epoch,
                generation,
                app,
                snapshot,
            } => {
                if generation != restore_gate.generation() || lock_epoch < self.lock_epoch {
                    return false;
                }
                let Some(snapshot) = snapshot else {
                    effects.push(Effect::Notify {
                        message: text(
                            self.language,
                            "窗口恢复未确认",
                            "Window restore was not confirmed",
                        )
                        .to_string(),
                        timeout_ms: NOTIFY_PROBLEM_TIMEOUT_MS,
                        icon: "shisa-tray-symbolic",
                    });
                    return false;
                };
                if seq < self.applied_policy_seq {
                    return false;
                }
                let (protected, allowed) = self.apply_policy_snapshot(seq, snapshot, now);
                effects.push(Effect::WindowRestore {
                    seq,
                    protected,
                    allowed,
                    app,
                });
                effects.push(Effect::ReconcilePrivacy(self.session_snapshot(seq)));
                false
            }
            InternalEvent::RestoreWindowResult { confirmed } => {
                if !confirmed {
                    effects.push(Effect::Notify {
                        message: text(
                            self.language,
                            "窗口恢复未确认",
                            "Window restore was not confirmed",
                        )
                        .to_string(),
                        timeout_ms: NOTIFY_PROBLEM_TIMEOUT_MS,
                        icon: "shisa-tray-symbolic",
                    });
                }
                false
            }
            InternalEvent::HideCompleted {
                hint_relock,
                hidden,
            } => {
                if hint_relock
                    && hidden
                    && !self.relock_hinted
                    && self.relock_hint_attempts < RELOCK_HINT_MAX_ATTEMPTS
                {
                    self.relock_hinted = true;
                    self.relock_hint_attempts += 1;
                    effects.push(Effect::SendRelockHint {
                        language: self.language,
                    });
                }
                false
            }
            InternalEvent::RelockHintNotDelivered => {
                self.relock_hinted = false;
                false
            }
            InternalEvent::LockOutcome {
                summary,
                consumed_unknown_dnd,
            } => {
                self.dnd_hinted |= consumed_unknown_dnd;
                self.last_lock = Some(summary);
                true
            }
            InternalEvent::NotificationCoverage { seq, coverage } => {
                if seq >= self.applied_coverage_seq {
                    self.applied_coverage_seq = seq;
                    self.notification_coverage = coverage;
                }
                false
            }
            InternalEvent::FaillockStatusRead { info } => {
                if let Some(message) =
                    self.faillock_notifier
                        .maybe_message(info, now, self.language)
                {
                    effects.push(Effect::Notify {
                        message,
                        timeout_ms: NOTIFY_PROBLEM_TIMEOUT_MS,
                        icon: LOCKED_ICON,
                    });
                }
                false
            }
            InternalEvent::SettingsOpened { should_raise } => {
                if should_raise {
                    self.activate_deadlines
                        .push((now + Duration::from_millis(300), BUS_NAME.to_string()));
                    self.activate_deadlines
                        .push((now + Duration::from_millis(900), BUS_NAME.to_string()));
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, unlocked: bool) -> AppStatus {
        AppStatus {
            id: id.into(),
            unlocked,
            configured_paths: Vec::new(),
            effective_paths: Vec::new(),
        }
    }

    #[test]
    fn stale_seq_and_pre_lock_epoch_results_are_dropped() {
        let mut state = CoordinatorState::new(Language::En);
        let gate = RestoreGate::default();
        let t0 = Instant::now();
        let mut effects = Vec::new();

        state.on_internal(InternalEvent::DaemonOnline, &gate, t0, &mut effects);
        let online_epoch = state.lock_epoch;
        effects.clear();

        // Apply seq=2 with one active ticket.
        state.on_internal(
            InternalEvent::RefreshCompleted {
                seq: 2,
                lock_epoch: online_epoch,
                apps: Some(vec![app("chat", true)]),
                has_folders: Some(false),
                refusals: None,
                snapshot: Some(AgentSnapshot {
                    protected_apps: vec!["chat".into()],
                    window_allowed: vec!["chat".into()],
                    next_ticket_expiry_ms: 60_000,
                    ..Default::default()
                }),
                reapply: false,
                check_clipboard_on_lock: false,
            },
            &gate,
            t0,
            &mut effects,
        );
        assert_eq!(
            state.ticketed,
            Some(TicketCounts {
                hidden: 0,
                total: 1
            })
        );
        effects.clear();

        // Out-of-order older seq=1 cannot revert tickets or window policy.
        state.on_internal(
            InternalEvent::RefreshCompleted {
                seq: 1,
                lock_epoch: online_epoch,
                apps: Some(vec![app("chat", false)]),
                has_folders: Some(true),
                refusals: None,
                snapshot: Some(AgentSnapshot {
                    protected_apps: vec!["old".into()],
                    window_allowed: Vec::new(),
                    next_ticket_expiry_ms: -1,
                    ..Default::default()
                }),
                reapply: false,
                check_clipboard_on_lock: false,
            },
            &gate,
            t0,
            &mut effects,
        );
        assert_eq!(
            state.ticketed,
            Some(TicketCounts {
                hidden: 0,
                total: 1
            })
        );
        assert_eq!(state.protected_apps, vec!["chat"]);
        assert!(effects.is_empty());

        // GlobalLocked advances lock_epoch and invalidates pre-lock reads.
        state.on_internal(InternalEvent::GlobalLocked, &gate, t0, &mut effects);
        let locked_epoch = state.lock_epoch;
        assert!(locked_epoch > online_epoch);
        effects.clear();

        // Lock refresh arrives first with 0 tickets.
        state.on_internal(
            InternalEvent::RefreshCompleted {
                seq: 3,
                lock_epoch: locked_epoch,
                apps: Some(vec![app("chat", false)]),
                has_folders: Some(false),
                refusals: None,
                snapshot: Some(AgentSnapshot {
                    protected_apps: vec!["chat".into()],
                    window_allowed: Vec::new(),
                    next_ticket_expiry_ms: -1,
                    ..Default::default()
                }),
                reapply: false,
                check_clipboard_on_lock: false,
            },
            &gate,
            t0,
            &mut effects,
        );
        assert_eq!(state.ticketed, Some(TicketCounts::default()));

        // A late poll started before the lock (even with a larger seq) is dropped.
        state.on_internal(
            InternalEvent::TicketPollCompleted {
                seq: 99,
                lock_epoch: online_epoch,
                poll: TicketPoll::Confirmed(TicketCounts {
                    hidden: 0,
                    total: 1,
                }),
                refusals: None,
                next_ticket_expiry_ms: None,
            },
            &gate,
            t0,
            &mut effects,
        );
        assert_eq!(state.ticketed, Some(TicketCounts::default()));
    }

    #[test]
    fn reconnect_clears_refusals_and_refreshes_on_return() {
        let mut state = CoordinatorState::new(Language::En);
        let gate = RestoreGate::default();
        let t0 = Instant::now();
        let mut effects = Vec::new();

        state.on_internal(InternalEvent::DaemonOnline, &gate, t0, &mut effects);
        assert!(state.daemon_online);
        assert!(effects.iter().any(|e| matches!(e, Effect::Refresh { .. })));

        state.refusals = LockRefusalSummary {
            generation: 1,
            count: 3,
            app_ids: vec!["chat".into()],
            app_names: vec!["Chat".into()],
        };
        effects.clear();

        assert!(state.on_internal(InternalEvent::DaemonOffline, &gate, t0, &mut effects));
        assert!(!state.daemon_online);
        assert_eq!(state.refusals.count, 0);
        assert_eq!(state.next_deadline(), None);

        // Reconnect increments lock_epoch and triggers a fresh Refresh.
        let offline_epoch = state.lock_epoch;
        assert!(state.on_internal(InternalEvent::DaemonOnline, &gate, t0, &mut effects));
        assert!(state.daemon_online);
        assert!(state.lock_epoch > offline_epoch);
        assert!(effects.iter().any(|e| matches!(e, Effect::Refresh { .. })));
    }

    #[test]
    fn exact_ticket_expiry_and_relock_timers_wake_without_polling() {
        let mut state = CoordinatorState::new(Language::En);
        let gate = RestoreGate::default();
        let t0 = Instant::now();
        let mut effects = Vec::new();

        state.on_internal(InternalEvent::DaemonOnline, &gate, t0, &mut effects);
        let epoch = state.lock_epoch;
        effects.clear();

        // Snapshot with a 3-second ticket expiry and a 5-second unfocus relock.
        state.on_internal(
            InternalEvent::RefreshCompleted {
                seq: 1,
                lock_epoch: epoch,
                apps: Some(vec![app("chat", true)]),
                has_folders: Some(false),
                refusals: None,
                snapshot: Some(AgentSnapshot {
                    protected_apps: vec!["chat".into()],
                    window_allowed: vec!["chat".into()],
                    relock_seconds: vec![("chat".into(), 5)],
                    next_ticket_expiry_ms: 3_000,
                    ..Default::default()
                }),
                reapply: false,
                check_clipboard_on_lock: false,
            },
            &gate,
            t0,
            &mut effects,
        );
        effects.clear();

        // Next deadline matches exact ticket expiry (+50ms guard).
        let expected_ticket = t0 + Duration::from_millis(3_050);
        assert_eq!(state.next_deadline(), Some(expected_ticket));

        // Window loses focus at t0 + 1s -> relock due at t0 + 6s.
        state.on_action(
            Action::WindowUnfocused("chat".into()),
            &gate,
            t0 + Duration::from_secs(1),
            &mut effects,
        );
        assert_eq!(state.next_deadline(), Some(expected_ticket));

        // Ticket expiry fires at t0 + 3.05s.
        state.on_tick(expected_ticket, &mut effects);
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::PollTickets { .. }))
        );
        effects.clear();

        // Daemon confirms first ticket expired while another ticket remains
        // for 2 more seconds -> coordinator re-arms the exact deadline.
        state.on_internal(
            InternalEvent::TicketPollCompleted {
                seq: 2,
                lock_epoch: epoch,
                poll: TicketPoll::Confirmed(TicketCounts {
                    hidden: 0,
                    total: 1,
                }),
                refusals: None,
                next_ticket_expiry_ms: Some(2_000),
            },
            &gate,
            expected_ticket,
            &mut effects,
        );
        let expected_second_ticket = expected_ticket + Duration::from_millis(2_050);
        assert_eq!(state.next_deadline(), Some(expected_second_ticket));

        // Second ticket expires -> daemon confirms no tickets remain.
        state.on_internal(
            InternalEvent::TicketPollCompleted {
                seq: 3,
                lock_epoch: epoch,
                poll: TicketPoll::Confirmed(TicketCounts::default()),
                refusals: None,
                next_ticket_expiry_ms: None,
            },
            &gate,
            expected_second_ticket,
            &mut effects,
        );
        // Only the focus-loss relock timer at t0 + 6s remains.
        assert_eq!(state.next_deadline(), Some(t0 + Duration::from_secs(6)));

        // Focus-loss relock fires precisely at t0 + 6s.
        state.on_tick(t0 + Duration::from_secs(6), &mut effects);
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::HideApp {
                app,
                hint_relock: true,
                ..
            } if app == "chat"
        )));
        // Once idle with no hidden windows, no tickets, and no unfocused clocks -> zero timers!
        assert_eq!(state.next_deadline(), None);
    }

    #[test]
    fn stale_hidden_tickets_still_updates_inventory_and_repolls() {
        let mut state = CoordinatorState::new(Language::En);
        let gate = RestoreGate::default();
        let t0 = Instant::now();
        let mut effects = Vec::new();

        state.on_internal(InternalEvent::DaemonOnline, &gate, t0, &mut effects);
        let pre_epoch = state.lock_epoch;
        state.ticketed = Some(TicketCounts {
            hidden: 0,
            total: 1,
        });
        // LockAll advances lock_epoch before the earlier hidden-ticket read returns.
        state.on_action(Action::LockAll, &gate, t0, &mut effects);
        effects.clear();

        let counts = HashMap::from([("chat".into(), 1)]);
        assert!(state.on_internal(
            InternalEvent::HiddenTicketsCompleted {
                seq: 1,
                lock_epoch: pre_epoch,
                version: (1, 1),
                counts: counts.clone(),
                ticketed: Some(TicketCounts {
                    hidden: 1,
                    total: 1,
                }),
            },
            &gate,
            t0,
            &mut effects,
        ));
        // Inventory updates, stale ticket count is NOT applied, and an immediate
        // repoll is dispatched at the current lock_epoch.
        assert_eq!(state.hidden_windows, ((1, 1), counts.clone()));
        assert_eq!(
            state.ticketed,
            Some(TicketCounts {
                hidden: 0,
                total: 1,
            })
        );
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::PollTickets { lock_epoch, hidden }
                if *lock_epoch == state.lock_epoch && *hidden == counts
        )));
    }
}
