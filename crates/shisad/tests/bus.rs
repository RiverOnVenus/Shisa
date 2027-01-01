//! The bus interface against a private dbus-daemon. No root needed: this
//! exercises the served object, the caller identity lookup and the routing of
//! authentication requests to the registered agent.

use shisa_core::config::MAX_PROTECTED_PATHS;
use shisa_core::dbus::{
    AppConfigSnapshot, AppStatus, GlobalConfigSnapshot, LaunchHistory, LockRefusalReport,
    ManagerProxyBlocking,
};
use shisa_core::error::{ErrorCode, ShisaError};
use shisad::activity;
use shisad::bus::{self, Msg};
use shisad::diag::Diag;
use shisad::events::{Event, Events};
use shisad::folders;
use shisad::policy::Change;
use shisad::policy::{AppPolicy, Grace, NotificationHidingMode, Policy, State, UserPolicy};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, UNIX_EPOCH};
use zbus::blocking::Connection;

struct PrivateBus {
    dir: PathBuf,
    daemon: Child,
}

/// Only one test may own DBUS_SYSTEM_BUS_ADDRESS at a time.
static ONE_BUS: Mutex<()> = Mutex::new(());

impl PrivateBus {
    fn start(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("shisad-bus-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("bus.sock");
        let config = dir.join("bus.conf");
        let xml = format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>system</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow user="*"/>
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
            socket.display()
        );
        std::fs::write(&config, xml).unwrap();
        let daemon = Command::new("dbus-daemon")
            .args([
                "--config-file".as_ref(),
                config.as_os_str(),
                "--nofork".as_ref(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("dbus-daemon");
        let address = format!("unix:path={}", socket.display());
        // The test binary starts with no bus connection in use yet.
        unsafe { std::env::set_var("DBUS_SYSTEM_BUS_ADDRESS", &address) };
        wait_for(|| socket.exists());
        PrivateBus { dir, daemon }
    }

    fn folders(&self) -> folders::Client {
        folders::Client::new(self.dir.join("folders"), self.dir.join("folders.sock"))
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

fn state() -> Arc<Mutex<State>> {
    let app = AppPolicy {
        id: "app".into(),
        grace: Grace::Timed(Duration::from_secs(300)),
        autostart: false,
        relock: Duration::ZERO,
        hide_notifications: false,
        mute_notifications: false,
        paths: vec!["/usr/bin/app".into()],
        effective: vec!["/usr/bin/app".into()],
        files: Vec::new(),
    };
    let user = UserPolicy {
        name: "tester".into(),
        prompt_timeout: Duration::from_secs(5),
        global_grace: Grace::Timed(Duration::from_secs(300)),
        unlock_all_on_auth: false,
        clear_on_lock: true,
        clear_clipboard_on_lock: true,
        disable_recent_files: false,
        apps: vec![app],
    };
    // 424242 stands in for a user without an agent.
    let other = UserPolicy {
        name: "nobody".into(),
        prompt_timeout: Duration::from_secs(5),
        global_grace: Grace::Timed(Duration::from_secs(300)),
        unlock_all_on_auth: false,
        clear_on_lock: true,
        clear_clipboard_on_lock: false,
        disable_recent_files: false,
        apps: Vec::new(),
    };
    let state = Arc::new(Mutex::new(State::default()));
    state.lock().unwrap().set_policy(Policy {
        users: HashMap::from([(uid(), user), (424242, other)]),
    });
    state
}

#[test]
fn interface_and_settings_changes() {
    // Kept alive for the whole test: dropping it kills the daemon.
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("iface");
    let state = state();
    let events = Arc::new(Events::new().unwrap());
    let wall_clock_seconds = || UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
    let before = wall_clock_seconds();
    let diag = Arc::new(Diag::new(PathBuf::from("/etc/shisa/users")));
    let log = Arc::new(activity::Log::default());
    let tx = bus::spawn(
        state.clone(),
        events.clone(),
        log.clone(),
        diag,
        Arc::new(Mutex::new(())),
        Arc::default(),
        bus.folders(),
    )
    .unwrap();
    // Wait until shisad owns the name.
    wait_for(|| {
        Connection::system()
            .is_ok_and(|conn| ManagerProxyBlocking::new(&conn).is_ok_and(|m| m.list_apps().is_ok()))
    });
    let conn = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&conn).unwrap();
    assert_eq!(manager.settings_generation().unwrap(), 0);
    let apps = manager.list_apps().unwrap();
    assert_eq!(
        apps,
        vec![AppStatus {
            id: "app".to_string(),
            unlocked: false,
            configured_paths: vec!["/usr/bin/app".to_string()],
            effective_paths: vec!["/usr/bin/app".to_string()],
        }]
    );
    // The activity page asks for the caller's launches; a fresh daemon has
    // none.
    assert_eq!(manager.recent_launches().unwrap(), LaunchHistory::default());
    // The diagnostics card reads the daemon's own numbers. The counts are the
    // caller's policy, the config file is the one that policy came from, and
    // the account check only says whether it could read /etc/shadow.
    let diag = manager.diagnostics().unwrap();
    assert_eq!(diag.version, env!("CARGO_PKG_VERSION"));
    assert_eq!((diag.reloaded_ms, diag.failed_ms), (0, 0));
    assert_eq!((diag.apps, diag.marked), (1, 1));
    assert_eq!(diag.config_path, "/etc/shisa/users/tester.toml");
    assert_eq!(diag.config_failed_ms, 0);

    let wait = Duration::from_secs(60);
    let deadline = activity::after(wait);
    log.record(uid(), 1, "app", 42, activity::ASKED, deadline, 0);
    let pending = manager.recent_launches().unwrap().rows;
    assert_eq!(
        (pending[0].deadline_ms, pending[0].resolved_ms),
        (deadline, 0)
    );
    log.resolve(1, activity::GRANTED);
    let resolved = manager.recent_launches().unwrap().rows;
    assert_eq!(resolved[0].deadline_ms, 0);
    let after = wall_clock_seconds();
    let observed_seconds = before.min(after)..=before.max(after);
    for timestamp in [
        diag.started_ms,
        pending[0].at_ms,
        resolved[0].resolved_ms,
        deadline - 60_000,
    ] {
        assert!(
            observed_seconds.contains(&(timestamp / 1_000)),
            "expected a Unix millisecond timestamp, got {timestamp}"
        );
    }

    manager.lock("app").unwrap();
    manager.lock("").unwrap();
    assert_eq!(
        manager.get_global_config().unwrap(),
        GlobalConfigSnapshot {
            grace_seconds: 300,
            grace_until_lock: false,
            clear_on_screen_lock: true,
            prompt_timeout_seconds: 5,
            unlock_all_on_auth: false,
            clear_clipboard_on_lock: true,
            disable_recent_files: false,
        }
    );
    assert_eq!(
        manager.get_app_config("app").unwrap(),
        AppConfigSnapshot {
            grace_seconds: 300,
            grace_until_lock: false,
            autostart: false,
            protected: true,
            relock_after_unfocus_seconds: 0,
            notification_hiding: "off".to_string(),
        }
    );
    // Unprivileged tests may not have permission on /run/faillock/shisa-lock,
    // so only require that the method answers and never claims locked when
    // unreadable.
    let faillock = manager.faillock_status().unwrap();
    assert!(faillock.known || !faillock.locked);

    // A settings change waits until the event loop reports the result.
    let (result_tx, result_rx) = mpsc::channel();
    let caller = conn.clone();
    std::thread::spawn(move || {
        let manager = ManagerProxyBlocking::new(&caller).unwrap();
        let _ = result_tx.send(manager.set_protected("app", false));
    });
    let (id, change_uid, app, change) = wait_change(&events);
    assert_eq!(change_uid, uid());
    assert_eq!(app, "app");
    assert_eq!(change, Change::Protected(false));
    tx.send(Msg::ChangeDone { id, result: Ok(()) }).unwrap();
    assert!(
        result_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_ok()
    );

    // The notification option is a three-mode string of one app and reaches
    // the event loop as one change carrying the mode.
    let (result_tx, result_rx) = mpsc::channel();
    let caller = conn.clone();
    std::thread::spawn(move || {
        let manager = ManagerProxyBlocking::new(&caller).unwrap();
        let _ = result_tx.send(manager.set_option(
            "app",
            "notification_hiding",
            zbus::zvariant::Value::from("with_windows"),
        ));
    });
    let (id, _, app, change) = wait_change(&events);
    assert_eq!(app, "app");
    assert_eq!(
        change,
        Change::NotificationHiding(NotificationHidingMode::WithWindows)
    );
    tx.send(Msg::ChangeDone { id, result: Ok(()) }).unwrap();
    assert!(
        result_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_ok()
    );

    for (mode, expected) in [
        ("always", NotificationHidingMode::Always),
        ("off", NotificationHidingMode::Off),
    ] {
        let (result_tx, result_rx) = mpsc::channel();
        let caller = conn.clone();
        std::thread::spawn(move || {
            let manager = ManagerProxyBlocking::new(&caller).unwrap();
            let _ = result_tx.send(manager.set_option(
                "app",
                "notification_hiding",
                zbus::zvariant::Value::from(mode),
            ));
        });
        let (id, _, app, change) = wait_change(&events);
        assert_eq!(app, "app");
        assert_eq!(change, Change::NotificationHiding(expected));
        tx.send(Msg::ChangeDone { id, result: Ok(()) }).unwrap();
        assert!(
            result_rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .is_ok()
        );
    }

    // The global clipboard option reaches the event loop as one boolean
    // change and is stored outside any app entry.
    let (result_tx, result_rx) = mpsc::channel();
    let caller = conn.clone();
    std::thread::spawn(move || {
        let manager = ManagerProxyBlocking::new(&caller).unwrap();
        let _ = result_tx.send(manager.set_option(
            "",
            "clear_clipboard_on_lock",
            zbus::zvariant::Value::from(false),
        ));
    });
    let (id, _, app, change) = wait_change(&events);
    assert!(app.is_empty());
    assert_eq!(change, Change::ClearClipboardOnLock(false));
    tx.send(Msg::ChangeDone { id, result: Ok(()) }).unwrap();
    assert!(
        result_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_ok()
    );

    let (result_tx, result_rx) = mpsc::channel();
    let caller = conn.clone();
    std::thread::spawn(move || {
        let manager = ManagerProxyBlocking::new(&caller).unwrap();
        let _ = result_tx.send(manager.set_option(
            "",
            "disable_recent_files",
            zbus::zvariant::Value::from(true),
        ));
    });
    let (id, _, app, change) = wait_change(&events);
    assert!(app.is_empty());
    assert_eq!(change, Change::DisableRecentFiles(true));
    tx.send(Msg::ChangeDone { id, result: Ok(()) }).unwrap();
    assert!(
        result_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_ok()
    );

    let (result_tx, result_rx) = mpsc::channel();
    let caller = conn.clone();
    let reset_call = std::thread::spawn(move || {
        let manager = ManagerProxyBlocking::new(&caller).unwrap();
        result_tx
            .send(manager.disable_notification_hiding())
            .unwrap();
    });
    let (id, change_uid, app, change) = wait_change(&events);
    assert_eq!(change_uid, uid());
    assert!(app.is_empty());
    assert_eq!(change, Change::DisableNotificationHiding);
    tx.send(Msg::ChangeDone { id, result: Ok(()) }).unwrap();
    result_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    reset_call.join().unwrap();

    // A refused change comes back to the caller as an error.
    let (result_tx, result_rx) = mpsc::channel();
    let caller = conn.clone();
    std::thread::spawn(move || {
        let manager = ManagerProxyBlocking::new(&caller).unwrap();
        let _ = result_tx.send(manager.set_protected("app", true));
    });
    let (id, ..) = wait_change(&events);
    tx.send(Msg::ChangeDone {
        id,
        result: Err(ShisaError::new(ErrorCode::AuthRejected, "not now")),
    })
    .unwrap();
    let refused = result_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap_err();
    assert_eq!(
        ErrorCode::from_zbus(&refused),
        Some(ErrorCode::AuthRejected)
    );

    // Unsupported options are refused without reaching the event loop.
    let manager = ManagerProxyBlocking::new(&conn).unwrap();
    let bad = manager.set_option("app", "nonsense", zbus::zvariant::Value::from(1u64));
    assert!(bad.is_err());
    // A global option cannot be changed through an app, or the other way
    // round: the authentication box names what the change is for.
    let bad = manager.set_option(
        "app",
        "clear_on_screen_lock",
        zbus::zvariant::Value::from(true),
    );
    assert!(bad.is_err());
    let bad = manager.set_option(
        "app",
        "clear_clipboard_on_lock",
        zbus::zvariant::Value::from(true),
    );
    assert!(bad.is_err());
    let bad = manager.set_option(
        "app",
        "disable_recent_files",
        zbus::zvariant::Value::from(true),
    );
    assert!(bad.is_err());
    let bad = manager.set_option("", "autostart", zbus::zvariant::Value::from(true));
    assert!(bad.is_err());
    let bad = manager.set_option(
        "",
        "notification_hiding",
        zbus::zvariant::Value::from("off"),
    );
    assert!(bad.is_err());
    let bad = manager.set_option(
        "app",
        "notification_hiding",
        zbus::zvariant::Value::from(1u64),
    );
    assert!(bad.is_err());
    let bad = manager.set_option(
        "app",
        "notification_hiding",
        zbus::zvariant::Value::from("nonsense"),
    );
    assert!(bad.is_err());
    // Values the daemon would not use as written never reach the event loop.
    let bad = manager.set_option(
        "app",
        "unlock_all_on_auth",
        zbus::zvariant::Value::from(true),
    );
    assert!(bad.is_err());
    let bad = manager.set_option("", "grace_until_lock", zbus::zvariant::Value::from(1u64));
    assert!(bad.is_err());
    let bad = manager.set_option("", "grace_seconds", zbus::zvariant::Value::from(u64::MAX));
    assert!(bad.is_err());
    let bad = manager.set_option(
        "",
        "prompt_timeout_seconds",
        zbus::zvariant::Value::from(600u64),
    );
    assert!(bad.is_err());
    let many: Vec<String> = (0..=MAX_PROTECTED_PATHS)
        .map(|i| format!("/tmp/shisa-path-{i}"))
        .collect();
    let bad = manager.set_option("app", "paths", zbus::zvariant::Value::from(many));
    assert!(bad.is_err());
    assert!(events.drain().is_empty());
}

fn wait_change(events: &Events) -> (u64, u32, String, Change) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        for event in events.drain() {
            if let Event::ChangeRequest {
                id,
                uid,
                app,
                change,
                ..
            } = event
            {
                return (id, uid, app, change);
            }
        }
        assert!(Instant::now() < deadline, "no ChangeRequest arrived");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_unlock(events: &Events) -> (u64, u32, String) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        for event in events.drain() {
            if let Event::UnlockRequest { id, uid, app, .. } = event {
                return (id, uid, app);
            }
        }
        assert!(Instant::now() < deadline, "no UnlockRequest arrived");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn start_daemon(bus: &PrivateBus, state: Arc<Mutex<State>>) -> (Arc<Events>, mpsc::Sender<Msg>) {
    start_daemon_with_settings(bus, state, Arc::default(), Arc::default())
}

fn start_daemon_with_settings(
    bus: &PrivateBus,
    state: Arc<Mutex<State>>,
    commit: Arc<Mutex<()>>,
    settings: Arc<Mutex<bus::SettingsClients>>,
) -> (Arc<Events>, mpsc::Sender<Msg>) {
    let events = Arc::new(Events::new().unwrap());
    let diag = Arc::new(Diag::new(PathBuf::from("/etc/shisa/users")));
    let tx = bus::spawn(
        state,
        events.clone(),
        Arc::new(activity::Log::default()),
        diag,
        commit,
        settings,
        bus.folders(),
    )
    .unwrap();
    wait_for(|| {
        Connection::system()
            .is_ok_and(|conn| ManagerProxyBlocking::new(&conn).is_ok_and(|m| m.list_apps().is_ok()))
    });
    (events, tx)
}

#[test]
fn window_states_and_relock_seconds_follow_the_policy() {
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("states");
    let state = state();
    {
        let mut state = state.lock().unwrap();
        let mut policy = state.policy().clone();
        policy.users.get_mut(&uid()).unwrap().apps[0].relock = Duration::from_secs(300);
        state.set_policy(policy);
        state.allow_window(uid(), "app");
    }
    let (_events, _tx) = start_daemon(&bus, state);
    let conn = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&conn).unwrap();
    let snapshot = manager.get_agent_snapshot().unwrap();
    assert_eq!(snapshot.protected_apps, vec!["app"]);
    assert_eq!(snapshot.window_allowed, vec!["app"]);
    assert_eq!(snapshot.relock_seconds, vec![("app".to_string(), 300)]);
    // Locking drops the window allowance, not the relock setting.
    manager.lock("").unwrap();
    let snapshot = manager.get_agent_snapshot().unwrap();
    assert_eq!(snapshot.protected_apps, vec!["app"]);
    assert!(snapshot.window_allowed.is_empty());
    assert_eq!(snapshot.relock_seconds, vec![("app".to_string(), 300)]);
}

#[test]
fn notification_hiding_lists_each_mode() {
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("notifications");
    let state = state();
    let (_events, _tx) = start_daemon(&bus, state.clone());
    let conn = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&conn).unwrap();
    assert!(
        manager
            .get_agent_snapshot()
            .unwrap()
            .notification_hiding
            .is_empty()
    );

    let set = |hide: bool, mute: bool| {
        let mut state = state.lock().unwrap();
        let mut policy = state.policy().clone();
        let app = &mut policy.users.get_mut(&uid()).unwrap().apps[0];
        app.hide_notifications = hide;
        app.mute_notifications = mute;
        state.set_policy(policy);
    };
    set(true, false);
    assert_eq!(
        manager.get_agent_snapshot().unwrap().notification_hiding,
        vec![("app".to_string(), false)]
    );
    assert_eq!(
        manager.get_app_config("app").unwrap().notification_hiding,
        "with_windows"
    );
    set(false, true);
    assert_eq!(
        manager.get_agent_snapshot().unwrap().notification_hiding,
        vec![("app".to_string(), true)]
    );
    assert_eq!(
        manager.get_app_config("app").unwrap().notification_hiding,
        "always"
    );
    set(true, true);
    assert_eq!(
        manager.get_agent_snapshot().unwrap().notification_hiding,
        vec![("app".to_string(), true)]
    );
    // The option is a setting, so a lock leaves it in place.
    manager.lock("").unwrap();
    assert_eq!(
        manager.get_agent_snapshot().unwrap().notification_hiding,
        vec![("app".to_string(), true)]
    );
    set(false, false);
    assert!(
        manager
            .get_agent_snapshot()
            .unwrap()
            .notification_hiding
            .is_empty()
    );
}

#[test]
fn a_lock_starts_a_new_generation_and_a_single_app_lock_stays_scoped() {
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("revocation");
    let state = state();
    let (_events, _tx) = start_daemon(&bus, state.clone());
    let conn = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&conn).unwrap();

    let before = state.lock().unwrap().revocation(uid(), "app");
    // An invalid id is refused instead of becoming a revocation key.
    assert!(manager.lock("bad/id").is_err());
    // A valid id that protects nothing is a no-op and starts no generation,
    // so repeated locks cannot grow the map with unprotected apps.
    let untouched = state.lock().unwrap().revocation(uid(), "not-protected");
    manager.lock("not-protected").unwrap();
    assert_eq!(
        state.lock().unwrap().revocation(uid(), "not-protected"),
        untouched
    );
    manager.lock("app").unwrap();
    let after = state.lock().unwrap().revocation(uid(), "app");
    assert_ne!(before.1, after.1, "a single-app lock must bump the app");
    assert_eq!(before.0, after.0, "it must leave other apps' locks alone");

    manager.lock("").unwrap();
    let global = state.lock().unwrap().revocation(uid(), "app");
    let settings = state.lock().unwrap().settings_revocation(uid());
    assert_ne!(after.0, global.0, "a global lock must bump the user");
    assert_eq!(after.1, global.1, "it must not bump the app generation");
    assert!(
        settings > 0,
        "a global lock must invalidate settings changes"
    );
    assert_eq!(manager.settings_generation().unwrap(), settings);
}

#[test]
fn hide_keeps_the_ticket_and_unhide_requires_it() {
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("hide");
    let state = state();
    state.lock().unwrap().allow_window(uid(), "app");
    let (_events, _tx) = start_daemon(&bus, state.clone());
    let conn = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&conn).unwrap();

