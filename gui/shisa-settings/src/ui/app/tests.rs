use super::{Change, SettingsView};
use crate::assets::ShisaAssets;
use crate::backend::{BoxFuture, LaunchHistory, R, SettingsBackend};
use crate::icons::{IconResolver, ResolvedIcon};
use crate::state::*;
use crate::theme::apply_theme;
use crate::ui::restore::{RestoreView, WAIT_MAX_ATTEMPTS};
use gpui_kit::Focusable;
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Context, Entity, HeadlessAppContext, Render, TestAppContext,
    Window, px, size,
};
use shisa_core::dbus::{
    AppConfigSnapshot, AppStatus, FolderStatus, GlobalConfigSnapshot, InstalledAppRow,
    OptionChange, ResolvedApp,
};
use shisa_core::i18n::Language;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CHAT: &str = "com.tencent.wechat";
const TELEGRAM: &str = "io.github.tdesktop_x64.TDesktop";

#[derive(Default)]
struct Mock {
    writes: Mutex<Vec<String>>,
    folders: Mutex<Vec<FolderStatus>>,
    folder_lists: Mutex<usize>,
    folder_gate: Mutex<Option<async_channel::Receiver<()>>>,
    has_folders_gate: Mutex<Option<async_channel::Receiver<()>>>,
    folder_error: Mutex<bool>,
    has_folders_error: Mutex<bool>,
    no_protected_apps: bool,
    applied_grace: Mutex<Option<u64>>,
    scans: Mutex<usize>,
    scan_gate: Mutex<Option<async_channel::Receiver<()>>>,
    inventory_gate: Mutex<Option<(usize, async_channel::Receiver<()>)>>,
    status_gate: Mutex<Option<async_channel::Receiver<()>>>,
    undo_error: Mutex<Option<String>>,
    failed_reads: Mutex<usize>,
    hidden: Mutex<bool>,
    keep_hidden: bool,
    duplicate_name: bool,
    offline: bool,
    delayed: Mutex<Option<async_channel::Receiver<u64>>>,
    write_gate: Mutex<Option<async_channel::Receiver<R<()>>>>,
    missing_password: bool,
    locked: bool,
    recent_files: Mutex<bool>,
    grace_until_lock: Mutex<bool>,
    unlock_all_on_auth: Mutex<bool>,
    icons: bool,
}

fn folder_status(path: &str, state: &str) -> FolderStatus {
    FolderStatus {
        path: path.into(),
        state: state.into(),
    }
}

fn ready<T: Send + 'static>(value: T) -> BoxFuture<'static, T> {
    Box::pin(std::future::ready(value))
}

impl Mock {
    fn record(&self, value: String) -> BoxFuture<'static, R<()>> {
        self.writes.lock().unwrap().push(value);
        ready(Ok(()))
    }
}

