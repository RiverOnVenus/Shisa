//! Dedicated bounded I/O workers driven by the single-owner coordinator.
//!
//! Each worker owns its external resources exclusively (reusable D-Bus
//! connections, KWin backend, settings launcher) and reports completions back
//! to the coordinator's internal mailbox lane tagged with monotonic sequence
//! and lock-epoch numbers.

use crate::actions::{Mailbox, RestoreRequest};
use crate::coordinator::{Effect, InternalEvent};
use crate::lock_ops::{
    NOTIFY_PROBLEM_TIMEOUT_MS, UnlockOutcome, authenticate_restore, complete_lock_all,
    daemon_reads, emit_lock_notification, hide_app, lock, lock_failure_summary, notify,
    send_lock_popup, send_relock_hint,
};
use crate::privacy::{
    ModuleContext, PrivacyEvent, PrivacyRegistry, SessionSnapshot, default_registry,
};
use crate::reconcile::verify_backend_lock;
use crate::settings_launch::SettingsClient;
use crate::tray_state::{
    LockRefusalSummary, TicketPoll, read_refusals, resolve_app_names, ticket_poll, ticketed_counts,
    update_refusal_summary,
};
use crate::window::{self, SessionPrivacyOps};
use futures_channel::oneshot;
use shisa_core::dbus::{
    LockRefusalReport, ManagerProxyBlocking, NotificationFileStatus, RecentFilesFileStatus,
    WindowLockReport,
};
use shisa_core::error::{ErrorCode, ShisaError, ShisaResult};
use shisa_core::i18n::Language;
use shisa_core::privacy::{HealthCheckItem, ModuleFileStatus, ModuleStatusReport};
use shisa_core::{notifications, recent_files};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::Duration;
use tracing::{debug, info, warn};
use zbus::blocking::Connection;

const RESTORE_WORKER_QUEUE_CAPACITY: usize = 64;
const SETTINGS_REAP_INTERVAL: Duration = Duration::from_secs(2);

/// Collection of worker handles dispatched by the coordinator event loop.
pub(crate) struct Workers {
    daemon: DaemonIoHandle,
    window: WindowWorkerHandle,
    lock: LockWorkerHandle,
    restore: RestoreWorkerHandle,
    privacy: PrivacyWorkerHandle,
}

impl Workers {
    pub(crate) fn start(
        mailbox: Arc<Mailbox<InternalEvent>>,
        backend: Option<Box<dyn window::Backend>>,
        privacy: PrivacyWorkerHandle,
    ) -> Self {
        let daemon = DaemonIoHandle::start(mailbox.clone());
        let window = WindowWorkerHandle::start(backend, mailbox.clone());
        let lock = LockWorkerHandle::start(window.clone(), mailbox.clone());
        let restore = RestoreWorkerHandle::start(mailbox);
        Self {
            daemon,
            window,
            lock,
            restore,
            privacy,
        }
    }

