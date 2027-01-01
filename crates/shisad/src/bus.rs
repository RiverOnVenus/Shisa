//! shisad's side of the system bus (docs/subsystems/configuration.md, docs/subsystems/authentication.md).
//!
//! The bus thread owns the connection, the served object and the registry of
//! session agents. Method calls reach the shared state directly. Everything
//! the event loop has to send out goes through the channel, so the fanotify
//! loop never waits for the bus.
//!
//! The interface methods are async on purpose. A blocking call made from a
//! method on the same connection would stop the executor that has to deliver
//! the reply, which deadlocks. The caller's uid lookup is exactly such a call.

use crate::activity;
use crate::diag::{self, Diag};
use crate::events::{Event, Events};
use crate::folders;
use crate::policy::{Change, NotificationHidingMode, State};
use futures_channel::oneshot;
use shisa_core::config::{MAX_PROTECTED_PATHS, valid_app_id};
use shisa_core::dbus::{
    AppRow, BUS_NAME, DiagRow, FaillockRow, FolderRow, INTERFACE, LaunchRow, LockRefusals,
    OBJECT_PATH, POLKIT_FOLDER_PROTECT, POLKIT_FOLDER_REMOVE, POLKIT_FOLDER_UNLOCK, POLKIT_LAUNCH,
    UnhideReply, WindowSnapshot,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, error, info};
use zbus::Connection as AsyncConnection;
use zbus::blocking::Connection;
use zbus::message::Header;

pub type Shared = Arc<Mutex<State>>;
static FOLDER_COMMIT: Mutex<()> = Mutex::new(());

fn lock_folders(folders: &folders::Client, uid: u32) -> Result<(), String> {
    let _commit = FOLDER_COMMIT.lock().unwrap();
    folders.request(uid, "lock-all", "").map(|_| ())
}

pub enum Msg {
    /// A ticket of this user was issued or dropped.
    StateChanged {
        uid: u32,
        app: String,
        unlocked: bool,
    },
    /// A launch of this user's app was refused. The agent stops a Portable
    /// sandbox left behind by the denied exec.
    LaunchRefused { uid: u32, app: String },
    /// The settings change is done, or refused. Answers the waiting method call.
    ChangeDone { id: u64, result: Result<(), String> },
    /// The screen of this user unlocked. KWin ignored the window changes made
    /// while it was locked, so the agent has to reapply the gate.
    SessionUnlocked { uid: u32 },
    /// Every graphical session of this user locked. Registered settings
    /// windows have to exit so their retained polkit decision expires with
    /// the process (docs/subsystems/authentication.md).
    SettingsLocked { destinations: Vec<String> },
    /// A bulk folder lock ran (for example on screen lock), so the session
    /// agent should refresh its locked folder snapshot.
    FoldersChanged { uid: u32 },
}

struct Waiter {
    uid: u32,
    result: oneshot::Sender<Result<(), String>>,
}

type Waiting = Arc<Mutex<HashMap<u64, Waiter>>>;

/// Authentication requests that may be queued or waiting for an answer.
/// Enforcing this before an event is queued keeps a local account from
/// growing the root daemon's wait table and event queue without bound.
pub const MAX_WAITING_AUTH: usize = 32;
pub const MAX_WAITING_AUTH_PER_USER: usize = 4;

fn register_waiter(
    waiting: &Waiting,
    id: u64,
    uid: u32,
    result: oneshot::Sender<Result<(), String>>,
) -> bool {
    let mut state = waiting.lock().unwrap();
    let mine = state.values().filter(|waiter| waiter.uid == uid).count();
    if state.len() >= MAX_WAITING_AUTH || mine >= MAX_WAITING_AUTH_PER_USER {
        return false;
    }
    state.insert(id, Waiter { uid, result });
    true
}

fn take_waiter(waiting: &Waiting, id: u64) -> Option<oneshot::Sender<Result<(), String>>> {
    waiting
        .lock()
        .unwrap()
        .remove(&id)
        .map(|waiter| waiter.result)
}

/// Settings windows per user, and the windows a lock has already invalidated.
///
/// polkit keeps `auth_admin_keep` against the caller's process, not the bus
/// connection, and its API does not let the root daemon revoke a session's
/// retained decision. A lock therefore tells the settings window to exit. The
/// locked names are also refused, so a window that misses the signal cannot
/// apply a change before the decision expires (docs/subsystems/authentication.md).
#[derive(Default)]
pub struct SettingsClients {
    clients: HashMap<u32, HashMap<String, bool>>,
}

/// Registration needs no authentication. The settings app is single-instance
/// per user, so a small bound covers stale names without letting a local
/// account grow the daemon without limit.
const MAX_SETTINGS_CLIENTS: usize = 8;

impl SettingsClients {
    fn register(&mut self, uid: u32, sender: String) -> bool {
        let clients = self.clients.entry(uid).or_default();
        if clients.contains_key(&sender) {
            return true;
        }
        if clients.len() >= MAX_SETTINGS_CLIENTS {
            return false;
        }
        clients.insert(sender, false);
        true
    }