    // Without a ticket, hiding drops the window permission and restoring it
    // has to ask for authentication.
    manager.hide("app").unwrap();
    assert!(
        manager
            .get_agent_snapshot()
            .unwrap()
            .window_allowed
            .is_empty()
    );
    assert!(!manager.unhide("app").unwrap().restored);
    assert!(
        manager
            .get_agent_snapshot()
            .unwrap()
            .window_allowed
            .is_empty()
    );

    // A ticket survives the hide, and unhide uses it instead of a prompt.
    state.lock().unwrap().grant(uid(), "app", Instant::now());
    manager.hide("app").unwrap();
    assert!(
        manager
            .list_apps()
            .unwrap()
            .iter()
            .any(|row| row.id == "app" && row.unlocked)
    );
    assert!(manager.unhide("app").unwrap().restored);
    assert_eq!(
        manager.get_agent_snapshot().unwrap().window_allowed,
        vec!["app"]
    );

    // A manual lock still drops the ticket, so unhide cannot bypass it.
    manager.hide("app").unwrap();
    manager.lock("app").unwrap();
    assert!(!manager.unhide("app").unwrap().restored);
    assert!(
        manager
            .get_agent_snapshot()
            .unwrap()
            .window_allowed
            .is_empty()
    );

    // Only Lock addresses every app.
    assert!(manager.hide("").is_err());
    assert!(manager.hide("bad/id").is_err());
    assert!(manager.unhide("bad/id").is_err());
}