impl SettingsBackend for Mock {
    fn app_version(&self) -> String {
        "1".into()
    }
    fn ui_language(&self) -> Language {
        Language::En
    }
    fn set_ui_language(&self, lang: Language) -> R<()> {
        self.writes.lock().unwrap().push(format!("{lang:?}"));
        Ok(())
    }
    fn agent_status(&self) -> BoxFuture<'_, R<bool>> {
        ready(Ok(!self.offline))
    }
    fn list_apps(&self) -> BoxFuture<'_, R<Vec<AppStatus>>> {
        if self.offline {
            return ready(Err("offline".into()));
        }
        if self.no_protected_apps {
            return ready(Ok(Vec::new()));
        }
        let path = "/usr/bin/wechat".to_string();
        let ayugram_unlocked = self.applied_grace.lock().unwrap().is_none();
        ready(Ok(vec![
            AppStatus {
                id: CHAT.into(),
                unlocked: false,
                configured_paths: vec![path.clone()],
                effective_paths: vec![path],
            },
            AppStatus {
                id: TELEGRAM.into(),
                unlocked: false,
                configured_paths: vec!["/usr/bin/64gram".into()],
                effective_paths: vec!["/usr/bin/64gram".into()],
            },
            AppStatus {
                id: "ayugram".into(),
                unlocked: ayugram_unlocked,
                configured_paths: vec![],
                effective_paths: vec![],
            },
        ]))
    }
    fn list_folders(&self) -> BoxFuture<'_, R<Vec<FolderStatus>>> {
        *self.folder_lists.lock().unwrap() += 1;
        let gate = self.folder_gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some(receiver) = gate {
                receiver.recv().await.unwrap();
            }
            if *self.folder_error.lock().unwrap() {
                return Err("folder read failed".into());
            }
            Ok(self.folders.lock().unwrap().clone())
        })
    }
    fn has_folders(&self) -> BoxFuture<'_, R<bool>> {
        let gate = self.has_folders_gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some(receiver) = gate {
                receiver.recv().await.unwrap();
            }
            if *self.has_folders_error.lock().unwrap() {
                return Err("folder registry read failed".into());
            }
            Ok(!self.folders.lock().unwrap().is_empty())
        })
    }
    fn folder(&self, action: &'static str, path: String) -> BoxFuture<'_, R<()>> {
        let mut folders = self.folders.lock().unwrap();
        folders.retain(|row| row.path != path);
        if action != "unprotect" {
            let status = if action == "unlock" {
                "unlocked"
            } else {
                "locked"
            };
            folders.push(FolderStatus {
                path: path.clone(),
                state: status.into(),
            });
        }
        self.record(format!("{action} {path}"))
    }
    fn list_installed(&self) -> BoxFuture<'_, R<Vec<InstalledAppRow>>> {
        *self.scans.lock().unwrap() += 1;
        let rows = [
            (
                TELEGRAM,
                if self.duplicate_name {
                    "WeChat"
                } else {
                    "64Gram Desktop"
                },
                "64gram",
            ),
            ("alma", "Alma", "alma"),
            ("amdgpu", "AMDGPU TOP (GUI)", "utilities-system-monitor"),
            ("studio", "Android Studio Rabbit Hole", "android-studio"),
            ("ark", "Ark", "ark"),
            ("ayugram", "AyuGram Desktop", "com.ayugram.desktop"),
            ("bitwarden", "Bitwarden", "bitwarden"),
            ("btrfs", "Btrfs Assistant", "btrfs-assistant"),
            ("cage", "Cage", "io.github.lee_xeo.Cage"),
            ("chatgpt", "ChatGPT", "chatgpt"),
            ("chromium", "Chromium", "chromium"),
            ("clawd", "Clawd on Desk", "clawd-on-desk"),
            ("cmake", "CMake", "CMakeSetup"),
            ("disk", "Disk Info", "QDiskInfo"),
            (CHAT, "WeChat", "wechat"),
        ]
        .into_iter()
        .map(|(id, name, icon)| InstalledAppRow {
            id: id.into(),
            name: name.into(),
            icon: icon.into(),
        })
        .collect();
        let gate = self.scan_gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some(receiver) = gate {
                receiver.recv().await.unwrap();
            }
            Ok(rows)
        })
    }
    fn app_config(&self, id: String) -> BoxFuture<'_, R<AppConfigSnapshot>> {
        let pending = self.delayed.lock().unwrap().take();
        let until_lock = *self.grace_until_lock.lock().unwrap();
        let notification_hiding = if id == TELEGRAM { "off" } else { "always" }.to_string();
        if pending.is_none()
            && let Some(grace) = *self.applied_grace.lock().unwrap()
            && (id == "ayugram" || id == CHAT)
        {
            return ready(Ok(AppConfigSnapshot {
                grace_seconds: grace,
                grace_until_lock: until_lock,
                autostart: false,
                protected: true,
                relock_after_unfocus_seconds: 1800,
                notification_hiding,
            }));
        }
        Box::pin(async move {
            let grace = if let Some(receiver) = pending {
                receiver.recv().await.unwrap()
            } else {
                3600
            };
            if id == TELEGRAM {
                return Ok(AppConfigSnapshot {
                    grace_seconds: 300,
                    grace_until_lock: until_lock,
                    autostart: false,
                    protected: true,
                    relock_after_unfocus_seconds: 1,
                    notification_hiding,
                });
            }
            Ok(AppConfigSnapshot {
                grace_seconds: grace,
                grace_until_lock: until_lock,
                autostart: false,
                protected: id == CHAT || id == "ayugram",
                relock_after_unfocus_seconds: 1800,
                notification_hiding,
            })
        })
    }
    fn resolve_app(&self, _: String) -> BoxFuture<'_, R<ResolvedApp>> {
        ready(Ok(ResolvedApp {
            paths: vec![],
            caveats: vec![],
        }))
    }
    fn notification_recognized(&self, _: String) -> BoxFuture<'_, bool> {
        ready(true)
    }
    fn file_changes_status(&self) -> BoxFuture<'_, R<Vec<shisa_core::privacy::ModuleFileStatus>>> {
        let notifications_pending = !self
            .writes
            .lock()
            .unwrap()
            .iter()
            .any(|write| write == "undo");
        let recent_pending = *self.recent_files.lock().unwrap();
        let gate = self.status_gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some(receiver) = gate {
                let _ = receiver.recv().await;
            }
            Ok(vec![
                shisa_core::privacy::ModuleFileStatus {
                    module_id: "notifications".into(),
                    name_en: "Notification hiding".into(),
                    name_zh: "通知隐藏".into(),
                    pending: notifications_pending,
                    targets: vec!["$XDG_CONFIG_HOME/plasmanotifyrc".into()],
                    item_count: u32::from(notifications_pending),
                    item_unit: "apps".into(),
                    snapshot_available: notifications_pending,
                    error: String::new(),
                },
                shisa_core::privacy::ModuleFileStatus {
                    module_id: "recent-files".into(),
                    name_en: "Recent files and locations".into(),
                    name_zh: "最近文件和位置".into(),
                    pending: recent_pending,
                    targets: if recent_pending {
                        vec![
                            "/home/user/.config/kdeglobals".into(),
                            "/home/user/.config/krunnerrc".into(),
                            "gsettings/remember-recent-files".into(),
                        ]
                    } else {
                        vec![]
                    },
                    item_count: if recent_pending { 3 } else { 0 },
                    item_unit: "settings".into(),
                    snapshot_available: recent_pending,
                    error: String::new(),
                },
            ])
        })
    }
    fn undo_file_changes(&self) -> BoxFuture<'_, R<()>> {
        if let Some(error) = self.undo_error.lock().unwrap().take() {
            return ready(Err(error));
        }
        *self.recent_files.lock().unwrap() = false;
        self.record("undo".into())
    }
    fn global_config(&self) -> BoxFuture<'_, R<GlobalConfigSnapshot>> {
        ready(Ok(GlobalConfigSnapshot {
            grace_seconds: 300,
            grace_until_lock: *self.grace_until_lock.lock().unwrap(),
            clear_on_screen_lock: true,
            prompt_timeout_seconds: 60,
            unlock_all_on_auth: *self.unlock_all_on_auth.lock().unwrap(),
            clear_clipboard_on_lock: false,
            disable_recent_files: *self.recent_files.lock().unwrap(),
        }))
    }
    fn recent_launches(&self) -> BoxFuture<'_, R<LaunchHistory>> {
        ready(Ok((
            vec![LaunchEntry {
                id: 1,
                at: now_unix_ms(),
                app: CHAT.into(),
                pid: 17,
                kind: "granted".into(),
                until: 0,
                resolved_at: 0,
            }],
            1,
            1,
            0,
        )))
    }
    fn refusals_since_lock(&self) -> BoxFuture<'_, R<LockRefusalSummary>> {
        ready(Ok(LockRefusalSummary {
            generation: 0,
            count: 0,
            apps: Vec::new(),
        }))
    }
    fn faillock_status(&self) -> BoxFuture<'_, R<FaillockStatus>> {
        ready(Ok(FaillockStatus {
            known: true,
            locked: self.locked,
            failures: 3,
            deny: 3,
            remaining_seconds: 8,
        }))
    }
    fn diagnostics(&self) -> BoxFuture<'_, R<DiagInfo>> {
        ready(Ok(DiagInfo {
            version: "1".into(),
            started: now_unix_ms(),
            reloaded: 0,
            failed: 0,
            apps: 2,
            marked: 1,
            config: "apps.toml".into(),
            admin_ready: !self.missing_password,
            config_failed: 0,
        }))
    }
    fn unlock(&self, id: String) -> BoxFuture<'_, R<()>> {
        if self.locked {
            return ready(Err("denied".into()));
        }
        self.record(format!("unlock {id}"))
    }
    fn set_protected(&self, id: String, on: bool) -> BoxFuture<'_, R<()>> {
        self.record(format!("protect {id} {on}"))
    }
    fn set_option(&self, id: String, option: OptionChange) -> BoxFuture<'_, R<()>> {
        match option {
            OptionChange::GraceSeconds(seconds) => {
                self.writes
                    .lock()
                    .unwrap()
                    .push(format!("grace {id} {seconds}"));
                let gate = self.write_gate.lock().unwrap().take();
                Box::pin(async move {
                    let outcome = if let Some(receiver) = gate {
                        receiver.recv().await.unwrap()
                    } else {
                        Ok(())
                    };
                    if outcome.is_ok() {
                        *self.applied_grace.lock().unwrap() = Some(seconds);
                        *self.grace_until_lock.lock().unwrap() = false;
                    }
                    outcome
                })
            }
            OptionChange::GraceUntilLock(on) => {
                *self.grace_until_lock.lock().unwrap() = on;
                self.record(format!("grace-until-lock {id} {on}"))
            }
            OptionChange::UnlockAllOnAuth(on) => {
                *self.unlock_all_on_auth.lock().unwrap() = on;
                self.record(format!("unlock-all {on}"))
            }
            OptionChange::Autostart(on) => self.record(format!("autostart {id} {on}")),
            OptionChange::RelockAfterUnfocusSeconds(seconds) => {
                self.record(format!("relock {id} {seconds}"))
            }
            OptionChange::NotificationHiding(mode) => {
                let mode = NotificationMode::from_wire(&mode);
                self.record(format!("notifications {id} {mode:?}"))
            }
            OptionChange::Paths(paths) => self.record(format!("paths {id} {paths:?}")),
            OptionChange::ClearOnScreenLock(on) => self.record(format!("clear {on}")),
            OptionChange::ClearClipboardOnLock(on) => self.record(format!("clipboard {on}")),
            OptionChange::DisableRecentFiles(on) => {
                *self.recent_files.lock().unwrap() = on;
                self.record(format!("recent-files {on}"))
            }
            OptionChange::PromptTimeoutSeconds(seconds) => {
                self.record(format!("timeout {seconds}"))
            }
        }
    }
    fn lock(&self, _: String, _: Option<Language>) -> BoxFuture<'_, R<Option<LockResult>>> {
        ready(Ok(Some(LockResult {
            summary: "Locked".into(),
            wait_for_inventory: false,
        })))
    }
    fn hidden_apps(&self) -> BoxFuture<'_, R<HashMap<String, u32>>> {
        if self.offline {
            return ready(Err("offline".into()));
        }
        let mut failures = self.failed_reads.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            return ready(Err("inventory unavailable".into()));
        }
        let mut gate = self.inventory_gate.lock().unwrap();
        let receiver = match gate.as_mut() {
            Some((0, _)) => gate.take().map(|(_, receiver)| receiver),
            Some((remaining, _)) => {
                *remaining -= 1;
                None
            }
            None => None,
        };
        let count = u32::from(*self.hidden.lock().unwrap());
        let mut counts = HashMap::from([(CHAT.into(), count)]);
        if self.duplicate_name {
            counts.insert(TELEGRAM.into(), 1);
        }
        Box::pin(async move {
            if let Some(receiver) = receiver {
                receiver.recv().await.unwrap();
            }
            Ok(counts)
        })
    }
    fn restore_hidden(&self, _: String) -> BoxFuture<'_, R<()>> {
        if self.locked {
            return ready(Err("denied".into()));
        }
        *self.hidden.lock().unwrap() = self.keep_hidden;
        ready(Ok(()))
    }
    fn icon(&self, name: String, pixels: u32) -> BoxFuture<'_, Option<ResolvedIcon>> {
        ready(if self.icons {
            IconResolver::default().resolve(&name, pixels)
        } else {
            None
        })
    }
    fn last_app(&self) -> Option<String> {
        Some(CHAT.into())
    }
    fn remember_last_app(&self, _: &str) {}
}