    fn senders(&self, uid: u32) -> Vec<String> {
        self.clients
            .get(&uid)
            .map(|clients| clients.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn prune(&mut self, uid: u32, disconnected: &HashSet<String>) {
        if let Some(clients) = self.clients.get_mut(&uid) {
            clients.retain(|name, _| !disconnected.contains(name));
        }
    }

    /// Locked registrations keep their slots until the connection closes.
    fn invalidate(&mut self, uid: u32) -> Vec<String> {
        self.clients
            .get_mut(&uid)
            .into_iter()
            .flatten()
            .map(|(name, locked)| {
                *locked = true;
                name.clone()
            })
            .collect()
    }

    fn is_locked(&self, uid: u32, sender: &str) -> bool {
        self.clients
            .get(&uid)
            .and_then(|clients| clients.get(sender))
            .copied()
            .unwrap_or(false)
    }
}

pub fn screen_locked(
    state: &Shared,
    settings: &Mutex<SettingsClients>,
    commit: &Mutex<()>,
    notify: &mpsc::Sender<Msg>,
    folders: &folders::Client,
    uid: u32,
) {
    let (cleared, destinations, lock_directories) = {
        let _commit = commit.lock().unwrap();
        let mut state = state.lock().unwrap();
        let lock_directories = state
            .policy()
            .users
            .get(&uid)
            .is_none_or(|user| user.clear_on_lock);
        let cleared = state.screen_locked(uid);
        drop(state);
        let destinations = settings.lock().unwrap().invalidate(uid);
        (cleared, destinations, lock_directories)
    };
    for app in cleared {
        debug!(uid, %app, "tickets cleared, every graphical session is locked");
        let _ = notify.send(Msg::StateChanged {
            uid,
            app,
            unlocked: false,
        });
    }
    let _ = notify.send(Msg::SettingsLocked { destinations });
    if lock_directories && !matches!(folders.registered(uid), Ok(false)) {
        if let Err(error) = lock_folders(folders, uid) {
            error!(uid, %error, "could not lock folders on screen lock");
        }
        let _ = notify.send(Msg::FoldersChanged { uid });
    }
}

/// Cap on threads doing desktop scans for D-Bus calls. The calls are cheap
/// and user-triggered, but without a cap any local user could queue them and
/// grow the root process without bound.
const MAX_WORKERS: usize = 8;
const MAX_WORKERS_PER_UID: usize = 2;

#[derive(Default)]
struct Limits {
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
struct WorkerPool {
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
    fn run(self: &Arc<Self>, job: Job) -> Result<(), String> {
        let spawn = {
            let mut state = self.state.lock().unwrap();
            if state.closed {
                return Err("worker pool closed".into());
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
                return Err(format!("worker: {e}"));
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
struct Slot {
    limits: Arc<Mutex<Limits>>,
    uid: u32,
}

impl Slot {
    fn acquire(limits: Arc<Mutex<Limits>>, uid: u32) -> Option<Self> {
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

/// Connect to the system bus, claim the name and serve the interface.
/// Answers that the loop must act on go through `events`, which wakes it.
///
/// The connection is built before the thread starts, so a second shisad that
/// cannot claim the name fails here and never starts the polkit flow.
pub fn spawn(
    state: Shared,
    events: Arc<Events>,
    activity: Arc<activity::Log>,
    diag: Arc<Diag>,
    commit: Arc<Mutex<()>>,
    settings: Arc<Mutex<SettingsClients>>,
    folders: folders::Client,
) -> Result<mpsc::Sender<Msg>, String> {
    let (tx, rx) = mpsc::channel::<Msg>();
    let agents: Arc<Mutex<HashMap<u32, String>>> = Arc::default();
    let waiting: Waiting = Arc::default();
    let iface = ManagerIface {
        folder_versions: Arc::default(),
        folders,
        installed: Arc::default(),
        resolved: Arc::default(),
        uids: Arc::default(),
        activity,
        diag,
        state,
        agents: agents.clone(),
        settings,
        events: events.clone(),
        waiting: waiting.clone(),
        limits: Arc::default(),
        workers: Arc::default(),
        commit,
    };
    let conn = (|| {
        zbus::blocking::connection::Builder::system()?
            .name(BUS_NAME)?
            .serve_at(OBJECT_PATH, iface)?
            .build()
    })()
    .map_err(|e| e.to_string())?;
    thread::Builder::new()
        .name("dbus".into())
        .spawn(move || run(conn, rx, agents, waiting, events))
        .map_err(|e| e.to_string())?;
    Ok(tx)
}

fn run(
    conn: Connection,
    rx: mpsc::Receiver<Msg>,
    agents: Arc<Mutex<HashMap<u32, String>>>,
    waiting: Waiting,
    events: Arc<Events>,
) {
    info!("serving on the system bus");
    loop {
        let msg = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(msg) => msg,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if conn.is_closed() {
                    error!("system bus connection closed");
                    events.push(Event::BusLost);
                    return;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        match msg {
            Msg::StateChanged { uid, app, unlocked } => {
                // Addressed to the user's agent. A broadcast would tell every
                // account on the machine which apps this user protects.
                let Some(dest) = agents.lock().unwrap().get(&uid).cloned() else {
                    continue;
                };
                if let Err(e) = conn.emit_signal(
                    Some(dest.as_str()),
                    OBJECT_PATH,
                    INTERFACE,
                    "StateChanged",
                    &(app, unlocked),
                ) {
                    debug!("StateChanged: {e}");
                }
            }
            Msg::LaunchRefused { uid, app } => {
                // Addressed to the user's agent, like StateChanged.
                let Some(dest) = agents.lock().unwrap().get(&uid).cloned() else {
                    continue;
                };
                if let Err(e) = conn.emit_signal(
                    Some(dest.as_str()),
                    OBJECT_PATH,
                    INTERFACE,
                    "LaunchRefused",
                    &(app,),
                ) {
                    debug!("LaunchRefused: {e}");
                }
            }
            Msg::ChangeDone { id, result } => {
                if let Some(tx) = take_waiter(&waiting, id) {
                    let _ = tx.send(result);
                }
            }
            Msg::SessionUnlocked { uid } => {
                let Some(dest) = agents.lock().unwrap().get(&uid).cloned() else {
                    continue;
                };
                if let Err(e) = conn.emit_signal(
                    Some(dest.as_str()),
                    OBJECT_PATH,
                    INTERFACE,
                    "SessionUnlocked",
                    &(),
                ) {
                    debug!("SessionUnlocked: {e}");
                }
            }
            Msg::SettingsLocked { destinations } => {
                for dest in destinations {
                    if let Err(e) = conn.emit_signal(
                        Some(dest.as_str()),
                        OBJECT_PATH,
                        INTERFACE,
                        "SettingsLocked",
                        &(),
                    ) {
                        debug!("SettingsLocked: {e}");
                    }
                }
            }
            Msg::FoldersChanged { uid } => {
                let Some(dest) = agents.lock().unwrap().get(&uid).cloned() else {
                    continue;
                };
                if let Err(e) = conn.emit_signal(
                    Some(dest.as_str()),
                    OBJECT_PATH,
                    INTERFACE,
                    "FoldersChanged",
                    &(),
                ) {
                    debug!("FoldersChanged: {e}");
                }
            }
        }
    }
}

/// How long desktop-file scan results are reused without a metadata change.
/// Directory timestamps invalidate them sooner after an install or removal;
/// this bounds in-place edits and changes to the session environment.
const DESKTOP_CACHE_AGE: Duration = Duration::from_secs(30);
/// How often a valid cache rechecks its directory metadata. Installs and
/// removals are seen within this window; the alternative would stat the
/// directories on every UI request.
const STAMP_REVALIDATE: Duration = Duration::from_millis(250);
/// Bus unique names do not repeat within one bus, so a connection's uid is
/// stable. The cap keeps short-lived clients from growing the map forever.
const UID_CACHE_CAP: usize = 256;
const CACHE_USERS: usize = 64;
const CACHE_APPS: usize = 256;

type InstalledRow = (String, String, String);
type ResolvedRow = (Vec<String>, Vec<String>);

struct InstalledSnapshot {
    stamp: shisa_core::desktop::DesktopStamp,
    built: Instant,
    checked: Instant,
    refreshing: bool,
    rows: Arc<Vec<InstalledRow>>,
}

type InstalledCache = Arc<Mutex<HashMap<u32, InstalledSnapshot>>>;

struct ResolvedSnapshot {
    stamp: shisa_core::desktop::DesktopStamp,
    built: Instant,
    checked: Instant,
    refreshing: bool,
    env: Arc<shisa_core::desktop::Env>,
    index: Arc<shisa_core::desktop::Index>,
    apps: HashMap<String, ResolvedRow>,
}

type ResolvedCache = Arc<Mutex<HashMap<u32, ResolvedSnapshot>>>;

struct ManagerIface {
    folder_versions: Arc<Mutex<HashMap<u32, u64>>>,
    folders: folders::Client,
    installed: InstalledCache,
    resolved: ResolvedCache,
    uids: Arc<Mutex<HashMap<String, u32>>>,
    activity: Arc<activity::Log>,
    diag: Arc<Diag>,
    state: Shared,
    agents: Arc<Mutex<HashMap<u32, String>>>,
    settings: Arc<Mutex<SettingsClients>>,
    events: Arc<Events>,
    waiting: Waiting,
    limits: Arc<Mutex<Limits>>,
    workers: Arc<WorkerPool>,
    /// Serializes a lock with the commit of an authenticated settings
    /// change. Both sides take this before the state lock.
    commit: Arc<Mutex<()>>,
}

#[zbus::interface(name = "io.github.RiverOnVenus.Shisa.Manager")]
impl ManagerIface {
    async fn has_folders(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<bool> {
        let uid = self.caller_uid(conn, &hdr).await?;
        self.folders
            .registered(uid)
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
    }

    async fn list_folders(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<Vec<FolderRow>> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if matches!(self.folders.registered(uid), Ok(false)) {
            return Ok(Vec::new());
        }
        let folders = self.folders.clone();
        self.blocking(uid, move || folders.request(uid, "list", ""))
            .await?
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn folder(
        &self,
        action: &str,
        path: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<()> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if uid == 0 || !folders::valid_path(path) {
            return Err(zbus::fdo::Error::InvalidArgs(
                "invalid folder path or account".into(),
            ));
        }
        let permission = match action {
            "protect" => Some(POLKIT_FOLDER_PROTECT),
            "unlock" => Some(POLKIT_FOLDER_UNLOCK),
            "unprotect" => Some(POLKIT_FOLDER_REMOVE),
            "lock" => None,
            _ => {
                return Err(zbus::fdo::Error::InvalidArgs(
                    "unknown folder action".into(),
                ));
            }
        };
        let version = self
            .folder_versions
            .lock()
            .unwrap()
            .get(&uid)
            .copied()
            .unwrap_or(0);
        let generation = self.state.lock().unwrap().settings_revocation(uid);
        if let Some(permission) = permission {
            let sender = hdr
                .sender()
                .ok_or_else(|| zbus::fdo::Error::Failed("no sender".into()))?;
            self.prompt(uid, sender.to_string(), path, permission, (0, 0))
                .await?;
        }
        let state = self.state.clone();
        let versions = self.folder_versions.clone();
        let folders = self.folders.clone();
        let action = action.to_owned();
        let path = path.to_owned();
        let result = self
            .blocking(uid, move || {
                let _commit = FOLDER_COMMIT.lock().unwrap();
                {
                    let mut versions = versions.lock().unwrap();
                    let current = versions.entry(uid).or_default();
                    if permission.is_some()
                        && (*current != version
                            || state.lock().unwrap().settings_revocation(uid) != generation)
                    {
                        return Err("locked before the authorization completed".into());
                    }
                    *current += 1;
                }
                folders.request(uid, &action, &path).map(|_| ())
            })
            .await?;
        let agent = self.agents.lock().unwrap().get(&uid).cloned();
        if let Some(agent) = agent {
            let _ = conn
                .emit_signal(
                    Some(agent.as_str()),
                    OBJECT_PATH,
                    INTERFACE,
                    "FoldersChanged",
                    &(),
                )
                .await;
        }
        result.map_err(zbus::fdo::Error::Failed)
    }

    async fn list_apps(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<Vec<AppRow>> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().list_apps(uid, Instant::now()))
    }

    /// The caller's recent launch decisions, oldest first, and the totals
    /// since the daemon started: requests, allowed, denied.
    async fn recent_launches(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<(Vec<LaunchRow>, u64, u64, u64)> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.activity.recent(uid))
    }

    /// Refused launches of the caller's apps since their last global lock.
    async fn refusals_since_lock(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<LockRefusals> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.activity.refusals_since_lock(uid))
    }

    /// The running daemon's own numbers, and whether the app-lock account has
    /// a password yet. The app and path counts are the caller's own.
    async fn diagnostics(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<DiagRow> {
        let uid = self.caller_uid(conn, &hdr).await?;
        let (apps, marked, known_name) = {
            let state = self.state.lock().unwrap();
            let user = state.policy().users.get(&uid);
            let apps = user.map(|u| u.apps.len() as u64).unwrap_or(0);
            let marked = user
                .map(|u| u.apps.iter().map(|a| a.effective.len() as u64).sum())
                .unwrap_or(0);
            let name = user.map(|u| u.name.clone());
            (apps, marked, name)
        };
        // The account lookup and the /etc/shadow read block like any file
        // access, so both run on a worker rather than the bus executor. A
        // user with no policy file still gets the path it would have.
        let (ready, name) = self
            .blocking(uid, move || {
                let name = known_name.or_else(|| shisa_core::users::name(uid));
                (diag::admin_ready(), name)
            })
            .await?;
        // Only this account's own failure is reported. Another account's
        // file does not make this caller's configuration unreadable, and
        // treating the daemon-wide timestamp as the caller's would tell a
        // user with no config that theirs is broken.
        let (config, config_failed) = match &name {
            Some(n) => (self.diag.config_path(n), self.diag.config_failed_for(n)),
            None => (String::new(), 0),
        };
        Ok((
            self.diag.version().to_string(),
            self.diag.started(),
            self.diag.reloaded(),
            self.diag.failed(),
            apps,
            marked,
            config,
            ready,
            config_failed,
        ))
    }

    async fn lock(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<()> {
        let uid = self.caller_uid(conn, &hdr).await?;
        let global = app_id.is_empty();
        // The app id becomes a key in the revocation map. Refuse garbage the
        // same way Hide and Unhide do instead of storing an arbitrary string.
        if !global && !valid_app_id(app_id) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "invalid app id {app_id:?}"
            )));
        }
        let (cleared, destinations) = {
            // The same mutex a settings change holds while it checks the
            // locked set and before it writes. The state clear and the
            // settings invalidation are one step for that check.
            let _commit = self.commit.lock().unwrap();
            let cleared = {
                let mut state = self.state.lock().unwrap();
                if global {
                    let cleared = state.clear_tickets(uid);
                    state.invalidate_settings(uid);
                    self.activity.note_global_lock(uid);
                    cleared
                } else {
                    state.lock_app(uid, app_id).into_iter().collect()
                }
            };
            let destinations = if global {
                // A settings window's polkit decision belongs to its
                // process. Ask it to exit so the decision cannot be used
                // after this hand-over (docs/subsystems/authentication.md).
                self.settings.lock().unwrap().invalidate(uid)
            } else {
                Vec::new()
            };
            (cleared, destinations)
        };
        let agent = self.agents.lock().unwrap().get(&uid).cloned();
        if global
            && let Some(agent) = agent.as_deref()
            && let Err(e) = conn
                .emit_signal(Some(agent), OBJECT_PATH, INTERFACE, "GlobalLocked", &())
                .await
        {
            debug!("GlobalLocked: {e}");
        }
        if let Some(agent) = agent.as_deref() {
            for app in cleared {
                state_changed(conn, agent, app, false).await;
            }
        }
        for dest in destinations {
            if let Err(e) = conn
                .emit_signal(
                    Some(dest.as_str()),
                    OBJECT_PATH,
                    INTERFACE,
                    "SettingsLocked",
                    &(),
                )
                .await
            {
                debug!("SettingsLocked: {e}");
            }
        }
        if global && !matches!(self.folders.registered(uid), Ok(false)) {
            let folders = self.folders.clone();
            let result = self
                .blocking(uid, move || lock_folders(&folders, uid))
                .await?;
            if let Some(agent) = agent.as_deref()
                && let Err(e) = conn
                    .emit_signal(Some(agent), OBJECT_PATH, INTERFACE, "FoldersChanged", &())
                    .await
            {
                debug!("FoldersChanged: {e}");
            }
            result.map_err(zbus::fdo::Error::Failed)?;
        }
        Ok(())
    }

    /// Drop one app's window permission but keep its ticket. The session
    /// agent's focus-loss timer calls this, and the `StateChanged` that
    /// follows makes the window layer conceal the window. The signal carries
    /// the ticket state, which the hide does not change. An empty app id is
    /// not accepted: only `Lock` acts on every app.
    async fn hide(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<()> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if !valid_app_id(app_id) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "invalid app id {app_id:?}"
            )));
        }
        let (hidden, unlocked) = {
            let mut state = self.state.lock().unwrap();
            let hidden = state.hide_app(uid, app_id);
            let unlocked = state.has_ticket(uid, app_id, Instant::now());
            (hidden, unlocked)
        };
        let agent = self.agents.lock().unwrap().get(&uid).cloned();
        if let (Some(app), Some(agent)) = (hidden, agent) {
            state_changed(conn, &agent, app, unlocked).await;
        }
        Ok(())
    }

    /// Restore a hidden app's window permission without another prompt when
    /// its ticket is still valid. False means the ticket is gone or expired,
    /// so the caller has to authenticate with `Unlock` first.
    async fn unhide(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<UnhideReply> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if !valid_app_id(app_id) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "invalid app id {app_id:?}"
            )));
        }
        let mut state = self.state.lock().unwrap();
        let restored = state.unhide_app(uid, app_id, Instant::now());
        Ok((restored, state.revocation(uid, app_id)))
    }

    /// Authenticate for an app and leave a ticket, as `shisa unlock` does.
    async fn unlock(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<()> {
        self.authenticate(app_id, None, hdr, conn).await
    }

    /// Authenticate like `Unlock`, but refuse the request when the lock
    /// generations the caller read before it decided to authenticate are no
    /// longer current. A session-agent restore pins them, so a lock that
    /// starts while the restore waits in its queue cannot leave the ticket
    /// that lock was meant to revoke.
    async fn unlock_if_current(
        &self,
        app_id: &str,
        generations: (u64, u64),
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<()> {
        self.authenticate(app_id, Some(generations), hdr, conn)
            .await
    }

    /// Apps whose windows may show. This is not the ticket set: a ticket
    /// expiring only means the next launch needs authentication, while an
    /// open window stays visible until a lock or a focus-loss hide
    /// (docs/subsystems/window-management.md).
    async fn window_states(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<Vec<String>> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().window_allowed(uid))
    }

    async fn window_snapshot(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<WindowSnapshot> {
        let uid = self.caller_uid(conn, &hdr).await?;
        let state = self.state.lock().unwrap();
        let protected = state
            .policy()
            .users
            .get(&uid)
            .into_iter()
            .flat_map(|user| &user.apps)
            .map(|app| app.id.clone())
            .collect();
        Ok((protected, state.window_allowed(uid)))
    }

    /// Installed applications for the settings list: id, name, icon.
    async fn list_installed(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<Vec<(String, String, String)>> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if let Some(hit) = lookup_installed(&self.installed, uid) {
            if hit.refresh {
                self.refresh_installed(uid);
            }
            return Ok(hit.value.as_ref().clone());
        }
        let installed = self.installed.clone();
        let resolved = self.resolved.clone();
        let rows = self
            .blocking(uid, move || fill_installed(&installed, &resolved, uid))
            .await?;
        let rows = rows.map_err(zbus::fdo::Error::Failed)?;
        Ok(rows.as_ref().clone())
    }

    /// Resolved paths and the caveats that go with them.
    async fn resolve_app(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<(Vec<String>, Vec<String>)> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if let Some(hit) = lookup_resolved(&self.resolved, uid, app_id) {
            if hit.refresh {
                self.refresh_resolved(uid, app_id.to_string());
            }
            return Ok(hit.value);
        }
        let installed = self.installed.clone();
        let resolved = self.resolved.clone();
        let app_id = app_id.to_string();
        let (result, refresh) = self
            .blocking(uid, move || {
                resolve_row(&installed, &resolved, uid, &app_id)
            })
            .await?;
        if let Some(app) = refresh {
            self.refresh_resolved(uid, app);
        }
        result.map_err(zbus::fdo::Error::Failed)
    }

    /// Effective grace period, autostart flag, protection state and the
    /// unfocus relock delay.
    async fn app_config(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<(u64, bool, bool, u64)> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().app_config(uid, app_id))
    }

    /// Per-app unfocus relock delays for the session agent. Apps with the
    /// feature off are left out.
    async fn relock_seconds(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<Vec<(String, u64)>> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().relock_seconds(uid))
    }

    /// Apps whose notifications the session agent hides, with `true` when the
    /// hiding ignores window visibility. Apps with hiding off are left out.
    async fn notification_hiding(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<Vec<(String, bool)>> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().notification_hiding(uid))
    }

    async fn disable_notification_hiding(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<()> {
        let uid = self.caller_uid(conn, &hdr).await?;
        let sender = hdr
            .sender()
            .ok_or_else(|| zbus::fdo::Error::Failed("no sender".into()))?
            .to_string();
        self.change(uid, "", Change::DisableNotificationHiding, sender)
            .await
    }

    /// Global grace period, whether the screen lock drops tickets, and the
    /// wait limit for the settings window.
    async fn global_config(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<(u64, bool, u64)> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().global_config(uid))
    }

    /// Whether the effective grace policy for `app_id` (or the global default
    /// when `app_id` is empty) keeps tickets valid until locked.
    async fn grace_until_lock(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<bool> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if !app_id.is_empty() && !valid_app_id(app_id) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "invalid app id {app_id:?}"
            )));
        }
        Ok(self.state.lock().unwrap().grace_until_lock(uid, app_id))
    }

    /// Whether authenticating any protected app also grants tickets for every
    /// other protected app whose grace period is non-zero.
    async fn unlock_all_on_auth(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<bool> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().unlock_all_on_auth(uid))
    }

    /// Whether a global lock clears the clipboard and Klipper history. The
    /// agent reads this after `GlobalLocked`, because it runs on the user's
    /// session bus while shisad runs as root.
    async fn clear_clipboard_on_lock(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<bool> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().clear_clipboard_on_lock(uid))
    }

    /// Whether KDE and GTK recording of recent files and locations is
    /// disabled. The settings window asks, then tells the agent to apply it.
    async fn disable_recent_files(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<bool> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().disable_recent_files(uid))
    }

    /// Current `pam_faillock` lockout state for `shisa-lock`. Runs on the
    /// blocking worker pool because reading `/etc/security/faillock.conf` and
    /// `/var/run/faillock/shisa-lock` touches the filesystem.
    async fn faillock_status(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<FaillockRow> {
        let uid = self.caller_uid(conn, &hdr).await?;
        self.blocking(uid, || crate::faillock::read_admin_status().into_row())
            .await
    }

    /// The generation a settings window records around its signal
    /// subscription and registration. A lock in that gap has no registered
    /// destination to signal, but changes the generation.
    async fn settings_generation(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<u64> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().settings_revocation(uid))
    }

    /// Mark an app as protected or not. The change only happens after the
    /// user authenticated (docs/subsystems/configuration.md), which the event loop arranges.
    async fn set_protected(
        &self,
        app_id: &str,
        on: bool,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<()> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if !valid_app_id(app_id) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "invalid app id {app_id:?}"
            )));
        }
        let sender = hdr
            .sender()
            .ok_or_else(|| zbus::fdo::Error::Failed("no sender".into()))?
            .to_string();
        self.change(uid, app_id, Change::Protected(on), sender)
            .await
    }

    /// Change one option. An empty app id addresses the user's global
    /// settings. Supported keys: grace_seconds, grace_until_lock,
    /// unlock_all_on_auth, autostart, paths, relock_after_unfocus_seconds,
    /// notification_hiding, clear_on_screen_lock, clear_clipboard_on_lock,
    /// disable_recent_files, prompt_timeout_seconds.
    /// `notification_hiding`
    /// takes "off", "with_windows", or "always" and writes both stored flags.
    async fn set_option(
        &self,
        app_id: &str,
        key: &str,
        value: zbus::zvariant::Value<'_>,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<()> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if !app_id.is_empty() && !valid_app_id(app_id) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "invalid app id {app_id:?}"
            )));
        }
        // An empty app id means the global settings, so the key has to match:
        // otherwise the authentication box would name one app while the change
        // lands in the global section (docs/subsystems/configuration.md).
        let global_only = matches!(
            key,
            "unlock_all_on_auth"
                | "clear_on_screen_lock"
                | "clear_clipboard_on_lock"
                | "disable_recent_files"
                | "prompt_timeout_seconds"
        );
        let app_only = matches!(
            key,
            "autostart" | "paths" | "relock_after_unfocus_seconds" | "notification_hiding"
        );
        if (app_id.is_empty() && app_only) || (!app_id.is_empty() && global_only) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "option {key} does not apply to {}",
                if app_id.is_empty() {
                    "the global settings"
                } else {
                    "an application"
                }
            )));
        }
        let change = parse_option(key, &value)?;
        crate::load::check_range(&change).map_err(zbus::fdo::Error::InvalidArgs)?;
        // An option of an app the user does not protect would fail after the
        // authentication. Refuse it before the box names an app that cannot
        // take the change.
        if !app_id.is_empty() && !self.state.lock().unwrap().is_protected(uid, app_id) {
            return Err(zbus::fdo::Error::Failed(format!(
                "{app_id} is not protected"
            )));
        }
        let sender = hdr
            .sender()
            .ok_or_else(|| zbus::fdo::Error::Failed("no sender".into()))?
            .to_string();
        self.change(uid, app_id, change, sender).await
    }

    async fn register_agent(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<()> {
        let uid = self.caller_uid(conn, &hdr).await?;
        let sender = hdr
            .sender()
            .ok_or_else(|| zbus::fdo::Error::Failed("no sender".into()))?
            .to_string();
        self.agents.lock().unwrap().insert(uid, sender);
        debug!(uid, "agent registered");
        Ok(())
    }

    /// Register this connection as a settings window. A global lock or screen
    /// lock sends `SettingsLocked` here so the window can exit and end
    /// polkit's process-keyed retained authorization.
    async fn register_settings(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<()> {
        let uid = self.caller_uid(conn, &hdr).await?;
        let sender = hdr
            .sender()
            .ok_or_else(|| zbus::fdo::Error::Failed("no sender".into()))?
            .to_string();
        let known = self.settings.lock().unwrap().senders(uid);
        let mut disconnected = HashSet::new();
        for name in known {
            if name_has_owner(conn, &name).await == Some(false) {
                disconnected.insert(name);
            }
        }
        let _commit = self.commit.lock().unwrap();
        let mut settings = self.settings.lock().unwrap();
        settings.prune(uid, &disconnected);
        if !settings.register(uid, sender) {
            return Err(zbus::fdo::Error::Failed(
                "too many registered settings windows".into(),
            ));
        }
        debug!(uid, "settings window registered");
        Ok(())
    }
}

impl ManagerIface {
    /// Run filesystem and NSS work off the zbus executor thread. A method
    /// that blocks there also holds up the reply for every other call on the
    /// connection, including the `caller_uid` lookup. The slot bounds how
    /// many workers one user can hold.
    async fn blocking<T: Send + 'static>(
        &self,
        uid: u32,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> zbus::fdo::Result<T> {
        let slot = Slot::acquire(self.limits.clone(), uid)
            .ok_or_else(|| zbus::fdo::Error::Failed("too many requests".into()))?;
        let (tx, rx) = oneshot::channel();
        self.workers
            .run(Box::new(move || {
                let _slot = slot;
                let _ = tx.send(work());
            }))
            .map_err(zbus::fdo::Error::Failed)?;
        rx.await
            .map_err(|_| zbus::fdo::Error::Failed("worker exited".into()))
    }

    fn refresh_installed(&self, uid: u32) {
        let Some(slot) = Slot::acquire(self.limits.clone(), uid) else {
            clear_installed_refresh(&self.installed, uid);
            return;
        };
        let installed = self.installed.clone();
        let resolved = self.resolved.clone();
        if self
            .workers
            .run(Box::new(move || {
                let _slot = slot;
                let _ = rebuild_installed(&installed, &resolved, uid);
            }))
            .is_err()
        {
            clear_installed_refresh(&self.installed, uid);
        }
    }

    fn refresh_resolved(&self, uid: u32, app_id: String) {
        let Some(slot) = Slot::acquire(self.limits.clone(), uid) else {
            clear_resolved_refresh(&self.resolved, uid);
            return;
        };
        let installed = self.installed.clone();
        let resolved = self.resolved.clone();
        if self
            .workers
            .run(Box::new(move || {
                let _slot = slot;
                let _ = rebuild_resolved(&installed, &resolved, uid, &app_id);
            }))
            .is_err()
        {
            clear_resolved_refresh(&self.resolved, uid);
        }
    }

    /// The body of `Unlock` and `UnlockIfCurrent`. A pinned request carries
    /// the lock generations its caller read before it decided to
    /// authenticate, and is refused when those are no longer current. Both
    /// paths capture the generation under the mutex a lock takes, before the
    /// request can wait, so a lock that starts after this point makes the
    /// answer fail at commit time instead of leaving a ticket the user
    /// already revoked.
    async fn authenticate(
        &self,
        app_id: &str,
        pin: Option<(u64, u64)>,
        hdr: Header<'_>,
        conn: &AsyncConnection,
    ) -> zbus::fdo::Result<()> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if !valid_app_id(app_id) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "invalid app id {app_id:?}"
            )));
        }
        if !self.state.lock().unwrap().is_protected(uid, app_id) {
            return Err(zbus::fdo::Error::Failed(format!(
                "{app_id} is not protected"
            )));
        }
        let sender = hdr
            .sender()
            .ok_or_else(|| zbus::fdo::Error::Failed("no sender".into()))?
            .to_string();
        let revocation = {
            let _commit = self.commit.lock().unwrap();
            let current = self.state.lock().unwrap().revocation(uid, app_id);
            if pin.is_some_and(|seen| seen != current) {
                return Err(zbus::fdo::Error::Failed(
                    "locked before the authorization started".into(),
                ));
            }
            current
        };
        self.prompt(uid, sender, app_id, POLKIT_LAUNCH, revocation)
            .await
    }

    async fn prompt(
        &self,
        uid: u32,
        sender: String,
        app_id: &str,
        action: &'static str,
        revocation: (u64, u64),
    ) -> zbus::fdo::Result<()> {
        let id = self.events.next_id();
        let (tx, rx) = oneshot::channel();
        if !register_waiter(&self.waiting, id, uid, tx) {
            return Err(zbus::fdo::Error::Failed(
                "too many pending authentication requests".into(),
            ));
        }
        self.events.push(Event::UnlockRequest {
            id,
            uid,
            action,
            app: app_id.to_string(),
            sender,
            revocation,
        });
        match rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(message)) => Err(zbus::fdo::Error::Failed(message)),
            Err(_) => Err(zbus::fdo::Error::Failed("request dropped".into())),
        }
    }

    /// Hand the change to the event loop and wait for the result. The loop
    /// asks the agent to authenticate this one change and then writes the
    /// configuration.
    async fn change(
        &self,
        uid: u32,
        app: &str,
        change: Change,
        sender: String,
    ) -> zbus::fdo::Result<()> {
        // A lock invalidated this window's retained decision. Refuse the
        // change even if polkit would still answer from it, so a window that
        // missed the signal cannot change protection after the hand-over.
        // The lock generation is read under the same mutex a lock takes, so
        // a lock that starts after this point makes the answer fail at
        // commit time instead of applying a change the user revoked.
        let (revocation, settings_revocation) = {
            let _commit = self.commit.lock().unwrap();
            if self.settings.lock().unwrap().is_locked(uid, &sender) {
                return Err(zbus::fdo::Error::Failed(
                    "settings locked, reopen Shisa Settings".into(),
                ));
            }
            let state = self.state.lock().unwrap();
            (state.revocation(uid, app), state.settings_revocation(uid))
        };
        let id = self.events.next_id();
        let (tx, rx) = oneshot::channel();
        if !register_waiter(&self.waiting, id, uid, tx) {
            return Err(zbus::fdo::Error::Failed(
                "too many pending authentication requests".into(),
            ));
        }
        let request = Event::ChangeRequest {
            id,
            uid,
            app: app.to_string(),
            change,
            sender,
            revocation,
            settings_revocation,
        };
        self.events.push(request);
        match rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(message)) => Err(zbus::fdo::Error::Failed(message)),
            Err(_) => Err(zbus::fdo::Error::Failed("request dropped".into())),
        }
    }
}

