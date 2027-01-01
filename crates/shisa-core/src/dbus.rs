//! Names and interfaces shared by shisad and the user-side tools.
//!
//! shisad owns the name on the system bus. The agent calls `RegisterAgent` so
//! state changes reach it, and the settings window calls `RegisterSettings` so
//! a lock can tell it to exit. `ListApps` and `Lock` act on the calling user
//! only, identified from the bus credentials.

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
    let hints = std::collections::HashMap::<String, zbus::zvariant::Value>::new();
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
/// or a method the service does not implement keeps its normal handling.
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

/// The running daemon predates this method. Other bus errors keep their
/// normal handling instead of pretending the feature is absent or empty.
pub fn method_absent(error: &zbus::Error) -> bool {
    matches!(
        error,
        zbus::Error::MethodError(name, _, _) if matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.UnknownMethod"
                | "org.freedesktop.DBus.Error.UnknownInterface"
        )
    )
}

/// One row of the application list: id, ticket state, configured paths and
/// the paths that were actually marked.
pub type AppRow = (String, bool, Vec<String>, Vec<String>);
pub type FolderRow = (String, String);

/// Protected app IDs and window allowances from the same policy read.
pub type WindowSnapshot = (Vec<String>, Vec<String>);

/// Whether a ticket restored the window, and the user's and the app's lock
/// generations read in the same locked read.
pub type UnhideReply = (bool, (u64, u64));

/// One launch decision for the activity page: id, unix milliseconds, app id,
/// pid, kind, for a request that waits for the user, when its box gives up
/// (unix milliseconds, 0 when not waiting), and when it was answered
/// (unix milliseconds, 0 while it waits).
pub type LaunchRow = (u64, i64, String, i32, String, i64, i64);

/// Refused launch decisions since the caller's last global lock: global-lock
/// generation (0 when no global lock has happened in this run), total refused
/// launches since that lock, and the distinct app ids involved (in order of
/// first refusal, capped).
pub type LockRefusals = (u64, u64, Vec<String>);

/// The daemon's own numbers for the settings window's diagnostics card:
/// version, start time, last reload, and the last load that could not mark
/// every configured path (unix milliseconds, 0 when the latest load was
/// complete), the caller's protected app count and marked path count, the
/// caller's config file, whether the app-lock account has a password yet, and
/// the caller's last configuration read or parse failure (unix milliseconds,
/// 0 when the caller's file loaded, when it has none, or when only another
/// account's file failed).
pub type DiagRow = (String, i64, i64, i64, u64, u64, String, bool, i64);

/// `pam_faillock` status for the app-lock account (`shisa-lock`): whether the
/// tally could be read (`known`), whether the account is currently locked
/// (`locked`), active failure count (`failures`), configured failure threshold
/// (`deny`), and remaining lockout seconds (`> 0` for a timed lockout, `-1`
/// when manual reset is required, `0` when unlocked or unknown).
pub type FaillockRow = (bool, bool, u32, u32, i64);

/// A lock's window report from the session agent: status, script
/// generation, matched windows, concealed windows, and the apps with a
/// window that stayed visible.
pub type LockReport = (u8, u64, u64, u64, Vec<(String, u32)>);

/// Every matched protected window is concealed.
pub const LOCK_CONFIRMED: u8 = 0;
/// Some matched protected windows stayed visible. `LockReport` names them.
pub const LOCK_PARTIAL: u8 = 1;
/// KWin did not report for the requested generation.
pub const LOCK_UNCONFIRMED: u8 = 2;
/// KWin's scripting interface is not available on this desktop.
pub const LOCK_NO_LAYER: u8 = 3;

