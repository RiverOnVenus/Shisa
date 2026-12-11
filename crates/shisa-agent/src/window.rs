//! The window layer (docs/subsystems/window-management.md).
//!
//! KWin runs a generated script that hides the windows of protected apps
//! whose tickets are gone. The script only reaches the session bus, so it
//! calls this agent, and the agent asks shisad on the system bus. The running
//! script reads new state revisions without reloading.
//!
//! This layer is best effort: the script and the agent run as the user, and
//! a same-user process can unload the script or change the window properties
//! back. It stops a casual click, not a determined account owner.

use futures_channel::oneshot;
use shisa_core::dbus::{LockReport, WINDOW_BUS_NAME, WINDOW_INTERFACE, WINDOW_PATH};
use shisa_core::desktop::{self, Env};
use shisa_core::files::{WriteDurability, write_atomic};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tracing::{debug, warn};
use zbus::Connection as AsyncConnection;
use zbus::blocking::{Connection, Proxy};
use zbus::message::Header;

const SNAPSHOT_FILE: &str = "window-snapshots.json";
/// The runtime directory is user-writable. A huge journal must not be read
/// into the agent or embedded into the next script.
const MAX_SNAPSHOT_BYTES: u64 = 1 << 20;
/// The script reports only after it has concealed. A failed journal write is
/// retried for about a second before the script falls back to the values it
/// holds in memory, so the wait must outlast that path, not just the load.
const SCRIPT_START_TIMEOUT: Duration = Duration::from_millis(3000);
const WINDOW_STATE_HEARTBEAT: Duration = Duration::from_secs(5);
/// A cached alias map is rebuilt after this long, so a desktop entry
/// installed or changed while the agent runs cannot stay behind a stale
/// collision check. A forced verification also rebuilds it.
const ALIAS_TTL: Duration = Duration::from_secs(30);
/// The focus and relock state shared by the session-bus service and the
/// refresh that follows shisad.
#[derive(Default)]
pub struct Tracker {
    /// App id to its unfocus delay in seconds. Apps with the feature off are
    /// absent, and 1 means hide as soon as the window loses focus.
    pub relock: HashMap<String, u64>,
    /// App id to when its window last lost focus.
    unfocused: HashMap<String, Instant>,
    focused: Option<String>,
}

impl Tracker {
    pub fn may_relock(&self, app: &str) -> bool {
        self.focused.as_deref() != Some(app)
            && !self.unfocused.contains_key(app)
            && self.relock.get(app).is_some_and(|delay| *delay > 0)
    }
    /// Apps that have been unfocused longer than their delay. The entry is
    /// removed so the timer fires once per focus cycle.
    pub fn take_due(&mut self, now: Instant) -> Vec<String> {
        let mut due = Vec::new();
        let relock = &self.relock;
        self.unfocused.retain(|app, since| {
            let Some(seconds) = relock.get(app).copied() else {
                return false;
            };
            if seconds == 0 {
                return false;
            }
            let delay = if seconds == 1 {
                Duration::ZERO
            } else {
                Duration::from_secs(seconds)
            };
            if now.saturating_duration_since(*since) >= delay {
                due.push(app.clone());
                false
            } else {
                true
            }
        });
        due
    }

    /// Drop clocks for apps whose windows are not allowed to show. A lock
    /// hides those windows, and a clock started before it must not fire after
    /// the user unlocks and shows the window again.
    pub fn retain_allowed(&mut self, allowed: &[String]) {
        self.unfocused
            .retain(|app, _| allowed.iter().any(|a| a == app));
    }
}

/// Wakes the loader when a freshly loaded script reaches its end and calls
/// back. KWin compiles the source asynchronously, so `run` right after
/// `loadScript` can silently do nothing. This is the proof that the new
/// script really executed and connected its handlers.
#[derive(Clone, Default)]
struct Inventory {
    version: (u64, u64),
    counts: HashMap<String, u32>,
}

/// What one script-generation reported about the protected windows it found.
/// `missed` names the apps that still have at least one window the script
/// could not conceal, so a lock result can say which app needs attention
/// instead of only how many windows are unconfirmed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowReport {
    pub matched: u32,
    pub hidden: u32,
    /// App id to the number of windows that stayed visible, sorted by id.
    pub missed: Vec<(String, u32)>,
}

/// Why a sync produced no report. A desktop without KWin is a different
/// result from a KWin that did not answer: the first is an unsupported window
/// layer, and the second is a state that still needs checking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoReport {
    /// KWin's scripting interface is not on the session bus. Other desktops
    /// are out of scope, so there is no window layer to report from.
    NoWindowLayer,
    /// KWin is present but no report was available for this revision: the
    /// script failed to load, the requested generation stayed silent, or the
    /// caller asked for no new revision.
    Unconfirmed,
}

#[derive(Default)]
struct Check {
    generation: u64,
    matched: u32,
    hidden: u32,
    missed: HashMap<String, u32>,
}

#[derive(Default)]
struct DesiredState {
    version: (u64, u64),
    payload: String,
    waiter: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
pub struct Ready {
    check: Mutex<Check>,
    /// The newest generation the agent published. A report above it cannot
    /// come from the script this agent loaded.
    expected: AtomicU64,
    desired: Mutex<DesiredState>,
    inventory: Mutex<Inventory>,
    snapshot_version: Mutex<(u64, u64)>,
    changed: Condvar,
}

impl Ready {
    pub fn new() -> Self {
        Ready::default()
    }

    fn expect(&self, generation: u64) {
        self.expected.store(generation, Ordering::SeqCst);
    }

    fn publish_state(&self, version: (u64, u64), payload: String) {
        let waiter = {
            let mut desired = self.desired.lock().unwrap();
            desired.version = version;
            desired.payload = payload;
            desired.waiter.take()
        };
        if let Some(waiter) = waiter {
            let _ = waiter.send(());
        }
    }

    async fn wait_for_state(&self, version: (u64, u64)) -> String {
        let wait = {
            let mut desired = self.desired.lock().unwrap();
            if desired.version != version {
                return desired.payload.clone();
            }
            let (wake, wait) = oneshot::channel();
            desired.waiter = Some(wake);
            wait
        };
        futures_lite::future::race(
            async {
                let _ = wait.await;
            },
            async {
                async_io::Timer::after(WINDOW_STATE_HEARTBEAT).await;
            },
        )
        .await;
        self.desired.lock().unwrap().payload.clone()
    }