#[test]
fn a_restore_pinned_before_a_lock_cannot_register_after_it() {
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("pinned");
    let state = state();
    state.lock().unwrap().allow_window(uid(), "app");
    let (events, tx) = start_daemon(&bus, state);
    let conn = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&conn).unwrap();

    // A restore reads its generations with the ticket check and is then held
    // up until after a lock. The pinned request must be refused without a
    // prompt, so the lock's revocation cannot be undone.
    let seen = manager.unhide("app").unwrap();
    assert!(!seen.restored);
    manager.lock("").unwrap();
    let err = manager
        .unlock_if_current("app", (seen.user_generation, seen.app_generation))
        .unwrap_err();
    assert_eq!(
        ErrorCode::from_zbus(&err),
        Some(ErrorCode::LockedBeforeAuthStart)
    );
    assert!(events.drain().is_empty());

    // Generations read after the lock are current, so the request registers
    // like a plain unlock.
    let current = manager.unhide("app").unwrap();
    assert!(!current.restored);
    let (result_tx, result_rx) = mpsc::channel();
    let caller = conn.clone();
    std::thread::spawn(move || {
        let manager = ManagerProxyBlocking::new(&caller).unwrap();
        let _ = result_tx.send(
            manager.unlock_if_current("app", (current.user_generation, current.app_generation)),
        );
    });
    let (id, _, app) = wait_unlock(&events);
    assert_eq!(app, "app");
    tx.send(Msg::ChangeDone { id, result: Ok(()) }).unwrap();
    assert!(
        result_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_ok()
    );
}

