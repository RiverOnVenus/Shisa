//! Structured D-Bus error codes shared across shisad, shisa-agent, shisa-cli,
//! and shisa-settings.
//!
//! Each error travels on D-Bus with a stable `io.github.RiverOnVenus.Shisa.Error.*`
//! name alongside an English diagnostic message for logs and `busctl`. Clients
//! translate by error code rather than matching substrings of English prose.

use std::fmt;
use zbus::message::{Header, Message};
use zbus::names::ErrorName;

pub const ERROR_PREFIX: &str = "io.github.RiverOnVenus.Shisa.Error.";

macro_rules! define_error_codes {
    ($( $variant:ident => ($dbus_suffix:literal, $wire:literal, $default_en:literal) ),* $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ErrorCode {
            $( $variant, )*
        }

        impl ErrorCode {
            pub const fn dbus_name(self) -> &'static str {
                match self {
                    $( Self::$variant => concat!("io.github.RiverOnVenus.Shisa.Error.", $dbus_suffix), )*
                }
            }

            pub const fn wire_code(self) -> &'static str {
                match self {
                    $( Self::$variant => $wire, )*
                }
            }

            pub const fn default_message(self) -> &'static str {
                match self {
                    $( Self::$variant => $default_en, )*
                }
            }

            pub fn from_dbus_name(name: &str) -> Option<Self> {
                match name {
                    "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner" => Some(Self::ServiceUnavailable),
                    $( concat!("io.github.RiverOnVenus.Shisa.Error.", $dbus_suffix) => Some(Self::$variant), )*
                    _ => None,
                }
            }

            pub fn from_wire_code(code: &str) -> Option<Self> {
                match code {
                    $( $wire => Some(Self::$variant), )*
                    _ => None,
                }
            }
        }
    };
}

