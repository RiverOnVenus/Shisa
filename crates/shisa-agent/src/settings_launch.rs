//! Launching and activating `shisa-settings` from the session agent.

use shisa_core::commands::{self, Tool};
use shisa_core::dbus::{SETTINGS_BUS_NAME, SETTINGS_INTERFACE, SETTINGS_PATH, service_absent};
use std::env;
use std::process::{Child, Command};
use std::time::Duration;
use tracing::{debug, error, info};
use zbus::blocking::{Connection, Proxy};

const DISPLAY_ENV_KEYS: [&str; 3] = ["WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY"];
const SETTINGS_ACTIVATE_TIMEOUT: Duration = Duration::from_secs(1);

/// Copy only display variables the agent lacks, skipping the systemd user
/// manager query entirely when every display variable is already present.
pub(crate) fn missing_display_env(
    present: impl Fn(&str) -> bool,
    read_manager: impl FnOnce() -> Vec<String>,
) -> Vec<(String, String)> {
    if DISPLAY_ENV_KEYS.iter().all(|key| present(key)) {
        return Vec::new();
    }
    select_display_vars(read_manager(), present)
}

/// The display variables the systemd user manager knows about and this
/// process lacks.
fn display_env_with(session: Option<&Connection>) -> Vec<(String, String)> {
    missing_display_env(
        |key| env::var_os(key).is_some(),
        || manager_environment_on(session),
    )
}

/// The whole environment the session's systemd user manager exports.
#[cfg(test)]
pub(crate) fn manager_environment() -> Vec<String> {
    manager_environment_on(None)
}

fn manager_environment_on(session: Option<&Connection>) -> Vec<String> {
    let owned;
    let connection = match session {
        Some(conn) => conn,
        None => {
            let Ok(conn) = Connection::session() else {
                return Vec::new();
            };
            owned = conn;
            &owned
        }
    };
    let Ok(manager) = Proxy::new(
        connection,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    ) else {
        return Vec::new();
    };
    manager
        .get_property::<Vec<String>>("Environment")
        .unwrap_or_default()
}

/// Keep the manager's display variables that `present` does not already
/// report.
pub(crate) fn select_display_vars(
    variables: Vec<String>,
    present: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    variables
        .into_iter()
        .filter_map(|entry| {
            entry
                .split_once('=')
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
        })
        .filter(|(key, _)| DISPLAY_ENV_KEYS.contains(&key.as_str()) && !present(key))
        .collect()
}

fn settings_session_connection() -> zbus::Result<Connection> {
    zbus::blocking::connection::Builder::session()?
        .method_timeout(SETTINGS_ACTIVATE_TIMEOUT)
        .build()
}

/// Reuses one session-bus connection on the auxiliary worker for activating an
/// already resident settings process, querying missing display variables, and
/// reaping spawned `systemd-run` launchers without per-launch reaper threads.
#[derive(Default)]
pub(crate) struct SettingsClient {
    conn: Option<Connection>,
    children: Vec<Child>,
}

impl SettingsClient {
    fn connection(&mut self) -> Option<&Connection> {
        if self.conn.is_none() {
            self.conn = settings_session_connection().ok();
        }
        self.conn.as_ref()
    }

    fn activate_existing(&mut self, restore: bool) -> bool {
        let Some(connection) = self.connection() else {
            return false;
        };
        match connection.call_method(
            Some(SETTINGS_BUS_NAME),
            SETTINGS_PATH,
            Some(SETTINGS_INTERFACE),
            "Activate",
            &(restore,),
        ) {
            Ok(_) => true,
            Err(error) => {
                if !service_absent(&error) {
                    self.conn = None;
                }
                false
            }
        }
    }

    pub(crate) fn has_children(&self) -> bool {
        !self.children.is_empty()
    }

    pub(crate) fn reap_children(&mut self) {
        self.children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    /// Open or activate `shisa-settings`. Returns `true` when the coordinator
    /// should schedule KWin window activation retries (`!restore`).
    pub(crate) fn open(&mut self, restore: bool) -> bool {
        self.reap_children();
        if self.activate_existing(restore) {
            info!("settings activated");
            return !restore;
        }
        let bin = settings_binary();
        let missing = display_env_with(self.connection());
        if !missing.is_empty() {
            debug!(
                keys = missing.len(),
                "settings: display env from the user manager"
            );
        }
        let args: &[&str] = if restore { &["--restore-windows"] } else { &[] };
        match spawn_settings_process(&bin, args, missing) {
            Ok(child) => {
                info!("settings opened");
                self.children.push(child);
                !restore
            }
            Err(e) => {
                error!("settings: {e}");
                false
            }
        }
    }
}

/// Resolve `shisa-settings` from trusted system directories (or
/// `SHISA_SETTINGS_BIN` during development) so a user-writable directory
/// earlier in PATH cannot supply the launcher.
fn settings_binary() -> std::path::PathBuf {
    commands::resolve_or_default(Tool::ShisaSettings)
}

fn spawn_settings_process(
    bin: &std::path::Path,
    extra_args: &[&str],
    missing: Vec<(String, String)>,
) -> std::io::Result<Child> {
    // The agent's user unit is a cgroup. Stopping or restarting it would kill
    // every process in that group, including an open settings window. A
    // transient scope gives the window its own lifetime, so the user can
    // keep reading the health line while the agent is down.
    let mut settings = Command::new(commands::resolve_or_default(Tool::SystemdRun));
    settings
        .args(["--user", "--scope", "--collect", "--quiet", "--"])
        .arg(bin)
        .args(extra_args)
        .envs(missing);
    settings.spawn()
}