#[test]
fn hide_reports_the_ticket_it_keeps() {
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("hide-signal");
    let state = state();
    let control = state.clone();
    let (_events, _tx) = start_daemon(&bus, state);

    let observer = Connection::system().unwrap();
    ManagerProxyBlocking::new(&observer)
        .unwrap()
        .register_agent()
        .unwrap();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (signal_tx, signal_rx) = mpsc::channel();
    let watcher = std::thread::spawn(move || {
        let agent = ManagerProxyBlocking::new(&observer).unwrap();
        let mut signals = agent.receive_state_changed().unwrap();
        ready_tx.send(()).unwrap();
        let seen = signals.next().map(|signal| {
            let args = signal.args().unwrap();
            (args.app_id, args.unlocked)
        });
        let _ = signal_tx.send(seen);
    });
    ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let caller = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&caller).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    // The match rule reaches the bus asynchronously. Grant a ticket and hide
    // again until the observer sees the signal.
    let seen = loop {
        control.lock().unwrap().grant(uid(), "app", Instant::now());
        manager.hide("app").unwrap();
        match signal_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Some(seen)) => break seen,
            Ok(None) => panic!("the signal stream ended"),
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            Err(e) => panic!("no StateChanged arrived: {e}"),
        }
    };
    // The hide removed the window permission, not the ticket it reports.
    assert_eq!(seen, ("app".to_string(), true));
    assert!(
        manager
            .get_agent_snapshot()
            .unwrap()
            .window_allowed
            .is_empty()
    );
    assert!(
        manager
            .list_apps()
            .unwrap()
            .iter()
            .any(|row| row.id == "app" && row.unlocked)
    );
    watcher.join().unwrap();
}