fn init(cx: &mut App) {
    gpui_kit::init(cx);
    cx.set_reduce_motion(true);
    apply_theme(false, None, cx);
}

fn mount_sized<View: Render>(
    cx: &mut TestAppContext,
    width: f32,
    height: f32,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<View>,
) -> (AnyWindowHandle, Entity<View>) {
    cx.update(init);
    let mut view = None;
    let handle = cx.open_window(size(px(width), px(height)), |window, cx| {
        let content = build(window, cx);
        view = Some(content.clone());
        Root::new(content, window, cx)
    });
    cx.run_until_parked();
    (handle.into(), view.unwrap())
}

fn mount<View: Render>(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<View>,
) -> (AnyWindowHandle, Entity<View>) {
    mount_sized(cx, 940., 620., build)
}

fn update<View: Render>(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    view: &Entity<View>,
    action: impl FnOnce(&mut View, &mut Window, &mut Context<View>),
) {
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| action(view, window, cx))
    })
    .unwrap();
    cx.run_until_parked();
}

fn restore(mock: Arc<Mock>, window: &mut Window, cx: &mut App) -> Entity<RestoreView> {
    *mock.hidden.lock().unwrap() = true;
    cx.new(|cx| {
        RestoreView::new(
            mock,
            Arc::new(|| ready(Err("settings failed".into()))),
            window,
            cx,
        )
    })
}

fn click(cx: &mut TestAppContext, handle: AnyWindowHandle, id: impl Into<gpui_kit::ElementId>) {
    cx.update_window(handle, |_, window, cx| window.click(id, cx))
        .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn narrow_help_popover_avoids_options(cx: &mut TestAppContext) {
    let (handle, _) = mount_sized(cx, 760., 520., |window, cx| {
        cx.new(|cx| SettingsView::new(Arc::new(Mock::default()), window, cx))
    });
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    click(cx, handle, "help-btn-notifications");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let popup = window.find("help-popup").bounds();
        let control = window.find("notifications").bounds();
        assert!(popup.top() >= px(0.) && popup.bottom() <= px(520.));
        assert!(
            popup.bottom() <= control.top(),
            "floating popover should open above options: popup={popup:?}, control={control:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn folder_help_floats_below_without_shifting_layout(cx: &mut TestAppContext) {
    let (handle, _) = mount_sized(cx, 760., 520., |window, cx| {
        cx.new(|cx| SettingsView::new(Arc::new(Mock::default()), window, cx))
    });
    click(cx, handle, "extensions");
    let add_before = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.find("folder-add").bounds()
        })
        .unwrap();
    click(cx, handle, "help-btn-folder");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let popup = window.find("help-popup").bounds();
        let button = window.find("help-btn-folder").bounds();
        let add = window.find("folder-add").bounds();
        assert_eq!(add, add_before);
        assert!(
            popup.top() >= button.bottom(),
            "folder help should open below top-row button: popup={popup:?}, button={button:?}"
        );
        assert!(popup.left() >= px(0.) && popup.right() <= px(760.));
        assert!(popup.top() >= px(0.) && popup.bottom() <= px(520.));
    })
    .unwrap();
}

#[gpui_kit::test]
fn help_escape_restores_focus_then_keyboard_changes_option(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount_sized(cx, 760., 520., |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, "help-btn-notifications");
    update(cx, handle, &view, |view, window, _| {
        assert_eq!(view.hint, Some("notifications"));
        assert!(view.help_focus["notifications"].is_focused(window));
    });
    cx.simulate_keystrokes(handle, "escape");
    update(cx, handle, &view, |view, window, _| {
        assert!(view.hint.is_none());
        assert!(view.help_focus["notifications"].is_focused(window));
    });
    cx.simulate_keystrokes(handle, "tab");
    cx.update_window(handle, |_, window, cx| window.press("enter", cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        *mock.writes.lock().unwrap(),
        [format!("notifications {CHAT} Off")]
    );
}

#[gpui_kit::test]
fn delayed_write_shows_inline_progress_blocks_double_click_and_recovers_on_cancel_or_retry(
    cx: &mut TestAppContext,
) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });

    // 1. Delayed write shows immediate pending feedback and ignores a rapid second click.
    let (tx, rx) = async_channel::bounded(1);
    *mock.write_gate.lock().unwrap() = Some(rx);
    click(cx, handle, ("grace", 1usize));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let state = view.read(cx);
        assert!(state.busy);
        assert_eq!(state.config.grace, 3600);
        assert!(window.try_find("saving-indicator").is_some());
    })
    .unwrap();
    click(cx, handle, ("grace", 2usize));
    assert_eq!(*mock.writes.lock().unwrap(), [format!("grace {CHAT} 300")]);

    // 2. Cancelling authentication reverts pending UI cleanly without an error banner.
    tx.try_send(Err("authentication cancelled".into())).unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let state = view.read(cx);
        assert!(!state.busy);
        assert!(state.pending.is_none());
        assert!(state.error.is_empty());
        assert_eq!(state.config.grace, 3600);
    });

    // 3. A real save error surfaces Retry and replays the write cleanly without a success toast.
    let (tx, rx) = async_channel::bounded(1);
    *mock.write_gate.lock().unwrap() = Some(rx);
    click(cx, handle, ("grace", 1usize));
    tx.try_send(Err("polkit error".into())).unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(view.read(cx).error, "polkit error");
        assert!(window.try_find("banner-retry").is_some());
    })
    .unwrap();
    click(cx, handle, "banner-retry");
    cx.update(|cx| {
        let state = view.read(cx);
        assert!(!state.busy);
        assert!(state.error.is_empty());
        assert!(state.toast.is_empty());
        assert_eq!(state.config.grace, 300);
    });
    assert_eq!(
        *mock.writes.lock().unwrap(),
        [
            format!("grace {CHAT} 300"),
            format!("grace {CHAT} 300"),
            format!("grace {CHAT} 300"),
        ]
    );
}

#[gpui_kit::test]
fn switching_apps_during_delayed_write_does_not_clobber_new_app(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    let (tx, rx) = async_channel::bounded(1);
    *mock.write_gate.lock().unwrap() = Some(rx);
    click(cx, handle, ("grace", 1usize));
    click(cx, handle, format!("app-{TELEGRAM}"));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let state = view.read(cx);
        assert_eq!(state.selected.as_deref(), Some(TELEGRAM));
        assert!(window.try_find("saving-indicator").is_none());
    })
    .unwrap();
    tx.try_send(Ok(())).unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let state = view.read(cx);
        assert!(!state.busy);
        assert_eq!(state.selected.as_deref(), Some(TELEGRAM));
        assert_eq!(state.config.relock, 1);
        assert_eq!(
            state.config.notifications.as_ref().map(|n| n.mode),
            Some(NotificationMode::Off)
        );
    });
}