fn stamp_current(stamp: &shisa_core::desktop::DesktopStamp, checked: &mut Instant) -> bool {
    if checked.elapsed() >= STAMP_REVALIDATE {
        if !stamp.matches() {
            return false;
        }
        *checked = Instant::now();
    }
    true
}

fn fresh(built: Instant) -> bool {
    built.elapsed() < DESKTOP_CACHE_AGE
}

struct Lookup<T> {
    value: T,
    refresh: bool,
}

fn lookup_installed(cache: &InstalledCache, uid: u32) -> Option<Lookup<Arc<Vec<InstalledRow>>>> {
    let mut cache = cache.lock().unwrap();
    let entry = cache.get_mut(&uid)?;
    if !stamp_current(&entry.stamp, &mut entry.checked) {
        return None;
    }
    let refresh = !fresh(entry.built) && !entry.refreshing;
    if refresh {
        entry.refreshing = true;
    }
    Some(Lookup {
        value: entry.rows.clone(),
        refresh,
    })
}

fn clear_installed_refresh(cache: &InstalledCache, uid: u32) {
    if let Some(entry) = cache.lock().unwrap().get_mut(&uid) {
        entry.refreshing = false;
    }
}

fn store_installed(
    cache: &InstalledCache,
    uid: u32,
    stamp: shisa_core::desktop::DesktopStamp,
    rows: Arc<Vec<InstalledRow>>,
    now: Instant,
) {
    let mut cache = cache.lock().unwrap();
    if cache.len() >= CACHE_USERS && !cache.contains_key(&uid) {
        cache.retain(|_, entry| entry.built.elapsed() < DESKTOP_CACHE_AGE);
        if cache.len() >= CACHE_USERS {
            cache.clear();
        }
    }
    cache.insert(
        uid,
        InstalledSnapshot {
            stamp,
            built: now,
            checked: now,
            refreshing: false,
            rows,
        },
    );
}

