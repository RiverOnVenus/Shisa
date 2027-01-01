//! Race tests for the single-owner coordinator's epoch/sequence validation,
//! ticket accounting, and restore/refresh ordering (BP-16, BP-45, BP-46).
//!
//! Each test pauses one reader inside its daemon call, mutates the fake
//! daemon, and drives the production [`CoordinatorState`] on real threads so
//! removing epoch or sequence checks fails the suite.

use super::*;
use crate::coordinator::{CoordinatorState, Effect, InternalEvent};
use crate::reconcile::DaemonReads;
use crate::window::Backend;
use notifications::{Concealer, Coverage};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;

impl TrayCell for Mutex<TrayState> {
    fn update<R>(&self, f: impl FnOnce(&mut TrayState) -> R) -> Option<R> {
        Some(f(&mut self.lock().unwrap()))
    }
}

fn tray_view(state: &CoordinatorState) -> TrayState {
    let mailbox = Arc::new(Mailbox::<InternalEvent>::default());
    let mut tray = TrayState {
        protected_count: 0,
        has_folders: false,
        hidden_windows: Default::default(),
        ticketed: None,
        last_lock: None,
        refusals: LockRefusalSummary::default(),
        offline: true,
        ticket_grants: HashMap::new(),
        language: Language::En,
        actions: ActionSender::trusted(&mailbox),
    };
    tray.apply_snapshot(&state.tray_snapshot());
    tray
}

fn row(app: &str, unlocked: bool) -> AppStatus {
    AppStatus {
        id: app.to_owned(),
        unlocked,
        configured_paths: Vec::new(),
        effective_paths: Vec::new(),
    }
}

fn ids(apps: &[&str]) -> Vec<String> {
    apps.iter().map(|app| (*app).to_owned()).collect()
}

/// Wait for a step another thread takes, without hanging the suite when it
/// never comes.
fn expect(rx: &mpsc::Receiver<()>, what: &str) {
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{what} never happened"));
}

/// A pause inside one daemon call: the caller reports that it is inside and
/// waits until the test releases it.
struct Pause {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

impl Pause {
    fn new() -> (Self, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered, arrived) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        (Self { entered, release }, arrived, resume)
    }

    fn hold(self) {
        let _ = self.entered.send(());
        let _ = self.release.recv();
    }
}

#[derive(Default)]
struct FakeDaemon {
    apps: Mutex<Vec<AppStatus>>,
    allowed: Mutex<Vec<String>>,
    pause: Mutex<Option<Pause>>,
    fail_snapshot: AtomicBool,
}

impl FakeDaemon {
    fn with_apps(apps: Vec<AppStatus>) -> Self {
        let daemon = Self::default();
        *daemon.apps.lock().unwrap() = apps;
        daemon
    }

    fn arm(&self, pause: Pause) {
        *self.pause.lock().unwrap() = Some(pause);
    }
}

impl DaemonReads for FakeDaemon {
    fn has_folders(&self) -> zbus::Result<bool> {
        Ok(false)
    }

    fn list_apps(&self) -> zbus::Result<Vec<AppStatus>> {
        let answer = self.apps.lock().unwrap().clone();
        let pause = self.pause.lock().unwrap().take();
        if let Some(pause) = pause {
            pause.hold();
        }
        Ok(answer)
    }

    fn agent_snapshot(&self) -> zbus::Result<shisa_core::dbus::AgentSnapshot> {
        if self.fail_snapshot.load(Ordering::Relaxed) {
            return Err(zbus::Error::Failure("snapshot failed".into()));
        }
        let apps = self.apps.lock().unwrap();
        Ok(shisa_core::dbus::AgentSnapshot {
            protected_apps: apps.iter().map(|row| row.id.clone()).collect(),
            window_allowed: self.allowed.lock().unwrap().clone(),
            next_ticket_expiry_ms: -1,
            ..Default::default()
        })
    }
}

