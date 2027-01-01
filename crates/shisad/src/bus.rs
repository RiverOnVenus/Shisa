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
use crate::diag::Diag;
use crate::events::{Event, Events};
use crate::folders;
use crate::policy::State;
use shisa_core::dbus::{BUS_NAME, INTERFACE, OBJECT_PATH};
use shisa_core::error::{ErrorCode, ShisaError, ShisaResult};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;
use tracing::{debug, error, info};
use zbus::Connection as AsyncConnection;
use zbus::blocking::Connection;
use zbus::message::Header;

mod clients;
mod desktop_cache;
mod iface;
mod workers;

pub use clients::SettingsClients;
pub use workers::{MAX_WAITING_AUTH, MAX_WAITING_AUTH_PER_USER};

use iface::ManagerIface;
use workers::{Waiting, take_waiter};

pub type Shared = Arc<Mutex<State>>;
static FOLDER_COMMIT: Mutex<()> = Mutex::new(());

fn lock_folders(folders: &folders::Client, uid: u32) -> ShisaResult<()> {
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
    ChangeDone { id: u64, result: ShisaResult<()> },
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

/// The uid behind a bus connection. The bus alone decides this, so the caller
/// cannot claim to be someone else.
async fn caller_uid(conn: &AsyncConnection, hdr: &Header<'_>) -> ShisaResult<u32> {
    let sender = hdr
        .sender()
        .ok_or_else(|| ShisaError::from_code(ErrorCode::NoSender))?;
    let reply = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetConnectionUnixUser",
            &(sender.as_str(),),
        )
        .await
        .map_err(|e| ShisaError::new(ErrorCode::DbusFailed, e.to_string()))?;
    reply
        .body()
        .deserialize::<u32>()
        .map_err(|e| ShisaError::new(ErrorCode::DbusFailed, e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_the_design() {
        assert_eq!(BUS_NAME, "io.github.RiverOnVenus.Shisa");
        assert_eq!(OBJECT_PATH, "/io/github/RiverOnVenus/Shisa/Manager");
    }
}