fn store_resolved(
    cache: &ResolvedCache,
    uid: u32,
    stamp: shisa_core::desktop::DesktopStamp,
    env: Arc<shisa_core::desktop::Env>,
    index: Arc<shisa_core::desktop::Index>,
    apps: HashMap<String, ResolvedRow>,
    now: Instant,
) {
    let mut cache = cache.lock().unwrap();
    if cache.len() >= CACHE_USERS && !cache.contains_key(&uid) {
        cache.retain(|_, entry| entry.built.elapsed() < DESKTOP_CACHE_AGE);
        if cache.len() >= CACHE_USERS {
            cache.clear();
        }
    }
    cache.insert(
        uid,
        ResolvedSnapshot {
            stamp,
            built: now,
            checked: now,
            refreshing: false,
            env,
            index,
            apps,
        },
    );
}

struct DesktopSnapshot {
    stamp: shisa_core::desktop::DesktopStamp,
    rows: Arc<Vec<InstalledRow>>,
    env: Arc<shisa_core::desktop::Env>,
    index: Arc<shisa_core::desktop::Index>,
}

fn scan_desktop_snapshot(uid: u32) -> Option<DesktopSnapshot> {
    let env = shisa_core::desktop::Env::for_user(uid)?;
    // Capture before scanning: a change during the scan leaves an old stamp,
    // so the next request rebuilds instead of keeping stale rows.
    let stamp = shisa_core::desktop::DesktopStamp::capture(&env);
    let (index, apps) = shisa_core::desktop::Index::scan_with_installed(&env);
    let rows = Arc::new(
        apps.into_iter()
            .map(|app| (app.id, app.name, app.icon))
            .collect(),
    );
    Some(DesktopSnapshot {
        stamp,
        rows,
        env: Arc::new(env),
        index: Arc::new(index),
    })
}

