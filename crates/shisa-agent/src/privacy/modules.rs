//! Concrete KDE desktop privacy module adapters registered in `PrivacyRegistry`.

use super::{ModuleContext, ModuleMeta, PrivacyEvent, PrivacyModule, SessionSnapshot};
use crate::actions::Mailbox;
use crate::coordinator::InternalEvent;
use crate::lock_ops::{daemon_reads, name_has_owner};
use crate::{clipboard, folders, media, portable};
use shisa_core::commands::{self, Tool};
use shisa_core::dbus::ManagerProxyBlocking;
use shisa_core::privacy::{
    HEALTH_NOTE, HEALTH_OK, HealthCheckItem, ModuleFileStatus, ModuleStatusReport,
};
use shisa_core::{notifications, recent_files};
use std::io;
use std::sync::Arc;
use tracing::debug;
use zbus::blocking::Connection;

fn session_has_owner(name: &str) -> Option<bool> {
    let conn = zbus::blocking::connection::Builder::session()
        .ok()?
        .method_timeout(std::time::Duration::from_millis(750))
        .build()
        .ok()?;
    Some(name_has_owner(&conn, name))
}

// ---------------------------------------------------------------------------
// 1. Klipper clipboard cleanup (one-shot on GlobalLocked)
// ---------------------------------------------------------------------------

pub(crate) struct ClipboardModule;

impl ClipboardModule {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl PrivacyModule for ClipboardModule {
    fn meta(&self) -> ModuleMeta {
        ModuleMeta {
            id: "clipboard",
            name_en: "Clipboard cleanup",
            name_zh: "剪贴板清理",
            required_tools: &[],
            required_capabilities: &["org.kde.klipper"],
            modifies_user_files: false,
        }
    }

    fn on_event(&mut self, event: &PrivacyEvent, snapshot: &SessionSnapshot) {
        if matches!(event, PrivacyEvent::GlobalLocked) && snapshot.clear_clipboard_on_lock {
            clipboard::clear_session_clipboard();
        }
    }

    fn status(&self, snapshot: &SessionSnapshot) -> ModuleStatusReport {
        let meta = self.meta();
        ModuleStatusReport {
            id: meta.id.into(),
            name_en: meta.name_en.into(),
            name_zh: meta.name_zh.into(),
            active: snapshot.clear_clipboard_on_lock,
            modifies_user_files: false,
            detail_en: if snapshot.clear_clipboard_on_lock {
                "Clears Klipper contents and history on global lock".into()
            } else {
                "Disabled".into()
            },
            detail_zh: if snapshot.clear_clipboard_on_lock {
                "全局锁定时清理 Klipper 剪贴板与历史".into()
            } else {
                "未启用".into()
            },
            file_status: ModuleFileStatus::default(),
        }
    }