#[gpui_kit::test]
fn header_deduplicates_title_sizes_narrow_segments_and_reveals_advanced(cx: &mut TestAppContext) {
    let (handle, _) = mount_sized(cx, 760., 400., |window, cx| {
        cx.new(|cx| SettingsView::new(Arc::new(Mock::default()), window, cx))
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("app-header-title").is_some());
        assert!(window.try_find("header-app-id").is_none());
        let notif_w = window.find("notifications").bounds().size.width;
        let relock_w = window.find("relock").bounds().size.width;
        assert!(
            notif_w < relock_w,
            "narrow notifications track should fit its content rather than stretching: notif={notif_w:?}, relock={relock_w:?}"
        );
    })
    .unwrap();
    click(cx, handle, "advanced");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        let app_id = window.find("coverage-app-id").bounds();
        assert!(
            app_id.bottom() <= px(400.),
            "expanding advanced in a short narrow window should reveal the first row: {app_id:?}"
        );
    })
    .unwrap();

    // Duplicate display names still disambiguate in the header.
    let dup = Arc::new(Mock {
        duplicate_name: true,
        ..Default::default()
    });
    let (dup_handle, _) = mount_sized(cx, 760., 520., |window, cx| {
        cx.new(|cx| SettingsView::new(dup, window, cx))
    });
    cx.update_window(dup_handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("header-app-id").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn first_screen_surfaces_setup_lockout_disclosure_and_choose_apps(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        missing_password: true,
        locked: true,
        no_protected_apps: true,
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock, window, cx))
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("password-notice").is_some());
        assert!(window.try_find("password-recheck").is_some());
        assert!(window.try_find("faillock-notice").is_some());
        assert!(window.try_find("faillock-details").is_none());
        assert!(window.try_find("choose-apps").is_some());
    })
    .unwrap();
    click(cx, handle, "faillock-details-toggle");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("faillock-details").is_some());
    })
    .unwrap();
    click(cx, handle, "choose-apps");
    update(cx, handle, &view, |view, window, cx| {
        assert_eq!(view.filter, SidebarFilter::All);
        assert!(view.search.read(cx).focus_handle(cx).is_focused(window));
    });
}

#[gpui_kit::test]
fn help_closes_on_escape_and_outside_click(cx: &mut TestAppContext) {
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(Arc::new(Mock::default()), window, cx))
    });
    click(cx, handle, "help-btn-notifications");
    cx.update(|cx| assert_eq!(view.read(cx).hint, Some("notifications")));
    cx.simulate_keystrokes(handle, "escape");
    cx.update(|cx| assert!(view.read(cx).hint.is_none()));
    click(cx, handle, "help-btn-relock");
    cx.update(|cx| assert_eq!(view.read(cx).hint, Some("relock")));
    click(cx, handle, ("filter", 1usize));
    cx.update(|cx| assert!(view.read(cx).hint.is_none()));
}

#[gpui_kit::test]
fn undo_retries_and_discards_pending_status_reads(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, "extensions");
    let card = cx.update(|cx| view.read(cx).files.clone().unwrap());
    *mock.undo_error.lock().unwrap() = Some("retry".into());
    update(cx, handle, &card, |card, window, cx| {
        card.start_confirm(window, cx);
        card.apply_undo(window, cx);
    });
    let (sender, receiver) = async_channel::bounded(1);
    *mock.status_gate.lock().unwrap() = Some(receiver);
    update(cx, handle, &card, |card, window, cx| {
        assert_eq!(card.action_error, "retry");
        assert!(card.can_undo());
        card.load_status(window, cx);
    });
    assert!(mock.status_gate.lock().unwrap().is_none());
    update(cx, handle, &card, |card, window, cx| {
        card.start_confirm(window, cx);
        card.apply_undo(window, cx);
    });
    drop(sender);
    cx.run_until_parked();
    cx.update(|cx| {
        let card = card.read(cx);
        assert!(card.restored);
        assert!(card.action_error.is_empty());
        assert!(!card.can_undo());
    });
}

#[gpui_kit::test]
fn file_changes_lists_recent_files_and_undo_clears_it(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, "extensions");
    let card = cx.update(|cx| view.read(cx).files.clone().unwrap());
    cx.update(|cx| {
        let card = card.read(cx);
        let recent = card.module("recent-files").unwrap();
        assert!(!card.can_undo() || !recent.pending);
        assert!(!recent.pending);
    });
    click(cx, handle, "recent-files");
    cx.update(|cx| {
        let card = card.read(cx);
        let recent = card.module("recent-files").unwrap();
        assert!(card.can_undo());
        assert!(recent.pending);
        assert_eq!(recent.targets.len(), 3);
        assert!(
            recent
                .targets
                .iter()
                .any(|t| t == "gsettings/remember-recent-files")
        );
    });
    update(cx, handle, &card, |card, window, cx| {
        card.start_confirm(window, cx);
        card.apply_undo(window, cx);
    });
    cx.update(|cx| {
        let card = card.read(cx);
        assert!(card.restored);
        assert!(!card.can_undo());
        assert!(!card.module("recent-files").unwrap().pending);
    });
    assert_eq!(*mock.writes.lock().unwrap(), ["recent-files true", "undo"]);
}

#[gpui_kit::test]
fn file_changes_collapses_paths_by_default_and_reveals_on_toggle_or_search(
    cx: &mut TestAppContext,
) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, "extensions");
    let card = cx.update(|cx| view.read(cx).files.clone().unwrap());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(!card.read(cx).open);
        assert!(window.try_find("file-changes-notifications-row").is_none());
        assert!(window.try_find("file-changes-recent-files-row").is_none());
    })
    .unwrap();
    click(cx, handle, "file-changes-undo");
    cx.update(|cx| {
        let card = card.read(cx);
        assert!(card.confirming);
        assert!(!card.open);
    });
    cx.simulate_keystrokes(handle, "escape");
    cx.update(|cx| assert!(!card.read(cx).confirming));
    click(cx, handle, "file-changes-toggle");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(card.read(cx).open);
        assert!(window.try_find("file-changes-notifications-row").is_some());
        assert!(window.try_find("file-changes-recent-files-row").is_some());
    })
    .unwrap();
    click(cx, handle, "file-changes-toggle");
    cx.update(|cx| assert!(!card.read(cx).open));
    click(cx, handle, "recent-files");
    update(cx, handle, &view, |view, window, cx| {
        view.settings_search
            .update(cx, |state, cx| state.replace_all("kdeglobals", window, cx));
    });
    cx.update(|cx| assert!(card.read(cx).open));
    update(cx, handle, &view, |view, window, cx| {
        view.settings_search
            .update(cx, |state, cx| state.replace_all("", window, cx));
    });
    cx.update(|cx| assert!(!card.read(cx).open));
}

#[gpui_kit::test]
fn moved_notes_open_via_help_buttons(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    update(cx, handle, &view, |view, _, cx| {
        view.advanced = true;
        cx.notify();
    });
    click(cx, handle, "help-btn-autostart");
    cx.update(|cx| assert_eq!(view.read(cx).hint, Some("autostart")));
    click(cx, handle, "general");
    click(cx, handle, "help-btn-clear");
    cx.update(|cx| assert_eq!(view.read(cx).hint, Some("clear")));
    click(cx, handle, "extensions");
    for id in ["folder", "recent", "clipboard"] {
        click(
            cx,
            handle,
            gpui_kit::SharedString::from(format!("help-btn-{id}")),
        );
        cx.update(|cx| assert_eq!(view.read(cx).hint, Some(id)));
        cx.simulate_keystrokes(handle, "escape");
        cx.update(|cx| assert!(view.read(cx).hint.is_none()));
    }
}

