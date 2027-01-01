//! Names, structured types, and proxy interfaces shared by shisad and the
//! user-side tools.
//!
//! shisad owns the name on the system bus. The agent calls `RegisterAgent` so
//! state changes reach it, and the settings window calls `RegisterSettings` so
//! a lock can tell it to exit. `ListApps` and `Lock` act on the calling user
//! only, identified from the bus credentials.

use serde::{Deserialize, Serialize};
use zbus::zvariant::{DeserializeDict, OwnedValue, SerializeDict, Type, Value};

pub const BUS_NAME: &str = "io.github.RiverOnVenus.Shisa";
pub const OBJECT_PATH: &str = "/io/github/RiverOnVenus/Shisa/Manager";
pub const INTERFACE: &str = "io.github.RiverOnVenus.Shisa.Manager";
/// The session agent's window gate. The KWin script calls it on the session
/// bus, and the agent forwards protected window events to shisad.
pub const WINDOW_BUS_NAME: &str = "io.github.RiverOnVenus.Shisa.Window";
pub const WINDOW_PATH: &str = "/io/github/RiverOnVenus/Shisa/Window";
pub const WINDOW_INTERFACE: &str = "io.github.RiverOnVenus.Shisa.Window";
/// The single-instance settings process on the session bus.
pub const SETTINGS_BUS_NAME: &str = "io.github.RiverOnVenus.Shisa.Settings";
pub const SETTINGS_PATH: &str = "/io/github/RiverOnVenus/Shisa/Settings";
pub const SETTINGS_INTERFACE: &str = "io.github.RiverOnVenus.Shisa.Settings";
/// polkit actions, defined in io.github.<user>.Shisa.policy.
pub const POLKIT_LAUNCH: &str = "io.github.RiverOnVenus.Shisa.launch";
pub const POLKIT_CHANGE: &str = "io.github.RiverOnVenus.Shisa.change";
pub const POLKIT_FOLDER_UNLOCK: &str = "io.github.RiverOnVenus.Shisa.folder-unlock";
pub const POLKIT_FOLDER_PROTECT: &str = "io.github.RiverOnVenus.Shisa.folder-protect";
pub const POLKIT_FOLDER_REMOVE: &str = "io.github.RiverOnVenus.Shisa.folder-remove";

pub fn notify(message: &str, timeout_ms: i32, icon: &str) -> zbus::Result<u32> {
    let conn = zbus::blocking::connection::Builder::session()?
        .method_timeout(std::time::Duration::from_millis(750))
        .build()?;
    let proxy = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )?;
    let hints = std::collections::HashMap::<String, Value>::new();
    proxy.call(
        "Notify",
        &(
            "Shisa",
            0u32,
            icon,
            "Shisa",
            message,
            Vec::<String>::new(),
            hints,
            timeout_ms,
        ),
    )
}

/// The answering service is not on the bus. A timeout, a permission error,
/// or a method failure keeps its normal handling.
pub fn service_absent(error: &zbus::Error) -> bool {
    matches!(
        error,
        zbus::Error::MethodError(name, _, _) if matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.ServiceUnknown"
                | "org.freedesktop.DBus.Error.NameHasNoOwner"
        )
    )
}

/// One row of the application list: id, ticket state, configured paths and
/// the paths that were actually marked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct AppStatus {
    pub id: String,
    pub unlocked: bool,
    pub configured_paths: Vec<String>,
    pub effective_paths: Vec<String>,
}

/// One protected folder registration and its current state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct FolderStatus {
    pub path: String,
    pub state: String,
}

/// One installed application returned by `ListInstalled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct InstalledAppRow {
    pub id: String,
    pub name: String,
    pub icon: String,
}

/// Resolved protected paths and caveats for one installed application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ResolvedApp {
    pub paths: Vec<String>,
    pub caveats: Vec<String>,
}

/// Whether a ticket restored the window, and the user's and the app's lock
/// generations read in the same locked read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct UnhideResult {
    pub restored: bool,
    pub user_generation: u64,
    pub app_generation: u64,
}