#[derive(Default)]
struct WindowCalls {
    synced: Vec<(Vec<String>, Vec<String>)>,
    restored: Vec<(Vec<String>, Vec<String>, String)>,
}

struct FakeBackend(Arc<Mutex<WindowCalls>>);

impl window::Backend for FakeBackend {
    fn refresh(&mut self, protected: &[String], allowed: &[String]) {
        self.0
            .lock()
            .unwrap()
            .synced
            .push((protected.to_vec(), allowed.to_vec()));
    }

    fn verify(
        &mut self,
        _protected: &[String],
        _allowed: &[String],
    ) -> (u64, Result<WindowReport, NoReport>) {
        unreachable!("refresh and restore do not ask for a lock report")
    }

    fn restore(&mut self, protected: &[String], allowed: &[String], app: &str) -> bool {
        self.0.lock().unwrap().restored.push((
            protected.to_vec(),
            allowed.to_vec(),
            app.to_owned(),
        ));
        true
    }

    fn activate(&mut self, _app: &str) {
        unreachable!("these paths do not activate windows separately")
    }

    fn reapply(&mut self) {
        unreachable!("these paths do not handle session unlock")
    }
}

#[derive(Clone, Copy, Debug)]
enum FirstReader {
    Poll,
    HiddenReport,
}

fn run_refresh(daemon: &FakeDaemon, seq: &AtomicU64, lock_epoch: u64) -> InternalEvent {
    let apps = daemon.list_apps().ok();
    let has_folders = apps.as_ref().and_then(|_| daemon.has_folders().ok());
    let snapshot = apps.as_ref().and_then(|_| daemon.agent_snapshot().ok());
    let seq = seq.fetch_add(1, Ordering::SeqCst);
    InternalEvent::RefreshCompleted {
        seq,
        lock_epoch,
        apps,
        has_folders,
        refusals: None,
        snapshot,
        reapply: false,
        check_clipboard_on_lock: false,
    }
}

/// A lock lands while a ticket read still carries the state from before it.
/// Because the coordinator tags reads with `lock_epoch` and bumps it on
/// `GlobalLocked`, the late pre-lock completion cannot overwrite the post-lock
/// ring even when it lands after the post-lock refresh (BP-16).
fn a_read_from_before_a_lock_cannot_override_it(first: FirstReader) {
    let daemon = FakeDaemon::with_apps(vec![row("chat", true)]);
    let seq = AtomicU64::new(1);
    let gate = RestoreGate::default();
    let state = Mutex::new(CoordinatorState::new(Language::En));
    {
        let mut s = state.lock().unwrap();
        let mut effects = Vec::new();
        s.on_internal(
            InternalEvent::DaemonOnline,
            &gate,
            Instant::now(),
            &mut effects,
        );
        s.ticketed = Some(TicketCounts {
            hidden: 0,
            total: 1,
        });
    }
    let pre_lock_epoch = state.lock().unwrap().lock_epoch;
    let (pause, arrived, resume) = Pause::new();
    daemon.arm(pause);

    thread::scope(|s| {
        let resume = resume;
        let reader = s.spawn(|| match first {
            FirstReader::Poll => {
                let read = daemon.list_apps();
                let poll = ticket_poll(&HashMap::new(), false, Some(read));
                let read_seq = seq.fetch_add(1, Ordering::SeqCst);
                let mut effects = Vec::new();
                state.lock().unwrap().on_internal(
                    InternalEvent::TicketPollCompleted {
                        seq: read_seq,
                        lock_epoch: pre_lock_epoch,
                        poll,
                        refusals: None,
                        next_ticket_expiry_ms: None,
                    },
                    &gate,
                    Instant::now(),
                    &mut effects,
                );
            }
            FirstReader::HiddenReport => {
                let counts = HashMap::from([("chat".to_owned(), 1)]);
                let ticketed = daemon
                    .list_apps()
                    .ok()
                    .map(|apps| ticketed_counts(&apps, &counts));
                let read_seq = seq.fetch_add(1, Ordering::SeqCst);
                let mut effects = Vec::new();
                state.lock().unwrap().on_internal(
                    InternalEvent::HiddenTicketsCompleted {
                        seq: read_seq,
                        lock_epoch: pre_lock_epoch,
                        version: (1, 1),
                        counts,
                        ticketed,
                    },
                    &gate,
                    Instant::now(),
                    &mut effects,
                );
            }
        });
        expect(&arrived, "the first ticket read");

        // The user locks while the older read is still paused.
        *daemon.apps.lock().unwrap() = vec![row("chat", false)];
        let post_lock_epoch = {
            let mut s = state.lock().unwrap();
            let mut effects = Vec::new();
            s.on_internal(
                InternalEvent::GlobalLocked,
                &gate,
                Instant::now(),
                &mut effects,
            );
            s.lock_epoch
        };
        let refresh_event = run_refresh(&daemon, &seq, post_lock_epoch);
        {
            let mut effects = Vec::new();
            state
                .lock()
                .unwrap()
                .on_internal(refresh_event, &gate, Instant::now(), &mut effects);
        }

        // Now release the stale pre-lock reader; it finishes AFTER the lock refresh
        // with an even larger `seq`, yet `lock_epoch` must still reject its stale tickets.
        resume.send(()).unwrap();
        reader.join().unwrap();
    });

    let final_state = state.into_inner().unwrap();
    let none = TicketCounts {
        hidden: 0,
        total: 0,
    };
    assert_eq!(final_state.ticketed, Some(none), "{first:?}");
    let tray = tray_view(&final_state);
    let expected = match first {
        FirstReader::Poll => "shisa-tray-symbolic",
        FirstReader::HiddenReport => LOCKED_ICON,
    };
    assert_eq!(tray.icon_name(), expected, "{first:?}");
}