/// Interpret a lock report from the agent. Unknown or inconsistent
/// confirmations must be shown as unconfirmed.
pub fn lock_status(report: &LockReport) -> u8 {
    let (status, _, matched, hidden, missed) = report;
    match *status {
        LOCK_CONFIRMED if matched == hidden && missed.is_empty() => LOCK_CONFIRMED,
        LOCK_PARTIAL if !missed.is_empty() => LOCK_PARTIAL,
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
    /// App id, whether a ticket is held now, configured paths, and the paths
    /// that were actually marked.
    fn list_apps(&self) -> zbus::Result<Vec<AppRow>>;
    fn list_folders(&self) -> zbus::Result<Vec<FolderRow>>;
    fn has_folders(&self) -> zbus::Result<bool>;
    fn folder(&self, action: &str, path: &str) -> zbus::Result<()>;
    /// Drop tickets and window permissions. An empty app id drops all of them.
    fn lock(&self, app_id: &str) -> zbus::Result<()>;
    /// Hide one app's windows but keep its ticket, so restoring them can
    /// reuse the current grace period. An empty app id is refused.
    fn hide(&self, app_id: &str) -> zbus::Result<()>;
    /// Show a hidden app's windows again without authentication when its
    /// ticket is still valid. False means the caller has to authenticate,
    /// and the generations are the lock generations read with that answer.
    fn unhide(&self, app_id: &str) -> zbus::Result<UnhideReply>;
    /// Authenticate for an app and leave a ticket, as `shisa unlock` does.
    fn unlock(&self, app_id: &str) -> zbus::Result<()>;
    /// `Unlock`, but only when the given lock generations are still current.
    /// The session agent pins a restore with the generations it read from
    /// `Unhide`, so a lock that starts before the request registers cannot
    /// leave the ticket that lock was meant to revoke.
    fn unlock_if_current(&self, app_id: &str, generations: (u64, u64)) -> zbus::Result<()>;
    /// Announce this process as the user's agent, for state changes.
    fn register_agent(&self) -> zbus::Result<()>;
    /// Announce this connection as a settings window. A global lock or a
    /// screen lock asks registered windows to exit, which ends polkit's
    /// process-keyed retained authorization (docs/subsystems/authentication.md).
    fn register_settings(&self) -> zbus::Result<()>;
    /// Installed applications: id, name, icon.
    fn list_installed(&self) -> zbus::Result<Vec<(String, String, String)>>;
    /// The caller's recent launches, oldest first, and the totals since the
    /// daemon started: requests, allowed, denied.
    fn recent_launches(&self) -> zbus::Result<(Vec<LaunchRow>, u64, u64, u64)>;
    /// Refused launches of the caller's apps since their last global lock.
    fn refusals_since_lock(&self) -> zbus::Result<LockRefusals>;
    /// The daemon's numbers for the settings window's diagnostics card.
    fn diagnostics(&self) -> zbus::Result<DiagRow>;
    /// Current `pam_faillock` lockout state for the app-lock account.
    fn faillock_status(&self) -> zbus::Result<FaillockRow>;
    /// Protected paths of an installed application, and the caveats.
    fn resolve_app(&self, app_id: &str) -> zbus::Result<(Vec<String>, Vec<String>)>;
    /// Effective grace period, autostart flag, protection state and the
    /// unfocus relock delay.
    fn app_config(&self, app_id: &str) -> zbus::Result<(u64, bool, bool, u64)>;
    /// Global grace period, whether the screen lock drops tickets, and the
    /// wait limit.
    fn global_config(&self) -> zbus::Result<(u64, bool, u64)>;
    /// Whether the effective grace policy for `app_id` (or the global default
    /// when empty) keeps tickets valid until locked.
    fn grace_until_lock(&self, app_id: &str) -> zbus::Result<bool>;
    /// Whether authenticating any protected app also grants tickets for every
    /// other protected app whose grace period is non-zero.
    fn unlock_all_on_auth(&self) -> zbus::Result<bool>;
    /// Whether a global lock clears the clipboard and Klipper history.
    fn clear_clipboard_on_lock(&self) -> zbus::Result<bool>;
    /// Whether recent files and locations tracking is disabled.
    fn disable_recent_files(&self) -> zbus::Result<bool>;
    /// Generation that invalidates a settings window's retained polkit
    /// authorization after a global or screen lock.
    fn settings_generation(&self) -> zbus::Result<u64>;
    /// Protect or unprotect an app. Needs authentication first.
    fn set_protected(&self, app_id: &str, on: bool) -> zbus::Result<()>;
    /// Apps whose windows may show. This is not the ticket set: a ticket
    /// expiring only affects the next launch (docs/subsystems/window-management.md).
    fn window_states(&self) -> zbus::Result<Vec<String>>;
    fn window_snapshot(&self) -> zbus::Result<WindowSnapshot>;
    /// Per-app unfocus relock delays, apps with the feature off left out.
    fn relock_seconds(&self) -> zbus::Result<Vec<(String, u64)>>;
    /// Apps whose notifications are hidden, with `true` when the hiding
    /// ignores window visibility. Apps with hiding off are left out.
    fn notification_hiding(&self) -> zbus::Result<Vec<(String, bool)>>;
    /// Disable notification hiding for all of the caller's apps in one policy change.
    fn disable_notification_hiding(&self) -> zbus::Result<()>;
    /// Change one option. An empty app id addresses the global settings.
    fn set_option(
        &self,
        app_id: &str,
        key: &str,
        value: zbus::zvariant::Value<'_>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    fn state_changed(&self, app_id: String, unlocked: bool) -> zbus::Result<()>;

    /// A launch was refused after authentication, or a waiting launch was
    /// revoked. The agent stops a Portable sandbox the denied exec left
    /// behind, so a retry can start the target again.
    #[zbus(signal)]
    fn launch_refused(&self, app_id: String) -> zbus::Result<()>;

    /// The screen unlocked and the window layer has to be reapplied.
    #[zbus(signal)]
    fn session_unlocked(&self) -> zbus::Result<()>;

    /// A global lock revoked every app. The agent clears Klipper when the
    /// user enabled that option.
    #[zbus(signal)]
    fn global_locked(&self) -> zbus::Result<()>;

    /// A global lock or screen lock invalidated the settings authorization.
    /// The window has to exit so its retained polkit decision cannot be
    /// reused after the desktop changes hands.
    #[zbus(signal)]
    fn settings_locked(&self) -> zbus::Result<()>;

    /// A folder changed state, including after a global or screen lock.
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
        for name in [
            "org.freedesktop.DBus.Error.UnknownMethod",
            "org.freedesktop.DBus.Error.UnknownInterface",
        ] {
            assert!(method_absent(&method_error(name)), "{name}");
        }
        for name in [
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "org.freedesktop.DBus.Error.AccessDenied",
            "org.freedesktop.DBus.Error.TimedOut",
        ] {
            assert!(!method_absent(&method_error(name)), "{name}");
        }
        assert!(!method_absent(&zbus::Error::InvalidReply));
    }
}