#[test]
fn only_a_global_lock_announces_clipboard_cleanup() {
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("global-lock-signal");
    let state = state();
    let (_events, _tx) = start_daemon(&bus, state);

    let observer = Connection::system().unwrap();
    ManagerProxyBlocking::new(&observer)
        .unwrap()
        .register_agent()
        .unwrap();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (signal_tx, signal_rx) = mpsc::channel();
    let watcher = std::thread::spawn(move || {
        let agent = ManagerProxyBlocking::new(&observer).unwrap();
        let mut signals = agent.receive_global_locked().unwrap();
        ready_tx.send(()).unwrap();
        let seen = signals.next().map(|_| true);
        let _ = signal_tx.send(seen);
    });
    ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let caller = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&caller).unwrap();
    manager.lock("app").unwrap();
    assert!(
        signal_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "an app-scoped lock must not clear the global clipboard"
    );
    manager.lock("").unwrap();
    assert_eq!(
        signal_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        Some(true)
    );
    watcher.join().unwrap();
}

#[test]
fn a_refused_launch_reaches_the_agent() {
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("launch-refused");
    let state = state();
    let (_events, tx) = start_daemon(&bus, state);

    let observer = Connection::system().unwrap();
    ManagerProxyBlocking::new(&observer)
        .unwrap()
        .register_agent()
        .unwrap();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (signal_tx, signal_rx) = mpsc::channel();
    let watcher = std::thread::spawn(move || {
        let agent = ManagerProxyBlocking::new(&observer).unwrap();
        let mut signals = agent.receive_launch_refused().unwrap();
        ready_tx.send(()).unwrap();
        let seen = signals.next().map(|signal| signal.args().unwrap().app_id);
        let _ = signal_tx.send(seen);
    });
    ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    // The match rule reaches the bus asynchronously. Send until the observer
    // sees the signal.
    let seen = loop {
        tx.send(Msg::LaunchRefused {
            uid: uid(),
            app: "app".into(),
        })
        .unwrap();
        match signal_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Some(seen)) => break seen,
            Ok(None) => panic!("the signal stream ended"),
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            Err(e) => panic!("no LaunchRefused arrived: {e}"),
        }
    };
    assert_eq!(seen, "app");
    watcher.join().unwrap();
}

