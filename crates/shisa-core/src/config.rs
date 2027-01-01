//! Per-user policy file, `/etc/shisa/users/<username>.toml` (docs/subsystems/configuration.md).

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;

/// Upper bound for the authentication wait. A `Type=exec` unit counts the
/// time a held exec takes against its 90 s start timeout (docs/subsystems/configuration.md).
pub const MAX_PROMPT_TIMEOUT: u64 = 85;
pub const MIN_PROMPT_TIMEOUT: u64 = 5;
/// Upper bound for a grace period, one year. A ticket's expiry is the time
/// of the authentication plus the grace period, and that sum must stay
/// representable: an absurd value would overflow and abort shisad.
pub const MAX_GRACE: u64 = 365 * 24 * 3600;
/// Upper bound for the unfocus relock delay. A day is already longer than
/// any window stays open without being touched.
pub const MAX_RELOCK_SECONDS: u64 = 24 * 3600;
/// Upper bound for the protected paths of one app. A desktop entry can list
/// many Exec lines, and the D-Bus API can carry a large array. The daemon
/// marks every path, so keep one app from growing the list without bound.
pub const MAX_PROTECTED_PATHS: usize = 64;
/// Defaults for both the file format and the settings window, which shows
/// them to a user who has no config file yet.
pub const DEFAULT_GRACE_SECONDS: u64 = 300;
pub const DEFAULT_PROMPT_TIMEOUT_SECONDS: u64 = 60;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserConfig {
    #[serde(default)]
    pub global: Global,
    #[serde(default)]
    pub apps: Vec<App>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grace {
    Timed(u64),
    UntilLock,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Global {
    pub grace_seconds: u64,
    /// Keep tickets valid until a manual lock, screen lock (when
    /// `clear_on_screen_lock` is on), policy change, or daemon restart.
    /// Written only when on, so a policy that never used it stays readable by
    /// an older shisad, which refuses unknown fields.
    #[serde(default, skip_serializing_if = "is_false")]
    pub grace_until_lock: bool,
    /// Grant tickets for every other protected app (except apps set to prompt
    /// every time) whenever any protected app authenticates. Written only when
    /// on, with the same downgrade caveat as `grace_until_lock`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub unlock_all_on_auth: bool,
    pub clear_on_screen_lock: bool,
    /// Clear the current clipboard and Klipper's history after a global
    /// lock. Written only when on, so a policy that never used it stays
    /// readable by an older shisad, which refuses unknown fields.
    #[serde(default, skip_serializing_if = "is_false")]
    pub clear_clipboard_on_lock: bool,
    /// Stop KDE and GTK from recording recent files and locations. Written
    /// only when on, with the same downgrade caveat as
    /// `clear_clipboard_on_lock`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub disable_recent_files: bool,
    pub prompt_timeout_seconds: u64,
}

impl Default for Global {
    fn default() -> Self {
        Global {
            grace_seconds: DEFAULT_GRACE_SECONDS,
            grace_until_lock: false,
            unlock_all_on_auth: false,
            clear_on_screen_lock: true,
            clear_clipboard_on_lock: false,
            disable_recent_files: false,
            prompt_timeout_seconds: DEFAULT_PROMPT_TIMEOUT_SECONDS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub id: String,
    #[serde(default)]
    pub paths: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grace_seconds: Option<u64>,
    /// Keep this app's ticket valid until locked, overriding a timed global
    /// grace period. Written only when on for downgrade compatibility.
    #[serde(default, skip_serializing_if = "is_false")]
    pub grace_until_lock: bool,
    #[serde(default)]
    pub autostart: Autostart,
    #[serde(default)]
    pub relock_after_unfocus_seconds: u64,
    /// Hide this app's desktop notifications while its windows are hidden
    /// (docs/subsystems/window-management.md). Written only when on, so a
    /// policy that never used it stays readable by an older shisad, which
    /// refuses unknown fields.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hide_notifications: bool,
    /// Hide this app's desktop notifications regardless of window visibility.
    /// The settings page writes this instead of `hide_notifications` for the
    /// Always mode. Both flags set is also read as Always. Written only when
    /// on, with the same downgrade caveat as `hide_notifications`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub mute_notifications: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Autostart {
    #[default]
    Prompt,
    Allow,
}

#[derive(Debug)]
pub struct ConfigError(String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// An application id is a desktop file id without the `.desktop` suffix.
/// Spaces are allowed: desktop files may contain them, and an id that
/// `installed` can return must be one `SetProtected` accepts.
pub fn valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && !id.starts_with('.')
        && !id.chars().any(|c| c == '/' || c.is_control())
}

impl UserConfig {
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let cfg: UserConfig = toml::from_str(text).map_err(|e| ConfigError(e.to_string()))?;
        let mut seen = HashSet::new();
        for app in &cfg.apps {
            if !valid_app_id(&app.id) {
                return Err(ConfigError(format!("invalid app id {:?}", app.id)));
            }
            if !seen.insert(app.id.as_str()) {
                return Err(ConfigError(format!("app {:?} listed twice", app.id)));
            }
            if let Some(p) = app.paths.iter().find(|p| !p.is_absolute()) {
                return Err(ConfigError(format!(
                    "app {:?}: path {:?} is not absolute",
                    app.id,
                    p.display()
                )));
            }
            if app.paths.len() > MAX_PROTECTED_PATHS {
                return Err(ConfigError(format!(
                    "app {:?} has more than {MAX_PROTECTED_PATHS} protected paths",
                    app.id
                )));
            }
        }
        Ok(cfg)
    }

    /// Effective grace policy of one app, falling back to the global setting.
    /// An explicit per-app `grace_until_lock = true` selects `UntilLock`; an
    /// explicit per-app `grace_seconds` overrides a global `grace_until_lock`.
    pub fn grace(&self, app: &App) -> Grace {
        if app.grace_until_lock {
            Grace::UntilLock
        } else if let Some(seconds) = app.grace_seconds {
            Grace::Timed(seconds.min(MAX_GRACE))
        } else {
            self.global_grace()
        }
    }

    /// Effective global grace policy.
    pub fn global_grace(&self) -> Grace {
        if self.global.grace_until_lock {
            Grace::UntilLock
        } else {
            Grace::Timed(self.global.grace_seconds.min(MAX_GRACE))
        }
    }

    /// Numeric grace period of one app, falling back to the global value.
    pub fn grace_seconds(&self, app: &App) -> u64 {
        app.grace_seconds
            .unwrap_or(self.global.grace_seconds)
            .min(MAX_GRACE)
    }

    /// Numeric grace period for apps without their own, kept inside [`MAX_GRACE`].
    pub fn global_grace_seconds(&self) -> u64 {
        self.global.grace_seconds.min(MAX_GRACE)
    }

    /// Turn the configuration back into the file format. shisad writes this
    /// after a settings change (docs/subsystems/configuration.md).
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        toml::to_string(self).map_err(|e| ConfigError(e.to_string()))
    }

    /// Authentication wait, kept inside the range that is safe for systemd.
    pub fn prompt_timeout_seconds(&self) -> u64 {
        self.global
            .prompt_timeout_seconds
            .clamp(MIN_PROMPT_TIMEOUT, MAX_PROMPT_TIMEOUT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ids_may_contain_spaces() {
        assert!(valid_app_id("My App"));
        assert!(!valid_app_id("../etc"));
        assert!(!valid_app_id("a/b"));
        assert!(!valid_app_id(""));
    }

    #[test]
    fn design_example_parses() {
        let cfg = UserConfig::parse(
            r#"
            [global]
            grace_seconds = 300
            clear_on_screen_lock = true
            clear_clipboard_on_lock = true
            prompt_timeout_seconds = 60

            [[apps]]
            id = "firefox-nightly"
            paths = ["/usr/lib/firefox-nightly/firefox"]
            grace_seconds = 600
            autostart = "prompt"
            relock_after_unfocus_seconds = 0
            "#,
        )
        .unwrap();
        assert_eq!(cfg.apps.len(), 1);
        assert_eq!(cfg.grace_seconds(&cfg.apps[0]), 600);
        assert_eq!(cfg.apps[0].autostart, Autostart::Prompt);
    }

    #[test]
    fn defaults_apply() {
        let cfg = UserConfig::parse("[[apps]]\nid = \"org.kde.kwrite\"\n").unwrap();
        assert_eq!(cfg.global, Global::default());
        assert_eq!(cfg.grace_seconds(&cfg.apps[0]), 300);
        assert!(cfg.apps[0].paths.is_empty());
        assert!(!cfg.apps[0].hide_notifications);
        assert!(!cfg.apps[0].mute_notifications);
        assert!(!cfg.global.clear_clipboard_on_lock);
        assert!(UserConfig::parse("").unwrap().apps.is_empty());
    }

    #[test]
    fn rejects_bad_input() {
        assert!(UserConfig::parse("[[apps]]\nid = \"a/b\"\n").is_err());
        assert!(UserConfig::parse("[[apps]]\nid = \"\"\n").is_err());
        assert!(UserConfig::parse("[[apps]]\nid = \"a\"\npaths = [\"bin/a\"]\n").is_err());
        assert!(UserConfig::parse("[[apps]]\nid = \"a\"\n[[apps]]\nid = \"a\"\n").is_err());
        assert!(UserConfig::parse("[[apps]]\nid = \"a\"\ngrace = 3\n").is_err());
        assert!(UserConfig::parse("[global]\ngrace_seconds = -1\n").is_err());
        assert!(UserConfig::parse("[[apps]]\nid = \"a\"\nautostart = \"yes\"\n").is_err());
        let paths = (0..=MAX_PROTECTED_PATHS)
            .map(|index| format!("\"/usr/bin/app{index}\""))
            .collect::<Vec<_>>()
            .join(", ");
        assert!(UserConfig::parse(&format!("[[apps]]\nid = \"a\"\npaths = [{paths}]\n")).is_err());
    }

    #[test]
    fn serializes_and_parses_back() {
        let text = r#"
            [global]
            grace_seconds = 120

            [[apps]]
            id = "app"
            paths = ["/usr/bin/app"]
            autostart = "allow"
        "#;
        let cfg = UserConfig::parse(text).unwrap();
        let written = cfg.to_toml().unwrap();
        assert_eq!(UserConfig::parse(&written).unwrap(), cfg);
        assert!(written.contains("grace_seconds = 120"));
        assert!(written.contains("paths = [\"/usr/bin/app\"]"));
        assert!(written.contains("autostart = \"allow\""));
        assert!(!written.contains("None"));
        assert!(!written.contains("hide_notifications"));
        assert!(!written.contains("mute_notifications"));
    }

    #[test]
    fn hide_notifications_defaults_off_and_round_trips() {
        let cfg = UserConfig::parse("[[apps]]\nid = \"a\"\n").unwrap();
        assert!(!cfg.apps[0].hide_notifications);

        let off = UserConfig::parse("[[apps]]\nid = \"a\"\nhide_notifications = false\n").unwrap();
        assert!(!off.apps[0].hide_notifications);
        assert!(!off.to_toml().unwrap().contains("hide_notifications"));

        let on = UserConfig::parse("[[apps]]\nid = \"a\"\nhide_notifications = true\n").unwrap();
        assert!(on.apps[0].hide_notifications);
        let written = on.to_toml().unwrap();
        assert!(written.contains("hide_notifications = true"));
        assert_eq!(UserConfig::parse(&written).unwrap(), on);
        assert!(UserConfig::parse("[[apps]]\nid = \"a\"\nhide_notifications = 1\n").is_err());
    }

    #[test]
    fn mute_notifications_defaults_off_and_round_trips() {
        let cfg = UserConfig::parse("[[apps]]\nid = \"a\"\n").unwrap();
        assert!(!cfg.apps[0].mute_notifications);

        let off = UserConfig::parse("[[apps]]\nid = \"a\"\nmute_notifications = false\n").unwrap();
        assert!(!off.apps[0].mute_notifications);
        assert!(!off.to_toml().unwrap().contains("mute_notifications"));

        let on = UserConfig::parse("[[apps]]\nid = \"a\"\nmute_notifications = true\n").unwrap();
        assert!(on.apps[0].mute_notifications);
        let written = on.to_toml().unwrap();
        assert!(written.contains("mute_notifications = true"));
        assert_eq!(UserConfig::parse(&written).unwrap(), on);
        assert!(UserConfig::parse("[[apps]]\nid = \"a\"\nmute_notifications = 1\n").is_err());
    }

    #[test]
    fn clear_clipboard_on_lock_defaults_off_and_round_trips() {
        let off = UserConfig::parse("[global]\nclear_clipboard_on_lock = false\n").unwrap();
        assert!(!off.global.clear_clipboard_on_lock);
        assert!(!off.to_toml().unwrap().contains("clear_clipboard_on_lock"));

        let on = UserConfig::parse("[global]\nclear_clipboard_on_lock = true\n").unwrap();
        assert!(on.global.clear_clipboard_on_lock);
        let written = on.to_toml().unwrap();
        assert!(written.contains("clear_clipboard_on_lock = true"));
        assert_eq!(UserConfig::parse(&written).unwrap(), on);
        assert!(UserConfig::parse("[global]\nclear_clipboard_on_lock = 1\n").is_err());
    }

    #[test]
    fn disable_recent_files_defaults_off_and_round_trips() {
        let off = UserConfig::parse("[global]\ndisable_recent_files = false\n").unwrap();
        assert!(!off.global.disable_recent_files);
        assert!(!off.to_toml().unwrap().contains("disable_recent_files"));

        let on = UserConfig::parse("[global]\ndisable_recent_files = true\n").unwrap();
        assert!(on.global.disable_recent_files);
        let written = on.to_toml().unwrap();
        assert!(written.contains("disable_recent_files = true"));
        assert_eq!(UserConfig::parse(&written).unwrap(), on);
        assert!(UserConfig::parse("[global]\ndisable_recent_files = 1\n").is_err());
    }

    #[test]
    fn both_notification_fields_parse_and_round_trip() {
        let cfg = UserConfig::parse(
            "[[apps]]\nid = \"a\"\nhide_notifications = true\nmute_notifications = true\n",
        )
        .unwrap();
        assert!(cfg.apps[0].hide_notifications);
        assert!(cfg.apps[0].mute_notifications);
        let written = cfg.to_toml().unwrap();
        assert!(written.contains("hide_notifications = true"));
        assert!(written.contains("mute_notifications = true"));
        assert_eq!(UserConfig::parse(&written).unwrap(), cfg);
    }

    #[test]
    fn grace_is_capped() {
        let cfg = UserConfig::parse(
            "[global]\ngrace_seconds = 9223372036854775807\n[[apps]]\nid = \"a\"\n[[apps]]\nid = \"b\"\ngrace_seconds = 9223372036854775807\n",
        )
        .unwrap();
        assert_eq!(cfg.global_grace_seconds(), MAX_GRACE);
        assert_eq!(cfg.grace_seconds(&cfg.apps[0]), MAX_GRACE);
        assert_eq!(cfg.grace_seconds(&cfg.apps[1]), MAX_GRACE);
    }

    #[test]
    fn prompt_timeout_is_clamped() {
        let high = UserConfig::parse("[global]\nprompt_timeout_seconds = 600\n").unwrap();
        assert_eq!(high.prompt_timeout_seconds(), MAX_PROMPT_TIMEOUT);
        let low = UserConfig::parse("[global]\nprompt_timeout_seconds = 0\n").unwrap();
        assert_eq!(low.prompt_timeout_seconds(), MIN_PROMPT_TIMEOUT);
    }

    #[test]
    fn grace_until_lock_and_unlock_all_default_off_and_round_trip() {
        let off = UserConfig::parse(
            "[global]\ngrace_until_lock = false\nunlock_all_on_auth = false\n[[apps]]\nid = \"a\"\ngrace_until_lock = false\n",
        )
        .unwrap();
        assert!(!off.global.grace_until_lock);
        assert!(!off.global.unlock_all_on_auth);
        assert!(!off.apps[0].grace_until_lock);
        let written = off.to_toml().unwrap();
        assert!(!written.contains("grace_until_lock"));
        assert!(!written.contains("unlock_all_on_auth"));

        let on = UserConfig::parse(
            "[global]\ngrace_until_lock = true\nunlock_all_on_auth = true\n[[apps]]\nid = \"inherit\"\n[[apps]]\nid = \"timed\"\ngrace_seconds = 0\n[[apps]]\nid = \"explicit\"\ngrace_until_lock = true\n",
        )
        .unwrap();
        assert_eq!(on.global_grace(), Grace::UntilLock);
        assert_eq!(on.grace(&on.apps[0]), Grace::UntilLock);
        assert_eq!(on.grace(&on.apps[1]), Grace::Timed(0));
        assert_eq!(on.grace(&on.apps[2]), Grace::UntilLock);
        assert!(on.global.unlock_all_on_auth);
        let written = on.to_toml().unwrap();
        assert!(written.contains("grace_until_lock = true"));
        assert!(written.contains("unlock_all_on_auth = true"));
        assert_eq!(UserConfig::parse(&written).unwrap(), on);

        let per_app = UserConfig::parse(
            "[global]\ngrace_seconds = 300\n[[apps]]\nid = \"a\"\ngrace_until_lock = true\n",
        )
        .unwrap();
        assert_eq!(per_app.global_grace(), Grace::Timed(300));
        assert_eq!(per_app.grace(&per_app.apps[0]), Grace::UntilLock);
    }
}