#[test]
fn a_ticket_read_from_before_a_lock_cannot_override_the_ring() {
    a_read_from_before_a_lock_cannot_override_it(FirstReader::Poll);
    a_read_from_before_a_lock_cannot_override_it(FirstReader::HiddenReport);
}

/// A refresh took an earlier sequence number while a restore took a newer
/// sequence number and published first. The notification layer drops the
/// refresh's older read, and the restore's own snapshot carries the newly
/// protected app to both the window layer and notifications (BP-45, BP-46).
#[test]
fn a_restore_that_wins_the_race_keeps_the_refresh_protected_apps() {
    let daemon = FakeDaemon::with_apps(vec![row("chat", true)]);
    let seq = AtomicU64::new(1);
    let gate = RestoreGate::default();
    let state = Mutex::new(CoordinatorState::new(Language::En));
    let calls = Arc::new(Mutex::new(WindowCalls::default()));
    let backend = Mutex::new(FakeBackend(calls.clone()));
    let concealer = Mutex::new(Concealer::default());
    let applied: Mutex<Vec<Vec<String>>> = Mutex::default();

    let publish = |read: u64, protected: &[String]| {
        concealer.lock().unwrap().sync(read, || {
            applied.lock().unwrap().push(protected.to_vec());
            Ok(Coverage::Complete)
        });
    };
    publish(seq.fetch_add(1, Ordering::SeqCst), &ids(&["chat"]));

    *daemon.apps.lock().unwrap() = vec![row("chat", true), row("mail", false)];
    *daemon.allowed.lock().unwrap() = ids(&["chat"]);

    let (at_publish, refresh_waiting) = mpsc::channel();
    let (restored_tx, restored) = mpsc::channel();

    let lock_epoch = {
        let mut s = state.lock().unwrap();
        let mut effects = Vec::new();
        s.on_internal(
            InternalEvent::DaemonOnline,
            &gate,
            Instant::now(),
            &mut effects,
        );
        s.lock_epoch
    };

    thread::scope(|s| {
        let restored_tx = restored_tx;
        let (daemon, seq, gate, state, backend, publish) =
            (&daemon, &seq, &gate, &state, &backend, &publish);
        let refresh = s.spawn(move || {
            let event = run_refresh(daemon, seq, lock_epoch);
            let mut effects = Vec::new();
            state
                .lock()
                .unwrap()
                .on_internal(event, gate, Instant::now(), &mut effects);
            for effect in effects {
                match effect {
                    Effect::WindowSync {
                        protected, allowed, ..
                    } => {
                        backend.lock().unwrap().refresh(&protected, &allowed);
                    }
                    Effect::ReconcilePrivacy(snapshot) => {
                        let _ = at_publish.send(());
                        expect(&restored, "the restore's publish");
                        publish(snapshot.seq, &snapshot.protected_apps);
                    }
                    _ => {}
                }
            }
        });

        expect(&refresh_waiting, "the refresh reaching its publish");

        // Restore runs with a newer monotonic sequence number and publishes first.
        let restore_snapshot = daemon.agent_snapshot().ok();
        let restore_seq = seq.fetch_add(1, Ordering::SeqCst);
        let mut restore_effects = Vec::new();
        state.lock().unwrap().on_internal(
            InternalEvent::RestoreSnapshotCompleted {
                seq: restore_seq,
                lock_epoch,
                generation: gate.generation(),
                app: "chat".into(),
                snapshot: restore_snapshot,
            },
            gate,
            Instant::now(),
            &mut restore_effects,
        );
        for effect in restore_effects {
            match effect {
                Effect::WindowRestore {
                    protected,
                    allowed,
                    app,
                    ..
                } => {
                    assert!(backend.lock().unwrap().restore(&protected, &allowed, &app));
                }
                Effect::ReconcilePrivacy(snapshot) => {
                    publish(snapshot.seq, &snapshot.protected_apps);
                }
                _ => {}
            }
        }
        restored_tx.send(()).unwrap();
        refresh.join().unwrap();
    });

    let both = ids(&["chat", "mail"]);
    let applied = applied.into_inner().unwrap();
    assert_eq!(applied.len(), 2, "the refresh's older read must be dropped");
    assert_eq!(
        applied.last(),
        Some(&both),
        "notifications lost the new app"
    );
    let calls = calls.lock().unwrap();
    assert_eq!(calls.synced, vec![(both.clone(), ids(&["chat"]))]);
    assert_eq!(
        calls.restored,
        vec![(both, ids(&["chat"]), "chat".to_owned())],
        "the window layer lost the new app"
    );
}