#[gpui_kit::test]
fn sidebar_filters_and_disabled_protection(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, ("filter", 1usize));
    cx.update(|cx| assert_eq!(view.read(cx).visible(cx).len(), 3));
    click(cx, handle, ("filter", 2usize));
    cx.update(|cx| assert_eq!(view.read(cx).visible(cx)[0].id, "ayugram"));
    click(cx, handle, ("filter", 0usize));
    click(cx, handle, "app-alma");
    cx.update(|cx| assert_eq!(view.read(cx).selected.as_deref(), Some("alma")));
    click(cx, handle, "protect");
    assert!(mock.writes.lock().unwrap().is_empty());
}

#[gpui_kit::test]
fn recent_files_control_toggles_from_extensions(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, "extensions");
    cx.update(|cx| {
        assert!(!view.read(cx).global.as_ref().unwrap().disable_recent_files);
    });
    click(cx, handle, "recent-files");
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.global.as_ref().unwrap().disable_recent_files);
        assert!(!view.busy);
    });
    click(cx, handle, "recent-files");
    cx.update(|cx| {
        assert!(!view.read(cx).global.as_ref().unwrap().disable_recent_files);
    });
    assert_eq!(
        *mock.writes.lock().unwrap(),
        ["recent-files true", "recent-files false"]
    );
}

#[gpui_kit::test]
fn folder_controls_refresh_after_each_change(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    mock.folders
        .lock()
        .unwrap()
        .push(folder_status("/home/user/Video library", "locked"));
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, "extensions");
    update(cx, handle, &view, |view, window, cx| {
        view.settings_search.update(cx, |state, cx| {
            state.replace_all("Video library", window, cx)
        });
    });
    click(cx, handle, ("folder-toggle", 0usize));
    click(cx, handle, ("folder-toggle", 0usize));
    click(cx, handle, ("folder-remove", 0usize));
    assert_eq!(
        *mock.writes.lock().unwrap(),
        [
            "unlock /home/user/Video library",
            "lock /home/user/Video library",
            "unprotect /home/user/Video library"
        ]
    );
}

#[gpui_kit::test]
fn changing_grace_refreshes_authorization_without_rescanning(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    update(cx, handle, &view, |view, window, cx| {
        view.select("ayugram".into(), window, cx)
    });
    cx.update(|cx| assert!(view.read(cx).current().unwrap().unlocked));
    let scans = *mock.scans.lock().unwrap();
    update(cx, handle, &view, |view, window, cx| {
        view.change(Change::Grace(0), window, cx);
    });
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.config.grace, 0);
        assert!(!view.current().unwrap().unlocked);
        assert!(!view.busy);
    });
    assert_eq!(*mock.scans.lock().unwrap(), scans);
}

#[gpui_kit::test]
fn changing_default_grace_refreshes_authorization_without_rescanning(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    let scans = *mock.scans.lock().unwrap();
    update(cx, handle, &view, |view, window, cx| {
        view.change(Change::DefaultGrace(0), window, cx);
    });
    cx.update(|cx| {
        let view = view.read(cx);
        let ayugram = view.apps.iter().find(|app| app.id == "ayugram").unwrap();
        assert!(!ayugram.unlocked);
        assert!(!view.busy);
    });
    assert_eq!(*mock.scans.lock().unwrap(), scans);
}

#[gpui_kit::test]
fn app_rows_do_not_wait_for_folder_reads(cx: &mut TestAppContext) {
    let (sender, receiver) = async_channel::bounded(1);
    let mock = Arc::new(Mock {
        has_folders_gate: Mutex::new(Some(receiver)),
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.apps_ready);
        assert!(view.selected.is_some());
        assert!(view.has_folders.is_none());
    });
    assert_eq!(*mock.folder_lists.lock().unwrap(), 0);
    sender.try_send(()).unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(view.read(cx).has_folders, Some(false)));
    click(cx, handle, "extensions");
    assert_eq!(*mock.folder_lists.lock().unwrap(), 1);
    cx.update(|cx| {
        assert!(matches!(&view.read(cx).folders, Some(Ok(rows)) if rows.is_empty()));
    });
}

#[gpui_kit::test]
fn folder_search_matches_visible_rows_and_actions(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        folders: Mutex::new(vec![
            folder_status(
                "/home/user/Videos/Archive/Family/Original/Final/Camera-A",
                "locked",
            ),
            folder_status(
                "/home/user/Videos/Archive/Family/Original/Final/Camera-B",
                "locked",
            ),
            folder_status("/home/user/Videos/Other", "unavailable"),
        ]),
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, "extensions");
    update(cx, handle, &view, |view, window, cx| {
        view.settings_search
            .update(cx, |state, cx| state.replace_all("Camera-B", window, cx));
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(("folder-path", 0usize)).is_none());
        assert!(window.try_find(("folder-path", 1usize)).is_some());
        assert!(window.try_find(("folder-path", 2usize)).is_none());
    })
    .unwrap();
    update(cx, handle, &view, |view, window, cx| {
        view.settings_search
            .update(cx, |state, cx| state.replace_all("Retry lock", window, cx));
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(("folder-path", 0usize)).is_none());
        assert!(window.try_find(("folder-path", 1usize)).is_none());
        assert!(window.try_find(("folder-path", 2usize)).is_some());
    })
    .unwrap();
    update(cx, handle, &view, |view, window, cx| {
        view.settings_search
            .update(cx, |state, cx| state.replace_all("Camera-B", window, cx));
    });
    click(cx, handle, ("folder-toggle", 1usize));
    assert_eq!(
        *mock.writes.lock().unwrap(),
        ["unlock /home/user/Videos/Archive/Family/Original/Final/Camera-B"]
    );
}

#[gpui_kit::test]
fn folder_search_finds_unlock_action(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        folders: Mutex::new(vec![folder_status("/home/user/Photos", "locked")]),
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, "extensions");
    update(cx, handle, &view, |view, window, cx| {
        view.settings_search
            .update(cx, |state, cx| state.replace_all("Unlock", window, cx));
    });
    click(cx, handle, ("folder-toggle", 0usize));
    assert_eq!(*mock.writes.lock().unwrap(), ["unlock /home/user/Photos"]);
}

#[gpui_kit::test]
fn folder_path_expands_to_the_full_path(cx: &mut TestAppContext) {
    let path = "/home/user/Videos/Archive/Family/Original/Final/Camera-A";
    let mock = Arc::new(Mock {
        folders: Mutex::new(vec![folder_status(path, "locked")]),
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, "extensions");
    click(cx, handle, ("folder-path", 0usize));
    cx.update(|cx| assert_eq!(view.read(cx).expanded_folder.as_deref(), Some(path)));
    click(cx, handle, ("folder-path", 0usize));
    cx.update(|cx| assert!(view.read(cx).expanded_folder.is_none()));
}

#[gpui_kit::test]
fn folder_change_keeps_controls_disabled_until_details_refresh(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        folders: Mutex::new(vec![folder_status("/home/user/Photos", "locked")]),
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, "extensions");
    let (sender, receiver) = async_channel::bounded(1);
    *mock.folder_gate.lock().unwrap() = Some(receiver);
    click(cx, handle, ("folder-toggle", 0usize));
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.busy);
        assert!(view.folder_refresh_pending);
        assert!(view.folders.is_none());
        assert!(view.reads.folders.is_some());
    });
    sender.try_send(()).unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(!view.busy);
        assert!(!view.folder_refresh_pending);
        assert!(matches!(
            &view.folders,
            Some(Ok(rows)) if rows.len() == 1 && rows[0].state == "unlocked"
        ));
    });
}

