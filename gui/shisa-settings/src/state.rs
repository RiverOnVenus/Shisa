//! Domain models and local UI state shared across settings and restore views.

use serde::{Deserialize, Serialize};
use shisa_core::dbus::{
    AppConfigSnapshot, DaemonDiagnostics, FaillockInfo, GlobalConfigSnapshot, LOCK_UNCONFIRMED,
    LockRefusalReport, NotificationFileStatus, RecentFilesFileStatus, WindowLockReport,
    lock_status,
};
use shisa_core::i18n::{self, Language};
use std::path::PathBuf;

pub const ADMIN_USER: &str = "shisa-lock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub protected: bool,
    pub unlocked: bool,
    pub paths: Vec<String>,
    pub effective: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub name: String,
    pub icon: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationSettings {
    pub mode: NotificationMode,
    pub recognized: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationMode {
    Off,
    WithWindows,
    Always,
}

impl NotificationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::WithWindows => "with_windows",
            Self::Always => "always",
        }
    }

    pub fn from_wire(value: &str) -> Self {
        match value {
            "always" => Self::Always,
            "with_windows" => Self::WithWindows,
            _ => Self::Off,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppConfigState {
    pub grace: u64,
    pub grace_until_lock: bool,
    pub autostart: bool,
    pub relock: u64,
    pub notifications: Option<NotificationSettings>,
    pub protected: bool,
    pub ready: bool,
}

impl AppConfigState {
    pub fn from_snapshot(snapshot: AppConfigSnapshot, recognized: bool) -> Self {
        Self {
            grace: snapshot.grace_seconds,
            grace_until_lock: snapshot.grace_until_lock,
            autostart: snapshot.autostart,
            relock: snapshot.relock_after_unfocus_seconds,
            notifications: Some(NotificationSettings {
                mode: NotificationMode::from_wire(&snapshot.notification_hiding),
                recognized,
            }),
            protected: snapshot.protected,
            ready: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalConfigState {
    pub grace: u64,
    pub grace_until_lock: bool,
    pub unlock_all_on_auth: bool,
    pub clear_on_lock: bool,
    pub prompt_timeout: u64,
    pub clipboard_on_lock: bool,
    pub disable_recent_files: bool,
}

impl Default for GlobalConfigState {
    fn default() -> Self {
        Self {
            grace: 300,
            grace_until_lock: false,
            unlock_all_on_auth: false,
            clear_on_lock: true,
            prompt_timeout: 60,
            clipboard_on_lock: false,
            disable_recent_files: false,
        }
    }
}

impl From<GlobalConfigSnapshot> for GlobalConfigState {
    fn from(snapshot: GlobalConfigSnapshot) -> Self {
        Self {
            grace: snapshot.grace_seconds,
            grace_until_lock: snapshot.grace_until_lock,
            unlock_all_on_auth: snapshot.unlock_all_on_auth,
            clear_on_lock: snapshot.clear_on_screen_lock,
            prompt_timeout: snapshot.prompt_timeout_seconds,
            clipboard_on_lock: snapshot.clear_clipboard_on_lock,
            disable_recent_files: snapshot.disable_recent_files,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagInfo {
    pub version: String,
    pub started: i64,
    pub reloaded: i64,
    pub failed: i64,
    pub apps: u64,
    pub marked: u64,
    pub config: String,
    pub admin_ready: bool,
    pub config_failed: i64,
}

impl From<DaemonDiagnostics> for DiagInfo {
    fn from(d: DaemonDiagnostics) -> Self {
        Self {
            version: d.version,
            started: d.started_ms,
            reloaded: d.reloaded_ms,
            failed: d.failed_ms,
            apps: d.apps,
            marked: d.marked,
            config: d.config_path,
            admin_ready: d.admin_ready,
            config_failed: d.config_failed_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaillockStatus {
    pub known: bool,
    pub locked: bool,
    pub failures: u32,
    pub deny: u32,
    pub remaining_seconds: i64,
}

impl From<FaillockInfo> for FaillockStatus {
    fn from(info: FaillockInfo) -> Self {
        Self {
            known: info.known,
            locked: info.locked,
            failures: info.failures,
            deny: info.deny,
            remaining_seconds: info.remaining_seconds,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct NotificationStatus {
    pub config_path: Option<String>,
    pub undo_pending: bool,
    pub apps: Vec<String>,
    pub config_error: Option<String>,
}

impl From<NotificationFileStatus> for NotificationStatus {
    fn from(status: NotificationFileStatus) -> Self {
        Self {
            config_path: (!status.config_path.is_empty()).then_some(status.config_path),
            undo_pending: status.undo_pending,
            apps: status.apps,
            config_error: (!status.config_error.is_empty()).then_some(status.config_error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct RecentFilesStatus {
    pub pending: bool,
    pub files: Vec<String>,
    pub gsettings: bool,
}

impl From<RecentFilesFileStatus> for RecentFilesStatus {
    fn from(status: RecentFilesFileStatus) -> Self {
        Self {
            pending: status.pending,
            files: status.files,
            gsettings: status.gsettings,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockRefusalSummary {
    pub generation: u64,
    pub count: u64,
    pub apps: Vec<String>,
}

impl From<LockRefusalReport> for LockRefusalSummary {
    fn from(report: LockRefusalReport) -> Self {
        Self {
            generation: report.generation,
            count: report.count,
            apps: report.app_ids,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockResult {
    pub summary: String,
    pub wait_for_inventory: bool,
}

impl LockResult {
    pub fn from_reply(report: &WindowLockReport, language: Language) -> Self {
        Self {
            summary: i18n::lock_report_text(report, language),
            wait_for_inventory: report.hidden > 0 || lock_status(report) == LOCK_UNCONFIRMED,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchEntry {
    pub id: u64,
    pub at: i64,
    pub app: String,
    pub pid: i32,
    pub kind: String,
    pub until: i64,
    pub resolved_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ActivityCounts {
    pub requests: u64,
    pub allowed: u64,
    pub denied: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarFilter {
    All,
    Protected,
    Unlocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityFilter {
    All,
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    App,
    General,
    Extensions,
    Activity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthLevel {
    Ok,
    Warn,
    Bad,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeClass {
    Ok,
    Wait,
    Bad,
}

/// Orders initial portal colour-scheme reads against live change signals.
/// A signal arriving before the initial read finishes wins, so the stale read
/// cannot revert a newer scheme (BP-50).
#[derive(Debug, Default, Clone)]
pub struct SchemeTracker {
    live_signal_seen: bool,
    dark: Option<bool>,
}

impl SchemeTracker {
    pub fn new(initial: Option<bool>) -> Self {
        Self {
            live_signal_seen: false,
            dark: initial,
        }
    }

    pub fn apply_initial_read(&mut self, value: Option<bool>) -> Option<bool> {
        if self.live_signal_seen {
            return None;
        }
        if let Some(dark) = value {
            self.dark = Some(dark);
            return Some(dark);
        }
        None
    }

    pub fn apply_signal(&mut self, value: Option<bool>) -> Option<bool> {
        if let Some(dark) = value {
            self.live_signal_seen = true;
            self.dark = Some(dark);
            return Some(dark);
        }
        None
    }

    pub fn is_dark(&self) -> bool {
        self.dark.unwrap_or(false)
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct StoredPrefs {
    last_app: Option<String>,
}

fn prefs_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".local/state"))
        })?;
    Some(base.join("shisa/settings-ui.toml"))
}

pub fn read_last_app() -> Option<String> {
    let path = prefs_path()?;
    let text = shisa_core::files::read_small_text(&path, 4096, |_, _| Ok(())).ok()?;
    let prefs: StoredPrefs = toml::from_str(&text).ok()?;
    prefs.last_app.filter(|id| !id.is_empty())
}

pub fn remember_last_app(app_id: &str) {
    let Some(path) = prefs_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let prefs = StoredPrefs {
        last_app: Some(app_id.to_owned()),
    };
    if let Ok(text) = toml::to_string(&prefs) {
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        let _ = shisa_core::files::write_atomic(
            &path,
            &temporary,
            text.as_bytes(),
            shisa_core::files::WriteDurability::RenameOnly,
        );
    }
}

pub fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
