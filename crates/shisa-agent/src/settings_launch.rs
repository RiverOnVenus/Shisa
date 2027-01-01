//! Launching and activating `shisa-settings` from the session agent.

use crate::window::SharedBackend;
use shisa_core::dbus::{
    BUS_NAME, SETTINGS_BUS_NAME, SETTINGS_INTERFACE, SETTINGS_PATH, service_absent,
};
use std::env;
use std::process::Command;
use std::thread;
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
///
/// A user unit can start before the compositor exports `WAYLAND_DISPLAY` or
/// `DISPLAY` to the manager, so the agent's own environment may not have
/// them. The GPUI settings window cannot open without one, so the missing
/// values are copied from the manager onto the child.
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

/// Reuses one session-bus connection on the action thread for activating an
/// already resident settings process and querying missing display variables.
#[derive(Default)]
pub(crate) struct SettingsClient(Option<Connection>);

impl SettingsClient {
    fn connection(&mut self) -> Option<&Connection> {
        if self.0.is_none() {
            self.0 = settings_session_connection().ok();
        }
        self.0.as_ref()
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
                    self.0 = None;
                }
                false
            }
        }
    }
}

/// The absolute settings path keeps a user-writable directory earlier in PATH
/// from supplying the launcher. `SHISA_SETTINGS_BIN` overrides it for
/// development. Arch, Fedora, and Debian install the settings binary and
/// systemd-run at these paths.
fn settings_binary() -> std::path::PathBuf {
    env::var_os("SHISA_SETTINGS_BIN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/usr/bin/shisa-settings".into())
}

fn spawn_settings_process(
    bin: &std::path::Path,
    extra_args: &[&str],
    missing: Vec<(String, String)>,
) -> std::io::Result<std::process::Child> {
    // The agent's user unit is a cgroup. Stopping or restarting it would kill
    // every process in that group, including an open settings window. A
    // transient scope gives the window its own lifetime, so the user can
    // keep reading the health line while the agent is down.
    let mut settings = Command::new("/usr/bin/systemd-run");
    settings
        .args(["--user", "--scope", "--collect", "--quiet", "--"])
        .arg(bin)
        .args(extra_args)
        .envs(missing);
    settings.spawn()
}

/// The tray brings an already open settings window forward. Wayland ignores
/// the toolkit's focus request without an activation token, so ask the
/// backend for it, the same way it restores an app. Two tries cover a window
/// that is still being created.
fn raise_settings(backend: &SharedBackend) {
    let backend = backend.clone();
    thread::spawn(move || {
        for delay in [Duration::from_millis(300), Duration::from_millis(900)] {
            thread::sleep(delay);
            if let Some(backend) = backend.lock().unwrap().as_mut() {
                backend.activate(BUS_NAME);
            }
        }
    });
}

pub(crate) fn open_settings(
    backend: &SharedBackend,
    settings_client: &mut SettingsClient,
    restore: bool,
) {
    if settings_client.activate_existing(restore) {
        info!("settings activated");
        if !restore {
            raise_settings(backend);
        }
        return;
    }
    let bin = settings_binary();
    let missing = display_env_with(settings_client.connection());
    if !missing.is_empty() {
        debug!(
            keys = missing.len(),
            "settings: display env from the user manager"
        );
    }
    let args: &[&str] = if restore { &["--restore-windows"] } else { &[] };
    match spawn_settings_process(&bin, args, missing) {
        // The agent outlives every settings process, so each launch that
        // nobody waits for stays a zombie. A second instance exits at once
        // after forwarding activation over D-Bus, so the count grows quickly.
        Ok(child) => {
            info!("settings opened");
            if !restore {
                raise_settings(backend);
            }
            thread::spawn(move || {
                let mut child = child;
                let _ = child.wait();
            });
        }
        Err(e) => error!("settings: {e}"),
    }
}