    pub(crate) fn dispatch(&self, effect: Effect) {
        match effect {
            Effect::Refresh {
                lock_epoch,
                reapply,
                check_clipboard_on_lock,
                reset_refusals_on_error,
            } => self.daemon.request_refresh(PendingRefresh {
                lock_epoch,
                reapply,
                check_clipboard_on_lock,
                reset_refusals_on_error,
            }),
            Effect::PollTickets { lock_epoch, hidden } => {
                self.daemon
                    .send(DaemonJob::PollTickets { lock_epoch, hidden });
            }
            Effect::ReadTicketsForHidden {
                lock_epoch,
                version,
                counts,
            } => {
                self.daemon.send(DaemonJob::ReadTicketsForHidden {
                    lock_epoch,
                    version,
                    counts,
                });
            }
            Effect::ReadRefusals {
                lock_epoch,
                reset_on_error,
            } => {
                self.daemon.send(DaemonJob::ReadRefusals {
                    lock_epoch,
                    reset_on_error,
                });
            }
            Effect::FetchRestoreSnapshot {
                lock_epoch,
                generation,
                app,
            } => {
                self.daemon.send(DaemonJob::FetchRestoreSnapshot {
                    lock_epoch,
                    generation,
                    app,
                });
            }
            Effect::HideApp {
                app,
                from_window_close,
                hint_relock,
            } => {
                self.daemon.send(DaemonJob::HideApp {
                    app,
                    from_window_close,
                    hint_relock,
                });
            }
            Effect::CheckFaillock => {
                self.daemon.send(DaemonJob::CheckFaillock);
            }
            Effect::WindowSync {
                seq,
                protected,
                allowed,
                reapply,
            } => {
                self.window.send(WindowJob::Sync {
                    seq,
                    protected,
                    allowed,
                    reapply,
                });
            }
            Effect::WindowRestore {
                seq,
                protected,
                allowed,
                app,
            } => {
                self.window.send(WindowJob::Restore {
                    seq,
                    protected,
                    allowed,
                    app,
                });
            }
            Effect::WindowActivate { app } => {
                self.window.send(WindowJob::Activate { app });
            }
            Effect::WindowReapply => {
                self.window.send(WindowJob::Reapply);
            }
            Effect::ReconcilePrivacy(snapshot) => {
                self.privacy.reconcile(snapshot);
            }
            Effect::DispatchPrivacyEvent(event) => {
                self.privacy.send(PrivacyJob::Event(event));
            }
            Effect::StartRestore(request) => {
                self.restore.send(request);
            }
            Effect::LockAll {
                reply,
                language,
                coverage,
                dnd_hinted,
            } => {
                self.lock.send(LockJob::LockAll {
                    reply,
                    language,
                    coverage,
                    dnd_hinted,
                });
            }
            Effect::VerifyLock {
                reply,
                language,
                coverage,
                dnd_hinted,
            } => {
                self.lock.send(LockJob::VerifyLock {
                    reply,
                    language,
                    coverage,
                    dnd_hinted,
                });
            }
            Effect::SendRelockHint { language } => {
                self.lock.send(LockJob::SendRelockHint { language });
            }
            Effect::Notify {
                message,
                timeout_ms,
                icon,
            } => {
                self.lock.send(LockJob::Notify {
                    message,
                    timeout_ms,
                    icon,
                });
            }
            Effect::OpenSettings { restore } => {
                self.privacy.send(PrivacyJob::OpenSettings { restore });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// DaemonIoWorker: serializes all short-timeout shisad reads and Hide calls,
// assigning strictly monotonic sequence numbers matching real server read order.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct PendingRefresh {
    lock_epoch: u64,
    reapply: bool,
    check_clipboard_on_lock: bool,
    reset_refusals_on_error: bool,
}

enum DaemonJob {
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
}

#[derive(Default)]
struct DaemonIoQueue {
    refresh: Option<PendingRefresh>,
    jobs: VecDeque<DaemonJob>,
    closed: bool,
}

#[derive(Clone)]
struct DaemonIoHandle {
    inner: Arc<(Mutex<DaemonIoQueue>, Condvar)>,
}

impl DaemonIoHandle {
    fn start(mailbox: Arc<Mailbox<InternalEvent>>) -> Self {
        let inner = Arc::new((Mutex::new(DaemonIoQueue::default()), Condvar::new()));
        let worker_queue = inner.clone();
        thread::Builder::new()
            .name("daemon-io".into())
            .spawn(move || daemon_io_loop(worker_queue, mailbox))
            .expect("daemon-io thread");
        Self { inner }
    }

    fn request_refresh(&self, next: PendingRefresh) {
        let mut queue = self.inner.0.lock().unwrap();
        queue.refresh = Some(match queue.refresh {
            Some(prev) => PendingRefresh {
                lock_epoch: prev.lock_epoch.max(next.lock_epoch),
                reapply: prev.reapply || next.reapply,
                check_clipboard_on_lock: prev.check_clipboard_on_lock
                    || next.check_clipboard_on_lock,
                reset_refusals_on_error: prev.reset_refusals_on_error
                    || next.reset_refusals_on_error,
            },
            None => next,
        });
        self.inner.1.notify_one();
    }

    fn send(&self, job: DaemonJob) {
        let mut queue = self.inner.0.lock().unwrap();
        queue.jobs.push_back(job);
        self.inner.1.notify_one();
    }
}

enum NextDaemonWork {
    Refresh(PendingRefresh),
    Job(DaemonJob),
    Closed,
}

fn ensure_daemon_conn(slot: &mut Option<Connection>) -> Option<&Connection> {
    if slot.as_ref().is_some_and(Connection::is_closed) {
        *slot = None;
    }
    if slot.is_none() {
        *slot = daemon_reads().ok();
    }
    slot.as_ref()
}

fn daemon_io_loop(
    queue: Arc<(Mutex<DaemonIoQueue>, Condvar)>,
    mailbox: Arc<Mailbox<InternalEvent>>,
) {
    let mut conn: Option<Connection> = None;
    let mut next_seq: u64 = 0;
    let mut refusal_cache = LockRefusalSummary::default();

    let mut alloc_seq = || -> u64 {
        next_seq = next_seq.wrapping_add(1);
        next_seq
    };

    loop {
        let work = {
            let mut guard = queue.0.lock().unwrap();
            loop {
                if let Some(job) = guard.jobs.pop_front() {
                    break NextDaemonWork::Job(job);
                }
                if let Some(refresh) = guard.refresh.take() {
                    break NextDaemonWork::Refresh(refresh);
                }
                if guard.closed {
                    break NextDaemonWork::Closed;
                }
                guard = queue.1.wait(guard).unwrap();
            }
        };

        match work {
            NextDaemonWork::Closed => return,
            NextDaemonWork::Refresh(req) => {
                let Some(connection) = ensure_daemon_conn(&mut conn) else {
                    if req.reapply {
                        let seq = alloc_seq();
                        mailbox.send_internal(InternalEvent::RefreshCompleted {
                            seq,
                            lock_epoch: req.lock_epoch,
                            apps: None,
                            has_folders: None,
                            refusals: req
                                .reset_refusals_on_error
                                .then(LockRefusalSummary::default),
                            snapshot: None,
                            reapply: true,
                            check_clipboard_on_lock: false,
                        });
                    }
                    continue;
                };
                let Ok(manager) = ManagerProxyBlocking::new(connection) else {
                    conn = None;
                    continue;
                };
                let apps = match manager.list_apps() {
                    Ok(apps) => Some(apps),
                    Err(error) => {
                        debug!("list apps: {error}");
                        conn = None;
                        None
                    }
                };
                let has_folders = if apps.is_some() {
                    manager.has_folders().ok()
                } else {
                    None
                };
                let refusal_report = if apps.is_some() {
                    read_refusals(manager.refusals_since_lock())
                        .or_else(|| req.reset_refusals_on_error.then(LockRefusalReport::default))
                } else if req.reset_refusals_on_error {
                    Some(LockRefusalReport::default())
                } else {
                    None
                };
                let refusals = refusal_report.map(|report| {
                    let _ =
                        update_refusal_summary(&mut refusal_cache, Some(report), resolve_app_names);
                    refusal_cache.clone()
                });
                let snapshot = if apps.is_some() {
                    match manager.get_agent_snapshot() {
                        Ok(snapshot) => Some(snapshot),
                        Err(error) => {
                            warn!("agent snapshot: {error}");
                            None
                        }
                    }
                } else {
                    None
                };
                let seq = alloc_seq();
                mailbox.send_internal(InternalEvent::RefreshCompleted {
                    seq,
                    lock_epoch: req.lock_epoch,
                    apps,
                    has_folders,
                    refusals,
                    snapshot,
                    reapply: req.reapply,
                    check_clipboard_on_lock: req.check_clipboard_on_lock,
                });
            }
            NextDaemonWork::Job(DaemonJob::PollTickets { lock_epoch, hidden }) => {
                let read = ensure_daemon_conn(&mut conn).map(|connection| {
                    ManagerProxyBlocking::new(connection).and_then(|manager| manager.list_apps())
                });
                let poll = ticket_poll(&hidden, false, read);
                let (refusals, next_ticket_expiry_ms) = match poll {
                    TicketPoll::Unconfirmed => {
                        conn = None;
                        (None, None)
                    }
                    TicketPoll::Confirmed(counts) => {
                        let manager = ensure_daemon_conn(&mut conn)
                            .and_then(|connection| ManagerProxyBlocking::new(connection).ok());
                        let refusals = manager
                            .as_ref()
                            .and_then(|manager| read_refusals(manager.refusals_since_lock()))
                            .map(|report| {
                                let _ = update_refusal_summary(
                                    &mut refusal_cache,
                                    Some(report),
                                    resolve_app_names,
                                );
                                refusal_cache.clone()
                            });
                        let next_ticket_expiry_ms = if counts.total > 0 {
                            manager
                                .as_ref()
                                .and_then(|manager| manager.get_agent_snapshot().ok())
                                .map(|snapshot| snapshot.next_ticket_expiry_ms)
                        } else {
                            None
                        };
                        (refusals, next_ticket_expiry_ms)
                    }
                    TicketPoll::Skip => (None, None),
                };
                let seq = alloc_seq();
                mailbox.send_internal(InternalEvent::TicketPollCompleted {
                    seq,
                    lock_epoch,
                    poll,
                    refusals,
                    next_ticket_expiry_ms,
                });
            }
            NextDaemonWork::Job(DaemonJob::ReadTicketsForHidden {
                lock_epoch,
                version,
                counts,
            }) => {
                let apps = ensure_daemon_conn(&mut conn)
                    .and_then(|connection| ManagerProxyBlocking::new(connection).ok())
                    .and_then(|manager| manager.list_apps().ok());
                if apps.is_none() {
                    conn = None;
                }
                let ticketed = apps.map(|apps| ticketed_counts(&apps, &counts));
                let seq = alloc_seq();
                mailbox.send_internal(InternalEvent::HiddenTicketsCompleted {
                    seq,
                    lock_epoch,
                    version,
                    counts,
                    ticketed,
                });
            }
            NextDaemonWork::Job(DaemonJob::ReadRefusals {
                lock_epoch,
                reset_on_error,
            }) => {
                let report = ensure_daemon_conn(&mut conn)
                    .and_then(|connection| ManagerProxyBlocking::new(connection).ok())
                    .and_then(|manager| read_refusals(manager.refusals_since_lock()));
                let refusals = report.map(|report| {
                    let _ =
                        update_refusal_summary(&mut refusal_cache, Some(report), resolve_app_names);
                    refusal_cache.clone()
                });
                let seq = alloc_seq();
                mailbox.send_internal(InternalEvent::RefusalsReadCompleted {
                    seq,
                    lock_epoch,
                    refusals,
                    reset_on_error,
                });
            }
            NextDaemonWork::Job(DaemonJob::FetchRestoreSnapshot {
                lock_epoch,
                generation,
                app,
            }) => {
                let snapshot = ensure_daemon_conn(&mut conn)
                    .and_then(|connection| ManagerProxyBlocking::new(connection).ok())
                    .and_then(|manager| manager.get_agent_snapshot().ok());
                if snapshot.is_none() {
                    conn = None;
                }
                let seq = alloc_seq();
                mailbox.send_internal(InternalEvent::RestoreSnapshotCompleted {
                    seq,
                    lock_epoch,
                    generation,
                    app,
                    snapshot,
                });
            }
            NextDaemonWork::Job(DaemonJob::HideApp {
                app,
                from_window_close,
                hint_relock,
            }) => {
                if !from_window_close {
                    info!(%app, "window sat unfocused, hiding it");
                }
                let hidden = ensure_daemon_conn(&mut conn)
                    .is_some_and(|connection| hide_app(connection, &app, from_window_close));
                if !hidden {
                    conn = None;
                }
                mailbox.send_internal(InternalEvent::HideCompleted {
                    hint_relock,
                    hidden,
                });
            }
            NextDaemonWork::Job(DaemonJob::CheckFaillock) => {
                let info = ensure_daemon_conn(&mut conn)
                    .and_then(|connection| ManagerProxyBlocking::new(connection).ok())
                    .and_then(|manager| manager.faillock_status().ok());
                if let Some(info) = info {
                    mailbox.send_internal(InternalEvent::FaillockStatusRead { info });
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// WindowWorker: exclusively owns `Option<Box<dyn window::Backend>>`.
// ---------------------------------------------------------------------------

enum WindowJob {
    Sync {
        seq: u64,
        protected: Vec<String>,
        allowed: Vec<String>,
        reapply: bool,
    },
    Restore {
        seq: u64,
        protected: Vec<String>,
        allowed: Vec<String>,
        app: String,
    },
    Activate {
        app: String,
    },
    Reapply,
    VerifyLock {
        reply: oneshot::Sender<WindowLockReport>,
    },
}

#[derive(Clone)]
struct WindowWorkerHandle {
    tx: mpsc::Sender<WindowJob>,
}

impl WindowWorkerHandle {
    fn start(
        backend: Option<Box<dyn window::Backend>>,
        mailbox: Arc<Mailbox<InternalEvent>>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("window".into())
            .spawn(move || window_worker_loop(backend, rx, mailbox))
            .expect("window worker thread");
        Self { tx }
    }

    fn send(&self, job: WindowJob) {
        let _ = self.tx.send(job);
    }

    fn verify_lock(&self) -> WindowLockReport {
        let (reply, wait) = oneshot::channel();
        if self.tx.send(WindowJob::VerifyLock { reply }).is_err() {
            return crate::lock_ops::lock_report(0, Err(window::NoReport::Unconfirmed));
        }
        futures_lite::future::block_on(wait)
            .unwrap_or_else(|_| crate::lock_ops::lock_report(0, Err(window::NoReport::Unconfirmed)))
    }
}

fn window_worker_loop(
    mut backend: Option<Box<dyn window::Backend>>,
    rx: mpsc::Receiver<WindowJob>,
    mailbox: Arc<Mailbox<InternalEvent>>,
) {
    let mut last_seq: u64 = 0;
    for job in rx {
        match job {
            WindowJob::Sync {
                seq,
                protected,
                allowed,
                reapply,
            } => {
                if seq >= last_seq {
                    last_seq = seq;
                    if let Some(backend) = backend.as_mut() {
                        backend.refresh(&protected, &allowed);
                    }
                }
                if reapply && let Some(backend) = backend.as_mut() {
                    backend.reapply();
                }
            }
            WindowJob::Restore {
                seq,
                protected,
                allowed,
                app,
            } => {
                let confirmed = if seq >= last_seq {
                    last_seq = seq;
                    backend.as_mut().is_some_and(|backend| {
                        allowed.iter().any(|id| id == &app)
                            && backend.restore(&protected, &allowed, &app)
                    })
                } else {
                    false
                };
                mailbox.send_internal(InternalEvent::RestoreWindowResult { confirmed });
            }
            WindowJob::Activate { app } => {
                if let Some(backend) = backend.as_mut() {
                    backend.activate(&app);
                }
            }
            WindowJob::Reapply => {
                if let Some(backend) = backend.as_mut() {
                    backend.reapply();
                }
            }
            WindowJob::VerifyLock { reply } => {
                let report = verify_backend_lock(backend.as_deref_mut());
                let _ = reply.send(report);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// LockWorker: executes Lock(""), triggers WindowWorker verification, and sends
// desktop notifications without blocking coordinator or daemon_io.
// ---------------------------------------------------------------------------

enum LockJob {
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
}

struct LockWorkerHandle {
    tx: mpsc::Sender<LockJob>,
}

impl LockWorkerHandle {
    fn start(window: WindowWorkerHandle, mailbox: Arc<Mailbox<InternalEvent>>) -> Self {
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("lock".into())
            .spawn(move || lock_worker_loop(rx, window, mailbox))
            .expect("lock worker thread");
        Self { tx }
    }

    fn send(&self, job: LockJob) {
        let _ = self.tx.send(job);
    }
}

fn lock_worker_loop(
    rx: mpsc::Receiver<LockJob>,
    window: WindowWorkerHandle,
    mailbox: Arc<Mailbox<InternalEvent>>,
) {
    let lock_error = |error: zbus::Error| {
        let code = ErrorCode::from_zbus(&error).unwrap_or(ErrorCode::DbusFailed);
        ShisaError::new(code, error.to_string())
    };
    for job in rx {
        match job {
            LockJob::LockAll {
                reply,
                language,
                coverage,
                dnd_hinted,
            } => {
                complete_lock_all(
                    || lock("").map_err(lock_error),
                    || window.verify_lock(),
                    reply,
                    |report| {
                        let (summary, consumed_unknown_dnd) =
                            emit_lock_notification(report, language, coverage, dnd_hinted);
                        mailbox.send_internal(InternalEvent::LockOutcome {
                            summary,
                            consumed_unknown_dnd,
                        });
                    },
                    |error| {
                        let summary = lock_failure_summary(error, language);
                        send_lock_popup(&summary, None, false, NOTIFY_PROBLEM_TIMEOUT_MS);
                        mailbox.send_internal(InternalEvent::LockOutcome {
                            summary,
                            consumed_unknown_dnd: false,
                        });
                    },
                );
            }
            LockJob::VerifyLock {
                reply,
                language,
                coverage,
                dnd_hinted,
            } => {
                let report = window.verify_lock();
                // Send the caller's reply before talking to the desktop
                // notification daemon, which may be slow or absent.
                let _ = reply.send(report.clone());
                let (summary, consumed_unknown_dnd) =
                    emit_lock_notification(&report, language, coverage, dnd_hinted);
                mailbox.send_internal(InternalEvent::LockOutcome {
                    summary,
                    consumed_unknown_dnd,
                });
            }
            LockJob::SendRelockHint { language } => {
                if !send_relock_hint(language) {
                    mailbox.send_internal(InternalEvent::RelockHintNotDelivered);
                }
            }
            LockJob::Notify {
                message,
                timeout_ms,
                icon,
            } => {
                notify(&message, timeout_ms, icon);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// RestoreWorker: serializes long-blocking polkit UnlockIfCurrent prompts.
// ---------------------------------------------------------------------------

struct RestoreWorkerHandle {
    tx: mpsc::SyncSender<RestoreRequest>,
}

impl RestoreWorkerHandle {
    fn start(mailbox: Arc<Mailbox<InternalEvent>>) -> Self {
        let (tx, rx) = mpsc::sync_channel::<RestoreRequest>(RESTORE_WORKER_QUEUE_CAPACITY);
        thread::Builder::new()
            .name("restore".into())
            .spawn(move || {
                for request in rx {
                    if !request.is_current() {
                        continue;
                    }
                    match authenticate_restore(&request) {
                        UnlockOutcome::Authorized => {
                            mailbox.send_internal(InternalEvent::RestoreAuthorized {
                                app: request.app.clone(),
                                generation: request.generation,
                            });
                        }
                        UnlockOutcome::Invalidated => {}
                        UnlockOutcome::Failed => {
                            mailbox.send_internal(InternalEvent::RestoreFailed);
                        }
                    }
                }
            })
            .expect("restore worker thread");
        Self { tx }
    }

    fn send(&self, request: RestoreRequest) {
        if let Err(mpsc::TrySendError::Full(_)) = self.tx.try_send(request) {
            warn!("restore worker queue full, dropping restore request");
        }
    }
}

// ---------------------------------------------------------------------------
// PrivacyWorker: owns PrivacyRegistry and SettingsClient, processing coalesced
// SessionSnapshot reconciliations, discrete PrivacyEvents, settings launch,
// and unified session-bus status/undo/health requests.
// ---------------------------------------------------------------------------

enum PrivacyJob {
    Event(PrivacyEvent),
    OpenSettings {
        restore: bool,
    },
    ModulesStatus(oneshot::Sender<ShisaResult<Vec<ModuleStatusReport>>>),
    FileChangesStatus(oneshot::Sender<ShisaResult<Vec<ModuleFileStatus>>>),
    UndoFileChanges {
        module_id: String,
        reply: oneshot::Sender<ShisaResult<()>>,
    },
    HealthChecks(oneshot::Sender<ShisaResult<Vec<HealthCheckItem>>>),
    NotificationsStatus(oneshot::Sender<ShisaResult<NotificationFileStatus>>),
    ResetNotifications(oneshot::Sender<ShisaResult<()>>),
    RecentFilesStatus(oneshot::Sender<ShisaResult<RecentFilesFileStatus>>),
    SyncRecentFiles(oneshot::Sender<ShisaResult<()>>),
}

#[derive(Default)]
struct PrivacyQueue {
    init: Option<(bool, bool)>,
    reconcile: Option<SessionSnapshot>,
    jobs: VecDeque<PrivacyJob>,
    closed: bool,
}

#[derive(Clone)]
pub(crate) struct PrivacyWorkerHandle {
    inner: Arc<(Mutex<PrivacyQueue>, Condvar)>,
}

impl PrivacyWorkerHandle {
    pub(crate) fn start(mailbox: Arc<Mailbox<InternalEvent>>) -> Self {
        let inner = Arc::new((Mutex::new(PrivacyQueue::default()), Condvar::new()));
        let queue = inner.clone();
        thread::Builder::new()
            .name("privacy".into())
            .spawn(move || privacy_worker_loop(queue, mailbox))
            .expect("privacy worker thread");
        Self { inner }
    }

    pub(crate) fn initialize(&self, has_session_bus: bool, window_layer_available: bool) {
        let mut queue = self.inner.0.lock().unwrap();
        queue.init = Some((has_session_bus, window_layer_available));
        self.inner.1.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn shutdown(&self) {
        let mut queue = self.inner.0.lock().unwrap();
        queue.closed = true;
        self.inner.1.notify_all();
    }

    fn reconcile(&self, snapshot: SessionSnapshot) {
        let mut queue = self.inner.0.lock().unwrap();
        if queue
            .reconcile
            .as_ref()
            .is_some_and(|pending| pending.seq > snapshot.seq)
        {
            return;
        }
        queue.reconcile = Some(snapshot);
        self.inner.1.notify_one();
    }

    fn send(&self, job: PrivacyJob) {
        let mut queue = self.inner.0.lock().unwrap();
        queue.jobs.push_back(job);
        self.inner.1.notify_one();
    }
}

impl SessionPrivacyOps for PrivacyWorkerHandle {
    fn privacy_modules_status(&self) -> oneshot::Receiver<ShisaResult<Vec<ModuleStatusReport>>> {
        let (tx, rx) = oneshot::channel();
        self.send(PrivacyJob::ModulesStatus(tx));
        rx
    }

    fn file_changes_status(&self) -> oneshot::Receiver<ShisaResult<Vec<ModuleFileStatus>>> {
        let (tx, rx) = oneshot::channel();
        self.send(PrivacyJob::FileChangesStatus(tx));
        rx
    }

    fn undo_file_changes(&self, module_id: String) -> oneshot::Receiver<ShisaResult<()>> {
        let (tx, rx) = oneshot::channel();
        self.send(PrivacyJob::UndoFileChanges {
            module_id,
            reply: tx,
        });
        rx
    }

    fn privacy_health_checks(&self) -> oneshot::Receiver<ShisaResult<Vec<HealthCheckItem>>> {
        let (tx, rx) = oneshot::channel();
        self.send(PrivacyJob::HealthChecks(tx));
        rx
    }

    fn notifications_status(&self) -> oneshot::Receiver<ShisaResult<NotificationFileStatus>> {
        let (tx, rx) = oneshot::channel();
        self.send(PrivacyJob::NotificationsStatus(tx));
        rx
    }

    fn reset_notifications(&self) -> oneshot::Receiver<ShisaResult<()>> {
        let (tx, rx) = oneshot::channel();
        self.send(PrivacyJob::ResetNotifications(tx));
        rx
    }

    fn recent_files_status(&self) -> oneshot::Receiver<ShisaResult<RecentFilesFileStatus>> {
        let (tx, rx) = oneshot::channel();
        self.send(PrivacyJob::RecentFilesStatus(tx));
        rx
    }

    fn sync_recent_files(&self) -> oneshot::Receiver<ShisaResult<()>> {
        let (tx, rx) = oneshot::channel();
        self.send(PrivacyJob::SyncRecentFiles(tx));
        rx
    }
}

enum NextPrivacyWork {
    Initialize {
        has_session_bus: bool,
        window_layer_available: bool,
    },
    Reconcile(SessionSnapshot),
    Job(PrivacyJob),
    Reap,
    Closed,
}

fn io_err(error: std::io::Error) -> ShisaError {
    ShisaError::new(ErrorCode::IoFailed, error.to_string())
}

fn privacy_worker_loop(
    queue: Arc<(Mutex<PrivacyQueue>, Condvar)>,
    mailbox: Arc<Mailbox<InternalEvent>>,
) {
    let mut registry = PrivacyRegistry::new();
    let mut initialized = false;
    let mut settings = SettingsClient::default();

    loop {
        let work = {
            let mut guard = queue.0.lock().unwrap();
            loop {
                if !initialized {
                    if let Some((has_session_bus, window_layer_available)) = guard.init.take() {
                        break NextPrivacyWork::Initialize {
                            has_session_bus,
                            window_layer_available,
                        };
                    }
                    if guard.closed {
                        break NextPrivacyWork::Closed;
                    }
                    guard = queue.1.wait(guard).unwrap();
                    continue;
                }
                if let Some(snapshot) = guard.reconcile.take() {
                    break NextPrivacyWork::Reconcile(snapshot);
                }
                if let Some(job) = guard.jobs.pop_front() {
                    break NextPrivacyWork::Job(job);
                }
                if guard.closed {
                    break NextPrivacyWork::Closed;
                }
                if settings.has_children() {
                    let (next, result) =
                        queue.1.wait_timeout(guard, SETTINGS_REAP_INTERVAL).unwrap();
                    guard = next;
                    if result.timed_out() {
                        break NextPrivacyWork::Reap;
                    }
                } else {
                    guard = queue.1.wait(guard).unwrap();
                }
            }
        };

        settings.reap_children();

        match work {
            NextPrivacyWork::Closed => {
                registry.shutdown_all();
                return;
            }
            NextPrivacyWork::Reap => {}
            NextPrivacyWork::Initialize {
                has_session_bus,
                window_layer_available,
            } => {
                registry = default_registry(window_layer_available);
                registry.start_all(&ModuleContext {
                    mailbox: mailbox.clone(),
                    has_session_bus,
                });
                initialized = true;
            }
            NextPrivacyWork::Reconcile(snapshot) => {
                registry.reconcile_all(snapshot);
            }
            NextPrivacyWork::Job(PrivacyJob::Event(event)) => {
                registry.dispatch_event(&event);
            }
            NextPrivacyWork::Job(PrivacyJob::OpenSettings { restore }) => {
                let should_raise = settings.open(restore);
                mailbox.send_internal(InternalEvent::SettingsOpened { should_raise });
            }
            NextPrivacyWork::Job(PrivacyJob::ModulesStatus(reply)) => {
                let _ = reply.send(Ok(registry.statuses()));
            }
            NextPrivacyWork::Job(PrivacyJob::FileChangesStatus(reply)) => {
                let _ = reply.send(registry.file_changes(None).map_err(io_err));
            }
            NextPrivacyWork::Job(PrivacyJob::UndoFileChanges { module_id, reply }) => {
                let filter = (!module_id.is_empty()).then_some(module_id.as_str());
                let _ = reply.send(registry.undo_file_changes(filter).map_err(io_err));
            }
            NextPrivacyWork::Job(PrivacyJob::HealthChecks(reply)) => {
                let _ = reply.send(Ok(registry.health_checks()));
            }
            NextPrivacyWork::Job(PrivacyJob::NotificationsStatus(reply)) => {
                let _ = reply.send(notifications::status().map_err(io_err));
            }
            NextPrivacyWork::Job(PrivacyJob::ResetNotifications(reply)) => {
                let _ = reply.send(
                    registry
                        .undo_file_changes(Some("notifications"))
                        .map_err(io_err),
                );
            }
            NextPrivacyWork::Job(PrivacyJob::RecentFilesStatus(reply)) => {
                let _ = reply.send(recent_files::status().map_err(io_err));
            }
            NextPrivacyWork::Job(PrivacyJob::SyncRecentFiles(reply)) => {
                let _ = reply.send(
                    registry
                        .undo_file_changes(Some("recent-files"))
                        .map_err(io_err),
                );
            }
        }
    }
}