/// One launch decision for the activity page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct LaunchDecision {
    pub id: u64,
    pub at_ms: i64,
    pub app_id: String,
    pub pid: i32,
    pub kind: String,
    pub deadline_ms: i64,
    pub resolved_ms: i64,
}

/// The caller's recent launch decisions (oldest first) and totals since daemon
/// startup.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct LaunchHistory {
    pub rows: Vec<LaunchDecision>,
    pub requests: u64,
    pub allowed: u64,
    pub denied: u64,
}

/// Refused launch decisions since the caller's last global lock.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct LockRefusalReport {
    pub generation: u64,
    pub count: u64,
    pub app_ids: Vec<String>,
}

/// The daemon's own numbers for the settings window's diagnostics card and
/// `shisa doctor`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct DaemonDiagnostics {
    pub version: String,
    pub started_ms: i64,
    pub reloaded_ms: i64,
    pub failed_ms: i64,
    pub apps: u64,
    pub marked: u64,
    pub config_path: String,
    pub admin_ready: bool,
    pub config_failed_ms: i64,
}

/// `pam_faillock` status for the app-lock account (`shisa-lock`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct FaillockInfo {
    pub known: bool,
    pub locked: bool,
    pub failures: u32,
    pub deny: u32,
    pub remaining_seconds: i64,
}

/// A lock's window report from the session agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct WindowLockReport {
    pub status: u8,
    pub generation: u64,
    pub matched: u64,
    pub hidden: u64,
    pub missed: Vec<(String, u32)>,
}

/// Atomic policy snapshot for the session agent, read under one policy lock.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct AgentSnapshot {
    pub protected_apps: Vec<String>,
    pub window_allowed: Vec<String>,
    pub relock_seconds: Vec<(String, u64)>,
    pub notification_hiding: Vec<(String, bool)>,
    pub clear_clipboard_on_lock: bool,
    pub disable_recent_files: bool,
    /// Milliseconds until the caller's earliest timed ticket expires.
    /// Negative means no timed ticket is active (no tickets or until-lock only).
    /// Zero means unknown or expiring immediately.
    pub next_ticket_expiry_ms: i64,
}

/// Caller's global settings snapshot, encoded as a D-Bus `a{sv}` dictionary so
/// future options add fields without adding new D-Bus methods.
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zvariant(signature = "dict")]
pub struct GlobalConfigSnapshot {
    pub grace_seconds: u64,
    pub grace_until_lock: bool,
    pub clear_on_screen_lock: bool,
    pub prompt_timeout_seconds: u64,
    pub unlock_all_on_auth: bool,
    pub clear_clipboard_on_lock: bool,
    pub disable_recent_files: bool,
}

/// Caller's effective per-app settings snapshot, encoded as a D-Bus `a{sv}`
/// dictionary.
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zvariant(signature = "dict")]
pub struct AppConfigSnapshot {
    pub grace_seconds: u64,
    pub grace_until_lock: bool,
    pub autostart: bool,
    pub protected: bool,
    pub relock_after_unfocus_seconds: u64,
    /// `"off"`, `"with_windows"`, or `"always"`.
    pub notification_hiding: String,
}

/// Typed option update for `Manager::SetOption` and `SettingsBackend::set_option`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptionChange {
    GraceSeconds(u64),
    GraceUntilLock(bool),
    UnlockAllOnAuth(bool),
    PromptTimeoutSeconds(u64),
    Autostart(bool),
    RelockAfterUnfocusSeconds(u64),
    ClearOnScreenLock(bool),
    ClearClipboardOnLock(bool),
    DisableRecentFiles(bool),
    NotificationHiding(String),
    Paths(Vec<String>),
}