#[test]
fn folder_authentication_cannot_commit_after_a_lock() {
    if uid() == 0 {
        return;
    }
    let _serial = ONE_BUS.lock().unwrap_or_else(|error| error.into_inner());
    let bus = PrivateBus::start("folder-authorization");
    let state = state();
    let (events, replies) = start_daemon(&bus, state.clone());
    let conn = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&conn).unwrap();
    assert!(manager.folder("unlock", "/home/user/../other").is_err());
    assert!(manager.folder("release-all", "/home/user/Private").is_err());
    assert!(events.drain().is_empty());
    let caller = conn.clone();
    let pending = std::thread::spawn(move || {
        ManagerProxyBlocking::new(&caller)
            .unwrap()
            .folder("unlock", "/home/user/Private")
    });
    let (id, owner, path) = wait_unlock(&events);
    assert_eq!((owner, path.as_str()), (uid(), "/home/user/Private"));
    state.lock().unwrap().invalidate_settings(uid());
    replies
        .send(Msg::ChangeDone { id, result: Ok(()) })
        .unwrap();
    let error = pending.join().unwrap().unwrap_err();
    assert_eq!(
        ErrorCode::from_zbus(&error),
        Some(ErrorCode::LockedBeforeAuthComplete)
    );
}

#[test]
fn unlock_waits_for_authentication_and_rejects_unknown_apps() {
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("unlock");
    let state = state();
    let (events, tx) = start_daemon(&bus, state);
    let conn = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&conn).unwrap();

    // These never reach the event loop, so no authentication box is started.
    assert!(manager.unlock("not-protected").is_err());
    assert!(manager.unlock("bad/id").is_err());
    assert!(events.drain().is_empty());

    let (result_tx, result_rx) = mpsc::channel();
    let caller = conn.clone();
    std::thread::spawn(move || {
        let manager = ManagerProxyBlocking::new(&caller).unwrap();
        let _ = result_tx.send(manager.unlock("app"));
    });
    let (id, unlock_uid, app) = wait_unlock(&events);
    assert_eq!(unlock_uid, uid());
    assert_eq!(app, "app");
    tx.send(Msg::ChangeDone { id, result: Ok(()) }).unwrap();
    assert!(
        result_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_ok()
    );
}

