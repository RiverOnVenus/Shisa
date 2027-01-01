//! Race tests for the tray's ticket lock and the restore's window state.
//!
//! Each test pauses one reader inside its daemon read, changes the fake
//! daemon, and lets a second caller run. They call the agent's own
//! coordination functions, so removing a lock or publishing a partial state
//! in the production code fails them (BP-16 and BP-46 in
//! docs/bug-properties.md).

use super::*;
use crate::reconcile::{DaemonReads, refresh_with};
use notifications::{Concealer, Coverage};

/// How long a test waits to see whether a caller that must be blocked got
/// through. A correct build never gets through, however slow the machine,
/// so the wait only bounds how quickly a broken lock is noticed.
const BLOCKED: Duration = Duration::from_millis(300);

impl TrayCell for Mutex<TrayState> {
    fn update<R>(&self, f: impl FnOnce(&mut TrayState) -> R) -> Option<R> {
        Some(f(&mut self.lock().unwrap()))
    }
}

fn tray(ticketed: Option<TicketCounts>) -> Mutex<TrayState> {
    let (tx, _requests) = mpsc::sync_channel(ACTION_QUEUE_CAPACITY);
    Mutex::new(TrayState {
        protected_count: 1,
        has_folders: false,
        hidden_windows: Default::default(),
        ticketed,
        last_lock: None,
        refusals: LockRefusalSummary::default(),
        offline: false,
        ticket_grants: HashMap::new(),
        language: Language::En,
        actions: ActionSender::new(
            tx,
            Arc::<Mutex<crate::QueueState>>::default(),
            ACTION_QUEUE_CAPACITY,
        ),
    })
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
/// never comes. Ten seconds is far past any scheduling delay.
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
    /// The pause, the receiver that sees the caller arrive, and the sender
    /// that lets it continue.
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

/// The daemon state a refresh, a poll, a hidden report, and a restore read.
/// `list_apps` takes its answer first and then waits in an armed pause, as a
/// slow reply carrying the older state would.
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
            ..Default::default()
        })
    }

    fn refusals_since_lock(&self) -> zbus::Result<LockRefusalReport> {
        Ok(LockRefusalReport::default())
    }
}

/// Records the protected and allowed lists the window layer received.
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

/// The ticket reader that holds the older answer when the lock lands.
#[derive(Clone, Copy, Debug)]
enum FirstReader {
    Poll,
    HiddenReport,
}