fn rebuild_installed(
    installed: &InstalledCache,
    resolved: &ResolvedCache,
    uid: u32,
) -> Result<Arc<Vec<InstalledRow>>, String> {
    let Some(snapshot) = scan_desktop_snapshot(uid) else {
        installed.lock().unwrap().remove(&uid);
        resolved.lock().unwrap().remove(&uid);
        return Err("no home directory".to_string());
    };
    let now = Instant::now();
    store_installed(
        installed,
        uid,
        snapshot.stamp.clone(),
        snapshot.rows.clone(),
        now,
    );
    store_resolved(
        resolved,
        uid,
        snapshot.stamp,
        snapshot.env,
        snapshot.index,
        HashMap::new(),
        now,
    );
    Ok(snapshot.rows)
}

fn fill_installed(
    installed: &InstalledCache,
    resolved: &ResolvedCache,
    uid: u32,
) -> Result<Arc<Vec<InstalledRow>>, String> {
    if let Some(hit) = lookup_installed(installed, uid)
        && !hit.refresh
    {
        return Ok(hit.value);
    }
    rebuild_installed(installed, resolved, uid)
}

fn lookup_resolved(cache: &ResolvedCache, uid: u32, app_id: &str) -> Option<Lookup<ResolvedRow>> {
    let mut cache = cache.lock().unwrap();
    let entry = cache.get_mut(&uid)?;
    if !stamp_current(&entry.stamp, &mut entry.checked) {
        return None;
    }
    let value = entry.apps.get(app_id)?.clone();
    let refresh = !fresh(entry.built) && !entry.refreshing;
    if refresh {
        entry.refreshing = true;
    }
    Some(Lookup { value, refresh })
}