#[test]
fn a_registered_agent_receives_state_changes() {
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("agent");
    let state = state();
    let control = state.clone();
    state.lock().unwrap().allow_window(uid(), "app");
    let (_events, _tx) = start_daemon(&bus, state);

    let observer = Connection::system().unwrap();
    let register = ManagerProxyBlocking::new(&observer).unwrap();
    register.register_agent().unwrap();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (signal_tx, signal_rx) = mpsc::channel();
    let watcher = std::thread::spawn(move || {
        let agent = ManagerProxyBlocking::new(&observer).unwrap();
        let mut signals = agent.receive_state_changed().unwrap();
        ready_tx.send(()).unwrap();
        let seen = signals.next().map(|signal| {
            let args = signal.args().unwrap();
            (args.app_id, args.unlocked)
        });
        let _ = signal_tx.send(seen);
    });
    ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let caller = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&caller).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    // The match rule reaches the bus asynchronously. Repeat the state change
    // until the observer sees it instead of sleeping for a fixed time.
    let seen = loop {
        control.lock().unwrap().allow_window(uid(), "app");
        manager.lock("app").unwrap();
        match signal_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Some(seen)) => break seen,
            Ok(None) => panic!("the signal stream ended"),
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            Err(e) => panic!("no StateChanged arrived: {e}"),
        }
    };
    assert_eq!(seen, ("app".to_string(), false));
    watcher.join().unwrap();
}

#[test]
fn a_global_or_screen_lock_ends_registered_settings_windows() {
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("settings-lock");
    let state = state();
    let commit = Arc::new(Mutex::new(()));
    let settings = Arc::default();
    let (_events, tx) =
        start_daemon_with_settings(&bus, state.clone(), commit.clone(), Arc::clone(&settings));

    let observer = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&observer).unwrap();

    // The match rule reaches the bus asynchronously. Repeat the global lock
    // until the observer sees the signal.
    let (seen_tx, seen_rx) = mpsc::channel();
    let watch_conn = observer.clone();
    let watcher = std::thread::spawn(move || {
        let manager = ManagerProxyBlocking::new(&watch_conn).unwrap();
        let mut signals = manager.receive_settings_locked().unwrap();
        let _ = seen_tx.send(signals.next().is_some());
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        manager.register_settings().unwrap();
        manager.lock("").unwrap();
        match seen_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(true) => break,
            Ok(false) => panic!("the signal stream ended"),
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            Err(e) => panic!("no SettingsLocked arrived: {e}"),
        }
    }
    watcher.join().unwrap();

    // The same connection is now in the locked set. A change that misses the
    // exit signal is refused instead of reaching its retained authorization.
    let (result_tx, result_rx) = mpsc::channel();
    let caller = observer.clone();
    std::thread::spawn(move || {
        let manager = ManagerProxyBlocking::new(&caller).unwrap();
        let _ = result_tx.send(manager.set_protected("app", false));
    });
    let refused = result_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the change was not refused");
    assert_eq!(
        ErrorCode::from_zbus(&refused.unwrap_err()),
        Some(ErrorCode::SettingsLocked)
    );

    let screen_observer = zbus::blocking::connection::Builder::system()
        .unwrap()
        .method_timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let manager = ManagerProxyBlocking::new(&screen_observer).unwrap();
    let mut signals = manager.receive_settings_locked().unwrap();
    manager.register_settings().unwrap();
    let generation = manager.settings_generation().unwrap();
    // Hold delivery until after the next D-Bus method. A slow notification
    // thread cannot extend the window's retained settings authorization.
    let (deferred, messages) = mpsc::channel();
    bus::screen_locked(&state, &settings, &commit, &deferred, &bus.folders(), uid());
    assert_eq!(
        ErrorCode::from_zbus(&manager.set_protected("app", false).unwrap_err()),
        Some(ErrorCode::SettingsLocked)
    );
    assert_eq!(manager.settings_generation().unwrap(), generation + 1);
    let (seen_tx, seen_rx) = mpsc::channel();
    let watcher = std::thread::spawn(move || {
        let _ = seen_tx.send(signals.next().is_some());
    });
    drop(deferred);
    for message in messages {
        tx.send(message).unwrap();
    }
    assert!(seen_rx.recv_timeout(Duration::from_secs(5)).unwrap());
    watcher.join().unwrap();
}