define_error_codes! {
    // Transport / bus / scheduling
    ServiceUnavailable => ("ServiceUnavailable", "service_unavailable", "Shisa service is not responding"),
    NoSender => ("NoSender", "no_sender", "no bus sender"),
    TooManyRequests => ("TooManyRequests", "too_many_requests", "too many requests"),
    RequestDropped => ("RequestDropped", "request_dropped", "request dropped"),
    WorkerFailed => ("WorkerFailed", "worker_failed", "worker failed"),
    TooManySettingsClients => ("TooManySettingsClients", "too_many_settings_clients", "too many registered settings windows"),
    DbusFailed => ("DbusFailed", "dbus_failed", "D-Bus call failed"),

    // Authentication and lock races
    AuthRejected => ("AuthRejected", "auth_rejected", "authentication was rejected"),
    AuthTimedOut => ("AuthTimedOut", "auth_timed_out", "authentication timed out"),
    AuthCancelled => ("AuthCancelled", "auth_cancelled", "authentication cancelled"),
    AuthStartFailed => ("AuthStartFailed", "auth_start_failed", "cannot start authentication"),
    TooManyPendingAuth => ("TooManyPendingAuth", "too_many_pending_auth", "too many pending authentication requests"),
    PolkitUnavailable => ("PolkitUnavailable", "polkit_unavailable", "polkit unavailable"),
    PolkitFailed => ("PolkitFailed", "polkit_failed", "polkit error"),
    LockedBeforeAuthStart => ("LockedBeforeAuthStart", "locked_before_auth_start", "locked before the authorization started"),
    LockedBeforeAuthComplete => ("LockedBeforeAuthComplete", "locked_before_auth_complete", "locked before the authorization completed"),
    LockedBeforeChangeApplied => ("LockedBeforeChangeApplied", "locked_before_change_applied", "locked before the change was applied"),
    SettingsLocked => ("SettingsLocked", "settings_locked", "settings locked, reopen Shisa Settings"),

    // Validation, options, policy, and files
    InvalidAppId => ("InvalidAppId", "invalid_app_id", "invalid app id"),
    AppNotProtected => ("AppNotProtected", "app_not_protected", "application is not protected"),
    UnsupportedOption => ("UnsupportedOption", "unsupported_option", "unsupported option"),
    OptionScopeMismatch => ("OptionScopeMismatch", "option_scope_mismatch", "option does not apply to this target"),
    GraceOutOfRange => ("GraceOutOfRange", "grace_out_of_range", "grace_seconds exceeds the maximum"),
    PromptTimeoutOutOfRange => ("PromptTimeoutOutOfRange", "prompt_timeout_out_of_range", "prompt_timeout_seconds is out of range"),
    RelockOutOfRange => ("RelockOutOfRange", "relock_out_of_range", "relock_after_unfocus_seconds exceeds the maximum"),
    TooManyProtectedPaths => ("TooManyProtectedPaths", "too_many_protected_paths", "too many protected paths"),
    EmptyProtectedPaths => ("EmptyProtectedPaths", "empty_protected_paths", "keep at least one protected path, or turn off protection instead"),
    PathNotAbsolute => ("PathNotAbsolute", "path_not_absolute", "protected paths must be absolute"),
    PathNotRegularFile => ("PathNotRegularFile", "path_not_regular_file", "not a regular file"),
    PathUnreadable => ("PathUnreadable", "path_unreadable", "cannot read path"),
    ProtectedOwnProgram => ("ProtectedOwnProgram", "protected_own_program", "Shisa's own programs cannot be protected, because authentication would be impossible"),
    ProtectedSystemProgram => ("ProtectedSystemProgram", "protected_system_program", "protecting a shell, interpreter or system program would affect the whole session"),
    NoUsableProtectedPath => ("NoUsableProtectedPath", "no_usable_protected_path", "application has no usable protected path"),
    DesktopNotFound => ("DesktopNotFound", "desktop_not_found", "desktop file not found"),
    ConfigTooLarge => ("ConfigTooLarge", "config_too_large", "config exceeds the maximum size"),
    FileTooLarge => ("FileTooLarge", "file_too_large", "file exceeds the maximum size"),
    NoHomeDirectory => ("NoHomeDirectory", "no_home_directory", "no home directory"),
    UnknownUser => ("UnknownUser", "unknown_user", "unknown user"),
    IoFailed => ("IoFailed", "io_failed", "I/O error"),

    // Folder protection
    FolderServiceUnavailable => ("FolderServiceUnavailable", "folder_service_unavailable", "folder service unavailable"),
    FolderInvalidPath => ("FolderInvalidPath", "folder_invalid_path", "invalid folder path"),
    FolderUnknownAction => ("FolderUnknownAction", "folder_unknown_action", "unknown folder action"),
    FolderAlreadyProtected => ("FolderAlreadyProtected", "folder_already_protected", "folder already protected or overlapping"),
    FolderNotProtected => ("FolderNotProtected", "folder_not_protected", "folder is not protected"),
    FolderOutsideAllowedRoot => ("FolderOutsideAllowedRoot", "folder_outside_allowed_root", "choose a folder inside your home directory or an owned mount"),
    FolderUnsupportedFs => ("FolderUnsupportedFs", "folder_unsupported_fs", "unsupported folder filesystem"),
    FolderIdentityChanged => ("FolderIdentityChanged", "folder_identity_changed", "folder identity changed"),
    FolderWrongOwner => ("FolderWrongOwner", "folder_wrong_owner", "folder belongs to another account"),
    FolderIsMountPoint => ("FolderIsMountPoint", "folder_is_mount_point", "folder is a mount point"),
    FolderNestedMount => ("FolderNestedMount", "folder_nested_mount", "nested mount in folder path"),
    FolderUnrelatedMount => ("FolderUnrelatedMount", "folder_unrelated_mount", "unrelated mount at folder path"),
    FolderTooMany => ("FolderTooMany", "folder_too_many", "too many protected folders"),
    FolderCoverStillMounted => ("FolderCoverStillMounted", "folder_cover_still_mounted", "folder cover still mounted"),
    FolderLockFailed => ("FolderLockFailed", "folder_lock_failed", "folder registered but lock failed"),
    FolderLockAllFailed => ("FolderLockAllFailed", "folder_lock_all_failed", "lock-all failed for one or more folders"),
    FolderRegistryInvalid => ("FolderRegistryInvalid", "folder_registry_invalid", "invalid folder registry"),

    // Session agent window service
    TooManyPendingWindowActions => ("TooManyPendingWindowActions", "too_many_pending_window_actions", "too many pending window actions"),
    OnlyKwinAllowed => ("OnlyKwinAllowed", "only_kwin_allowed", "only KWin may restore a hidden window"),
    WindowCheckDropped => ("WindowCheckDropped", "window_check_dropped", "window check dropped"),
    LockResultDropped => ("LockResultDropped", "lock_result_dropped", "lock result dropped"),
}