fn clear_resolved_refresh(cache: &ResolvedCache, uid: u32) {
    if let Some(entry) = cache.lock().unwrap().get_mut(&uid) {
        entry.refreshing = false;
    }
}

fn resolve_row(
    installed: &InstalledCache,
    cache: &ResolvedCache,
    uid: u32,
    app_id: &str,
) -> (Result<ResolvedRow, String>, Option<String>) {
    let cached = {
        let mut cache = cache.lock().unwrap();
        cache.get_mut(&uid).and_then(|entry| {
            if !stamp_current(&entry.stamp, &mut entry.checked) {
                return None;
            }
            let row = entry.apps.get(app_id)?.clone();
            let refresh = !fresh(entry.built) && !entry.refreshing;
            if refresh {
                entry.refreshing = true;
            }
            Some((row, refresh))
        })
    };
    if let Some((row, refresh)) = cached {
        return (Ok(row), refresh.then(|| app_id.to_string()));
    }
    let base = {
        let mut cache = cache.lock().unwrap();
        cache.get_mut(&uid).and_then(|entry| {
            if !stamp_current(&entry.stamp, &mut entry.checked) {
                return None;
            }
            let stale = !fresh(entry.built);
            let refresh = stale && !entry.refreshing;
            if refresh {
                entry.refreshing = true;
            }
            Some((entry.env.clone(), entry.index.clone(), refresh))
        })
    };
    if let Some((env, index, refresh)) = base {
        let row = match resolved_row(&index, &env, app_id) {
            Ok(row) => row,
            Err(error) => return (Err(error), refresh.then(|| app_id.to_string())),
        };
        {
            let mut cache = cache.lock().unwrap();
            if let Some(entry) = cache.get_mut(&uid)
                && Arc::ptr_eq(&entry.index, &index)
            {
                if entry.apps.len() >= CACHE_APPS && !entry.apps.contains_key(app_id) {
                    entry.apps.clear();
                }
                entry.apps.insert(app_id.to_string(), row.clone());
            }
        }
        return (Ok(row), refresh.then(|| app_id.to_string()));
    }
    let Some(snapshot) = scan_desktop_snapshot(uid) else {
        installed.lock().unwrap().remove(&uid);
        cache.lock().unwrap().remove(&uid);
        return (Err("no home directory".to_string()), None);
    };
    let resolved = resolved_row(&snapshot.index, &snapshot.env, app_id);
    let now = Instant::now();
    store_installed(installed, uid, snapshot.stamp.clone(), snapshot.rows, now);
    let mut apps = HashMap::new();
    if let Ok(row) = &resolved {
        apps.insert(app_id.to_string(), row.clone());
    }
    store_resolved(
        cache,
        uid,
        snapshot.stamp,
        snapshot.env,
        snapshot.index,
        apps,
        now,
    );
    (resolved, None)
}