    fn save_snapshots(&self, path: &Path, generation: u64, sequence: u64, snapshots: &str) -> bool {
        let mut stored = self.snapshot_version.lock().unwrap();
        let version = (generation, sequence);
        if generation != self.expected.load(Ordering::SeqCst) || version < *stored {
            return false;
        }
        if version == *stored {
            return true;
        }
        if let Err(error) = write_atomic(
            path,
            &path.with_extension("tmp"),
            snapshots.as_bytes(),
            WriteDurability::RenameOnly,
        ) {
            warn!("window snapshots: {}: {error}", path.display());
            return false;
        }
        *stored = version;
        true
    }

    fn note(&self, generation: u64, matched: u32, hidden: u32, missed: HashMap<String, u32>) {
        if generation > self.expected.load(Ordering::SeqCst) {
            return;
        }
        let mut current = self.check.lock().unwrap();
        if generation > current.generation {
            *current = Check {
                generation,
                matched,
                hidden,
                missed,
            };
            self.changed.notify_all();
        }
    }

    fn wait(&self, generation: u64, timeout: Duration) -> bool {
        let mut current = self.check.lock().unwrap();
        let deadline = Instant::now() + timeout;
        while current.generation < generation {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, result) = self.changed.wait_timeout(current, deadline - now).unwrap();
            current = guard;
            if result.timed_out() && current.generation < generation {
                return false;
            }
        }
        current.generation == generation
    }

    /// The report of one generation, if that script has checked. A later
    /// generation's report does not stand in for a missing one.
    fn report(&self, generation: u64) -> Option<WindowReport> {
        let current = self.check.lock().unwrap();
        if current.generation != generation {
            return None;
        }
        let mut missed = current
            .missed
            .iter()
            .map(|(app, count)| (app.clone(), *count))
            .collect::<Vec<_>>();
        missed.sort_by(|left, right| left.0.cmp(&right.0));
        Some(WindowReport {
            matched: current.matched,
            hidden: current.hidden,
            missed,
        })
    }
}

/// The KWin script is the only sender allowed to report window state, focus,
/// or a window activation. The session bus is shared by every process of
/// the user, so compare the sender with the current owner of KWin's name. A
/// live probe showed the script's calls arriving from that same unique name.
async fn from_kwin(conn: &AsyncConnection, hdr: &Header<'_>) -> bool {
    let Some(sender) = hdr.sender() else {
        return false;
    };
    let Ok(reply) = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &("org.kde.KWin",),
        )
        .await
    else {
        return false;
    };
    let Ok(owner) = reply.body().deserialize::<String>() else {
        return false;
    };
    owner == sender.to_string()
}

/// The script reports one app per line as `<count>\t<app id>`. A malformed
/// line is skipped: the window layer is best effort, and one bad entry must
/// not discard the rest of the report.
fn parse_counts(text: &str) -> HashMap<String, u32> {
    text.lines()
        .filter_map(|line| {
            let (count, app) = line.split_once('\t')?;
            Some((app.to_owned(), count.parse().ok()?))
        })
        .collect()
}

pub(super) struct RestoreRequest {
    pub(super) app: String,
    pending: Arc<Mutex<HashSet<String>>>,
}

impl Drop for RestoreRequest {
    fn drop(&mut self) {
        self.pending.lock().unwrap().remove(&self.app);
    }
}

/// The script reports focus changes and its own generation once it has
/// started. The agent accepts those reports only from KWin. The daemon
/// authorizes each restore through a ticket or polkit.
#[derive(Clone)]
pub struct WindowService {
    actions: super::ActionSender,
    trusted_actions: super::ActionSender,
    pending_restores: Arc<Mutex<HashSet<String>>>,
    tracker: Arc<Mutex<Tracker>>,
    ready: Arc<Ready>,
}

impl WindowService {
    pub(super) fn new(
        tracker: Arc<Mutex<Tracker>>,
        ready: Arc<Ready>,
        actions: super::ActionSender,
        trusted_actions: super::ActionSender,
    ) -> Self {
        WindowService {
            tracker,
            ready,
            actions,
            trusted_actions,
            pending_restores: Arc::default(),
        }
    }

    fn queue_restore(&self, app: String, actions: &super::ActionSender) -> zbus::fdo::Result<()> {
        if !self.pending_restores.lock().unwrap().insert(app.clone()) {
            return Ok(());
        }
        actions
            .send(super::Action::Unlock(RestoreRequest {
                app,
                pending: self.pending_restores.clone(),
            }))
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
    }

    /// The bookkeeping behind `WindowEvent`, kept synchronous so the unit
    /// tests can exercise it without a bus connection. Focus events update
    /// the relock clock, and a close report is forwarded to the action
    /// thread, which drops the app's window permission.
    fn apply_window_event(&self, app_id: &str, event: &str) -> bool {
        let mut tracker = self.tracker.lock().unwrap();
        match event {
            // The window lost focus. Start its relock clock when the app has
            // the feature enabled.
            "unfocused" => {
                if tracker.focused.as_deref() == Some(app_id) {
                    tracker.focused = None;
                }
                if tracker.relock.contains_key(app_id) {
                    tracker
                        .unfocused
                        .entry(app_id.to_string())
                        .or_insert_with(Instant::now);
                }
            }
            // The app has the focus again: a switch back before the delay
            // must cancel the hide, or the window would vanish while the
            // user is working in it.
            "focused" => {
                tracker.unfocused.remove(app_id);
                tracker.focused = Some(app_id.to_string());
            }
            // The app's last window closed. The script reports every
            // protected app's close because its cached window state can lag a
            // grant. Dropping the permission keeps the ticket for the next
            // reopen. `Hide` is a no-op when the app has no permission.
            "closed" => {
                return self
                    .trusted_actions
                    .send(super::Action::AppWindowClosed(app_id.to_string()))
                    .is_ok();
            }
            _ => {}
        }
        true
    }
}

#[zbus::interface(name = "io.github.RiverOnVenus.Shisa.Window")]
impl WindowService {
    fn window_state(&self) -> String {
        self.ready.desired.lock().unwrap().payload.clone()
    }