#[gpui_kit::test]
fn folder_read_failure_keeps_lock_all_and_warns(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        no_protected_apps: true,
        folders: Mutex::new(vec![folder_status("/home/user/Photos", "locked")]),
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    *mock.folder_error.lock().unwrap() = true;
    *mock.has_folders_error.lock().unwrap() = true;
    click(cx, handle, "extensions");
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.has_folders, Some(true));
        assert_eq!(view.health(), ("health.folders", HealthLevel::Warn));
        assert!(matches!(&view.folders, Some(Err(_))));
    });
    click(cx, handle, "lock-all");
    cx.update(|cx| assert_eq!(view.read(cx).toast, "Locked"));
}

#[gpui_kit::test]
fn unknown_folder_status_warns_and_retries(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        no_protected_apps: true,
        folders: Mutex::new(vec![folder_status("/home/user/Photos", "locked")]),
        folder_error: Mutex::new(true),
        has_folders_error: Mutex::new(true),
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, "extensions");
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.has_folders, None);
        assert_eq!(view.health(), ("health.folders", HealthLevel::Warn));
        assert!(matches!(&view.folders, Some(Err(_))));
    });
    click(cx, handle, "lock-all");
    cx.update(|cx| assert!(view.read(cx).toast.is_empty()));
    *mock.folder_error.lock().unwrap() = false;
    *mock.has_folders_error.lock().unwrap() = false;
    click(cx, handle, "folder-retry");
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.has_folders, Some(true));
        assert_eq!(view.health(), ("health.ok", HealthLevel::Ok));
        assert!(matches!(&view.folders, Some(Ok(rows)) if rows.len() == 1));
    });
}

#[gpui_kit::test]
fn unavailable_folder_warns_and_keeps_lock_all(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        no_protected_apps: true,
        folders: Mutex::new(vec![folder_status("/home/user/Photos", "unavailable")]),
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, "extensions");
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(
            view.health(),
            ("health.folderUnavailable", HealthLevel::Warn)
        );
        assert_eq!(view.has_folders, Some(true));
    });
    click(cx, handle, "lock-all");
    cx.update(|cx| assert_eq!(view.read(cx).toast, "Locked"));
}

#[gpui_kit::test]
fn notifications_clipboard_and_language_controls(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    click(cx, handle, ("notifications", 2usize));
    assert!(mock.writes.lock().unwrap().is_empty());
    click(cx, handle, ("notifications", 1usize));
    click(cx, handle, ("notifications", 0usize));
    click(cx, handle, "extensions");
    click(cx, handle, "clipboard");
    click(cx, handle, "general");
    click(cx, handle, ("language", 0usize));
    cx.update(|cx| assert_eq!(view.read(cx).lang, Language::ZhCn));
    assert_eq!(
        *mock.writes.lock().unwrap(),
        [
            format!("notifications {CHAT} WithWindows"),
            format!("notifications {CHAT} Off"),
            "clipboard true".into(),
            "ZhCn".into(),
        ]
    );
}

#[gpui_kit::test]
fn slow_startup_preserves_navigation(cx: &mut TestAppContext) {
    let (sender, receiver) = async_channel::bounded(1);
    let mock = Arc::new(Mock {
        scan_gate: Mutex::new(Some(receiver)),
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock, window, cx))
    });
    click(cx, handle, "general");
    sender.try_send(()).unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.apps_ready);
        assert_eq!(view.page, SettingsPage::General);
        assert!(view.selected.is_none());
    });
}

#[gpui_kit::test]
fn offline_services_disable_lock_all(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        offline: true,
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock, window, cx))
    });
    click(cx, handle, "general");
    click(cx, handle, "lock-all");
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.health(), ("health.bothOff", HealthLevel::Bad));
        assert!(view.toast.is_empty());
    });
}

#[gpui_kit::test]
fn sidebar_pointer_keyboard_and_search(cx: &mut TestAppContext) {
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(Arc::new(Mock::default()), window, cx))
    });
    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
    visual.simulate_click(gpui_kit::point(px(74.), px(149.)), Default::default());
    cx.run_until_parked();
    update(cx, handle, &view, |view, window, cx| {
        assert!(view.list_focus.is_focused(window));
        assert_eq!(view.selected.as_ref(), Some(&view.visible(cx)[0].id));
    });
    cx.simulate_keystrokes(handle, "down");
    update(cx, handle, &view, |view, _, cx| {
        assert_eq!(view.roving.as_ref(), Some(&view.visible(cx)[1].id));
        assert_eq!(view.selected.as_ref(), Some(&view.visible(cx)[0].id));
    });
    cx.update_window(handle, |_, window, cx| window.press("enter", cx))
        .unwrap();
    cx.run_until_parked();
    update(cx, handle, &view, |view, window, cx| {
        assert_eq!(view.selected.as_ref(), Some(&view.visible(cx)[1].id));
        view.search.read(cx).focus_handle(cx).focus(window, cx);
    });
    cx.simulate_input(handle, "WeChat");
    update(cx, handle, &view, |view, _, cx| {
        assert_eq!(view.visible(cx).len(), 1);
        assert_eq!(view.visible(cx)[0].id, CHAT);
    });
    cx.simulate_keystrokes(handle, "escape");
    cx.update(|cx| assert!(view.read(cx).search.read(cx).value().is_empty()));
}

#[gpui_kit::test]
fn path_and_timeout_commit_only_valid_edits(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    update(cx, handle, &view, |view, window, cx| {
        view.advanced = true;
        view.path.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    });
    cx.simulate_input(handle, "/opt/测试");
    cx.simulate_keystrokes(handle, "enter");
    update(cx, handle, &view, |view, window, cx| {
        assert_eq!(
            *mock.writes.lock().unwrap(),
            [format!("paths {CHAT} [\"/usr/bin/wechat\", \"/opt/测试\"]")]
        );
        view.navigate(SettingsPage::General, window, cx);
    });
    for value in ["4", "86", "20"] {
        update(cx, handle, &view, |view, window, cx| {
            view.timeout.read(cx).focus_handle(cx).focus(window, cx);
            view.timeout
                .update(cx, |input, cx| input.replace_all(value, window, cx));
        });
        cx.simulate_keystrokes(handle, "enter");
    }
    update(cx, handle, &view, |view, window, cx| {
        view.language(Language::ZhCn, window, cx);
        assert_eq!(view.lang, Language::ZhCn);
    });
    assert_eq!(&mock.writes.lock().unwrap()[1..], &["timeout 20", "ZhCn"]);
}

#[gpui_kit::test]
fn a_second_edit_waits_for_the_saved_value(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    let (sender, receiver) = async_channel::bounded(1);
    *mock.delayed.lock().unwrap() = Some(receiver);
    update(cx, handle, &view, |view, window, cx| {
        view.change(Change::Grace(45), window, cx)
    });
    update(cx, handle, &view, |view, window, cx| {
        assert!(view.busy);
        view.change(Change::Grace(45), window, cx);
    });
    sender.try_send(45).unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(!view.read(cx).busy);
        assert_eq!(view.read(cx).config.grace, 45);
    });
    assert_eq!(*mock.writes.lock().unwrap(), [format!("grace {CHAT} 45")]);
}