fn resolved_row(
    index: &shisa_core::desktop::Index,
    env: &shisa_core::desktop::Env,
    app_id: &str,
) -> Result<ResolvedRow, String> {
    let found =
        shisa_core::desktop::resolve_in(index, app_id, env).map_err(|error| error.to_string())?;
    let language = env.language();
    Ok((
        found
            .paths
            .iter()
            .map(|path| path.display().to_string())
            .collect(),
        found
            .notes
            .iter()
            .map(|note| note.message(language))
            .collect(),
    ))
}

fn rebuild_resolved(
    installed: &InstalledCache,
    cache: &ResolvedCache,
    uid: u32,
    app_id: &str,
) -> Result<(), String> {
    let Some(snapshot) = scan_desktop_snapshot(uid) else {
        installed.lock().unwrap().remove(&uid);
        cache.lock().unwrap().remove(&uid);
        return Err("no home directory".to_string());
    };
    let resolved = resolved_row(&snapshot.index, &snapshot.env, app_id);
    let now = Instant::now();
    store_installed(installed, uid, snapshot.stamp.clone(), snapshot.rows, now);
    let mut apps = HashMap::new();
    if let Ok(row) = &resolved {
        apps.insert(app_id.to_string(), row.clone());
    }
    // Store the fresh index even when the app itself is gone, so a later read
    // does not keep serving the stale row and retrying the same refresh.
    store_resolved(
        cache,
        uid,
        snapshot.stamp,
        snapshot.env,
        snapshot.index,
        apps,
        now,
    );
    resolved.map(|_| ())
}

