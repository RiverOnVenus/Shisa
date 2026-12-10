//! Types shared by shisad and the user-side tools.

pub mod config;
pub mod dbus;
pub mod desktop;
pub mod files;
pub mod i18n;
pub mod plasma_notifications;
pub mod users;

/// Per-user policy files live here, one `<username>.toml` each (docs/subsystems/configuration.md).
pub const CONFIG_DIR: &str = "/etc/shisa/users";