#[gpui_kit::test]
fn newer_selection_wins_even_for_the_same_app(cx: &mut TestAppContext) {
    let (sender, receiver) = async_channel::bounded(1);
    let mock = Arc::new(Mock {
        delayed: Mutex::new(Some(receiver)),
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock, window, cx))
    });
    update(cx, handle, &view, |view, window, cx| {
        assert_eq!(view.selected.as_deref(), Some(CHAT));
        assert!(!view.config.ready);
        view.select(CHAT.into(), window, cx);
    });
    let _ = sender.try_send(1);
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(view.read(cx).config.grace, 3600));
}

#[test]
fn live_appearance_wins_over_the_initial_read() {
    let mut tracker = SchemeTracker::default();
    tracker.apply_signal(Some(true));
    assert_eq!(tracker.apply_initial_read(Some(false)), None);
    assert!(tracker.is_dark());
}

#[gpui_kit::test]
fn general_search_and_undo_confirmation(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    update(cx, handle, &view, |view, window, cx| {
        view.navigate(SettingsPage::General, window, cx)
    });
    update(cx, handle, &view, |view, window, cx| {
        assert!(!view.global.as_ref().unwrap().clipboard_on_lock);
        view.settings_search
            .update(cx, |state, cx| state.replace_all("APPS.TOML", window, cx));
    });
    update(cx, handle, &view, |view, window, cx| {
        assert!(view.diag_open);
        view.settings_search
            .update(cx, |state, cx| state.replace_all("", window, cx));
    });
    update(cx, handle, &view, |view, window, cx| {
        assert!(!view.diag_open);
        view.navigate(SettingsPage::Extensions, window, cx);
    });
    update(cx, handle, &view, |view, window, cx| {
        view.files
            .as_ref()
            .unwrap()
            .update(cx, |files, cx| files.start_confirm(window, cx));
    });
    cx.simulate_keystrokes(handle, "escape");
    update(cx, handle, &view, |view, window, cx| {
        view.files.as_ref().unwrap().update(cx, |files, cx| {
            assert!(!files.confirming);
            files.apply_undo(window, cx);
            assert!(mock.writes.lock().unwrap().is_empty());
            files.start_confirm(window, cx);
        });
    });
    cx.update_window(handle, |_, window, cx| window.press("enter", cx))
        .unwrap();
    update(cx, handle, &view, |view, window, cx| {
        view.files.as_ref().unwrap().update(cx, |files, cx| {
            assert!(!files.confirming);
            assert!(mock.writes.lock().unwrap().is_empty());
            files.start_confirm(window, cx);
            files.apply_undo(window, cx);
        });
    });
    assert_eq!(*mock.writes.lock().unwrap(), ["undo"]);
}

#[gpui_kit::test]
fn invalid_paths_are_rejected(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    update(cx, handle, &view, |view, window, cx| {
        view.path
            .update(cx, |state, cx| state.set_value("relative", window, cx));
        view.add_path(window, cx);
        assert!(!view.error.is_empty());
    });
    assert!(mock.writes.lock().unwrap().is_empty());
}

#[gpui_kit::test]
fn unlock_all_and_grace_until_lock_controls(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock.clone(), window, cx))
    });
    // Per-app Until lock segment (index 4: Every time, 5m, 30m, 1h, Until lock, Custom).
    update(cx, handle, &view, |view, window, cx| {
        view.select(CHAT.into(), window, cx);
    });
    click(cx, handle, ("grace", 4usize));
    cx.update(|cx| {
        assert!(view.read(cx).config.grace_until_lock);
        assert!(!view.read(cx).custom_grace);
    });
    // Switching back to 5 minutes (index 1) from Until lock writes grace_seconds.
    click(cx, handle, ("grace", 1usize));
    cx.update(|cx| {
        assert!(!view.read(cx).config.grace_until_lock);
    });

    // Global General page: Until lock, back to 5m (same numeric default 300), and unlock-all switch + help.
    click(cx, handle, "general");
    click(cx, handle, ("grace", 4usize));
    cx.update(|cx| {
        let global = view.read(cx).global.as_ref().unwrap();
        assert!(global.grace_until_lock);
        assert!(!view.read(cx).custom_default);
    });
    click(cx, handle, ("grace", 1usize));
    cx.update(|cx| {
        let global = view.read(cx).global.as_ref().unwrap();
        assert!(!global.grace_until_lock);
    });
    click(cx, handle, "help-btn-unlock_all");
    cx.update(|cx| assert_eq!(view.read(cx).hint, Some("unlock_all")));
    click(cx, handle, "unlock-all");
    cx.update(|cx| {
        let global = view.read(cx).global.as_ref().unwrap();
        assert!(global.unlock_all_on_auth);
    });
    let writes = mock.writes.lock().unwrap().clone();
    assert!(writes.contains(&format!("grace-until-lock {CHAT} true")));
    assert!(writes.contains(&format!("grace {CHAT} 300")));
    assert!(writes.contains(&"grace-until-lock  true".to_string()));
    assert!(writes.contains(&"grace  300".to_string()));
    assert!(writes.contains(&"unlock-all true".to_string()));
}

#[gpui_kit::test]
fn authentication_failure_preserves_lockout_details(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        locked: true,
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| SettingsView::new(mock, window, cx))
    });
    update(cx, handle, &view, |view, window, cx| {
        assert_eq!(view.health().1, HealthLevel::Warn);
        view.change(Change::Unlock, window, cx);
    });
    cx.update(|cx| {
        assert!(
            view.read(cx)
                .error
                .contains("faillock --user shisa-lock --reset")
        )
    });
}

#[gpui_kit::test]
fn duplicate_restore_names_show_ids_in_stable_order(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        duplicate_name: true,
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| restore(mock, window, cx));
    for _ in 0..2 {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let rows = &view.read(cx).rows;
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].name, rows[1].name);
            assert_eq!(rows[0].id, CHAT);
            assert_eq!(rows[1].id, TELEGRAM);
            for index in 0..rows.len() {
                assert!(window.try_find(("restore-app-id", index)).is_some());
            }
        })
        .unwrap();
        update(cx, handle, &view, |view, window, cx| {
            view.reload(window, cx)
        });
    }
}

#[gpui_kit::test]
fn restore_rows_show_before_installed_names_arrive(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (sender, receiver) = async_channel::bounded(1);
    *mock.scan_gate.lock().unwrap() = Some(receiver);
    let (handle, view) = mount(cx, |window, cx| restore(mock.clone(), window, cx));
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(!view.loading);
        assert_eq!(view.rows.len(), 1);
        assert_eq!(view.rows[0].id, CHAT);
        assert_eq!(view.rows[0].name, CHAT);
    });
    sender.try_send(()).unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(view.read(cx).rows[0].name, "WeChat"));
    update(cx, handle, &view, |view, _, _| {
        assert_eq!(view.rows[0].name, "WeChat");
    });
}

#[gpui_kit::test]
fn unconfirmed_restore_keeps_the_panel_open(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        keep_hidden: true,
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| restore(mock, window, cx));
    update(cx, handle, &view, |view, window, cx| {
        view.wait_interval = Duration::ZERO;
        view.restore(CHAT.into(), window, cx);
    });
    cx.update(|cx| {
        assert_eq!(view.read(cx).rows.len(), 1);
        assert_eq!(
            view.read(cx).error,
            "Could not restore the window. Try again."
        );
    });
}

#[gpui_kit::test]
fn settings_error_survives_restore_refresh(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| restore(mock.clone(), window, cx));
    let (sender, receiver) = async_channel::bounded(1);
    *mock.inventory_gate.lock().unwrap() = Some((1, receiver));
    cx.simulate_keystrokes(handle, "enter");
    update(cx, handle, &view, |view, window, cx| {
        assert!(view.opening.is_some());
        view.open_settings(window, cx);
    });
    sender.try_send(()).unwrap();
    cx.run_until_parked();
    cx.dispatcher.advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    cx.update(|cx| assert!(view.read(cx).notice.is_empty()));
    cx.update(|cx| assert_eq!(view.read(cx).error, "settings failed"));
}