fn parse_option(key: &str, value: &zbus::zvariant::Value<'_>) -> zbus::fdo::Result<Change> {
    use zbus::zvariant::Value;
    let invalid = || zbus::fdo::Error::InvalidArgs(format!("unsupported option {key}"));
    let seconds = |value: &Value<'_>| match value {
        Value::U64(v) => Some(*v),
        Value::U32(v) => Some(*v as u64),
        Value::I64(v) if *v >= 0 => Some(*v as u64),
        _ => None,
    };
    match key {
        "grace_seconds" => seconds(value).map(Change::Grace).ok_or_else(invalid),
        "grace_until_lock" => match value {
            Value::Bool(on) => Ok(Change::GraceUntilLock(*on)),
            _ => Err(invalid()),
        },
        "unlock_all_on_auth" => match value {
            Value::Bool(on) => Ok(Change::UnlockAllOnAuth(*on)),
            _ => Err(invalid()),
        },
        "prompt_timeout_seconds" => seconds(value)
            .map(Change::PromptTimeout)
            .ok_or_else(invalid),
        "autostart" => match value {
            Value::Bool(on) => Ok(Change::Autostart(*on)),
            Value::Str(s) => match s.as_str() {
                "allow" => Ok(Change::Autostart(true)),
                "prompt" => Ok(Change::Autostart(false)),
                _ => Err(invalid()),
            },
            _ => Err(invalid()),
        },
        "relock_after_unfocus_seconds" => seconds(value).map(Change::Relock).ok_or_else(invalid),
        "clear_on_screen_lock" => match value {
            Value::Bool(on) => Ok(Change::ClearOnLock(*on)),
            _ => Err(invalid()),
        },
        "clear_clipboard_on_lock" => match value {
            Value::Bool(on) => Ok(Change::ClearClipboardOnLock(*on)),
            _ => Err(invalid()),
        },
        "disable_recent_files" => match value {
            Value::Bool(on) => Ok(Change::DisableRecentFiles(*on)),
            _ => Err(invalid()),
        },
        "notification_hiding" => match value {
            Value::Str(mode) => match mode.as_str() {
                "off" => Ok(Change::NotificationHiding(NotificationHidingMode::Off)),
                "with_windows" => Ok(Change::NotificationHiding(
                    NotificationHidingMode::WithWindows,
                )),
                "always" => Ok(Change::NotificationHiding(NotificationHidingMode::Always)),
                _ => Err(invalid()),
            },
            _ => Err(invalid()),
        },
        "paths" => {
            let Value::Array(array) = value else {
                return Err(invalid());
            };
            if array.len() > MAX_PROTECTED_PATHS {
                return Err(zbus::fdo::Error::InvalidArgs(format!(
                    "at most {MAX_PROTECTED_PATHS} protected paths"
                )));
            }
            let mut paths = Vec::new();
            for item in array.iter() {
                let Ok(path) = item.downcast_ref::<&str>() else {
                    return Err(invalid());
                };
                paths.push(std::path::PathBuf::from(path));
            }
            Ok(Change::Paths(paths))
        }
        _ => Err(invalid()),
    }
}

async fn state_changed(conn: &AsyncConnection, agent: &str, app: String, unlocked: bool) {
    let sent = conn
        .emit_signal(
            Some(agent),
            OBJECT_PATH,
            INTERFACE,
            "StateChanged",
            &(app, unlocked),
        )
        .await;
    if let Err(e) = sent {
        debug!("StateChanged: {e}");
    }
}

impl ManagerIface {
    /// The uid behind a bus connection, remembered by the connection's unique
    /// name. The bus alone decides the uid, so the caller cannot claim to be
    /// someone else.
    async fn caller_uid(&self, conn: &AsyncConnection, hdr: &Header<'_>) -> zbus::fdo::Result<u32> {
        let sender = hdr
            .sender()
            .ok_or_else(|| zbus::fdo::Error::Failed("no sender".into()))?
            .to_string();
        if let Some(uid) = self.uids.lock().unwrap().get(&sender).copied() {
            return Ok(uid);
        }
        let uid = caller_uid(conn, hdr).await?;
        let mut uids = self.uids.lock().unwrap();
        if uids.len() >= UID_CACHE_CAP && !uids.contains_key(&sender) {
            uids.clear();
        }
        uids.insert(sender, uid);
        Ok(uid)
    }
}

/// The uid behind a bus connection. The bus alone decides this, so the caller
/// cannot claim to be someone else.
async fn caller_uid(conn: &AsyncConnection, hdr: &Header<'_>) -> zbus::fdo::Result<u32> {
    let sender = hdr
        .sender()
        .ok_or_else(|| zbus::fdo::Error::Failed("no sender".into()))?;
    let reply = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetConnectionUnixUser",
            &(sender.as_str(),),
        )
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
    reply
        .body()
        .deserialize::<u32>()
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
}

async fn name_has_owner(conn: &AsyncConnection, name: &str) -> Option<bool> {
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &(name,),
    )
    .await
    .ok()
    .and_then(|reply| reply.body().deserialize::<bool>().ok())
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

    #[test]
    fn disable_recent_files_option_parses_a_boolean() {
        let value = zbus::zvariant::Value::from(true);
        assert_eq!(
            parse_option("disable_recent_files", &value).unwrap(),
            Change::DisableRecentFiles(true)
        );
        let value = zbus::zvariant::Value::from(1u64);
        assert!(parse_option("disable_recent_files", &value).is_err());
    }

    #[test]
    fn grace_until_lock_and_unlock_all_options_parse_booleans() {
        let on = zbus::zvariant::Value::from(true);
        assert_eq!(
            parse_option("grace_until_lock", &on).unwrap(),
            Change::GraceUntilLock(true)
        );
        assert_eq!(
            parse_option("unlock_all_on_auth", &on).unwrap(),
            Change::UnlockAllOnAuth(true)
        );
        let wrong = zbus::zvariant::Value::from(1u64);
        assert!(parse_option("grace_until_lock", &wrong).is_err());
        assert!(parse_option("unlock_all_on_auth", &wrong).is_err());
    }

    #[test]
    fn names_match_the_design() {
        assert_eq!(BUS_NAME, "io.github.RiverOnVenus.Shisa");
        assert_eq!(OBJECT_PATH, "/io/github/RiverOnVenus/Shisa/Manager");
    }

    #[test]
    fn settings_registration_keeps_locked_clients_in_the_capacity_limit() {
        let mut clients = SettingsClients::default();
        for index in 0..MAX_SETTINGS_CLIENTS {
            assert!(clients.register(1, format!(":1.{index}")));
        }
        assert!(!clients.register(1, ":1.extra".into()));

        let locked = clients.invalidate(1);
        assert_eq!(locked.len(), MAX_SETTINGS_CLIENTS);
        for index in 0..MAX_SETTINGS_CLIENTS {
            assert!(clients.is_locked(1, &format!(":1.{index}")));
        }

        assert!(clients.register(1, ":1.0".into()));
        assert!(clients.is_locked(1, ":1.0"));
        assert!(!clients.register(1, ":2.new".into()));
        clients.prune(1, &HashSet::from([":1.0".into()]));
        assert!(clients.register(1, ":2.new".into()));
    }

    #[test]
    fn settings_pruning_preserves_new_registrations() {
        let mut clients = SettingsClients::default();
        assert!(clients.register(1, ":1.old".into()));
        assert_eq!(clients.senders(1), vec![":1.old"]);
        assert!(clients.register(1, ":1.current".into()));
        clients.prune(1, &HashSet::from([":1.old".into()]));
        assert_eq!(clients.senders(1), vec![":1.current"]);
    }
}