#[test]
fn refusals_since_lock_tracks_only_global_locks() {
    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("refusals-since-lock");
    let state = state();
    let events = Arc::new(Events::new().unwrap());
    let diag = Arc::new(Diag::new(PathBuf::from("/etc/shisa/users")));
    let log = Arc::new(activity::Log::default());
    let _tx = bus::spawn(
        state,
        events,
        log.clone(),
        diag,
        Arc::new(Mutex::new(())),
        Arc::default(),
        bus.folders(),
    )
    .unwrap();
    wait_for(|| {
        Connection::system()
            .is_ok_and(|conn| ManagerProxyBlocking::new(&conn).is_ok_and(|m| m.list_apps().is_ok()))
    });
    let conn = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&conn).unwrap();

    // No global lock has happened yet, and an app-scoped lock does not start one.
    assert_eq!(
        manager.refusals_since_lock().unwrap(),
        LockRefusalReport {
            generation: 0,
            count: 0,
            app_ids: vec![],
        }
    );
    log.record(uid(), 1, "app", 10, activity::DENIED, 0, 0);
    manager.lock("app").unwrap();
    log.record(uid(), 2, "app", 11, activity::ASKED, 0, 0);
    assert_eq!(
        manager.refusals_since_lock().unwrap(),
        LockRefusalReport {
            generation: 0,
            count: 0,
            app_ids: vec![],
        }
    );

    // A global lock starts generation 1; pre-lock prompts revoked after it do
    // not appear as post-lock refusals.
    manager.lock("").unwrap();
    log.resolve(2, activity::REVOKED);
    assert_eq!(
        manager.refusals_since_lock().unwrap(),
        LockRefusalReport {
            generation: 1,
            count: 0,
            app_ids: vec![],
        }
    );

    log.record(uid(), 3, "wechat", 12, activity::ASKED, 0, 1);
    log.resolve(3, activity::DENIED);
    log.record(uid(), 4, "telegram", 13, activity::ASKED, 0, 1);
    log.resolve(4, activity::CANCELLED);
    // An app-scoped lock does not clear the global-lock summary.
    manager.lock("app").unwrap();
    assert_eq!(
        manager.refusals_since_lock().unwrap(),
        LockRefusalReport {
            generation: 1,
            count: 2,
            app_ids: vec!["wechat".into(), "telegram".into()],
        }
    );

    // Another global lock resets the summary for the next lending session.
    manager.lock("").unwrap();
    assert_eq!(
        manager.refusals_since_lock().unwrap(),
        LockRefusalReport {
            generation: 2,
            count: 0,
            app_ids: vec![],
        }
    );
}

#[test]
fn global_lock_uses_isolated_folder_service_only_when_registered() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    let _serial = ONE_BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = PrivateBus::start("folder-lock");
    let state = state();
    let (_events, _tx) = start_daemon(&bus, state);
    let conn = Connection::system().unwrap();
    let manager = ManagerProxyBlocking::new(&conn).unwrap();

    // Without a registration file in the isolated store, folder queries and
    // global locks succeed without touching host /var/lib/shisa-folders or
    // /run/shisa-folders/control.
    assert!(!manager.has_folders().unwrap());
    assert!(manager.list_folders().unwrap().is_empty());
    manager.lock("").unwrap();

    // Once registered, a global lock sends `lock-all` to the isolated helper socket.
    let store = bus.dir.join("folders");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join(uid().to_string()), "").unwrap();
    let listener = UnixListener::bind(bus.dir.join("folders.sock")).unwrap();
    let expected = format!("{}\tlock-all\t\n", uid());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        assert_eq!(line, expected);
        writeln!(stream, "ok").unwrap();
    });
    assert!(manager.has_folders().unwrap());
    manager.register_agent().unwrap();
    let (seen_tx, seen_rx) = mpsc::channel();
    let watch_conn = conn.clone();
    let watcher = std::thread::spawn(move || {
        let manager = ManagerProxyBlocking::new(&watch_conn).unwrap();
        let mut signals = manager.receive_folders_changed().unwrap();
        let _ = seen_tx.send(signals.next().is_some());
    });
    // Give the match rule time to reach the bus before the single lock.
    std::thread::sleep(Duration::from_millis(200));
    manager.lock("").unwrap();
    server.join().unwrap();
    assert_eq!(
        seen_rx.recv_timeout(Duration::from_secs(3)),
        Ok(true),
        "global lock must notify the registered agent after locking folders"
    );
    watcher.join().unwrap();
}