#[gpui_kit::test]
fn refresh_and_restore_share_an_expired_scan(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| restore(mock.clone(), window, cx));
    let (sender, receiver) = async_channel::bounded(1);
    *mock.scan_gate.lock().unwrap() = Some(receiver);
    cx.dispatcher.advance_clock(Duration::from_secs(31));
    update(cx, handle, &view, |view, window, cx| {
        view.reload(window, cx)
    });
    cx.simulate_keystrokes(handle, "enter");
    assert_eq!(*mock.scans.lock().unwrap(), 2);
    cx.update(|cx| assert_eq!(view.read(cx).notice, "Restored."));
    sender.try_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(*mock.scans.lock().unwrap(), 2);
}

#[gpui_kit::test]
fn failed_inventory_reads_cannot_confirm_a_restore(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| restore(mock.clone(), window, cx));
    *mock.failed_reads.lock().unwrap() = WAIT_MAX_ATTEMPTS;
    update(cx, handle, &view, |view, window, cx| {
        view.wait_interval = Duration::ZERO;
        view.restore(CHAT.into(), window, cx);
    });
    cx.dispatcher.advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    cx.update(|cx| {
        assert!(view.read(cx).rows.is_empty());
        assert_eq!(
            view.read(cx).error,
            "Could not restore the window. Try again."
        );
    });
}

#[gpui_kit::test]
fn restore_keeps_known_folder_protection_when_refresh_fails(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        no_protected_apps: true,
        folders: Mutex::new(vec![folder_status("/home/user/Photos", "locked")]),
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| {
            RestoreView::new(
                mock.clone(),
                Arc::new(|| ready(Err("settings failed".into()))),
                window,
                cx,
            )
        })
    });
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.has_protected, Some(true));
        assert!(!view.folders_failed);
    });
    *mock.has_folders_error.lock().unwrap() = true;
    update(cx, handle, &view, |view, window, cx| {
        view.reload(window, cx)
    });
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.has_protected, Some(true));
        assert!(view.folders_failed);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("restore-folder-retry").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn restore_folder_read_failure_is_unknown_not_empty(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock {
        no_protected_apps: true,
        has_folders_error: Mutex::new(true),
        ..Default::default()
    });
    let (handle, view) = mount(cx, |window, cx| {
        cx.new(|cx| {
            RestoreView::new(
                mock.clone(),
                Arc::new(|| ready(Err("settings failed".into()))),
                window,
                cx,
            )
        })
    });
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.has_protected, None);
        assert!(view.folders_failed);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("restore-folder-retry").is_some());
    })
    .unwrap();
    *mock.has_folders_error.lock().unwrap() = false;
    click(cx, handle, "restore-folder-retry");
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.has_protected, Some(false));
        assert!(!view.folders_failed);
    });
}

#[gpui_kit::test]
fn restore_closes_only_after_confirming_the_last_window(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| restore(mock.clone(), window, cx));
    *mock.failed_reads.lock().unwrap() = 1;
    cx.simulate_keystrokes(handle, "enter");
    cx.update(|cx| assert!(view.read(cx).opening.is_some()));
    cx.dispatcher.advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(view.read(cx).notice, "Restored."));
    assert_eq!(cx.windows().len(), 1);
    cx.dispatcher.advance_clock(Duration::from_millis(560));
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
}

#[gpui_kit::test]
fn locking_cancels_auto_close_after_last_restore(cx: &mut TestAppContext) {
    let mock = Arc::new(Mock::default());
    let (handle, view) = mount(cx, |window, cx| restore(mock.clone(), window, cx));
    update(cx, handle, &view, |view, window, cx| {
        view.reload(window, cx)
    });
    cx.simulate_keystrokes(handle, "enter");
    update(cx, handle, &view, |view, window, cx| {
        assert!(view.rows.is_empty());
        assert_eq!(view.notice, "Restored.");
        view.lock_all(window, cx);
    });
    cx.dispatcher.advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    cx.update(|cx| assert_eq!(view.read(cx).notice, "Locked"));
    assert_eq!(*mock.scans.lock().unwrap(), 1);
}

#[test]
#[ignore = "requires a Vulkan renderer and desktop fonts"]
fn render_settings_windows() {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(ShisaAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(init);
    let mock = Arc::new(Mock {
        icons: true,
        folders: Mutex::new(vec![
            folder_status(
                "/home/user/Videos/Archive/Family recordings/Original footage/2026/December/Edited/Final/Camera-A",
                "locked",
            ),
            folder_status(
                "/home/user/Videos/Archive/Family recordings/Original footage/2026/December/Edited/Final/Camera-B",
                "locked",
            ),
            folder_status("/home/user/Videos/Other", "unavailable"),
        ]),
        ..Default::default()
    });
    let capture = |cx: &mut HeadlessAppContext, handle, name: &str| {
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.capture_screenshot(handle)
            .unwrap()
            .save(std::env::temp_dir().join(format!("shisa-{name}.png")))
            .unwrap();
    };
    for (width, height, dark) in [(940., 620., false), (760., 520., true)] {
        cx.update(|cx| apply_theme(dark, None, cx));
        let mut entity = None;
        let handle = cx
            .open_window(size(px(width), px(height)), |window, cx| {
                let view = cx.new(|cx| SettingsView::new(mock.clone(), window, cx));
                entity = Some(view.clone());
                cx.new(|cx| Root::new(view, window, cx))
            })
            .unwrap()
            .into();
        let view = entity.unwrap();
        cx.simulate_window_scale_factor_change(handle, 1.25);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.select(TELEGRAM.into(), window, cx))
        })
        .unwrap();
        capture(&mut cx, handle, &format!("app-{width}"));
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.select(CHAT.into(), window, cx);
                view.language(Language::ZhCn, window, cx);
            })
        })
        .unwrap();
        capture(&mut cx, handle, &format!("zh-{width}"));
        cx.update_window(handle, |_, window, cx| {
            window.click("help-btn-notifications", cx);
            window.render_frame(cx);
            let popup = window.find("help-popup").bounds();
            assert!(popup.top() >= px(0.) && popup.bottom() <= px(height));
            assert!(popup.left() >= px(0.) && popup.right() <= px(width));
        })
        .unwrap();
        capture(&mut cx, handle, &format!("help-{width}"));
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |view, cx| {
                view.hide_hint(cx);
                view.advanced = true;
                cx.notify();
            })
        })
        .unwrap();
        capture(&mut cx, handle, &format!("advanced-{width}"));
        for page in [
            SettingsPage::General,
            SettingsPage::Extensions,
            SettingsPage::Activity,
        ] {
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| view.navigate(page, window, cx))
            })
            .unwrap();
            capture(&mut cx, handle, &format!("{page:?}-{width}"));
        }
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.navigate(SettingsPage::Extensions, window, cx);
                view.language(Language::En, window, cx);
            })
        })
        .unwrap();
        capture(&mut cx, handle, &format!("folders-{width}"));
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.apps.iter_mut().for_each(|app| app.protected = false);
                view.has_folders = Some(true);
                view.folders = Some(Err("service unavailable".into()));
                view.registration_failed = true;
                view.language(Language::ZhCn, window, cx);
                cx.notify();
            })
        })
        .unwrap();
        capture(&mut cx, handle, &format!("read-error-{width}"));
    }
    let handle = cx
        .open_window(size(px(384.), px(400.)), |window, cx| {
            let panel = restore(mock, window, cx);
            cx.new(|cx| Root::new(panel, window, cx))
        })
        .unwrap();
    capture(&mut cx, handle.into(), "restore");
}