#[test]
fn a_slow_tray_read_cannot_undo_a_newer_restore() {
    let daemon = FakeDaemon::with_apps(vec![row("chat", true)]);
    let seq = AtomicU64::new(1);
    let gate = RestoreGate::default();
    let state = Mutex::new(CoordinatorState::new(Language::En));
    let calls = Arc::new(Mutex::new(WindowCalls::default()));
    let backend = Mutex::new(FakeBackend(calls.clone()));
    let publications = Mutex::new(Vec::new());

    let lock_epoch = {
        let mut s = state.lock().unwrap();
        let mut effects = Vec::new();
        s.on_internal(
            InternalEvent::DaemonOnline,
            &gate,
            Instant::now(),
            &mut effects,
        );
        s.lock_epoch
    };

    let (pause, arrived, resume) = Pause::new();
    daemon.arm(pause);

    thread::scope(|s| {
        let resume = resume;
        let refresh = s.spawn(|| {
            let event = run_refresh(&daemon, &seq, lock_epoch);
            let mut effects = Vec::new();
            state
                .lock()
                .unwrap()
                .on_internal(event, &gate, Instant::now(), &mut effects);
            for effect in effects {
                match effect {
                    Effect::WindowSync {
                        protected, allowed, ..
                    } => backend.lock().unwrap().refresh(&protected, &allowed),
                    Effect::ReconcilePrivacy(snapshot) => publications
                        .lock()
                        .unwrap()
                        .push((snapshot.protected_apps, snapshot.window_allowed)),
                    _ => {}
                }
            }
        });
        expect(&arrived, "the old app list");

        *daemon.apps.lock().unwrap() = vec![row("chat", true), row("mail", false)];
        *daemon.allowed.lock().unwrap() = ids(&["chat"]);

        let restore_snapshot = daemon.agent_snapshot().ok();
        let restore_seq = seq.fetch_add(1, Ordering::SeqCst);
        let mut effects = Vec::new();
        state.lock().unwrap().on_internal(
            InternalEvent::RestoreSnapshotCompleted {
                seq: restore_seq,
                lock_epoch,
                generation: gate.generation(),
                app: "chat".into(),
                snapshot: restore_snapshot,
            },
            &gate,
            Instant::now(),
            &mut effects,
        );
        for effect in effects {
            match effect {
                Effect::WindowRestore {
                    protected,
                    allowed,
                    app,
                    ..
                } => assert!(backend.lock().unwrap().restore(&protected, &allowed, &app)),
                Effect::ReconcilePrivacy(snapshot) => publications
                    .lock()
                    .unwrap()
                    .push((snapshot.protected_apps, snapshot.window_allowed)),
                _ => {}
            }
        }

        resume.send(()).unwrap();
        refresh.join().unwrap();
    });

    let current = (ids(&["chat", "mail"]), ids(&["chat"]));
    assert_eq!(calls.lock().unwrap().synced, vec![current.clone()]);
    assert_eq!(
        publications.into_inner().unwrap(),
        vec![current.clone(), current]
    );
}