    async fn wait_window_state(
        &self,
        instance: &str,
        revision: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> String {
        let (Ok(instance), Ok(revision)) = (instance.parse(), revision.parse()) else {
            return String::new();
        };
        if !from_kwin(conn, &hdr).await {
            return String::new();
        }
        self.ready.wait_for_state((instance, revision)).await
    }

    fn hidden_apps(&self) -> HashMap<String, u32> {
        self.ready.inventory.lock().unwrap().counts.clone()
    }

    fn restore_window(&self, app: String) -> zbus::fdo::Result<()> {
        self.queue_restore(app, &self.actions)
    }

    /// KWin activated a locked window, for example from its app's tray icon.
    /// The restore checks the ticket and asks polkit if one is needed.
    async fn restore_activated_window(
        &self,
        app: String,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<()> {
        if !from_kwin(conn, &hdr).await {
            return Err(zbus::fdo::Error::Failed(
                "only KWin may restore a hidden window".into(),
            ));
        }
        self.queue_restore(app, &self.trusted_actions)
    }

    /// The script waits for this write before changing a newly concealed window.
    async fn save_window_snapshots(
        &self,
        generation: &str,
        sequence: &str,
        snapshots: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> bool {
        if !from_kwin(conn, &hdr).await {
            return false;
        }
        if snapshots.len() as u64 > MAX_SNAPSHOT_BYTES {
            return false;
        }
        let (Ok(generation), Ok(sequence)) = (generation.parse(), sequence.parse()) else {
            return false;
        };
        let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") else {
            return false;
        };
        self.ready.save_snapshots(
            &PathBuf::from(runtime).join("shisa").join(SNAPSHOT_FILE),
            generation,
            sequence,
            snapshots,
        )
    }

    async fn windows_checked(
        &self,
        generation: &str,
        matched: &str,
        hidden: &str,
        missed: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) {
        if !from_kwin(conn, &hdr).await {
            return;
        }
        if let (Ok(generation), Ok(matched), Ok(hidden)) =
            (generation.parse(), matched.parse(), hidden.parse())
        {
            self.ready
                .note(generation, matched, hidden, parse_counts(missed));
        }
    }

    async fn hidden_windows(
        &self,
        generation: &str,
        sequence: &str,
        counts: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> bool {
        if !from_kwin(conn, &hdr).await {
            return false;
        }
        let (Ok(generation), Ok(sequence)) = (generation.parse(), sequence.parse()) else {
            return false;
        };
        let counts = parse_counts(counts);
        let previous = {
            let mut current = self.ready.inventory.lock().unwrap();
            if (generation, sequence) <= current.version {
                return false;
            }
            let previous = current.clone();
            *current = Inventory {
                version: (generation, sequence),
                counts: counts.clone(),
            };
            previous
        };
        if let Err(error) = self
            .trusted_actions
            .send(super::Action::HiddenWindows((generation, sequence), counts))
        {
            let mut current = self.ready.inventory.lock().unwrap();
            if current.version == (generation, sequence) {
                *current = previous;
            }
            debug!("hidden windows: {error}");
            return false;
        }
        true
    }

    async fn media_windows(
        &self,
        generation: &str,
        sequence: &str,
        windows: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> bool {
        if !from_kwin(conn, &hdr).await {
            return false;
        }
        let (Ok(generation), Ok(sequence)) = (generation.parse(), sequence.parse()) else {
            return false;
        };
        generation == self.ready.expected.load(Ordering::SeqCst)
            && super::media::publish_windows((generation, sequence), windows)
    }

    /// The result of this call's fresh window check, for the panel and the
    /// CLI. A missing report is not an error here: the status says whether
    /// KWin was silent or has no scripting interface on this desktop.
    async fn verify_lock_report(&self) -> zbus::fdo::Result<LockReport> {
        let (reply, wait) = oneshot::channel();
        self.actions
            .send(super::Action::VerifyLockReport(reply))
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        wait.await
            .map_err(|_| zbus::fdo::Error::Failed("window check dropped".into()))
    }

    /// The app lost or regained focus, or its last window closed. The agent
    /// starts and cancels the relock clock, and drops the window permission
    /// of a closed app while keeping its ticket.
    async fn window_event(
        &self,
        app_id: String,
        _pid: String,
        event: String,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<bool> {
        if !from_kwin(conn, &hdr).await {
            return Ok(false);
        }
        Ok(self.apply_window_event(&app_id, &event))
    }
}

/// Writes the script into the runtime directory and loads it into KWin.
pub struct Gate {
    session: Connection,
    directory: PathBuf,
    loaded: Option<(Vec<String>, Vec<String>)>,
    generation: u64,
    instance: u64,
    foreground: String,
    /// KWin only runs a script's handlers when it is loaded under a new
    /// plugin name. Each generation gets its own name, and the last one is
    /// kept in `gate-plugin` so a restarted agent can unload it.
    plugin: String,
    /// Set when a script of a generation has started.
    ready: Arc<Ready>,
    /// The protected and restore ids the alias map was built from, and the
    /// map. A load that only changes the allowed list reuses it.
    alias_cache: AliasCache,
    /// Scripts left by earlier generations or agents. They are unloaded only
    /// after a fresh script has reported started: unloading one script right
    /// before loading another makes KWin ignore the new one.
    stale: Vec<String>,
}

type AliasCache = Option<(Vec<String>, Vec<(String, String)>, Instant)>;

impl Gate {
    /// None when there is no runtime directory to keep the script in. The
    /// agent still runs, the window layer just stays off.
    pub fn new(session: Connection, ready: Arc<Ready>) -> Option<Self> {
        let dir = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
        let directory = dir.join("shisa");
        if let Err(e) = fs::create_dir_all(&directory) {
            warn!("window gate: {}: {e}", directory.display());
            return None;
        }
        let mut gate = Gate {
            session,
            directory,
            loaded: None,
            // A delayed report from the preceding agent must not satisfy a new check.
            generation: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_micros() as u64,
            plugin: String::new(),
            ready,
            alias_cache: None,
            stale: Vec::new(),
            instance: 0,
            foreground: String::new(),
        };
        // A previous agent leaves its script behind. Its handlers keep
        // running until a fresh generation is up, because unloading it now
        // would make KWin drop the next load.
        if let Ok(previous) = fs::read_to_string(gate.plugin_file()) {
            let previous = previous.trim();
            if !previous.is_empty() {
                gate.stale.push(previous.to_string());
            }
        }
        Some(gate)
    }

    /// Match the windows to the protected apps and the apps whose windows
    /// are allowed to show. A verification requests a fresh revision and
    /// returns what the script found, including the apps it could not
    /// conceal. A missing report says whether KWin is absent or silent.
    pub fn sync(
        &mut self,
        protected: &[String],
        allowed: &[String],
        verify: bool,
    ) -> Result<WindowReport, NoReport> {
        let mut protected = protected.to_vec();
        let mut allowed = allowed.to_vec();
        protected.sort();
        allowed.sort();
        if !verify && self.loaded.as_ref() == Some(&(protected.clone(), allowed.clone())) {
            // A KWin restart or a manual unload drops the script without
            // telling the agent. Load it again instead of trusting the
            // cached list.
            if (protected.is_empty() && self.plugin.is_empty() && self.stale.is_empty())
                || self.is_loaded()
            {
                // Nothing changed and the script is still loaded. The caller
                // that runs this path ignores the result.
                return Err(NoReport::Unconfirmed);
            }
            self.loaded = None;
        }
        // Apps the user stopped protecting since the last load. The running
        // script may have hidden their windows, so the new one has to give
        // them back (docs/subsystems/window-management.md).
        let restore: Vec<String> = self
            .loaded
            .as_ref()
            .map(|(previous, _)| {
                previous
                    .iter()
                    .filter(|app| !protected.contains(app))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if protected.is_empty() && !verify {
            if restore.is_empty()
                && (self.loaded.is_some()
                    || !self
                        .directory
                        .join(SNAPSHOT_FILE)
                        .try_exists()
                        .unwrap_or(true))
            {
                self.unload();
                self.loaded = Some((protected, allowed));
                return Err(NoReport::Unconfirmed);
            }
            // Nothing stays protected, but the windows of the dropped apps
            // are still hidden by the running script. Load one generation
            // that gives them back, then stop.
            match self.load(&protected, &allowed, &restore, verify) {
                Ok(()) => {
                    self.unload();
                    self.loaded = Some((protected, allowed));
                }
                Err(LoadError::Missing) => {
                    // No KWin, so nothing is hidden by a script any more.
                    self.loaded = Some((protected, allowed));
                    return Err(NoReport::NoWindowLayer);
                }
                // Keep the previous lists so the next refresh retries; the
                // old script still hides those windows.
                Err(LoadError::Other(why)) => warn!("window gate: {why}"),
            }
            return Err(NoReport::Unconfirmed);
        }
        match self.load(&protected, &allowed, &restore, verify) {
            Ok(()) => {
                debug!(
                    protected = protected.len(),
                    allowed = allowed.len(),
                    restore = restore.len(),
                    "window gate loaded"
                );
                self.loaded = Some((protected, allowed));
                self.ready
                    .report(self.generation)
                    .ok_or(NoReport::Unconfirmed)
            }
            // KWin is not there, which is normal on other desktops. Ask
            // again on the next refresh in case it just started.
            Err(LoadError::Missing) => {
                debug!("window gate: KWin scripting is not available");
                Err(NoReport::NoWindowLayer)
            }
            Err(LoadError::Other(why)) => {
                warn!("window gate: {why}");
                Err(NoReport::Unconfirmed)
            }
        }
    }

    /// The script generation the last check used. A report for another
    /// generation does not belong to this lock operation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Bring one app's window to the front after the tray unlocked it. The
    /// gate only changes visibility, so without this the restored window
    /// stays behind whatever the user was looking at.
    pub fn activate(&mut self, app: &str) {
        let Some((protected, allowed)) = self.loaded.clone() else {
            return;
        };
        self.restore(&protected, &allowed, app);
    }

    pub fn restore(&mut self, protected: &[String], allowed: &[String], app: &str) -> bool {
        self.foreground = app.to_owned();
        let confirmed = self.sync(protected, allowed, true).is_ok();
        self.foreground.clear();
        confirmed
    }

    fn run_script(&self, path: &Path, plugin: &str) -> Result<(), LoadError> {
        let scripting = Proxy::new(
            &self.session,
            "org.kde.KWin",
            "/Scripting",
            "org.kde.kwin.Scripting",
        )
        .map_err(kwin_error)?;
        let path = path
            .to_str()
            .ok_or_else(|| LoadError::Other("script path".into()))?;
        // KWin 6.8 reuses the object path of an unloaded script. Running the
        // returned path can then execute whatever script now owns that ID,
        // often an older gate. Detect the collision before running, and keep
        // the colliding ID occupied so KWin allocates another one.
        //
        // The collision has to be detected by asking for the script's own
        // object: `Introspect` on /Scripting does not list Script{id} children
        // in KWin 6.8, even right after loadScript returned that ID. Looking
        // for the node in the parent document never finds it and reports every
        // load as a collision.
        let mut reservations = Vec::new();
        let result = (|| {
            for attempt in 0..32 {
                let id: i32 = scripting
                    .call("loadScript", &(path, plugin))
                    .map_err(kwin_error)?;
                if id < 0 {
                    return Err(LoadError::Other(format!("KWin refused to load {plugin}")));
                }
                if let Some(object) = self.script_object(id) {
                    let result = Proxy::new(
                        &self.session,
                        "org.kde.KWin",
                        object.as_str(),
                        "org.kde.kwin.Script",
                    )
                    .and_then(|script| script.call::<_, _, ()>("run", &()))
                    .map_err(kwin_error);
                    if result.is_err() {
                        self.unload_named(plugin);
                    }
                    return result;
                }
                let reservation = format!("{plugin}-reserved-{attempt}");
                let _: i32 = scripting
                    .call("loadScript", &("/dev/null", reservation.as_str()))
                    .inspect_err(|_| self.unload_named(plugin))
                    .map_err(kwin_error)?;
                reservations.push(reservation);
                self.unload_named(plugin);
            }
            Err(LoadError::Other(
                "KWin script IDs are still occupied".into(),
            ))
        })();
        for reservation in reservations {
            self.unload_named(&reservation);
        }
        result
    }

    fn load(
        &mut self,
        protected: &[String],
        allowed: &[String],
        restore: &[String],
        refresh_aliases: bool,
    ) -> Result<(), LoadError> {
        let aliases = self.aliases_for(protected, restore, refresh_aliases);
        if self.is_loaded() {
            self.generation += 1;
            self.ready.expect(self.generation);
            self.publish_state(protected, allowed, restore, &aliases);
            if self.ready.wait(self.generation, SCRIPT_START_TIMEOUT) {
                return Ok(());
            }
        }
        self.bootstrap(protected, allowed, restore, &aliases)
    }

    fn publish_state(
        &self,
        protected: &[String],
        allowed: &[String],
        restore: &[String],
        aliases: &[(String, String)],
    ) {
        let payload = format!(
            "[{},{},{},{},{},{},{}]",
            self.instance,
            self.generation,
            js_list(protected),
            js_list(allowed),
            js_list(restore),
            js_string(&self.foreground),
            js_object(aliases),
        );
        self.ready
            .publish_state((self.instance, self.generation), payload);
    }

    fn bootstrap(
        &mut self,
        protected: &[String],
        allowed: &[String],
        restore: &[String],
        aliases: &[(String, String)],
    ) -> Result<(), LoadError> {
        // KWin compiles the source asynchronously and `run` can silently do
        // nothing. The script calls back once it has started, and a fresh
        // generation is tried if that does not arrive. A new name also keeps
        // KWin from reusing the old handlers. Old scripts are unloaded only
        // after the new one reports: unloading right before a load makes
        // KWin ignore the next script.
        let mut attempted: Vec<String> = Vec::new();
        for attempt in 0..2 {
            if attempt > 0 {
                debug!("window gate: the script did not report, loading another");
            }
            self.generation += 1;
            self.instance = self.generation;
            self.ready.expect(self.generation);
            self.publish_state(protected, allowed, restore, aliases);
            let path = self
                .directory
                .join(format!("kwin-gate-{}.js", self.generation));
            // Read after publishing the generation, under the writer lock. A
            // retiring script cannot replace this snapshot after the handoff.
            let snapshots = {
                let _writer = self.ready.snapshot_version.lock().unwrap();
                read_snapshots(&self.directory.join(SNAPSHOT_FILE))
            };
            let source = script_for_foreground(
                protected,
                allowed,
                restore,
                aliases,
                self.generation,
                &self.foreground,
                snapshots.as_deref().unwrap_or("[]"),
            );
            write_atomic(
                &path,
                &path.with_extension("tmp"),
                source.as_bytes(),
                WriteDurability::RenameOnly,
            )
            .map_err(|error| LoadError::Other(format!("{}: {error}", path.display())))?;
            let plugin = format!(
                "shisa-window-gate-{}-{}",
                std::process::id(),
                self.generation
            );
            if let Err(error) = self.run_script(&path, &plugin) {
                for name in attempted {
                    self.unload_named(&name);
                }
                return Err(error);
            }
            attempted.push(plugin);
            if self.ready.wait(self.generation, SCRIPT_START_TIMEOUT) {
                // The fresh script is running. Retire everything older.
                let running = attempted.pop().unwrap_or_default();
                let mut retired = std::mem::take(&mut self.stale);
                retired.append(&mut attempted);
                for name in retired {
                    self.unload_named(&name);
                }
                let previous = std::mem::take(&mut self.plugin);
                if !previous.is_empty() {
                    self.unload_named(&previous);
                }
                self.plugin = running;
                let _ = fs::write(self.plugin_file(), &self.plugin);
                self.remove_old_scripts(&path);
                return Ok(());
            }
        }
        // Nothing reported. Leave no half-loaded scripts behind.
        for name in attempted {
            self.unload_named(&name);
        }
        Err(LoadError::Other(
            "the window gate script did not report started".into(),
        ))
    }

    pub fn unload(&mut self) {
        for name in std::mem::take(&mut self.stale) {
            self.unload_named(&name);
        }
        if self.plugin.is_empty() {
            return;
        }
        self.unload_named(&self.plugin);
        self.plugin.clear();
        let _ = fs::remove_file(self.plugin_file());
    }

    /// Run the current lists again. KWin drops the window changes a script
    /// makes while the screen is locked, so after an unlock the same script
    /// has to be applied once more.
    pub fn force(&mut self) {
        let Some((protected, allowed)) = self.loaded.clone() else {
            return;
        };
        if protected.is_empty() {
            return;
        }
        match self.load(&protected, &allowed, &[], true) {
            Ok(()) => debug!("window gate reapplied after unlock"),
            Err(LoadError::Missing) => debug!("window gate: KWin scripting is not available"),
            Err(LoadError::Other(why)) => warn!("window gate: {why}"),
        }
    }

    fn is_loaded(&self) -> bool {
        if self.plugin.is_empty() {
            return false;
        }
        let Ok(scripting) = Proxy::new(
            &self.session,
            "org.kde.KWin",
            "/Scripting",
            "org.kde.kwin.Scripting",
        ) else {
            return false;
        };
        scripting
            .call::<_, _, bool>("isScriptLoaded", &(self.plugin.as_str(),))
            .unwrap_or(false)
    }

    fn plugin_file(&self) -> PathBuf {
        self.directory.join("gate-plugin")
    }

    fn unload_named(&self, name: &str) {
        let Ok(scripting) = Proxy::new(
            &self.session,
            "org.kde.KWin",
            "/Scripting",
            "org.kde.kwin.Scripting",
        ) else {
            return;
        };
        let _: bool = scripting.call("unloadScript", &(name,)).unwrap_or(false);
    }

    /// Older generations are unloaded already. Removing them keeps the
    /// runtime directory from collecting one file per ticket change. A
    /// one-shot activation script had its turn before this generation
    /// compiled, so its source goes too.
    fn remove_old_scripts(&self, current: &Path) {
        let Ok(entries) = fs::read_dir(&self.directory) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let old_gate =
                name.starts_with("kwin-gate-") && name.ends_with(".js") && entry.path() != current;
            let old_activation = name.starts_with("shisa-activate-") && name.ends_with(".js");
            if old_gate || old_activation {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

#[derive(Debug)]
enum LoadError {
    /// KWin's scripting interface is not on the session bus.
    Missing,
    Other(String),
}

impl Gate {
    /// Window identifiers that differ from the app id, mapped back to it.
    /// The map depends on the protected and restore lists and on the installed
    /// desktop files. A normal load reuses a map built within `ALIAS_TTL`, and
    /// a forced verification rebuilds it so a newly installed entry cannot
    /// stay behind a stale collision check.
    fn aliases_for(
        &mut self,
        protected: &[String],
        restore: &[String],
        refresh: bool,
    ) -> Vec<(String, String)> {
        let ids = alias_ids(protected, restore);
        let now = Instant::now();
        if let Some(aliases) = cached_aliases(&self.alias_cache, &ids, refresh, now) {
            return aliases;
        }
        let aliases = desktop::window_aliases(&ids, &Env::current());
        self.alias_cache = Some((ids, aliases.clone(), now));
        aliases
    }

    /// The object path that `loadScript` just handed out, if the script with
    /// that ID is the one this process loaded.
    ///
    /// KWin 6.8 does not list `Script{id}` nodes when `/Scripting` is
    /// introspected, so the ID cannot be checked from the parent document.
    /// Asking for the object itself does work: a live script answers
    /// `org.kde.kwin.Script`, while an ID owned by someone else answers with
    /// an interface this code does not recognise. Anything other than our own
    /// interface counts as a collision, which is the safe reading.
    fn script_object(&self, id: i32) -> Option<String> {
        let object = format!("/Scripting/Script{id}");
        {
            let proxy = Proxy::new(
                &self.session,
                "org.kde.KWin",
                object.as_str(),
                "org.kde.kwin.Script",
            )
            .ok()?;
            // A wrong interface fails here, so a successful introspection
            // means the object speaks Script and can be told to run.
            proxy.introspect().ok()?;
        }
        Some(object)
    }
}

fn kwin_error(e: zbus::Error) -> LoadError {
    match &e {
        zbus::Error::MethodError(name, _, _)
            if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown"
                || name.as_str() == "org.freedesktop.DBus.Error.NameHasNoOwner" =>
        {
            LoadError::Missing
        }
        _ => LoadError::Other(e.to_string()),
    }
}

/// Read the snapshot journal without trusting its type or size. The file is
/// user-writable, and a corrupt journal must not stop the window layer.
fn read_snapshots(path: &Path) -> Option<String> {
    match shisa_core::files::read_small_text(path, MAX_SNAPSHOT_BYTES, |_, _| Ok(())) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            warn!("window snapshots: {}: {error}", path.display());
            None
        }
    }
}

/// The script the agent writes for KWin. The arrays, the alias map, the
/// snapshot journal and the generation are the values that change between
/// loads. `restore` holds apps that were protected at the previous load and
/// whose windows may still be hidden. The script with no restart foreground.
/// Only the tests need this shape.
#[cfg(test)]
fn script_for(
    protected: &[String],
    allowed: &[String],
    restore: &[String],
    generation: u64,
) -> String {
    script_for_foreground(protected, allowed, restore, &[], generation, "", "[]")
}

/// A cached alias map, when it still matches and has not expired. A forced
/// verification never uses the cache.
fn cached_aliases(
    cache: &AliasCache,
    ids: &[String],
    refresh: bool,
    now: Instant,
) -> Option<Vec<(String, String)>> {
    if refresh {
        return None;
    }
    let (cached, aliases, built) = cache.as_ref()?;
    if cached != ids || now.duration_since(*built) >= ALIAS_TTL {
        return None;
    }
    Some(aliases.clone())
}

/// The app ids whose window identities may need an alias. `restore` covers
/// windows a previous generation hid after the app lost protection.
fn alias_ids(protected: &[String], restore: &[String]) -> Vec<String> {
    let mut ids: Vec<String> = protected.iter().chain(restore).cloned().collect();
    ids.sort();
    ids.dedup();
    ids
}

/// `foreground` is the app that had focus when the agent restarted. The
/// first reconcile raises its window, and later polls pass the daemon's
/// value instead. `snapshots` is the journal text; `aliases` goes in last so
/// a desktop-file value that looks like a later placeholder is not rewritten.
fn script_for_foreground(
    protected: &[String],
    allowed: &[String],
    restore: &[String],
    aliases: &[(String, String)],
    generation: u64,
    foreground: &str,
    snapshots: &str,
) -> String {
    TEMPLATE
        .replace("\"@SERVICE@\"", &js_string(WINDOW_BUS_NAME))
        .replace("\"@PATH@\"", &js_string(WINDOW_PATH))
        .replace("\"@IFACE@\"", &js_string(WINDOW_INTERFACE))
        .replace("/* @PROTECTED@ */ []", &js_list(protected))
        .replace("/* @ALLOWED@ */ []", &js_list(allowed))
        .replace("/* @RESTORE@ */ []", &js_list(restore))
        .replace("/* @GENERATION@ */ 0", &generation.to_string())
        .replace("/* @FOREGROUND@ */ \"\"", &js_string(foreground))
        .replace("/* @SNAPSHOTS@ */ \"[]\"", &js_string(snapshots))
        .replace("/* @ALIASES@ */ {}", &js_object(aliases))
}

fn js_list(ids: &[String]) -> String {
    let items = ids.iter().map(|id| js_string(id)).collect::<Vec<_>>();
    format!("[{}]", items.join(", "))
}

fn js_object(pairs: &[(String, String)]) -> String {
    let items = pairs
        .iter()
        .map(|(key, value)| format!("{}: {}", js_string(key), js_string(value)))
        .collect::<Vec<_>>();
    format!("{{{}}}", items.join(", "))
}

fn js_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

const TEMPLATE: &str = include_str!("gate-script.js");

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn service_with_actions(
        tracker: Arc<Mutex<Tracker>>,
    ) -> (WindowService, std::sync::mpsc::Receiver<crate::Action>) {
        let (actions, requests) =
            std::sync::mpsc::sync_channel(super::super::ACTION_QUEUE_CAPACITY);
        let queued = Arc::new(Mutex::new(0));
        let bus = super::super::ActionSender::new(
            actions.clone(),
            queued.clone(),
            super::super::ACTION_QUEUE_CAPACITY - super::super::TRUSTED_ACTION_RESERVE,
        );
        let trusted =
            super::super::ActionSender::new(actions, queued, super::super::ACTION_QUEUE_CAPACITY);
        (
            WindowService::new(tracker, Arc::new(Ready::new()), bus, trusted),
            requests,
        )
    }

    #[test]
    fn restores_for_one_app_coalesce_until_the_worker_finishes() {
        let (service, requests) = service_with_actions(Arc::default());
        service
            .queue_restore("app".into(), &service.trusted_actions)
            .unwrap();
        service.restore_window("app".into()).unwrap();

        let crate::Action::Unlock(active) = requests.try_recv().unwrap() else {
            panic!("expected an unlock request");
        };
        assert_eq!(active.app, "app");
        service
            .queue_restore("app".into(), &service.trusted_actions)
            .unwrap();
        assert!(requests.try_recv().is_err());

        service.restore_window("other.app".into()).unwrap();
        assert!(
            matches!(requests.try_recv(), Ok(crate::Action::Unlock(other)) if other.app == "other.app")
        );
        drop(active);
        service.restore_window("app".into()).unwrap();
        assert!(
            matches!(requests.try_recv(), Ok(crate::Action::Unlock(retry)) if retry.app == "app")
        );
    }

    #[test]
    fn a_window_state_publish_reaches_waiters_on_either_side_of_the_update() {
        use futures_lite::future::{block_on, poll_once};

        block_on(async {
            let ready = Ready::new();
            ready.publish_state((1, 1), "initial".into());
            let mut waiting = std::pin::pin!(ready.wait_for_state((1, 1)));
            assert_eq!(poll_once(waiting.as_mut()).await, None);

            ready.publish_state((1, 2), "updated".into());
            assert_eq!(poll_once(waiting).await.as_deref(), Some("updated"));
            assert_eq!(
                poll_once(ready.wait_for_state((1, 1))).await.as_deref(),
                Some("updated")
            );
        });
    }

    // These two compare the generated script's text. They catch a list or an
    // event name being dropped, not whether the script does the right thing:
    // running it needs a KWin session.
    #[test]
    fn only_the_current_window_revision_can_replace_saved_snapshots() {
        let directory =
            std::env::temp_dir().join(format!("shisa-snapshots-{}", std::process::id()));
        let path = directory.join(SNAPSHOT_FILE);
        let ready = Ready::default();
        ready.expect(1);
        assert!(!ready.save_snapshots(&path, 1, 1, "first"));
        fs::create_dir(&directory).unwrap();
        assert!(ready.save_snapshots(&path, 1, 1, "first"));
        let temporary = path.with_extension("tmp");
        fs::create_dir(&temporary).unwrap();
        assert!(!ready.save_snapshots(&path, 1, 3, "blocked"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "first");
        fs::remove_dir(&temporary).unwrap();
        let sibling = directory.join("sibling");
        fs::write(&sibling, "untouched").unwrap();
        std::os::unix::fs::symlink(&sibling, &temporary).unwrap();
        assert!(ready.save_snapshots(&path, 1, 3, "latest"));
        assert_eq!(fs::read_to_string(sibling).unwrap(), "untouched");
        assert!(!ready.save_snapshots(&path, 1, 2, "delayed"));
        ready.expect(2);
        assert!(!ready.save_snapshots(&path, 1, 4, "retired"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "latest");
        assert!(ready.save_snapshots(&path, 2, 1, "[]"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "[]");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn an_oversized_snapshot_file_is_ignored() {
        let directory =
            std::env::temp_dir().join(format!("shisa-snapshot-size-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(SNAPSHOT_FILE);
        fs::write(&path, vec![b'x'; MAX_SNAPSHOT_BYTES as usize + 1]).unwrap();
        assert!(read_snapshots(&path).is_none());
        fs::write(&path, "[]").unwrap();
        assert_eq!(read_snapshots(&path).as_deref(), Some("[]"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn the_script_carries_every_list() {
        let script = script_for(
            &["org.kde.kwrite".into(), "a\"b".into()],
            &["org.kde.kwrite".into()],
            &["old.app".into()],
            7,
        );
        assert!(script.contains(r#"let PROTECTED = ["org.kde.kwrite", "a\"b"];"#));
        assert!(script.contains(r#"let ALLOWED = ["org.kde.kwrite"];"#));
        assert!(script.contains(r#"let RESTORE = ["old.app"];"#));
        assert!(script.contains("let generation = 7;"));
        assert!(script.contains(&format!("const SERVICE = \"{WINDOW_BUS_NAME}\";")));
        // A reload keeps the focus tracking instead of losing one cycle.
        assert!(script.contains("workspace.activeWindow"));
        // The loader waits for this report before trusting the load.
        assert!(script.contains(r#""WindowsChecked""#));
    }

    #[test]
    fn the_script_cancels_a_relock_when_the_app_regains_focus() {
        let script = script_for(&["app".into()], &[], &[], 1);
        assert!(script.contains(r#""unfocused""#));
        assert!(script.contains(r#""focused""#));
    }

    #[test]
    fn app_ids_are_escaped_for_the_script() {
        assert_eq!(js_string("a\"b\\c"), r#""a\"b\\c""#);
        assert_eq!(js_string("a\nb"), r#""a\nb""#);
        let escaped = js_string("a\u{2028}b");
        assert_eq!(escaped.len(), 10);
        assert!(escaped.contains("u2028"));
        let escaped = js_string("a\u{2029}b");
        assert_eq!(escaped.len(), 10);
        assert!(escaped.contains("u2029"));
    }

    #[test]
    fn the_restart_foreground_reaches_the_first_reconcile() {
        let source = script_for_foreground(&[], &[], &[], &[], 3, "org.kde.kate", "[]");
        assert!(source.contains(r#"reconcile("org.kde.kate");"#));
        assert!(script_for(&[], &[], &[], 3).contains(r#"reconcile("");"#));
    }

    #[test]
    fn the_script_carries_window_aliases() {
        let script = script_for_foreground(
            &["com.tencent.wechat".into()],
            &[],
            &[],
            &[("wechat".into(), "com.tencent.wechat".into())],
            1,
            "",
            "[]",
        );
        assert!(script.contains(r#"let ALIASES = {"wechat": "com.tencent.wechat"};"#));
        assert!(script_for(&[], &[], &[], 1).contains("let ALIASES = {};"));
    }

    #[test]
    fn an_alias_that_looks_like_a_placeholder_is_not_rewritten() {
        let script = script_for_foreground(
            &["app".into()],
            &[],
            &[],
            &[("/* @GENERATION@ */ 0".into(), "app".into())],
            5,
            "",
            "[]",
        );
        assert!(script.contains(r#"{"/* @GENERATION@ */ 0": "app"}"#));
        assert!(script.contains("let generation = 5;"));
    }

    #[test]
    fn a_cached_alias_map_expires_and_a_forced_check_ignores_it() {
        let ids = vec!["app".to_string()];
        let aliases = vec![("class".to_string(), "app".to_string())];
        let now = Instant::now();
        let fresh: AliasCache = Some((ids.clone(), aliases.clone(), now - Duration::from_secs(1)));
        assert_eq!(
            cached_aliases(&fresh, &ids, false, now),
            Some(aliases.clone())
        );
        assert_eq!(cached_aliases(&fresh, &ids, true, now), None);
        let stale: AliasCache = Some((ids.clone(), aliases, now - ALIAS_TTL));
        assert_eq!(cached_aliases(&stale, &ids, false, now), None);
        assert_eq!(
            cached_aliases(&stale, &["other".to_string()], false, now),
            None
        );
    }

    #[test]
    fn alias_keys_and_values_are_escaped_for_the_script() {
        assert_eq!(
            js_object(&[("a\"b".into(), "c\\d".into())]),
            r#"{"a\"b": "c\\d"}"#
        );
        assert_eq!(js_object(&[]), "{}");
    }

    #[test]
    fn a_long_unfocused_window_is_due() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.relock.insert("app".into(), 10);
        tracker.unfocused.insert("app".into(), now);
        assert!(tracker.take_due(now + Duration::from_secs(9)).is_empty());
        assert_eq!(
            tracker.take_due(now + Duration::from_secs(10)),
            vec!["app".to_string()]
        );
        // One firing per focus cycle.
        assert!(tracker.take_due(now + Duration::from_secs(20)).is_empty());

        // The immediate preset hides on the first look.
        tracker.relock.insert("now".into(), 1);
        tracker.unfocused.insert("now".into(), now);
        assert_eq!(tracker.take_due(now), vec!["now".to_string()]);
    }

    #[test]
    fn a_disabled_app_drops_its_pending_relock() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.relock.insert("off".into(), 5);
        tracker.unfocused.insert("off".into(), now);
        // The user turns the feature off while the window is unfocused.
        tracker.relock.remove("off");
        assert!(tracker.take_due(now + Duration::from_secs(9)).is_empty());
        assert!(tracker.unfocused.is_empty());
    }

    #[test]
    fn a_lock_drops_the_clock_of_the_hidden_window() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.relock.insert("shown".into(), 60);
        tracker.relock.insert("hidden".into(), 60);
        tracker.unfocused.insert("shown".into(), now);
        tracker.unfocused.insert("hidden".into(), now);
        // The user locked "hidden"; unlocking it later must not inherit the
        // old clock.
        tracker.retain_allowed(&["shown".to_string()]);
        assert!(tracker.unfocused.contains_key("shown"));
        assert!(!tracker.unfocused.contains_key("hidden"));
    }

    #[test]
    fn a_started_script_wakes_only_its_own_generation() {
        let ready = Ready::new();
        assert!(!ready.wait(1, Duration::from_millis(20)));
        let ready = Arc::new(ready);
        let waiter = ready.clone();
        let handle = thread::spawn(move || waiter.wait(2, Duration::from_millis(500)));
        thread::sleep(Duration::from_millis(20));
        ready.expect(2);
        ready.note(2, 3, 2, HashMap::new());
        ready.note(1, 0, 0, HashMap::new());
        assert_eq!(ready.report(2).map(|r| (r.matched, r.hidden)), Some((3, 2)));
        assert!(!ready.wait(1, Duration::ZERO));
        assert!(handle.join().unwrap());
        assert!(ready.wait(2, Duration::from_millis(1)));
    }

    #[test]
    fn a_report_above_the_expected_generation_is_ignored() {
        let ready = Ready::new();
        ready.expect(5);
        ready.note(u64::MAX, 0, 0, HashMap::new());
        assert!(ready.report(u64::MAX).is_none());
        ready.note(5, 1, 1, HashMap::new());
        assert_eq!(ready.report(5).map(|r| (r.matched, r.hidden)), Some((1, 1)));
    }

    #[test]
    fn a_window_report_names_the_apps_that_stayed_visible() {
        let ready = Ready::new();
        ready.expect(3);
        ready.note(
            3,
            3,
            2,
            HashMap::from([("org.kde.kate".into(), 1), ("org.kde.dolphin".into(), 2)]),
        );
        let report = ready.report(3).unwrap();
        assert_eq!(report.matched, 3);
        assert_eq!(report.hidden, 2);
        assert_eq!(
            report.missed,
            vec![("org.kde.dolphin".into(), 2), ("org.kde.kate".into(), 1),]
        );
        // A check for another generation does not borrow this report.
        assert!(ready.report(2).is_none());
    }

    #[test]
    fn regaining_focus_cancels_the_pending_hide() {
        let tracker = Arc::new(Mutex::new(Tracker::default()));
        tracker.lock().unwrap().relock.insert("app".into(), 5);
        let (service, _requests) = service_with_actions(tracker.clone());
        assert!(service.apply_window_event("app", "unfocused"));
        assert!(tracker.lock().unwrap().unfocused.contains_key("app"));
        assert!(service.apply_window_event("app", "focused"));
        assert!(!tracker.lock().unwrap().unfocused.contains_key("app"));
        assert!(!tracker.lock().unwrap().may_relock("app"));
        // The timer never fires for this focus cycle.
        assert!(
            tracker
                .lock()
                .unwrap()
                .take_due(Instant::now() + Duration::from_secs(60))
                .is_empty()
        );
    }

    #[test]
    fn only_an_unfocused_event_starts_the_clock() {
        let tracker = Arc::new(Mutex::new(Tracker::default()));
        tracker.lock().unwrap().relock.insert("app".into(), 5);
        let (service, _requests) = service_with_actions(tracker.clone());
        assert!(service.apply_window_event("app", "unfocused"));
        assert!(tracker.lock().unwrap().unfocused.contains_key("app"));
        // An app without the feature is not tracked at all.
        assert!(service.apply_window_event("other", "unfocused"));
        assert!(!tracker.lock().unwrap().unfocused.contains_key("other"));
        // Other events do not touch the clock.
        tracker.lock().unwrap().unfocused.remove("app");
        assert!(service.apply_window_event("app", "activated"));
        assert!(tracker.lock().unwrap().unfocused.is_empty());
    }

    #[test]
    fn a_closed_window_event_asks_the_agent_to_drop_window_permission() {
        let tracker = Arc::new(Mutex::new(Tracker::default()));
        let (service, requests) = service_with_actions(tracker);
        assert!(service.apply_window_event("app", "closed"));
        assert!(matches!(
            requests.try_recv(),
            Ok(crate::Action::AppWindowClosed(app)) if app == "app"
        ));
    }
}