impl ErrorCode {
    /// Extract a structured error code from a `zbus::Error`, covering both
    /// Shisa's custom D-Bus error names and bus-level unavailability errors.
    pub fn from_zbus(error: &zbus::Error) -> Option<Self> {
        match error {
            zbus::Error::MethodError(name, _, _) => Self::from_dbus_name(name.as_str()),
            zbus::Error::InputOutput(io)
                if matches!(
                    io.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                ) =>
            {
                Some(Self::ServiceUnavailable)
            }
            _ => None,
        }
    }
}

/// Structured D-Bus error carrying a stable [`ErrorCode`] and diagnostic text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShisaError {
    pub code: ErrorCode,
    pub detail: String,
}

impl ShisaError {
    pub fn new(code: ErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }

    pub fn from_code(code: ErrorCode) -> Self {
        Self {
            code,
            detail: code.default_message().to_string(),
        }
    }
}

impl fmt::Display for ShisaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for ShisaError {}

impl zbus::DBusError for ShisaError {
    fn create_reply(&self, msg: &Header<'_>) -> zbus::Result<Message> {
        Message::error(msg, self.name())?.build(&self.detail)
    }

    fn name(&self) -> ErrorName<'_> {
        ErrorName::from_static_str_unchecked(self.code.dbus_name())
    }

    fn description(&self) -> Option<&str> {
        Some(self.detail.as_str())
    }
}

pub type ShisaResult<T> = Result<T, ShisaError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dbus_error_names_round_trip_through_zbus_messages() {
        let call = Message::method_call("/Test", "Call")
            .unwrap()
            .build(&())
            .unwrap();
        for code in [
            ErrorCode::AuthRejected,
            ErrorCode::SettingsLocked,
            ErrorCode::InvalidAppId,
            ErrorCode::FolderNotProtected,
            ErrorCode::TooManyPendingWindowActions,
        ] {
            let err = ShisaError::from_code(code);
            let reply = zbus::DBusError::create_reply(&err, &call.header()).unwrap();
            let zerr = zbus::Error::from(reply);
            assert_eq!(ErrorCode::from_zbus(&zerr), Some(code));
            assert_eq!(ErrorCode::from_wire_code(code.wire_code()), Some(code));
        }
    }

    #[test]
    fn standard_dbus_unavailable_errors_map_to_service_unavailable() {
        let call = Message::method_call("/Test", "Call")
            .unwrap()
            .build(&())
            .unwrap();
        for name in [
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "org.freedesktop.DBus.Error.NameHasNoOwner",
        ] {
            let reply = Message::error(&call.header(), name)
                .unwrap()
                .build(&"no owner")
                .unwrap();
            assert_eq!(
                ErrorCode::from_zbus(&zbus::Error::from(reply)),
                Some(ErrorCode::ServiceUnavailable)
            );
        }
    }
}