#[test]
fn a_failed_snapshot_preserves_windows_and_keeps_lock_available() {
    let daemon = FakeDaemon::with_apps(vec![row("mail", false)]);
    let seq = AtomicU64::new(1);
    let gate = RestoreGate::default();
    let mut state = CoordinatorState::new(Language::En);
    let mut effects = Vec::new();
    state.on_internal(
        InternalEvent::DaemonOnline,
        &gate,
        Instant::now(),
        &mut effects,
    );
    let lock_epoch = state.lock_epoch;
    effects.clear();

    daemon.fail_snapshot.store(true, Ordering::Relaxed);
    let failed_refresh = run_refresh(&daemon, &seq, lock_epoch);
    state.on_internal(failed_refresh, &gate, Instant::now(), &mut effects);

    assert_eq!(state.protected_count, 1);
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::WindowSync { .. } | Effect::ReconcilePrivacy(_))),
        "failed snapshot must not touch windows or extensions"
    );

    effects.clear();
    let failed_restore_seq = seq.fetch_add(1, Ordering::SeqCst);
    state.on_internal(
        InternalEvent::RestoreSnapshotCompleted {
            seq: failed_restore_seq,
            lock_epoch,
            generation: gate.generation(),
            app: "mail".into(),
            snapshot: daemon.agent_snapshot().ok(),
        },
        &gate,
        Instant::now(),
        &mut effects,
    );
    assert!(
        effects.iter().any(|e| matches!(e, Effect::Notify { .. })),
        "failed restore snapshot notifies unconfirmed restore"
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::WindowRestore { .. }))
    );

    // Once snapshot reads recover, the next refresh publishes cleanly.
    effects.clear();
    daemon.fail_snapshot.store(false, Ordering::Relaxed);
    let recovered = run_refresh(&daemon, &seq, lock_epoch);
    state.on_internal(recovered, &gate, Instant::now(), &mut effects);
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::WindowSync {
            protected,
            allowed,
            ..
        } if *protected == ids(&["mail"]) && allowed.is_empty()
    )));
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::ReconcilePrivacy(snapshot)
            if snapshot.protected_apps == ids(&["mail"]) && snapshot.window_allowed.is_empty()
    )));
}