impl OptionChange {
    pub const fn key(&self) -> &'static str {
        match self {
            Self::GraceSeconds(_) => "grace_seconds",
            Self::GraceUntilLock(_) => "grace_until_lock",
            Self::UnlockAllOnAuth(_) => "unlock_all_on_auth",
            Self::PromptTimeoutSeconds(_) => "prompt_timeout_seconds",
            Self::Autostart(_) => "autostart",
            Self::RelockAfterUnfocusSeconds(_) => "relock_after_unfocus_seconds",
            Self::ClearOnScreenLock(_) => "clear_on_screen_lock",
            Self::ClearClipboardOnLock(_) => "clear_clipboard_on_lock",
            Self::DisableRecentFiles(_) => "disable_recent_files",
            Self::NotificationHiding(_) => "notification_hiding",
            Self::Paths(_) => "paths",
        }
    }

    pub fn to_owned_value(&self) -> OwnedValue {
        match self {
            Self::GraceSeconds(v)
            | Self::PromptTimeoutSeconds(v)
            | Self::RelockAfterUnfocusSeconds(v) => Value::from(*v).try_into().unwrap(),
            Self::GraceUntilLock(v)
            | Self::UnlockAllOnAuth(v)
            | Self::Autostart(v)
            | Self::ClearOnScreenLock(v)
            | Self::ClearClipboardOnLock(v)
            | Self::DisableRecentFiles(v) => Value::from(*v).try_into().unwrap(),
            Self::NotificationHiding(s) => Value::from(s.as_str()).try_into().unwrap(),
            Self::Paths(paths) => Value::from(paths.clone()).try_into().unwrap(),
        }
    }
}

/// Session-bus status for Plasma notification hiding file changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct NotificationFileStatus {
    pub config_path: String,
    pub snapshot_available: bool,
    pub snapshot_originally_absent: bool,
    pub undo_pending: bool,
    pub apps: Vec<String>,
    /// Empty when the configuration file is readable and valid.
    pub config_error: String,
}

/// Session-bus status for KDE/GTK recent-files setting changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RecentFilesFileStatus {
    pub pending: bool,
    pub files: Vec<String>,
    pub gsettings: bool,
}

/// Every matched protected window is concealed.
pub const LOCK_CONFIRMED: u8 = 0;
/// Some matched protected windows stayed visible. `WindowLockReport` names them.
pub const LOCK_PARTIAL: u8 = 1;
/// KWin did not report for the requested generation.
pub const LOCK_UNCONFIRMED: u8 = 2;
/// KWin's scripting interface is not available on this desktop.
pub const LOCK_NO_LAYER: u8 = 3;

/// Interpret a lock report from the agent. Unknown or inconsistent
/// confirmations must be shown as unconfirmed.
pub fn lock_status(report: &WindowLockReport) -> u8 {
    match report.status {
        LOCK_CONFIRMED if report.matched == report.hidden && report.missed.is_empty() => {
            LOCK_CONFIRMED
        }
        LOCK_PARTIAL if !report.missed.is_empty() => LOCK_PARTIAL,
        LOCK_NO_LAYER => LOCK_NO_LAYER,
        _ => LOCK_UNCONFIRMED,
    }
}