    fn health_checks(&self) -> Vec<HealthCheckItem> {
        match session_has_owner("org.kde.klipper") {
            Some(true) => vec![HealthCheckItem {
                module_id: "clipboard".into(),
                check_id: "klipper".into(),
                severity: HEALTH_OK,
                summary_en: "Klipper is reachable for lock-time clipboard cleanup".into(),
                summary_zh: "Klipper 可用，可在全局锁定时清理剪贴板".into(),
                fix_en: String::new(),
                fix_zh: String::new(),
            }],
            Some(false) => vec![HealthCheckItem {
                module_id: "clipboard".into(),
                check_id: "klipper".into(),
                severity: HEALTH_NOTE,
                summary_en: "Klipper is not running on the session bus; clipboard cleanup is unavailable".into(),
                summary_zh: "会话总线上未检测到 Klipper，剪贴板清理不可用".into(),
                fix_en: "Enable Plasma's Clipboard system tray applet if you want lock-time clipboard cleanup".into(),
                fix_zh: "如需锁定时清理剪贴板，请启用 Plasma 系统托盘中的剪贴板组件".into(),
            }],
            None => Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Portable sandbox cleanup (one-shot on LaunchRefused)
// ---------------------------------------------------------------------------

pub(crate) struct PortableModule {
    stops: Option<portable::PortableStops>,
}

impl PortableModule {
    pub(crate) fn new() -> Self {
        Self { stops: None }
    }
}

impl PrivacyModule for PortableModule {
    fn meta(&self) -> ModuleMeta {
        ModuleMeta {
            id: "portable",
            name_en: "Portable sandbox cleanup",
            name_zh: "Portable 沙盒清理",
            required_tools: &[],
            required_capabilities: &["session-dbus"],
            modifies_user_files: false,
        }
    }

    fn on_event(&mut self, event: &PrivacyEvent, _snapshot: &SessionSnapshot) {
        if let PrivacyEvent::LaunchRefused { app } = event {
            let stops = self
                .stops
                .get_or_insert_with(portable::PortableStops::start);
            stops.stop(app);
        }
    }

    fn status(&self, snapshot: &SessionSnapshot) -> ModuleStatusReport {
        let meta = self.meta();
        ModuleStatusReport {
            id: meta.id.into(),
            name_en: meta.name_en.into(),
            name_zh: meta.name_zh.into(),
            active: snapshot.daemon_online,
            modifies_user_files: false,
            detail_en: "Stops stale Portable controllers after refused launches".into(),
            detail_zh: "启动被拒后停止残留的 Portable 沙盒控制器".into(),
            file_status: ModuleFileStatus::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// 3. KDE/GTK recent-files disabling (declarative + file undo)
// ---------------------------------------------------------------------------

pub(crate) struct RecentFilesModule {
    last_synced: Option<bool>,
}

impl RecentFilesModule {
    pub(crate) fn new() -> Self {
        Self { last_synced: None }
    }

    pub(crate) fn sync_now(&mut self) -> io::Result<()> {
        let result = recent_files::sync_now();
        self.last_synced = None;
        result
    }
}

impl PrivacyModule for RecentFilesModule {
    fn meta(&self) -> ModuleMeta {
        ModuleMeta {
            id: "recent-files",
            name_en: "Recent files and locations",
            name_zh: "最近文件和位置",
            required_tools: &["gsettings", "systemctl"],
            required_capabilities: &["kconfig-notify"],
            modifies_user_files: true,
        }
    }

    fn reconcile(&mut self, snapshot: &SessionSnapshot) {
        if !snapshot.daemon_online {
            self.last_synced = None;
            return;
        }
        if self.last_synced == Some(snapshot.disable_recent_files) {
            return;
        }
        match recent_files::sync(snapshot.disable_recent_files) {
            Ok(()) => self.last_synced = Some(snapshot.disable_recent_files),
            Err(error) => debug!("recent-files settings: {error}"),
        }
    }

    fn status(&self, snapshot: &SessionSnapshot) -> ModuleStatusReport {
        let meta = self.meta();
        let file_status = self
            .file_changes()
            .ok()
            .flatten()
            .unwrap_or_else(|| ModuleFileStatus {
                module_id: meta.id.into(),
                name_en: meta.name_en.into(),
                name_zh: meta.name_zh.into(),
                item_unit: "settings".into(),
                ..Default::default()
            });
        ModuleStatusReport {
            id: meta.id.into(),
            name_en: meta.name_en.into(),
            name_zh: meta.name_zh.into(),
            active: snapshot.disable_recent_files,
            modifies_user_files: true,
            detail_en: if snapshot.disable_recent_files {
                "Recent-file recording disabled".into()
            } else {
                "Inactive".into()
            },
            detail_zh: if snapshot.disable_recent_files {
                "已禁用最近文件记录".into()
            } else {
                "未启用".into()
            },
            file_status,
        }
    }

    fn file_changes(&self) -> io::Result<Option<ModuleFileStatus>> {
        recent_files::file_status().map(Some)
    }

    fn undo_file_changes(&mut self) -> io::Result<()> {
        self.sync_now()
    }

    fn health_checks(&self) -> Vec<HealthCheckItem> {
        recent_files::health_checks()
    }
}

// ---------------------------------------------------------------------------
// 4. Plasma notification hiding (declarative + owned Concealer + file undo)
// ---------------------------------------------------------------------------

pub(crate) struct NotificationsModule {
    concealer: notifications::Concealer,
    daemon_conn: Option<Connection>,
    mailbox: Option<Arc<Mailbox<InternalEvent>>>,
}

impl NotificationsModule {
    pub(crate) fn new() -> Self {
        Self {
            concealer: notifications::Concealer::default(),
            daemon_conn: None,
            mailbox: None,
        }
    }

    fn daemon_connection(&mut self) -> Option<&Connection> {
        if self.daemon_conn.as_ref().is_some_and(Connection::is_closed) {
            self.daemon_conn = None;
        }
        if self.daemon_conn.is_none() {
            self.daemon_conn = daemon_reads().ok();
        }
        self.daemon_conn.as_ref()
    }
}

impl PrivacyModule for NotificationsModule {
    fn meta(&self) -> ModuleMeta {
        ModuleMeta {
            id: "notifications",
            name_en: "Notification hiding",
            name_zh: "通知隐藏",
            required_tools: &["kwriteconfig6"],
            required_capabilities: &["plasma-kconfig"],
            modifies_user_files: true,
        }
    }

    fn start(&mut self, ctx: &ModuleContext) {
        self.mailbox = Some(ctx.mailbox.clone());
    }

    fn reconcile(&mut self, snapshot: &SessionSnapshot) {
        if !snapshot.daemon_online || snapshot.seq == 0 {
            return;
        }
        let Some(conn) = self.daemon_connection() else {
            return;
        };
        let Ok(manager) = ManagerProxyBlocking::new(conn) else {
            self.daemon_conn = None;
            return;
        };
        let coverage = self.concealer.sync_with_manager(
            snapshot.seq,
            &snapshot.protected_apps,
            &snapshot.window_allowed,
            &manager,
        );
        if let Some(mailbox) = &self.mailbox {
            mailbox.send_internal(InternalEvent::NotificationCoverage {
                seq: snapshot.seq,
                coverage,
            });
        }
    }

    fn status(&self, snapshot: &SessionSnapshot) -> ModuleStatusReport {
        let meta = self.meta();
        let file_status = self
            .file_changes()
            .ok()
            .flatten()
            .unwrap_or_else(|| ModuleFileStatus {
                module_id: meta.id.into(),
                name_en: meta.name_en.into(),
                name_zh: meta.name_zh.into(),
                item_unit: "apps".into(),
                ..Default::default()
            });
        let enabled_apps = snapshot.notification_hiding.len();
        ModuleStatusReport {
            id: meta.id.into(),
            name_en: meta.name_en.into(),
            name_zh: meta.name_zh.into(),
            active: enabled_apps > 0,
            modifies_user_files: true,
            detail_en: format!(
                "{enabled_apps} apps configured ({:?})",
                self.concealer.coverage()
            ),
            detail_zh: format!("{enabled_apps} 个应用已配置"),
            file_status,
        }
    }

    fn file_changes(&self) -> io::Result<Option<ModuleFileStatus>> {
        notifications::file_status().map(Some)
    }

    fn undo_file_changes(&mut self) -> io::Result<()> {
        notifications::reset()
    }

    fn health_checks(&self) -> Vec<HealthCheckItem> {
        notifications::health_checks()
    }
}

// ---------------------------------------------------------------------------
// 5. Media playback muting (instance-owned MediaRuntime, zero global statics)
// ---------------------------------------------------------------------------

pub(crate) struct MediaModule {
    runtime: Option<media::MediaRuntime>,
}

impl MediaModule {
    pub(crate) fn new() -> Self {
        Self { runtime: None }
    }
}

impl PrivacyModule for MediaModule {
    fn meta(&self) -> ModuleMeta {
        ModuleMeta {
            id: "media",
            name_en: "Playback muting",
            name_zh: "播放静音",
            required_tools: &["pw-dump", "pw-cli", "stdbuf", "timeout", "pactl"],
            required_capabilities: &["pipewire-or-pulseaudio"],
            modifies_user_files: false,
        }
    }

    fn start(&mut self, ctx: &ModuleContext) {
        if ctx.has_session_bus {
            self.runtime = media::MediaRuntime::start();
        }
    }

    fn reconcile(&mut self, snapshot: &SessionSnapshot) {
        if let Some(runtime) = &self.runtime
            && snapshot.seq > 0
        {
            runtime.publish(
                snapshot.seq,
                &snapshot.protected_apps,
                &snapshot.window_allowed,
            );
        }
    }

    fn on_event(&mut self, event: &PrivacyEvent, _snapshot: &SessionSnapshot) {
        if let PrivacyEvent::WindowPidsReported { version, windows } = event
            && let Some(runtime) = &self.runtime
        {
            let _ = runtime.publish_windows(*version, windows.clone());
        }
    }

    fn status(&self, _snapshot: &SessionSnapshot) -> ModuleStatusReport {
        let meta = self.meta();
        let active = self.runtime.is_some();
        ModuleStatusReport {
            id: meta.id.into(),
            name_en: meta.name_en.into(),
            name_zh: meta.name_zh.into(),
            active,
            modifies_user_files: false,
            detail_en: if active {
                "Monitoring playback streams for locked apps".into()
            } else {
                "Inactive (missing runtime directory or session bus)".into()
            },
            detail_zh: if active {
                "正在监控锁定应用的音频播放流".into()
            } else {
                "未启用（缺少运行时目录或会话总线）".into()
            },
            file_status: ModuleFileStatus::default(),
        }
    }

    fn health_checks(&self) -> Vec<HealthCheckItem> {
        let has_pw = commands::is_available(Tool::PwDump) && commands::is_available(Tool::PwCli);
        let has_pa = commands::is_available(Tool::Pactl);
        if has_pw {
            vec![HealthCheckItem {
                module_id: "media".into(),
                check_id: "audio-tools".into(),
                severity: HEALTH_OK,
                summary_en:
                    "PipeWire CLI tools (pw-dump, pw-cli) are available for playback muting".into(),
                summary_zh: "PipeWire 工具（pw-dump、pw-cli）可用，支持锁定应用静音".into(),
                fix_en: String::new(),
                fix_zh: String::new(),
            }]
        } else if has_pa {
            vec![HealthCheckItem {
                module_id: "media".into(),
                check_id: "audio-tools".into(),
                severity: HEALTH_OK,
                summary_en: "pactl is available for PulseAudio playback muting".into(),
                summary_zh: "pactl 可用，支持 PulseAudio 播放静音".into(),
                fix_en: String::new(),
                fix_zh: String::new(),
            }]
        } else {
            vec![HealthCheckItem {
                module_id: "media".into(),
                check_id: "audio-tools".into(),
                severity: HEALTH_NOTE,
                summary_en: "Neither PipeWire CLI tools nor pactl were found; locked-app playback muting is unavailable".into(),
                summary_zh: "未找到 PipeWire 工具或 pactl，锁定应用播放静音不可用".into(),
                fix_en: "Install pipewire (providing pw-dump and pw-cli) to mute locked apps".into(),
                fix_zh: "安装 pipewire（提供 pw-dump 与 pw-cli）以启用锁定应用静音".into(),
            }]
        }
    }
}

// ---------------------------------------------------------------------------
// 6. Dolphin folder unlock integration (instance-owned FolderRuntime)
// ---------------------------------------------------------------------------

pub(crate) struct FoldersModule {
    runtime: Option<folders::FolderRuntime>,
    synced_online: bool,
    last_has_folders: bool,
}

impl FoldersModule {
    pub(crate) fn new() -> Self {
        Self {
            runtime: None,
            synced_online: false,
            last_has_folders: false,
        }
    }
}

impl PrivacyModule for FoldersModule {
    fn meta(&self) -> ModuleMeta {
        ModuleMeta {
            id: "folders",
            name_en: "Dolphin folder unlock",
            name_zh: "Dolphin 文件夹解锁联动",
            required_tools: &[],
            required_capabilities: &["session-dbus"],
            modifies_user_files: false,
        }
    }

    fn start(&mut self, ctx: &ModuleContext) {
        if !ctx.has_session_bus {
            return;
        }
        let mailbox = ctx.mailbox.clone();
        self.runtime = Some(folders::FolderRuntime::start(move || {
            mailbox.send_internal(InternalEvent::FolderUnlockFailed);
        }));
    }

    fn reconcile(&mut self, snapshot: &SessionSnapshot) {
        if !snapshot.daemon_online {
            self.synced_online = false;
            return;
        }
        let should_sync = !self.synced_online || self.last_has_folders != snapshot.has_folders;
        self.synced_online = true;
        self.last_has_folders = snapshot.has_folders;
        if should_sync && let Some(runtime) = &self.runtime {
            runtime.sync_folders();
        }
    }

    fn on_event(&mut self, event: &PrivacyEvent, _snapshot: &SessionSnapshot) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        match event {
            PrivacyEvent::GlobalLocked | PrivacyEvent::FoldersChanged => runtime.sync_folders(),
            PrivacyEvent::DolphinActivity { pid } => runtime.notify_dolphin(*pid),
            _ => {}
        }
    }

    fn status(&self, snapshot: &SessionSnapshot) -> ModuleStatusReport {
        let meta = self.meta();
        ModuleStatusReport {
            id: meta.id.into(),
            name_en: meta.name_en.into(),
            name_zh: meta.name_zh.into(),
            active: self.runtime.is_some() && snapshot.has_folders,
            modifies_user_files: false,
            detail_en: if snapshot.has_folders {
                "Watching Dolphin for locked folder entry".into()
            } else {
                "No protected folders registered".into()
            },
            detail_zh: if snapshot.has_folders {
                "正在监听 Dolphin 进入已锁定文件夹".into()
            } else {
                "尚未登记受保护文件夹".into()
            },
            file_status: ModuleFileStatus::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// 7. KWin window layer status & health adapter
// ---------------------------------------------------------------------------

pub(crate) struct WindowLayerModule {
    available: bool,
}

impl WindowLayerModule {
    pub(crate) fn new(available: bool) -> Self {
        Self { available }
    }
}

impl PrivacyModule for WindowLayerModule {
    fn meta(&self) -> ModuleMeta {
        ModuleMeta {
            id: "windows",
            name_en: "KWin window concealment",
            name_zh: "KWin 窗口隐藏",
            required_tools: &[],
            required_capabilities: &["org.kde.KWin"],
            modifies_user_files: false,
        }
    }

    fn status(&self, snapshot: &SessionSnapshot) -> ModuleStatusReport {
        let meta = self.meta();
        let protected = snapshot.protected_apps.len();
        let hidden = snapshot.hidden_window_count;
        ModuleStatusReport {
            id: meta.id.into(),
            name_en: meta.name_en.into(),
            name_zh: meta.name_zh.into(),
            active: self.available && protected > 0,
            modifies_user_files: false,
            detail_en: format!("{protected} protected apps, {hidden} hidden windows"),
            detail_zh: format!("{protected} 个受保护应用，{hidden} 个已隐藏窗口"),
            file_status: ModuleFileStatus::default(),
        }
    }

    fn health_checks(&self) -> Vec<HealthCheckItem> {
        match session_has_owner("org.kde.KWin") {
            Some(true) if self.available => vec![HealthCheckItem {
                module_id: "windows".into(),
                check_id: "kwin-scripting".into(),
                severity: HEALTH_OK,
                summary_en: "KWin scripting interface is available for window concealment".into(),
                summary_zh: "KWin 脚本接口可用，支持隐藏受保护应用窗口".into(),
                fix_en: String::new(),
                fix_zh: String::new(),
            }],
            Some(false) | Some(true) => vec![HealthCheckItem {
                module_id: "windows".into(),
                check_id: "kwin-scripting".into(),
                severity: HEALTH_NOTE,
                summary_en: "KWin window concealment is unavailable in this session; launch gating still applies".into(),
                summary_zh: "当前会话无法使用 KWin 窗口隐藏，应用启动拦截仍正常生效".into(),
                fix_en: "Run inside a KDE Plasma Wayland session with KWin scripting enabled".into(),
                fix_zh: "请在启用了 KWin 脚本的 KDE Plasma Wayland 会话中运行".into(),
            }],
            None => Vec::new(),
        }
    }
}
