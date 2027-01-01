//! A real KWin session in the virtual backend, driven by the real shisa-agent
//! through a private session bus. The daemon side is a small fake manager on
//! a private system bus. The test skips when the KWin/Wayland toolchain is not
//! installed, so the regular workspace run stays usable on other machines.

use futures_channel::oneshot;
use shisa_core::dbus::{
    AgentSnapshot, AppStatus, BUS_NAME, INTERFACE, LOCK_CONFIRMED, OBJECT_PATH, UnhideResult,
    WINDOW_BUS_NAME, WINDOW_INTERFACE, WINDOW_PATH, WindowLockReport, lock_status,
};
use shisa_core::error::{ErrorCode, ShisaError};
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, MessageIterator, Proxy};

const SOCKET: &str = "wayland-shisa-test";
const WINDOW_TIMEOUT: Duration = Duration::from_secs(10);

const PROBE_SCRIPT: &str = r#"
const SERVICE = "__SERVICE__";
const PATH = "/TestProbe";
const IFACE = "__IFACE__";
let parentSetup = !__INITIALIZE_WINDOWS__;
let unrelatedSetup = !__INITIALIZE_WINDOWS__;
function snapshot() {
  for (const w of workspace.windowList()) {
    const id = w.desktopFileName || w.resourceClass;
    if (!parentSetup && id === "test.parent") {
      w.minimized = true;
      w.opacity = 0.75;
      w.skipPager = true;
      parentSetup = true;
    }
    if (!unrelatedSetup && id === "test.unrelated") {
      w.minimized = true;
      w.opacity = 0;
      w.skipTaskbar = true;
      w.skipSwitcher = true;
      w.skipPager = true;
      unrelatedSetup = true;
    }
  }
  const list = workspace.windowList().map((w) => ({
    id: String(w.internalId),
    desktopFileName: w.desktopFileName,
    resourceClass: w.resourceClass,
    opacity: w.opacity,
    minimized: w.minimized,
    active: w.active,
    skipTaskbar: w.skipTaskbar,
    skipSwitcher: w.skipSwitcher,
    skipPager: w.skipPager,
    transient: w.transientFor ? String(w.transientFor.internalId) : "",
  }));
  callDBus(SERVICE, PATH, IFACE, "ProbeReport", JSON.stringify(list), function () {});
}
snapshot();
const timer = new QTimer();
timer.interval = 100;
timer.timeout.connect(snapshot);
timer.start();
"#;

#[derive(Default)]
struct ManagerState {
    apps: Vec<AppStatus>,
    allowed: Vec<String>,
    notification_hiding: Vec<(String, bool)>,
    ticket: bool,
    unlock_attempts: usize,
    unlock_reply: Option<oneshot::Sender<bool>>,
}

struct FakeManager {
    state: Arc<Mutex<ManagerState>>,
}

#[zbus::interface(name = "io.github.RiverOnVenus.Shisa.Manager")]
impl FakeManager {
    fn list_apps(&self) -> Vec<AppStatus> {
        self.state.lock().unwrap().apps.clone()
    }

    fn get_agent_snapshot(&self) -> AgentSnapshot {
        let state = self.state.lock().unwrap();
        AgentSnapshot {
            protected_apps: state.apps.iter().map(|row| row.id.clone()).collect(),
            window_allowed: state.allowed.clone(),
            relock_seconds: Vec::new(),
            notification_hiding: state.notification_hiding.clone(),
            clear_clipboard_on_lock: false,
            disable_recent_files: false,
            next_ticket_expiry_ms: -1,
        }
    }

    fn unhide(&self, app: &str) -> UnhideResult {
        let mut state = self.state.lock().unwrap();
        let restored = state.ticket;
        if restored {
            state.allowed.push(app.to_string());
        }
        UnhideResult {
            restored,
            user_generation: 0,
            app_generation: 0,
        }
    }

    async fn unlock_if_current(&self, app: &str, _seen: (u64, u64)) -> Result<(), ShisaError> {
        let (reply, decision) = oneshot::channel();
        {
            let mut state = self.state.lock().unwrap();
            state.unlock_attempts += 1;
            state.unlock_reply = Some(reply);
        }
        if decision.await == Ok(true) {
            self.state.lock().unwrap().allowed.push(app.to_string());
            Ok(())
        } else {
            Err(ShisaError::new(
                ErrorCode::AuthCancelled,
                "simulated cancellation",
            ))
        }
    }

    fn register_agent(&self) {}
}

struct ProbeReport {
    snapshots: String,
}

struct Probe {
    reports: Arc<Mutex<Vec<ProbeReport>>>,
}