#[zbus::proxy(
    interface = "io.github.RiverOnVenus.Shisa.Manager",
    default_service = "io.github.RiverOnVenus.Shisa",
    default_path = "/io/github/RiverOnVenus/Shisa/Manager"
)]
pub trait Manager {
    fn list_apps(&self) -> zbus::Result<Vec<AppStatus>>;
    fn list_folders(&self) -> zbus::Result<Vec<FolderStatus>>;
    fn has_folders(&self) -> zbus::Result<bool>;
    fn folder(&self, action: &str, path: &str) -> zbus::Result<()>;
    /// Drop tickets and window permissions. An empty app id drops all of them.
    fn lock(&self, app_id: &str) -> zbus::Result<()>;
    /// Hide one app's windows but keep its ticket, so restoring them can
    /// reuse the current grace period. An empty app id is refused.
    fn hide(&self, app_id: &str) -> zbus::Result<()>;
    /// Show a hidden app's windows again without authentication when its
    /// ticket is still valid.
    fn unhide(&self, app_id: &str) -> zbus::Result<UnhideResult>;
    /// Authenticate for an app and leave a ticket, as `shisa unlock` does.
    fn unlock(&self, app_id: &str) -> zbus::Result<()>;
    /// `Unlock`, but only when the given lock generations are still current.
    fn unlock_if_current(&self, app_id: &str, generations: (u64, u64)) -> zbus::Result<()>;
    /// Announce this process as the user's agent, for state changes.
    fn register_agent(&self) -> zbus::Result<()>;
    /// Announce this connection as a settings window.
    fn register_settings(&self) -> zbus::Result<()>;
    /// Installed applications: id, name, icon.
    fn list_installed(&self) -> zbus::Result<Vec<InstalledAppRow>>;
    /// The caller's recent launches, oldest first, and totals since startup.
    fn recent_launches(&self) -> zbus::Result<LaunchHistory>;
    /// Refused launches of the caller's apps since their last global lock.
    fn refusals_since_lock(&self) -> zbus::Result<LockRefusalReport>;
    /// The daemon's numbers for the settings window's diagnostics card.
    fn diagnostics(&self) -> zbus::Result<DaemonDiagnostics>;
    /// Current `pam_faillock` lockout state for the app-lock account.
    fn faillock_status(&self) -> zbus::Result<FaillockInfo>;
    /// Protected paths of an installed application, and the caveats.
    fn resolve_app(&self, app_id: &str) -> zbus::Result<ResolvedApp>;
    /// Caller's global settings snapshot (`a{sv}`).
    fn get_global_config(&self) -> zbus::Result<GlobalConfigSnapshot>;
    /// Caller's effective per-app settings snapshot (`a{sv}`).
    fn get_app_config(&self, app_id: &str) -> zbus::Result<AppConfigSnapshot>;
    /// Atomic policy and window snapshot for the session agent.
    fn get_agent_snapshot(&self) -> zbus::Result<AgentSnapshot>;
    /// Generation that invalidates a settings window's retained polkit
    /// authorization after a global or screen lock.
    fn settings_generation(&self) -> zbus::Result<u64>;
    /// Protect or unprotect an app. Needs authentication first.
    fn set_protected(&self, app_id: &str, on: bool) -> zbus::Result<()>;
    /// Disable notification hiding for all of the caller's apps in one policy change.
    fn disable_notification_hiding(&self) -> zbus::Result<()>;
    /// Change one option. An empty app id addresses the global settings.
    fn set_option(&self, app_id: &str, key: &str, value: Value<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    fn state_changed(&self, app_id: String, unlocked: bool) -> zbus::Result<()>;

    #[zbus(signal)]
    fn launch_refused(&self, app_id: String) -> zbus::Result<()>;

    #[zbus(signal)]
    fn session_unlocked(&self) -> zbus::Result<()>;

    #[zbus(signal)]
    fn global_locked(&self) -> zbus::Result<()>;

    #[zbus(signal)]
    fn settings_locked(&self) -> zbus::Result<()>;

    #[zbus(signal)]
    fn folders_changed(&self) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_absent_service_allows_a_fallback() {
        let call = zbus::Message::method_call("/Test", "ResolveApp")
            .unwrap()
            .build(&())
            .unwrap();
        let method_error = |name: &str| {
            let reply = zbus::Message::error(&call.header(), name)
                .unwrap()
                .build(&"test error")
                .unwrap();
            zbus::Error::from(reply)
        };
        for name in [
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "org.freedesktop.DBus.Error.NameHasNoOwner",
        ] {
            assert!(service_absent(&method_error(name)), "{name}");
        }
        for name in [
            "org.freedesktop.DBus.Error.UnknownMethod",
            "org.freedesktop.DBus.Error.UnknownInterface",
            "org.freedesktop.DBus.Error.AccessDenied",
            "org.freedesktop.DBus.Error.NoReply",
            "org.freedesktop.DBus.Error.TimedOut",
        ] {
            assert!(!service_absent(&method_error(name)), "{name}");
        }
        assert!(!service_absent(&zbus::Error::InvalidReply));
    }
}
