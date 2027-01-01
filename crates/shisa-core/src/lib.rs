//! Types shared by shisad and the user-side tools.

pub mod commands;
pub mod config;
pub mod dbus;
pub mod desktop;
pub mod error;
pub mod files;
pub mod i18n;
#[cfg(feature = "session-files")]
pub mod notifications;
pub mod plasma_notifications;
pub mod privacy;
#[cfg(feature = "session-files")]
pub mod recent_files;
pub mod users;

/// Per-user policy files live here, one `<username>.toml` each (docs/subsystems/configuration.md).
pub const CONFIG_DIR: &str = "/etc/shisa/users";