#[zbus::interface(name = "io.github.RiverOnVenus.Shisa.TestProbe")]
impl Probe {
    fn probe_report(&self, snapshots: &str) {
        self.reports.lock().unwrap().push(ProbeReport {
            snapshots: snapshots.to_string(),
        });
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ProbeWindow {
    id: String,
    desktop_file_name: String,
    resource_class: String,
    opacity: f64,
    minimized: bool,
    skip_taskbar: bool,
    skip_switcher: bool,
    skip_pager: bool,
    transient: String,
}

#[derive(Clone, Debug)]
struct JournalEntry {
    opacity: f64,
    minimized: bool,
    skip_taskbar: bool,
    skip_switcher: bool,
    skip_pager: bool,
}

#[derive(Clone)]
struct Original {
    parent: ProbeWindow,
    dialog: ProbeWindow,
    unrelated: ProbeWindow,
}

struct Harness {
    root: PathBuf,
    runtime: PathBuf,
    probe_name: String,
    bus_session: Child,
    bus_system: Child,
    kwin: Option<Child>,
    client: Option<Child>,
    agent: Option<Child>,
    manager: Arc<Mutex<ManagerState>>,
    reports: Arc<Mutex<Vec<ProbeReport>>>,
    session: Connection,
    system: Connection,
    kwin_log: PathBuf,
    client_log: PathBuf,
    agent_log: PathBuf,
    original: Option<Original>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        for child in [
            self.agent.as_mut(),
            self.client.as_mut(),
            self.kwin.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = self.bus_session.kill();
        let _ = self.bus_session.wait();
        let _ = self.bus_system.kill();
        let _ = self.bus_system.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Harness {
    fn new() -> Result<Option<Self>, String> {
        let missing = missing_tools();
        if !missing.is_empty() {
            eprintln!("skip virtual KWin: missing {}", missing.join(", "));
            return Ok(None);
        }

        let root = env::temp_dir().join(format!("shisa-kwin-virtual-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let runtime = root.join("runtime");
        fs::create_dir_all(&runtime).map_err(|e| e.to_string())?;
        fs::create_dir_all(root.join("home")).map_err(|e| e.to_string())?;
        fs::create_dir_all(root.join("config")).map_err(|e| e.to_string())?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;

        let session_log = root.join("session-bus.log");
        let system_log = root.join("system-bus.log");
        let (mut bus_session, session_addr) = start_bus(&root, "session", "session", &session_log)?;
        let (mut bus_system, system_addr) = match start_bus(&root, "system", "system", &system_log)
        {
            Ok(value) => value,
            Err(error) => {
                let _ = bus_session.kill();
                return Err(error);
            }
        };

        // SAFETY: this integration test binary has one test, and every child
        // process must use the private buses, runtime directory and socket.
        unsafe {
            env::set_var("DBUS_SESSION_BUS_ADDRESS", &session_addr);
            env::set_var("DBUS_SYSTEM_BUS_ADDRESS", &system_addr);
            env::set_var("XDG_RUNTIME_DIR", &runtime);
            env::set_var("WAYLAND_DISPLAY", SOCKET);
            env::set_var("HOME", root.join("home"));
            env::set_var("XDG_CONFIG_HOME", root.join("config"));
            env::set_var("XDG_STATE_HOME", root.join("state"));
            env::set_var("XDG_SESSION_TYPE", "wayland");
            env::set_var("XDG_CURRENT_DESKTOP", "KDE");
            env::remove_var("DISPLAY");
        }

        let manager = Arc::new(Mutex::new(ManagerState {
            apps: vec![AppStatus {
                id: "test.parent".to_string(),
                unlocked: false,
                configured_paths: Vec::new(),
                effective_paths: Vec::new(),
            }],
            notification_hiding: vec![("test.parent".to_string(), false)],
            ..ManagerState::default()
        }));
        let reports: Arc<Mutex<Vec<ProbeReport>>> = Arc::new(Mutex::new(Vec::new()));
        let probe_name = format!("{BUS_NAME}.TestProbe");

        let system = match zbus::blocking::connection::Builder::address(system_addr.as_str())
            .map_err(|e| e.to_string())
            .and_then(|builder| {
                builder
                    .name(BUS_NAME)
                    .map_err(|e| e.to_string())
                    .and_then(|builder| {
                        builder
                            .serve_at(
                                OBJECT_PATH,
                                FakeManager {
                                    state: manager.clone(),
                                },
                            )
                            .map_err(|e| e.to_string())
                    })
                    .and_then(|builder| builder.build().map_err(|e| e.to_string()))
            }) {
            Ok(connection) => connection,
            Err(error) => {
                let _ = bus_session.kill();
                let _ = bus_system.kill();
                return Err(error);
            }
        };
        let session = match zbus::blocking::connection::Builder::address(session_addr.as_str())
            .map_err(|e| e.to_string())
            .and_then(|builder| {
                builder
                    .name(probe_name.as_str())
                    .map_err(|e| e.to_string())
                    .and_then(|builder| {
                        builder
                            .serve_at(
                                "/TestProbe",
                                Probe {
                                    reports: reports.clone(),
                                },
                            )
                            .map_err(|e| e.to_string())
                    })
                    .and_then(|builder| builder.build().map_err(|e| e.to_string()))
            }) {
            Ok(connection) => connection,
            Err(error) => {
                let _ = bus_session.kill();
                let _ = bus_system.kill();
                return Err(error);
            }
        };

        let mut harness = Harness {
            root,
            runtime,
            probe_name,
            bus_session,
            bus_system,
            kwin: None,
            client: None,
            agent: None,
            manager,
            reports,
            session,
            system,
            kwin_log: PathBuf::new(),
            client_log: PathBuf::new(),
            agent_log: PathBuf::new(),
            original: None,
        };
        harness.kwin_log = harness.root.join("kwin.log");
        harness.client_log = harness.root.join("client.log");
        harness.agent_log = harness.root.join("agent.log");
        harness.start_kwin()?;
        harness.start_client()?;
        harness.load_probe(true)?;
        harness.original = Some(harness.wait_original()?);
        Ok(Some(harness))
    }

    fn start_kwin(&mut self) -> Result<(), String> {
        let log = File::create(&self.kwin_log).map_err(|e| e.to_string())?;
        let err = log.try_clone().map_err(|e| e.to_string())?;
        let child = Command::new("kwin_wayland")
            .args(["--virtual", "--socket", SOCKET, "--no-lockscreen"])
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(err))
            .spawn()
            .map_err(|e| format!("kwin_wayland: {e}"))?;
        self.kwin = Some(child);
        wait_until(Duration::from_secs(15), "the virtual KWin socket", || {
            self.runtime.join(SOCKET).exists()
        })?;
        wait_until(Duration::from_secs(15), "org.kde.KWin", || {
            name_has_owner(&self.session, "org.kde.KWin")
        })?;
        Ok(())
    }

    fn start_client(&mut self) -> Result<(), String> {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("wayland_test_client.c");
        let client = build_client(&fixture, &self.root)?;
        let log = File::create(&self.client_log).map_err(|e| e.to_string())?;
        let err = log.try_clone().map_err(|e| e.to_string())?;
        let child = Command::new(client)
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(err))
            .spawn()
            .map_err(|e| format!("wayland-test-client: {e}"))?;
        self.client = Some(child);
        Ok(())
    }

    fn load_probe(&self, initialize_windows: bool) -> Result<(), String> {
        let script = PROBE_SCRIPT
            .replace("__SERVICE__", &self.probe_name)
            .replace("__IFACE__", "io.github.RiverOnVenus.Shisa.TestProbe")
            .replace("__INITIALIZE_WINDOWS__", &initialize_windows.to_string());
        let path = self.root.join("probe.js");
        fs::write(&path, script).map_err(|e| e.to_string())?;
        self.load_script(&path, "shisa-test-probe")
    }

    fn load_script(&self, path: &Path, plugin: &str) -> Result<(), String> {
        let path = path.to_str().ok_or("script path is not UTF-8")?;
        let scripting = Proxy::new(
            &self.session,
            "org.kde.KWin",
            "/Scripting",
            "org.kde.kwin.Scripting",
        )
        .map_err(|e| e.to_string())?;
        let id: i32 = scripting
            .call("loadScript", &(path, plugin))
            .map_err(|e| e.to_string())?;
        let object = format!("/Scripting/Script{id}");
        let script = Proxy::new(
            &self.session,
            "org.kde.KWin",
            object.as_str(),
            "org.kde.kwin.Script",
        )
        .map_err(|e| e.to_string())?;
        script.introspect().map_err(|e| e.to_string())?;
        script
            .call::<_, _, ()>("run", &())
            .map_err(|e| e.to_string())
    }

    fn wait_original(&self) -> Result<Original, String> {
        let mut found = None;
        wait_until(WINDOW_TIMEOUT, "the test windows", || {
            if let Some((parent, dialog, unrelated)) = self.probe_state()
                && (parent.opacity - 0.75).abs() < 0.01
                && parent.minimized
                && parent.skip_pager
                && unrelated.opacity == 0.0
                && unrelated.minimized
                && unrelated.skip_taskbar
                && unrelated.skip_switcher
                && unrelated.skip_pager
            {
                found = Some(Original {
                    parent,
                    dialog,
                    unrelated,
                });
                return true;
            }
            false
        })?;
        found.ok_or_else(|| "the test windows did not reach their setup state".into())
    }

    fn start_agent(&mut self) -> Result<(), String> {
        if self.agent.is_some() {
            return Ok(());
        }
        let log = File::create(&self.agent_log).map_err(|e| e.to_string())?;
        let err = log.try_clone().map_err(|e| e.to_string())?;
        let child = Command::new(agent_binary())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(err))
            .spawn()
            .map_err(|e| format!("shisa-agent: {e}"))?;
        self.agent = Some(child);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if name_has_owner(&self.session, WINDOW_BUS_NAME) {
                return Ok(());
            }
            if let Some(child) = self.agent.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                return Err(format!("shisa-agent exited with {status}"));
            }
            if Instant::now() >= deadline {
                return Err("the agent window service did not appear".into());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn stop_agent(&mut self) {
        if let Some(mut child) = self.agent.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn set_allowed(&self, allowed: &[&str], unlocked: bool) -> Result<(), String> {
        self.manager.lock().unwrap().allowed = allowed.iter().map(|app| app.to_string()).collect();
        self.system
            .emit_signal(
                None::<&str>,
                OBJECT_PATH,
                INTERFACE,
                "StateChanged",
                &("test.parent", unlocked),
            )
            .map_err(|e| e.to_string())
    }

    fn lock(&self) -> Result<(), String> {
        self.set_allowed(&[], false)
    }

    fn allow(&self, app: &str) -> Result<(), String> {
        self.set_allowed(&[app], true)
    }

    fn set_notification_hiding(&self, modes: &[(&str, bool)]) -> Result<(), String> {
        self.manager.lock().unwrap().notification_hiding = modes
            .iter()
            .map(|(app, always)| ((*app).to_string(), *always))
            .collect();
        self.system
            .emit_signal(
                None::<&str>,
                OBJECT_PATH,
                INTERFACE,
                "StateChanged",
                &("test.parent", true),
            )
            .map_err(|e| e.to_string())
    }

    fn hidden(&self) -> HashMap<String, u32> {
        let Ok(proxy) = Proxy::new(
            &self.session,
            WINDOW_BUS_NAME,
            WINDOW_PATH,
            WINDOW_INTERFACE,
        ) else {
            return HashMap::new();
        };
        proxy.call("HiddenApps", &()).unwrap_or_default()
    }

    fn wait_hidden(&self, app: &str, count: u32) -> Result<(), String> {
        wait_until(Duration::from_secs(5), "the hidden window count", || {
            self.hidden().get(app).copied() == Some(count)
        })
    }

    fn wait_hidden_empty(&self) -> Result<(), String> {
        wait_until(Duration::from_secs(5), "the empty hidden list", || {
            self.hidden().is_empty()
        })
    }

    fn probe_state(&self) -> Option<(ProbeWindow, ProbeWindow, ProbeWindow)> {
        let json = {
            let reports = self.reports.lock().unwrap();
            reports.last()?.snapshots.clone()
        };
        let windows = probe_windows(&json).ok()?;
        let parent = windows
            .iter()
            .find(|w| w.resource_class == "test.parent" || w.desktop_file_name == "test.parent")?
            .clone();
        let dialog = windows.iter().find(|w| w.transient == parent.id)?.clone();
        let unrelated = windows
            .iter()
            .find(|w| {
                w.resource_class == "test.unrelated" || w.desktop_file_name == "test.unrelated"
            })?
            .clone();
        Some((parent, dialog, unrelated))
    }

    fn wait_pair(
        &self,
        what: &str,
        predicate: impl Fn(&ProbeWindow, &ProbeWindow) -> bool,
    ) -> Result<(ProbeWindow, ProbeWindow), String> {
        let mut found = None;
        wait_until(WINDOW_TIMEOUT, what, || {
            if let Some((parent, dialog, _)) = self.probe_state()
                && predicate(&parent, &dialog)
            {
                found = Some((parent, dialog));
                return true;
            }
            false
        })?;
        found.ok_or_else(|| format!("{what}: no matching window snapshot"))
    }

    fn probe_json(&self) -> String {
        self.reports
            .lock()
            .unwrap()
            .last()
            .map(|report| report.snapshots.clone())
            .unwrap_or_default()
    }

    fn wait_unrelated(&self, original: &ProbeWindow) -> Result<(), String> {
        wait_until(Duration::from_secs(5), "the unrelated window", || {
            self.probe_state()
                .is_some_and(|(_, _, unrelated)| unrelated == *original)
        })
    }

    fn journal(&self) -> Result<HashMap<String, JournalEntry>, String> {
        let path = self.runtime.join("shisa").join("window-snapshots.json");
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "[]".to_string(),
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        journal_entries(&text)
    }

    fn wait_journal_empty(&self) -> Result<(), String> {
        wait_until(Duration::from_secs(5), "the empty journal", || {
            self.journal().is_ok_and(|entries| entries.is_empty())
        })
    }

    /// Wait for the app's notification switches in the private config
    /// directory. Skipped where kwriteconfig6 is not installed, because the
    /// agent then logs the failure and leaves notifications alone.
    fn wait_notifications(&self, hidden: bool) -> Result<(), String> {
        if !Path::new("/usr/bin/kwriteconfig6").exists() {
            return Ok(());
        }
        let path = self.root.join("config").join("plasmanotifyrc");
        let manifest = self.root.join("state/shisa/notifications/manifest.toml");
        let what = if hidden {
            "the notifications to be hidden"
        } else {
            "the notifications to be restored"
        };
        wait_until(Duration::from_secs(10), what, || {
            let text = fs::read_to_string(&path).unwrap_or_default();
            let group = text
                .split("[Applications][test.parent]")
                .nth(1)
                .map(|rest| rest.split("\n[").next().unwrap_or(""))
                .unwrap_or("");
            let concealed = [
                "ShowPopups=false",
                "ShowInHistory=false",
                "ShowBadges=false",
            ]
            .iter()
            .all(|line| group.lines().any(|l| l.trim() == *line))
                && manifest.is_file();
            if hidden {
                concealed
            } else {
                !group.contains("=false")
            }
        })
    }

    fn log(&self, path: &Path) -> String {
        let text = fs::read_to_string(path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().rev().take(20).collect();
        lines.into_iter().rev().collect::<Vec<_>>().join("\n")
    }

    fn activate_parent(&self, attempt: &str) -> Result<(), String> {
        let path = self.root.join("activate.js");
        fs::write(
            &path,
            r#"
const parent = workspace.windowList().find(w => w.resourceClass === "test.parent");
parent.minimized = false;
workspace.activeWindow = parent;
"#,
        )
        .map_err(|e| e.to_string())?;
        self.load_script(&path, &format!("shisa-test-activate-{attempt}"))
    }

    fn answer_unlock(&self, attempts: usize, approved: bool) -> Result<(), String> {
        wait_until(WINDOW_TIMEOUT, "the pending unlock", || {
            let state = self.manager.lock().unwrap();
            state.unlock_attempts == attempts && state.unlock_reply.is_some()
        })?;
        if !approved {
            let conn = zbus::blocking::connection::Builder::session()
                .and_then(|builder| builder.method_timeout(Duration::from_secs(5)).build())
                .map_err(|e| e.to_string())?;
            let report: WindowLockReport =
                Proxy::new(&conn, WINDOW_BUS_NAME, WINDOW_PATH, WINDOW_INTERFACE)
                    .and_then(|proxy| proxy.call("VerifyLockReport", &()))
                    .map_err(|e| format!("checking a lock while authentication is pending: {e}"))?;
            if lock_status(&report) != LOCK_CONFIRMED || report.matched == 0 {
                return Err(format!(
                    "unexpected pending-authentication lock report: {report:?}"
                ));
            }
        }
        let hidden = self
            .probe_state()
            .is_some_and(|(parent, dialog, _)| concealed(&parent) && concealed(&dialog));
        if !hidden {
            return Err("the window showed while authentication was pending".into());
        }
        self.manager
            .lock()
            .unwrap()
            .unlock_reply
            .take()
            .ok_or("the unlock no longer needs an answer")?
            .send(approved)
            .map_err(|_| "the unlock caller went away".into())
    }

    fn wait_foreground(&self) -> Result<(), String> {
        wait_until(WINDOW_TIMEOUT, "the restored parent to have focus", || {
            jq(
                &self.probe_json(),
                r#"any(.[]; .resourceClass == "test.parent" and .active and (.minimized | not) and .opacity > 0)"#,
            )
            .is_ok_and(|out| out.trim() == "true")
        })
    }

    fn verify_activated_restore(&self) -> Result<(), String> {
        self.lock()?;
        self.wait_hidden("test.parent", 2)?;
        self.activate_parent("cancel")?;
        self.answer_unlock(1, false)?;
        wait_until(WINDOW_TIMEOUT, "the agent to finish cancellation", || {
            self.log(&self.agent_log).contains("simulated cancellation")
        })?;
        self.wait_pair("the windows after cancellation", |p, d| {
            concealed(p) && concealed(d)
        })?;
        if !self.manager.lock().unwrap().allowed.is_empty() {
            return Err("cancelling granted window permission".into());
        }

        self.activate_parent("approve")?;
        self.answer_unlock(2, true)?;
        self.wait_foreground()?;
        self.wait_notifications(false)?;

        self.lock()?;
        self.wait_hidden("test.parent", 2)?;
        self.manager.lock().unwrap().ticket = true;
        self.activate_parent("ticket")?;
        self.wait_foreground()?;
        if self.manager.lock().unwrap().unlock_attempts != 2 {
            return Err("a valid ticket started another authentication".into());
        }

        let window = Proxy::new(
            &self.session,
            WINDOW_BUS_NAME,
            WINDOW_PATH,
            WINDOW_INTERFACE,
        )
        .map_err(|e| e.to_string())?;
        let denied = window.call::<_, _, ()>("RestoreActivatedWindow", &("test.parent",));
        if !denied.is_err_and(|error| error.to_string().contains("only KWin")) {
            return Err("a non-KWin caller did not get the sender-check refusal".into());
        }
        Ok(())
    }

    fn verify_offline_notification_recovery(&mut self) -> Result<(), String> {
        if !Path::new("/usr/bin/kwriteconfig6").exists() {
            return Ok(());
        }
        self.lock()?;
        self.wait_notifications(true)?;
        self.stop_agent();
        let path = self.root.join("config/plasmanotifyrc");
        if notification_command(&["reset", "--apply"]).is_ok() {
            return Err("reset succeeded with notification hiding still enabled".into());
        }

        let status = notification_command(&["status", "--format=toml"])?;
        if status
            .get("snapshot_available")
            .and_then(toml::Value::as_bool)
            != Some(true)
        {
            return Err("the first backup is missing".into());
        }
        // Simulate the field commit landing before the agent could notify
        // Plasma or remove the journal entries.
        let restored = b"[Applications][test.parent]\n[Applications][zzz]\nSeen=true\n\
                            [DoNotDisturb]\nWhenScreensMirrored=false\n";
        fs::write(&path, restored).map_err(|e| e.to_string())?;
        let inode = fs::metadata(&path).map_err(|e| e.to_string())?.ino();

        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .path("/plasmanotifyrc")
            .map_err(|e| e.to_string())?
            .interface("org.kde.kconfig.notify")
            .map_err(|e| e.to_string())?
            .member("ConfigChanged")
            .map_err(|e| e.to_string())?
            .build();
        let listener = Connection::session().map_err(|e| e.to_string())?;
        let mut signals =
            MessageIterator::for_match_rule(rule, &listener, None).map_err(|e| e.to_string())?;
        let (send, receive) = std::sync::mpsc::channel();
        let receive_signal = thread::spawn(move || {
            if let Some(Ok(signal)) = signals.next() {
                let body = signal
                    .body()
                    .deserialize::<BTreeMap<String, Vec<Vec<u8>>>>();
                let _ = send.send(body);
            }
        });
        self.manager.lock().unwrap().notification_hiding.clear();
        let changes = notification_command(&["reset", "--apply"]).and_then(|_| {
            receive
                .recv_timeout(Duration::from_secs(5))
                .map_err(|e| format!("the KConfig change signal did not arrive: {e}"))?
                .map_err(|e| e.to_string())
        });
        let _ = listener.close();
        receive_signal
            .join()
            .map_err(|_| "the KConfig change listener panicked")?;
        let changes = changes?;
        let expected = BTreeMap::from([(
            "Applications\x1dtest.parent".to_owned(),
            vec![
                b"ShowBadges".to_vec(),
                b"ShowInHistory".to_vec(),
                b"ShowPopups".to_vec(),
            ],
        )]);
        if changes != expected {
            return Err(format!(
                "the KConfig change signal had the wrong payload: {changes:?}"
            ));
        }
        if fs::read(&path).map_err(|e| e.to_string())? != restored
            || fs::metadata(&path).map_err(|e| e.to_string())?.ino() != inode
        {
            return Err("the retry rewrote the already restored file".into());
        }

        let status = notification_command(&["status", "--format=toml"])?;
        if status["snapshot_available"].as_bool() != Some(false)
            || status["undo_pending"].as_bool() != Some(false)
        {
            return Err("the undo kept the completed cycle active".into());
        }

        self.wait_notifications(false)?;
        self.allow("test.parent")?;
        self.start_agent()
    }

    fn run(&mut self) -> Result<(), String> {
        let original = self.original.clone().ok_or("missing original state")?;
        self.start_agent()?;
        let concealed_pair =
            self.wait_pair("the concealed windows", |p, d| concealed(p) && concealed(d))?;
        let journal = self.journal()?;
        let parent_entry = journal
            .get(&concealed_pair.0.id)
            .ok_or("the parent is missing from the journal")?;
        let dialog_entry = journal
            .get(&concealed_pair.1.id)
            .ok_or("the dialog is missing from the journal")?;
        if !state_matches(&original.parent, parent_entry)
            || !state_matches(&original.dialog, dialog_entry)
        {
            return Err(format!(
                "the journal does not keep the original states: {journal:?}"
            ));
        }
        if journal.contains_key(&original.unrelated.id) {
            return Err("the journal contains the unrelated window".into());
        }
        self.wait_hidden("test.parent", 2)?;
        self.wait_notifications(true)?;
        self.allow("test.parent")?;
        self.wait_pair("the restored windows", |p, d| {
            *p == original.parent && *d == original.dialog
        })?;
        self.wait_hidden_empty()?;
        self.wait_journal_empty()?;
        self.wait_unrelated(&original.unrelated)?;
        self.wait_notifications(false)?;
        self.verify_offline_notification_recovery()?;
        self.wait_pair("the windows after offline notification recovery", |p, d| {
            *p == original.parent && *d == original.dialog
        })?;
        self.wait_journal_empty()?;

        // Always mode keeps notifications hidden while the window is allowed,
        // and reset refuses until the mode is off.
        self.set_notification_hiding(&[("test.parent", true)])?;
        self.wait_notifications(true)?;
        self.allow("test.parent")?;
        self.wait_notifications(true)?;
        if notification_command(&["reset", "--apply"]).is_ok() {
            return Err("reset succeeded with the always mode enabled".into());
        }
        self.set_notification_hiding(&[("test.parent", false)])?;
        self.wait_notifications(false)?;

        // A failed journal write still conceals, and the in-memory originals
        // restore when the app is allowed again.
        let temp = self.runtime.join("shisa").join("window-snapshots.tmp");
        let _ = fs::remove_file(&temp);
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir(&temp).map_err(|e| format!("{}: {e}", temp.display()))?;
        self.lock()?;
        self.wait_pair("the fallback conceal", |p, d| concealed(p) && concealed(d))?;
        self.wait_hidden("test.parent", 2)?;
        if !self.journal()?.is_empty() {
            return Err("the failed save replaced the journal".into());
        }
        fs::remove_dir(&temp).map_err(|e| format!("{}: {e}", temp.display()))?;
        self.allow("test.parent")?;
        self.wait_pair("the restored windows after the failed save", |p, d| {
            *p == original.parent && *d == original.dialog
        })?;
        self.wait_journal_empty()?;

        // The window ids and the journal survive an agent restart.
        self.lock()?;
        let before = self.wait_pair("the concealed windows before the restart", |p, d| {
            concealed(p) && concealed(d)
        })?;
        let journal_before = self.journal()?;
        self.stop_agent();
        thread::sleep(Duration::from_millis(200));
        self.start_agent()?;
        let after = self.wait_pair("the concealed windows after the restart", |p, d| {
            concealed(p) && concealed(d)
        })?;
        if before.0.id != after.0.id || before.1.id != after.1.id {
            return Err("a window got a new internalId across the restart".into());
        }
        let mut before_keys: Vec<String> = journal_before.keys().cloned().collect();
        let mut after_keys: Vec<String> = self.journal()?.keys().cloned().collect();
        before_keys.sort();
        after_keys.sort();
        if before_keys != after_keys {
            return Err("the journal keys changed across the restart".into());
        }
        self.allow("test.parent")?;
        self.wait_pair("the restored windows after the restart", |p, d| {
            *p == original.parent && *d == original.dialog
        })?;
        self.wait_journal_empty()?;

        // A corrupt journal is ignored and the concealed windows migrate
        // back to the defaults.
        self.lock()?;
        self.wait_pair("the concealed windows before corruption", |p, d| {
            concealed(p) && concealed(d)
        })?;
        self.stop_agent();
        let journal_path = self.runtime.join("shisa").join("window-snapshots.json");
        fs::write(&journal_path, "not json")
            .map_err(|e| format!("{}: {e}", journal_path.display()))?;
        self.allow("test.parent")?;
        self.start_agent()?;
        self.wait_pair("the windows migrated from the corrupt journal", |p, d| {
            p.opacity == 1.0 && !p.minimized && d.opacity == 1.0 && !d.minimized
        })?;
        self.wait_journal_empty()?;

        // An oversized journal is ignored the same way.
        self.lock()?;
        self.wait_pair(
            "the concealed windows before the oversized journal",
            |p, d| concealed(p) && concealed(d),
        )?;
        self.stop_agent();
        fs::write(&journal_path, vec![b'x'; 2 * 1024 * 1024])
            .map_err(|e| format!("{}: {e}", journal_path.display()))?;
        self.allow("test.parent")?;
        self.start_agent()?;
        self.wait_pair("the windows migrated from the oversized journal", |p, d| {
            p.opacity == 1.0 && !p.minimized && d.opacity == 1.0 && !d.minimized
        })?;
        self.wait_journal_empty()?;

        // A restart before the unlock loses the in-memory values. The valid
        // empty journal has no entry for the concealed windows, so the new
        // generation records them with the defaults.
        fs::create_dir(&temp).map_err(|e| format!("{}: {e}", temp.display()))?;
        self.lock()?;
        self.wait_pair("the fallback conceal before the restart", |p, d| {
            concealed(p) && concealed(d)
        })?;
        fs::remove_dir(&temp).map_err(|e| format!("{}: {e}", temp.display()))?;
        self.stop_agent();
        self.start_agent()?;
        self.wait_pair("the recovered windows after the restart", |p, d| {
            concealed(p) && concealed(d)
        })?;
        wait_until(Duration::from_secs(5), "the recovered journal", || {
            self.journal().is_ok_and(|entries| !entries.is_empty())
        })?;
        self.allow("test.parent")?;
        self.wait_pair("the recovered windows after the unlock", |p, d| {
            p.opacity == 1.0 && !p.minimized && !p.skip_pager && d.opacity == 1.0 && !d.minimized
        })?;
        self.wait_journal_empty()?;
        self.wait_unrelated(&original.unrelated)?;

        // A lost compositor removes the script even though the policy has
        // not changed. Keep the agent running and refresh the same lock.
        self.lock()?;
        let before = self.wait_pair("the windows before losing KWin", |p, d| {
            concealed(p) && concealed(d)
        })?;
        let mut kwin = self.kwin.take().ok_or("missing KWin process")?;
        kwin.kill().map_err(|e| e.to_string())?;
        kwin.wait().map_err(|e| e.to_string())?;
        if let Some(mut client) = self.client.take() {
            let _ = client.kill();
            client.wait().map_err(|e| e.to_string())?;
        }
        self.reports.lock().unwrap().clear();
        self.start_kwin()?;
        self.start_client()?;
        // The agent can already be concealing windows in the new session.
        // Observe them without overwriting the properties it set.
        self.load_probe(false)?;
        self.lock()?;
        self.wait_pair("the new windows after losing KWin", |p, d| {
            p.id != before.0.id && d.id != before.1.id && concealed(p) && concealed(d)
        })?;
        self.wait_hidden("test.parent", 2)?;
        self.allow("test.parent")?;
        self.wait_hidden_empty()?;
        self.wait_journal_empty()?;

        let minimize = self.root.join("minimize.js");
        fs::write(
            &minimize,
            r#"
const parent = workspace.windowList().find(w => w.resourceClass === "test.parent");
for (const w of workspace.windowList()) {
  if (w === parent || w.transientFor === parent) w.minimized = true;
}
"#,
        )
        .map_err(|e| e.to_string())?;
        self.load_script(&minimize, "shisa-test-minimize")?;
        self.wait_pair("both windows minimized", |p, d| p.minimized && d.minimized)?;
        self.lock()?;
        self.wait_hidden("test.parent", 2)?;
        self.allow("test.parent")?;
        self.wait_journal_empty()?;
        self.wait_pair("both windows restored to minimized", |p, d| {
            p.opacity == 1.0 && d.opacity == 1.0 && p.minimized && d.minimized
        })?;
        Proxy::new(
            &self.session,
            WINDOW_BUS_NAME,
            WINDOW_PATH,
            WINDOW_INTERFACE,
        )
        .and_then(|proxy| proxy.call::<_, _, ()>("RestoreWindow", &("test.parent",)))
        .map_err(|e| e.to_string())?;
        self.wait_pair("the main window opened by explicit restore", |p, _| {
            !p.minimized
        })?;
        self.verify_activated_restore()
    }
}

fn agent_binary() -> OsString {
    env::var_os("SHISA_TEST_AGENT_BIN").unwrap_or_else(|| env!("CARGO_BIN_EXE_shisa-agent").into())
}

fn notification_command(args: &[&str]) -> Result<toml::Table, String> {
    let output = Command::new(agent_binary())
        .arg("notifications")
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    if args.contains(&"--format=toml") {
        String::from_utf8_lossy(&output.stdout)
            .parse::<toml::Table>()
            .map_err(|e| e.to_string())
    } else {
        Ok(toml::Table::new())
    }
}

#[test]
#[ignore = "starts a private KWin Wayland compositor and requires KDE and Wayland tools"]
fn a_virtual_kwin_session_keeps_the_window_journal() {
    let Some(mut harness) = Harness::new().unwrap_or_else(|e| panic!("{e}")) else {
        return;
    };
    if let Err(error) = harness.run() {
        panic!(
            "{error}\n--- journal ---\n{}\n--- probe ---\n{}\n--- kwin ---\n{}\n--- agent ---\n{}\n--- client ---\n{}",
            harness.log(&harness.runtime.join("shisa/window-snapshots.json")),
            harness.probe_json(),
            harness.log(&harness.kwin_log),
            harness.log(&harness.agent_log),
            harness.log(&harness.client_log),
        );
    }
}

fn concealed(window: &ProbeWindow) -> bool {
    window.opacity == 0.0
        && window.minimized
        && window.skip_taskbar
        && window.skip_switcher
        && window.skip_pager
}

fn state_matches(window: &ProbeWindow, entry: &JournalEntry) -> bool {
    (window.opacity - entry.opacity).abs() < 0.001
        && window.minimized == entry.minimized
        && window.skip_taskbar == entry.skip_taskbar
        && window.skip_switcher == entry.skip_switcher
        && window.skip_pager == entry.skip_pager
}

fn probe_windows(json: &str) -> Result<Vec<ProbeWindow>, String> {
    let filter = r#".[] | [(.id // ""), (.desktopFileName // ""), (.resourceClass // ""), ((.opacity // 0)|tostring), ((.minimized // false)|tostring), ((.skipTaskbar // false)|tostring), ((.skipSwitcher // false)|tostring), ((.skipPager // false)|tostring), (.transient // "")] | @tsv"#;
    let output = jq(json, filter)?;
    let mut windows = Vec::new();
    for line in output.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 9 {
            continue;
        }
        windows.push(ProbeWindow {
            id: fields[0].to_string(),
            desktop_file_name: fields[1].to_string(),
            resource_class: fields[2].to_string(),
            opacity: fields[3].parse().unwrap_or(0.0),
            minimized: fields[4] == "true",
            skip_taskbar: fields[5] == "true",
            skip_switcher: fields[6] == "true",
            skip_pager: fields[7] == "true",
            transient: fields[8].to_string(),
        });
    }
    Ok(windows)
}

fn journal_entries(text: &str) -> Result<HashMap<String, JournalEntry>, String> {
    let filter = r#".[] | [(.[0] // ""), ((.[1].opacity // 0)|tostring), ((.[1].minimized // false)|tostring), ((.[1].skipTaskbar // false)|tostring), ((.[1].skipSwitcher // false)|tostring), ((.[1].skipPager // false)|tostring)] | @tsv"#;
    let output = jq(text, filter)?;
    let mut entries = HashMap::new();
    for line in output.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 6 {
            continue;
        }
        entries.insert(
            fields[0].to_string(),
            JournalEntry {
                opacity: fields[1].parse().unwrap_or(0.0),
                minimized: fields[2] == "true",
                skip_taskbar: fields[3] == "true",
                skip_switcher: fields[4] == "true",
                skip_pager: fields[5] == "true",
            },
        );
    }
    Ok(entries)
}

fn jq(input: &str, filter: &str) -> Result<String, String> {
    let mut child = Command::new("jq")
        .args(["-r", filter])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("jq: {e}"))?;
    child
        .stdin
        .take()
        .ok_or_else(|| "jq stdin".to_string())?
        .write_all(input.as_bytes())
        .map_err(|e| e.to_string())?;
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!("jq: {}", String::from_utf8_lossy(&output.stderr)));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn name_has_owner(connection: &Connection, name: &str) -> bool {
    connection
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "NameHasOwner",
            &(name,),
        )
        .ok()
        .and_then(|reply| reply.body().deserialize::<bool>().ok())
        .unwrap_or(false)
}

fn wait_until(
    timeout: Duration,
    what: &str,
    mut condition: impl FnMut() -> bool,
) -> Result<(), String> {
    let start = Instant::now();
    loop {
        if condition() {
            return Ok(());
        }
        if start.elapsed() >= timeout {
            return Err(format!("timed out waiting for {what}"));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn missing_tools() -> Vec<String> {
    let mut missing = Vec::new();
    for tool in ["kwin_wayland", "wayland-scanner", "cc", "dbus-daemon", "jq"] {
        if find_in_path(tool).is_none() {
            missing.push(tool.to_string());
        }
    }
    if find_xdg_shell().is_none() {
        missing.push("xdg-shell.xml".to_string());
    }
    missing
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    env::split_paths(&paths)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

fn find_xdg_shell() -> Option<PathBuf> {
    [
        "/usr/share/wayland-protocols/stable/xdg-shell/xdg-shell.xml",
        "/usr/share/qt6/wayland/protocols/xdg-shell/xdg-shell.xml",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|path| path.is_file())
}

fn start_bus(root: &Path, name: &str, kind: &str, log: &Path) -> Result<(Child, String), String> {
    let socket = root.join(format!("{name}.sock"));
    let config = root.join(format!("{name}.conf"));
    let xml = format!(
        r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>{kind}</type>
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
    fs::write(&config, xml).map_err(|e| e.to_string())?;
    let log = File::create(log).map_err(|e| e.to_string())?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    let child = Command::new("dbus-daemon")
        .args(["--config-file", config.to_str().ok_or("bus config path")?])
        .arg("--nofork")
        .stdout(Stdio::null())
        .stderr(Stdio::from(err))
        .spawn()
        .map_err(|e| format!("dbus-daemon: {e}"))?;
    if let Err(error) = wait_until(Duration::from_secs(5), "the private bus socket", || {
        socket.exists()
    }) {
        let mut child = child;
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok((child, format!("unix:path={}", socket.display())))
}

fn build_client(fixture: &Path, out: &Path) -> Result<PathBuf, String> {
    let xml = find_xdg_shell().ok_or("xdg-shell.xml is missing")?;
    let header = out.join("xdg-shell-client-protocol.h");
    let code = out.join("xdg-shell-protocol.c");
    run(
        "wayland-scanner",
        &[
            "client-header",
            xml.to_str().ok_or("xdg-shell path")?,
            header.to_str().ok_or("header path")?,
        ],
    )?;
    run(
        "wayland-scanner",
        &[
            "private-code",
            xml.to_str().ok_or("xdg-shell path")?,
            code.to_str().ok_or("code path")?,
        ],
    )?;
    let flags = Command::new("pkg-config")
        .args(["--cflags", "--libs", "wayland-client"])
        .output()
        .map_err(|e| format!("pkg-config: {e}"))?;
    if !flags.status.success() {
        return Err(format!(
            "pkg-config: {}",
            String::from_utf8_lossy(&flags.stderr)
        ));
    }
    let binary = out.join("wayland-test-client");
    let mut cc = Command::new("cc");
    cc.arg("-std=gnu11")
        .arg("-O0")
        .arg("-o")
        .arg(&binary)
        .arg(fixture)
        .arg(&code)
        .arg("-I")
        .arg(out);
    for flag in String::from_utf8_lossy(&flags.stdout).split_whitespace() {
        cc.arg(flag);
    }
    let status = cc.status().map_err(|e| format!("cc: {e}"))?;
    if !status.success() {
        return Err("cc rejected the Wayland test client".into());
    }
    Ok(binary)
}

fn run(tool: &str, args: &[&str]) -> Result<(), String> {
    let status = Command::new(tool)
        .args(args)
        .status()
        .map_err(|e| format!("{tool}: {e}"))?;
    if !status.success() {
        return Err(format!("{tool} failed"));
    }
    Ok(())
}