/// A lock lands while a ticket read still carries the state from before it.
/// The refresh that follows the lock must wait for that read to publish, so
/// the ring ends on the lock's count instead of the older one.
fn a_read_from_before_a_lock_cannot_override_it(first: FirstReader) {
    let daemon = FakeDaemon::with_apps(vec![row("chat", true)]);
    let tray = tray(Some(TicketCounts {
        hidden: 0,
        total: 1,
    }));
    let backend: SharedBackend = Arc::new(Mutex::new(Some(Box::new(FakeBackend(Arc::default())))));
    let tracker = Mutex::new(window::Tracker::default());
    let ticket_sync = Mutex::new(());
    let (pause, arrived, resume) = Pause::new();
    daemon.arm(pause);
    let (done_tx, done) = mpsc::channel();

    thread::scope(|s| {
        // Owned here so a failed assertion drops it while unwinding, which
        // releases the paused reader instead of hanging the scope's join.
        let resume = resume;
        let reader = s.spawn(|| match first {
            FirstReader::Poll => {
                poll_tickets(&tray, &ticket_sync, || Some(daemon.list_apps()));
            }
            FirstReader::HiddenReport => report_hidden_windows(
                &tray,
                &ticket_sync,
                (1, 1),
                HashMap::from([("chat".to_owned(), 1)]),
                |hidden| {
                    let apps = daemon.list_apps().ok()?;
                    Some(ticketed_counts(&apps, hidden))
                },
            ),
        });
        expect(&arrived, "the first ticket read");
        // The user locks while the older answer is still on its way.
        *daemon.apps.lock().unwrap() = vec![row("chat", false)];
        s.spawn(|| {
            refresh_with(
                &tray,
                &daemon,
                &backend,
                &tracker,
                &ticket_sync,
                |_, _, _| {},
            );
            let _ = done_tx.send(());
        });
        assert!(
            done.recv_timeout(BLOCKED).is_err(),
            "{first:?}: the refresh published while an older ticket read was in flight"
        );
        resume.send(()).unwrap();
        reader.join().unwrap();
        expect(&done, "the refresh after the lock");
    });

    let tray = tray.into_inner().unwrap();
    let none = TicketCounts {
        hidden: 0,
        total: 0,
    };
    assert_eq!(tray.ticketed, Some(none), "{first:?}");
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

/// A refresh found a newly protected app and took its read number first. A
/// tray restore then read a newer number and published before the refresh,
/// which the notification layer then drops as stale. The restore's own
/// publish must carry the new app to the window layer and the notifications.
#[test]
fn a_restore_that_wins_the_race_keeps_the_refresh_protected_apps() {
    let daemon = FakeDaemon::with_apps(vec![row("chat", true)]);
    let tray = tray(None);
    let calls = Arc::new(Mutex::new(WindowCalls::default()));
    let backend: SharedBackend = Arc::new(Mutex::new(Some(Box::new(FakeBackend(calls.clone())))));
    let tracker = Mutex::new(window::Tracker::default());
    let ticket_sync = Mutex::new(());
    let concealer = Mutex::new(Concealer::default());
    let applied: Mutex<Vec<Vec<String>>> = Mutex::default();
    let publish = |read: u64, protected: &[String]| {
        concealer.lock().unwrap().sync(read, || {
            applied.lock().unwrap().push(protected.to_vec());
            Ok(Coverage::Complete)
        });
    };
    // The state the notification layer had before the new app.
    publish(notifications::next_read(), &ids(&["chat"]));
    *daemon.apps.lock().unwrap() = vec![row("chat", true), row("mail", false)];
    *daemon.allowed.lock().unwrap() = ids(&["chat"]);
    let (at_publish, refresh_waiting) = mpsc::channel();
    let (restored_tx, restored) = mpsc::channel();

    thread::scope(|s| {
        // Owned here so a failed restore drops it while unwinding, which
        // wakes the waiting refresh instead of leaving it for the timeout.
        let restored_tx = restored_tx;
        let (tray, daemon, backend, tracker) = (&tray, &daemon, &backend, &tracker);
        let (ticket_sync, publish) = (&ticket_sync, &publish);
        let refresh = s.spawn(move || {
            refresh_with(
                tray,
                daemon,
                backend,
                tracker,
                ticket_sync,
                |read, protected, _| {
                    // The refresh has its read number and released the backend lock.
                    let _ = at_publish.send(());
                    expect(&restored, "the restore's publish");
                    publish(read, protected);
                },
            );
        });
        expect(&refresh_waiting, "the refresh reaching its publish");
        let shown = restore_with("chat", daemon, backend, |read, protected, _| {
            publish(read, protected)
        });
        assert_eq!(shown, Some(true));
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
    let tray = tray(None);
    let calls = Arc::new(Mutex::new(WindowCalls::default()));
    let backend: SharedBackend = Arc::new(Mutex::new(Some(Box::new(FakeBackend(calls.clone())))));
    let tracker = Mutex::new(window::Tracker::default());
    let ticket_sync = Mutex::new(());
    let publications = Mutex::new(Vec::new());
    let publish = |_: u64, protected: &[String], allowed: &[String]| {
        publications
            .lock()
            .unwrap()
            .push((protected.to_vec(), allowed.to_vec()));
    };
    let (pause, arrived, resume) = Pause::new();
    daemon.arm(pause);
    thread::scope(|s| {
        let resume = resume;
        let refresh =
            s.spawn(|| refresh_with(&tray, &daemon, &backend, &tracker, &ticket_sync, publish));
        expect(&arrived, "the old app list");
        *daemon.apps.lock().unwrap() = vec![row("chat", true), row("mail", false)];
        *daemon.allowed.lock().unwrap() = ids(&["chat"]);
        assert_eq!(restore_with("chat", &daemon, &backend, publish), Some(true));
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
    let tray = tray(None);
    tray.lock().unwrap().protected_count = 0;
    let calls = Arc::new(Mutex::new(WindowCalls::default()));
    let backend: SharedBackend = Arc::new(Mutex::new(Some(Box::new(FakeBackend(calls.clone())))));
    let tracker = Mutex::new(window::Tracker::default());
    let tickets = Mutex::new(());
    daemon.fail_snapshot.store(true, Ordering::Relaxed);
    refresh_with(&tray, &daemon, &backend, &tracker, &tickets, |_, _, _| {
        panic!("invalid publication")
    });
    assert_eq!(tray.lock().unwrap().protected_count, 1);
    assert_eq!(
        restore_with("mail", &daemon, &backend, |_, _, _| panic!(
            "invalid restore"
        )),
        None
    );
    assert!(calls.lock().unwrap().synced.is_empty());
    assert!(calls.lock().unwrap().restored.is_empty());
    daemon.fail_snapshot.store(false, Ordering::Relaxed);
    refresh_with(
        &tray,
        &daemon,
        &backend,
        &tracker,
        &tickets,
        |_, protected, allowed| {
            assert_eq!(protected, ids(&["mail"]));
            assert!(allowed.is_empty());
        },
    );
    assert_eq!(calls.lock().unwrap().synced, vec![(ids(&["mail"]), vec![])]);
}
