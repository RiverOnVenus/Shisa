use super::components::*;
use super::file_changes::FileChangesCard;
use crate::assets::*;
use crate::backend::SettingsBackend;
use crate::format::*;
use crate::i18n::{LANGUAGES, plural, t, t_args};
use crate::icons::ResolvedIcon;
use crate::state::*;
use crate::theme::*;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use shisa_core::i18n::Language;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

mod controls;
mod detail;
mod general;
mod layout;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Search,
    SettingsSearch,
    Grace,
    Relock,
    DefaultGrace,
    Timeout,
    Path,
}

#[derive(Clone)]
enum Change {
    Protect(bool),
    Grace(u64),
    GraceUntilLock,
    Relock(u64),
    Autostart(bool),
    Notifications(NotificationMode),
    Paths(Vec<String>),
    Folder(&'static str, String),
    DefaultGrace(u64),
    DefaultGraceUntilLock,
    UnlockAll(bool),
    Clear(bool),
    Clipboard(bool),
    RecentFiles(bool),
    Timeout(u64),
    LockAll,
    Revoke,
    Unlock,
}

#[derive(Clone, PartialEq)]
enum PendingControl {
    Protect(bool),
    Grace(u64),
    GraceUntilLock,
    Relock(u64),
    Autostart(bool),
    Notifications(NotificationMode),
    Paths,
    Folder(String),
    DefaultGrace(u64),
    DefaultGraceUntilLock,
    UnlockAll(bool),
    Clear(bool),
    Clipboard(bool),
    RecentFiles(bool),
    Timeout(u64),
    LockAll,
    Revoke,
    Unlock,
}

struct PendingChange {
    app_id: String,
    control: PendingControl,
    status_key: &'static str,
}

#[derive(Clone)]
struct FailedChange {
    app_id: String,
    change: Change,
}

fn is_auth_cancelled(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("authentication cancelled")
        || lower.contains("authentication canceled")
        || err.contains("认证取消")
}

#[derive(Default)]
struct Reads {
    apps: Option<Task<()>>,
    folders: Option<Task<()>>,
    agent: Option<Task<()>>,
    selection: Option<Task<()>>,
    global: Option<Task<()>>,
    diagnostics: Option<Task<()>>,
    faillock: Option<Task<()>>,
    recent: Option<Task<()>>,
    activity: Option<Task<()>>,
}

pub struct SettingsView {
    backend: Arc<dyn SettingsBackend>,
    lang: Language,
    page: SettingsPage,
    apps: Vec<AppEntry>,
    folders: Option<Result<Vec<shisa_core::dbus::FolderRow>, String>>,
    folders_generation: u64,
    folder_refresh_pending: bool,
    has_folders: Option<bool>,
    registration_failed: bool,
    expanded_folder: Option<String>,
    apps_ready: bool,
    icons: HashMap<String, Option<ResolvedIcon>>,
    icon_size: u32,
    filter: SidebarFilter,
    selected: Option<String>,
    roving: Option<String>,
    list_focus: FocusHandle,
    sidebar_scroll: ScrollHandle,
    scroll: ScrollHandle,
    config: AppConfigState,
    resolved: Option<Vec<String>>,
    notes: Vec<String>,
    advanced: bool,
    reveal_advanced: bool,
    custom_grace: bool,
    global: Option<GlobalConfigState>,
    recent_files: Option<bool>,
    custom_default: bool,
    files: Option<Entity<FileChangesCard>>,
    diag_open: bool,
    faillock_details: bool,
    diag: Option<DiagInfo>,
    faillock: Option<FaillockStatus>,
    daemon: bool,
    agent: bool,
    activity: Vec<LaunchEntry>,
    counts: ActivityCounts,
    activity_error: bool,
    activity_filter: ActivityFilter,
    fresh: HashSet<u64>,
    hint: Option<&'static str>,
    pinned: bool,
    help_focus: HashMap<&'static str, FocusHandle>,
    help_bounds: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    search: Entity<InputState>,
    settings_search: Entity<InputState>,
    grace: Entity<InputState>,
    relock: Entity<InputState>,
    default_grace: Entity<InputState>,
    timeout: Entity<InputState>,
    path: Entity<InputState>,
    error: String,
    toast: String,
    busy: bool,
    reloading_change: bool,
    pending: Option<PendingChange>,
    failed_change: Option<FailedChange>,
    restore_focus: Option<FocusHandle>,
    reads: Reads,
    toast_timer: Option<Task<()>>,
    fresh_timer: Option<Task<()>>,
    _poll: Task<()>,
    _live: Task<()>,
}

impl SettingsView {
    pub fn new(
        backend: Arc<dyn SettingsBackend>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let lang = backend.ui_language();
        window.set_window_title(&t(lang, "app.title"));
        let mut input = |field, key: &str| {
            let state = cx.new(|cx| InputState::new(window, cx).placeholder(t(lang, key)));
            cx.subscribe_in(
                &state,
                window,
                move |view, state, event: &InputEvent, window, cx| {
                    view.input_event(field, state, event, window, cx);
                },
            )
            .detach();
            state
        };
        let mut view = Self {
            backend,
            lang,
            search: input(Field::Search, "sidebar.search"),
            settings_search: input(Field::SettingsSearch, "top.search"),
            grace: input(Field::Grace, ""),
            relock: input(Field::Relock, ""),
            default_grace: input(Field::DefaultGrace, ""),
            timeout: input(Field::Timeout, ""),
            path: input(Field::Path, "app.path.placeholder"),
            page: SettingsPage::App,
            apps: Vec::new(),
            folders: None,
            folders_generation: 0,
            folder_refresh_pending: false,
            has_folders: None,
            registration_failed: false,
            expanded_folder: None,
            apps_ready: false,
            icons: HashMap::new(),
            icon_size: 0,
            filter: SidebarFilter::All,
            selected: None,
            roving: None,
            list_focus: cx.focus_handle().tab_stop(true),
            sidebar_scroll: ScrollHandle::new(),
            scroll: ScrollHandle::new(),
            config: AppConfigState::default(),
            resolved: None,
            notes: Vec::new(),
            advanced: false,
            reveal_advanced: false,
            custom_grace: false,
            global: None,
            recent_files: None,
            custom_default: false,
            files: None,
            diag_open: false,
            faillock_details: false,
            diag: None,
            faillock: None,
            daemon: false,
            agent: false,
            activity: Vec::new(),
            counts: ActivityCounts::default(),
            activity_error: false,
            activity_filter: ActivityFilter::All,
            fresh: HashSet::new(),
            hint: None,
            pinned: false,
            help_focus: HashMap::from([
                ("relock", cx.focus_handle().tab_stop(true)),
                ("notifications", cx.focus_handle().tab_stop(true)),
                ("autostart", cx.focus_handle().tab_stop(true)),
                ("unlock_all", cx.focus_handle().tab_stop(true)),
                ("clear", cx.focus_handle().tab_stop(true)),
                ("timeout", cx.focus_handle().tab_stop(true)),
                ("folder", cx.focus_handle().tab_stop(true)),
                ("recent", cx.focus_handle().tab_stop(true)),
                ("clipboard", cx.focus_handle().tab_stop(true)),
            ]),
            help_bounds: Rc::new(RefCell::new(HashMap::new())),
            error: String::new(),
            toast: String::new(),
            busy: false,
            reloading_change: false,
            pending: None,
            failed_change: None,
            restore_focus: None,
            reads: Reads::default(),
            toast_timer: None,
            fresh_timer: None,
            _poll: cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_secs(10))
                        .await;
                    if this
                        .update_in(cx, |view, window, cx| {
                            view.poll(window, cx);
                            if view.page == SettingsPage::App {
                                view.load_activity(cx);
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }),
            _live: cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(800))
                        .await;
                    if this
                        .update(cx, |view, cx| {
                            if view.page == SettingsPage::Activity && view.reads.activity.is_none()
                            {
                                view.load_activity(cx);
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }),
        };
        cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                view.poll(window, cx);
            } else {
                view.hide_hint(cx);
            }
        })
        .detach();
        view.poll(window, cx);
        view.diagnostics(false, cx);
        view.check_faillock(false, cx);
        view
    }

    fn current(&self) -> Option<&AppEntry> {
        self.apps
            .iter()
            .find(|app| Some(&app.id) == self.selected.as_ref())
    }

    pub(super) fn is_duplicate_name(&self, name: &str) -> bool {
        self.apps.iter().filter(|app| app.name == name).count() > 1
    }

    pub(super) fn has_protected_apps(&self) -> bool {
        self.apps.iter().any(|app| app.protected)
    }

    fn pending_for_app(&self) -> Option<&PendingChange> {
        self.pending
            .as_ref()
            .filter(|pending| self.selected.as_deref() == Some(pending.app_id.as_str()))
    }

    fn pending_global(&self) -> Option<&PendingChange> {
        self.pending
            .as_ref()
            .filter(|pending| pending.app_id.is_empty())
    }

    fn pending_status(&self, pending: &PendingChange) -> String {
        t(self.lang, pending.status_key)
    }

    pub(super) fn focus_app_chooser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = SidebarFilter::All;
        self.sidebar_scroll.set_offset(Point::default());
        self.search.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let backend = self.backend.clone();
        self.reads.agent = Some(cx.spawn(async move |this, cx| {
            let online = backend.agent_status().await.unwrap_or(false);
            let _ = this.update(cx, |view, cx| {
                if view.agent != online {
                    view.agent = online;
                    cx.notify();
                }
            });
        }));
        self.refresh(self.apps.is_empty(), window, cx);
        if self.reads.folders.is_none() {
            self.load_folders(cx);
        }
        if self.page == SettingsPage::Extensions && self.reads.recent.is_none() {
            self.load_recent_files(cx);
        }
    }

    fn load_recent_files(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        self.reads.recent = Some(cx.spawn(async move |this, cx| {
            let result = backend.recent_files_disabled().await;
            let _ = this.update(cx, |view, cx| {
                view.reads.recent = None;
                view.recent_files = result.ok().flatten();
                view.finish_reload();
                cx.notify();
            });
        }));
    }

    fn load_folders(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let details = self.page == SettingsPage::Extensions;
        self.folders_generation += 1;
        let generation = self.folders_generation;
        self.reads.folders = Some(cx.spawn(async move |this, cx| {
            let folders = if details {
                Some(backend.list_folders().await)
            } else {
                None
            };
            let registered = match &folders {
                Some(Ok(rows)) => Ok(!rows.is_empty()),
                _ => backend.has_folders().await,
            };
            let _ = this.update(cx, |view, cx| {
                if view.folders_generation != generation {
                    return;
                }
                let was_busy = view.busy;
                view.reads.folders = None;
                let failed = registered.is_err();
                let mut changed = view.registration_failed != failed;
                view.registration_failed = failed;
                if let Ok(known) = registered
                    && view.has_folders != Some(known)
                {
                    view.has_folders = Some(known);
                    changed = true;
                }
                if (details || view.has_folders == Some(false)) && view.folders != folders {
                    view.folders = folders;
                    changed = true;
                }
                view.folder_refresh_pending = false;
                view.finish_reload();
                if changed || was_busy != view.busy {
                    cx.notify();
                }
            });
        }));
    }

    fn folder_warning(&self) -> Option<&'static str> {
        match &self.folders {
            Some(Err(_)) => Some("health.folders"),
            _ if self.registration_failed => Some("health.folders"),
            Some(Ok(rows))
                if rows
                    .iter()
                    .any(|(_, status)| !matches!(status.as_str(), "locked" | "unlocked")) =>
            {
                Some("health.folderUnavailable")
            }
            _ => None,
        }
    }

    fn refresh(&mut self, full: bool, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        self.reads.apps = Some(cx.spawn_in(window, async move |this, cx| {
            let result = if full {
                let (installed, protected) =
                    futures_util::join!(backend.list_installed(), backend.list_apps());
                installed.and_then(|rows| protected.map(|list| merge_apps(rows, &list)))
            } else {
                let protected = backend.list_apps().await;
                let Some(mut rows) = this.read_with(cx, |view, _| view.apps.clone()).ok() else {
                    return;
                };
                match protected {
                    Ok(list) if apply_protection(&mut rows, &list).is_empty() => Ok(rows),
                    Ok(list) => backend
                        .list_installed()
                        .await
                        .map(|rows| merge_apps(rows, &list)),
                    Err(err) => Err(err),
                }
            };
            let _ = this.update_in(cx, |view, window, cx| {
                let was_busy = view.busy;
                view.reads.apps = None;
                view.finish_reload();
                let daemon = result.is_ok();
                let ready_changed = !view.apps_ready || view.daemon != daemon;
                view.daemon = daemon;
                view.apps_ready = true;
                let rows = match result {
                    Ok(rows) => rows,
                    Err(err) => {
                        if full && view.error.is_empty() {
                            view.error = err;
                            cx.notify();
                        } else if ready_changed || was_busy != view.busy {
                            cx.notify();
                        }
                        return;
                    }
                };
                let changed = ready_changed || view.apps != rows;
                view.apps = rows;
                view.load_icons(window.scale_factor(), cx);
                if view.page != SettingsPage::App {
                    if changed || was_busy != view.busy {
                        cx.notify();
                    }
                    return;
                }
                if let Some(current) = view.current() {
                    if view.reads.selection.is_none()
                        && (current.protected != view.config.protected || !view.config.ready)
                    {
                        view.load_selection(current.id.clone(), window, cx);
                    }
                    if changed || was_busy != view.busy {
                        cx.notify();
                    }
                    return;
                }
                let last = view.backend.last_app();
                let target = view
                    .apps
                    .iter()
                    .find(|app| Some(&app.id) == last.as_ref())
                    .or(view.apps.first());
                if let Some(app) = target {
                    view.select(app.id.clone(), window, cx);
                } else if changed || was_busy != view.busy {
                    view.selected = None;
                    cx.notify();
                }
            });
        }));
    }

    fn load_icons(&mut self, scale: f32, cx: &mut Context<Self>) {
        let pixels = icon_pixels(scale);
        if self.icon_size != pixels {
            self.icons.clear();
            self.icon_size = pixels;
        }
        let mut names = Vec::new();
        for app in &self.apps {
            if app.icon.is_empty() || self.icons.contains_key(&app.icon) {
                continue;
            }
            self.icons.insert(app.icon.clone(), None);
            names.push(app.icon.clone());
        }
        if names.is_empty() {
            return;
        }
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let loaded = super::load_icon_batch(backend, names, pixels).await;
            let _ = this.update(cx, |view, cx| {
                if view.icon_size != pixels {
                    return;
                }
                view.icons.extend(loaded);
                cx.notify();
            });
        })
        .detach();
    }

    fn navigate(&mut self, page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) {
        self.reads.selection = None;
        self.reads.global = None;
        self.finish_reload();
        self.reads.activity = None;
        self.files = None;
        self.page = page;
        self.selected = None;
        self.advanced = false;
        self.reveal_advanced = false;
        self.scroll.set_offset(Point::default());
        self.help_bounds.borrow_mut().clear();
        self.hide_hint(cx);
        if page == SettingsPage::General {
            self.global = None;
            self.diag_open = false;
            self.settings_search
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.load_global(window, cx);
            self.diagnostics(false, cx);
            self.check_faillock(false, cx);
        } else if page == SettingsPage::Extensions {
            self.settings_search
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.folders = None;
            self.reads.folders = None;
            self.recent_files = None;
            self.reads.recent = None;
            self.global = None;
            let files =
                cx.new(|cx| FileChangesCard::new(self.backend.clone(), self.lang, window, cx));
            cx.observe(&files, |_, _, cx| cx.notify()).detach();
            self.files = Some(files);
            self.load_folders(cx);
            self.load_recent_files(cx);
            self.load_global(window, cx);
        } else {
            self.load_activity(cx);
        }
        cx.notify();
    }

    fn select(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(SettingsPage::App, window, cx);
        self.backend.remember_last_app(&id);
        self.roving = Some(id.clone());
        self.selected = Some(id.clone());
        self.path
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.custom_grace = false;
        self.config = AppConfigState::default();
        self.load_selection(id, window, cx);
    }

    fn load_selection(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        self.reads.selection = Some(cx.spawn_in(window, async move |this, cx| {
            let (config, grace_until_lock, resolved, notifications) = futures_util::join!(
                backend.app_config(id.clone()),
                backend.grace_until_lock(id.clone()),
                backend.resolve_app(id.clone()),
                backend.notification_settings(id.clone())
            );
            let _ = this.update_in(cx, |view, window, cx| {
                view.reads.selection = None;
                view.finish_reload();
                if view.selected.as_ref() != Some(&id) {
                    return;
                }
                cx.notify();
                let (grace, autostart, protected, relock) = match config {
                    Ok(config) => config,
                    Err(err) => {
                        view.error = err;
                        return;
                    }
                };
                let grace_until_lock = grace_until_lock.ok().flatten();
                view.config = AppConfigState {
                    grace,
                    grace_until_lock,
                    autostart,
                    protected,
                    relock,
                    notifications: notifications.ok(),
                    ready: true,
                };
                (view.resolved, view.notes) = match resolved {
                    Ok((paths, notes)) => (Some(paths), notes),
                    Err(err) => (None, vec![err]),
                };
                view.custom_grace = !grace_until_lock.unwrap_or(false) && !is_preset(grace);
                view.grace.update(cx, |state, cx| {
                    state.set_value(grace.to_string(), window, cx)
                });
                view.relock.update(cx, |state, cx| {
                    state.set_value(relock.to_string(), window, cx)
                });
            });
        }));
    }

    fn load_global(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        self.reads.global = Some(cx.spawn_in(window, async move |this, cx| {
            let (config, grace_until_lock, unlock_all, clipboard) = futures_util::join!(
                backend.global_config(),
                backend.grace_until_lock(String::new()),
                backend.unlock_all_on_auth(),
                backend.clipboard_on_lock()
            );
            let _ = this.update_in(cx, |view, window, cx| {
                view.reads.global = None;
                view.finish_reload();
                cx.notify();
                let (grace, clear_on_lock, prompt_timeout) = match config {
                    Ok(config) => config,
                    Err(err) => {
                        view.error = err;
                        return;
                    }
                };
                let grace_until_lock = grace_until_lock.ok().flatten();
                view.global = Some(GlobalConfigState {
                    grace,
                    grace_until_lock,
                    unlock_all_on_auth: unlock_all.ok().flatten(),
                    clear_on_lock,
                    prompt_timeout,
                    clipboard_on_lock: clipboard.ok().flatten(),
                });
                view.custom_default = !grace_until_lock.unwrap_or(false) && !is_preset(grace);
                view.default_grace.update(cx, |state, cx| {
                    state.set_value(grace.to_string(), window, cx)
                });
                view.timeout.update(cx, |state, cx| {
                    state.set_value(prompt_timeout.to_string(), window, cx)
                });
            });
        }));
    }

    fn diagnostics(&mut self, recheck: bool, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        self.reads.diagnostics = Some(cx.spawn(async move |this, cx| {
            let result = backend.diagnostics().await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(diag) => {
                        if recheck {
                            view.say(
                                t(
                                    view.lang,
                                    if diag.admin_ready {
                                        "password.ready"
                                    } else {
                                        "password.missing"
                                    },
                                ),
                                cx,
                            );
                        }
                        view.diag = Some(diag);
                        view.reveal_diagnostics_match(cx);
                    }
                    Err(err) if recheck => view.error = err,
                    Err(_) => {}
                }
                cx.notify();
            });
        }));
    }

    fn check_faillock(&mut self, recheck: bool, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        self.reads.faillock = Some(cx.spawn(async move |this, cx| {
            let result = backend.faillock_status().await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(Some(status)) if status.known => {
                        if recheck {
                            view.say(
                                t(
                                    view.lang,
                                    if status.locked {
                                        "faillock.stillLocked"
                                    } else {
                                        "faillock.cleared"
                                    },
                                ),
                                cx,
                            );
                        }
                        view.faillock = Some(status);
                        view.reveal_diagnostics_match(cx);
                    }
                    Err(err) if recheck => view.error = err,
                    _ if recheck => view.error = t(view.lang, "faillock.unknown"),
                    _ => {}
                }
                cx.notify();
            });
        }));
    }

    fn load_activity(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        self.reads.activity = Some(cx.spawn(async move |this, cx| {
            let result = backend.recent_launches().await;
            let _ = this.update(cx, |view, cx| {
                view.reads.activity = None;
                let failed = result.is_err();
                let error_changed = view.activity_error != failed;
                view.activity_error = failed;
                let Ok((rows, requests, allowed, denied)) = result else {
                    if error_changed {
                        cx.notify();
                    }
                    return;
                };
                let counts = ActivityCounts {
                    requests,
                    allowed,
                    denied,
                };
                if !error_changed && view.counts == counts && view.activity == rows {
                    return;
                }
                if view.page == SettingsPage::Activity && !view.activity.is_empty() {
                    let previous: HashMap<_, _> = view
                        .activity
                        .iter()
                        .map(|row| (row.id, &row.kind))
                        .collect();
                    let fresh: HashSet<_> = rows
                        .iter()
                        .filter(|row| previous.get(&row.id) != Some(&&row.kind))
                        .map(|row| row.id)
                        .collect();
                    if !fresh.is_empty() {
                        view.fresh = fresh;
                        view.fresh_timer = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(1200))
                                .await;
                            let _ = this.update(cx, |view, cx| {
                                view.fresh.clear();
                                cx.notify();
                            });
                        }));
                    }
                }
                view.counts = counts;
                view.activity = rows;
                cx.notify();
            });
        }));
    }

    fn say(&mut self, text: String, cx: &mut Context<Self>) {
        self.error.clear();
        self.toast = text;
        self.toast_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let _ = this.update(cx, |view, cx| {
                view.toast.clear();
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn finish_reload(&mut self) {
        if self.reloading_change
            && self.reads.apps.is_none()
            && self.reads.global.is_none()
            && self.reads.selection.is_none()
            && self.reads.recent.is_none()
            && !self.folder_refresh_pending
        {
            self.reloading_change = false;
            self.busy = false;
            self.pending = None;
            self.restore_focus = None;
        }
    }

    fn revert_draft_inputs(&mut self, app_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == SettingsPage::App
            && self.selected.as_deref() == Some(app_id)
            && self.config.ready
        {
            self.custom_grace =
                !self.config.grace_until_lock.unwrap_or(false) && !is_preset(self.config.grace);
            self.grace.update(cx, |state, cx| {
                state.set_value(self.config.grace.to_string(), window, cx)
            });
            self.relock.update(cx, |state, cx| {
                state.set_value(self.config.relock.to_string(), window, cx)
            });
        }
        if let Some(global) = &self.global {
            self.custom_default =
                !global.grace_until_lock.unwrap_or(false) && !is_preset(global.grace);
            self.default_grace.update(cx, |state, cx| {
                state.set_value(global.grace.to_string(), window, cx)
            });
            self.timeout.update(cx, |state, cx| {
                state.set_value(global.prompt_timeout.to_string(), window, cx)
            });
        }
    }

    fn retry_failed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(failed) = self.failed_change.take() else {
            return;
        };
        self.apply_change(Some(failed.app_id), failed.change, window, cx);
    }

    fn change(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_change(None, change, window, cx);
    }

    fn apply_change(
        &mut self,
        explicit_id: Option<String>,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy
            || self
                .files
                .as_ref()
                .is_some_and(|card| card.read(cx).working)
        {
            return;
        }
        let global = matches!(
            change,
            Change::DefaultGrace(_)
                | Change::DefaultGraceUntilLock
                | Change::UnlockAll(_)
                | Change::Clear(_)
                | Change::Clipboard(_)
                | Change::Timeout(_)
        );
        let all = matches!(change, Change::LockAll);
        let folder = matches!(change, Change::Folder(..));
        let recent = matches!(change, Change::RecentFiles(_));
        let id = if global || all || folder || recent {
            String::new()
        } else if let Some(id) = explicit_id.or_else(|| self.selected.clone()) {
            id
        } else {
            return;
        };
        let full = matches!(change, Change::Protect(_) | Change::Paths(_)) || all;
        let refresh = full
            || matches!(
                change,
                Change::Grace(_)
                    | Change::GraceUntilLock
                    | Change::DefaultGrace(_)
                    | Change::DefaultGraceUntilLock
                    | Change::Unlock
                    | Change::Revoke
            );
        let reload = matches!(
            change,
            Change::Protect(_)
                | Change::Paths(_)
                | Change::Grace(_)
                | Change::GraceUntilLock
                | Change::Relock(_)
                | Change::Notifications(_)
                | Change::Autostart(_)
        );
        let name = self
            .apps
            .iter()
            .find(|app| app.id == id)
            .map(|app| app.name.clone())
            .unwrap_or_default();
        let lang = self.lang;
        let status_key = match &change {
            Change::LockAll | Change::Revoke | Change::Folder("lock", _) => "busy.lock",
            Change::Unlock => "busy.auth",
            _ => "busy.saving",
        };
        let control = match &change {
            Change::Protect(on) => PendingControl::Protect(*on),
            Change::Grace(seconds) => PendingControl::Grace(*seconds),
            Change::GraceUntilLock => PendingControl::GraceUntilLock,
            Change::Relock(seconds) => PendingControl::Relock(*seconds),
            Change::Autostart(on) => PendingControl::Autostart(*on),
            Change::Notifications(mode) => PendingControl::Notifications(*mode),
            Change::Paths(_) => PendingControl::Paths,
            Change::Folder(_, path) => PendingControl::Folder(path.clone()),
            Change::DefaultGrace(seconds) => PendingControl::DefaultGrace(*seconds),
            Change::DefaultGraceUntilLock => PendingControl::DefaultGraceUntilLock,
            Change::UnlockAll(on) => PendingControl::UnlockAll(*on),
            Change::Clear(on) => PendingControl::Clear(*on),
            Change::Clipboard(on) => PendingControl::Clipboard(*on),
            Change::RecentFiles(on) => PendingControl::RecentFiles(*on),
            Change::Timeout(seconds) => PendingControl::Timeout(*seconds),
            Change::LockAll => PendingControl::LockAll,
            Change::Revoke => PendingControl::Revoke,
            Change::Unlock => PendingControl::Unlock,
        };
        let retry_change = change.clone();
        if refresh {
            self.reads.apps = None;
        }
        if folder || all {
            self.reads.folders = None;
            self.folders_generation += 1;
            self.folder_refresh_pending = true;
        }
        self.reads.faillock = None;
        self.restore_focus = window.focused(cx);
        self.busy = true;
        self.pending = Some(PendingChange {
            app_id: id.clone(),
            control,
            status_key,
        });
        self.failed_change = None;
        self.error.clear();
        self.toast.clear();
        let backend = self.backend.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut message = None;
            let result = match change {
                Change::Folder(action, path) => backend.folder(action, path).await,
                Change::Protect(on) => backend.set_protected(id.clone(), on).await,
                Change::Grace(seconds) | Change::DefaultGrace(seconds) => {
                    backend.set_grace(id.clone(), seconds).await
                }
                Change::GraceUntilLock | Change::DefaultGraceUntilLock => {
                    backend.set_grace_until_lock(id.clone(), true).await
                }
                Change::UnlockAll(on) => backend.set_unlock_all_on_auth(on).await,
                Change::Relock(seconds) => backend.set_relock(id.clone(), seconds).await,
                Change::Autostart(on) => backend.set_autostart(id.clone(), on).await,
                Change::Notifications(mode) => {
                    backend.set_notification_mode(id.clone(), mode).await
                }
                Change::Paths(paths) => backend.set_paths(id.clone(), paths).await,
                Change::Clear(on) => backend.set_clear_on_lock(on).await,
                Change::Clipboard(on) => backend.set_clipboard_on_lock(on).await,
                Change::RecentFiles(on) => backend.set_recent_files_disabled(on).await,
                Change::Timeout(seconds) => backend.set_prompt_timeout(seconds).await,
                Change::LockAll => backend
                    .lock(String::new(), Some(lang))
                    .await
                    .map(|report| message = report.map(|report| report.summary)),
                Change::Revoke => backend
                    .lock(id.clone(), None)
                    .await
                    .map(|_| message = Some(t_args(lang, "toast.locked", &[("app", &name)]))),
                Change::Unlock => backend
                    .unlock(id.clone())
                    .await
                    .map(|_| message = Some(t_args(lang, "toast.authorized", &[("app", &name)]))),
            };
            let failure = if result.is_err() {
                backend.faillock_status().await.ok().flatten()
            } else {
                None
            };
            let _ = this.update_in(cx, |view, window, cx| {
                view.reloading_change = true;
                if let Err(err) = result {
                    if failure.as_ref().is_some_and(|status| status.known) {
                        view.faillock = failure
                    }
                    let banner = format_faillock_banner(view.faillock.as_ref(), ADMIN_USER, lang);
                    view.folder_refresh_pending = false;
                    view.revert_draft_inputs(&id, window, cx);
                    if is_auth_cancelled(&err) && banner.is_empty() {
                        view.error.clear();
                        view.failed_change = None;
                        if let Some(focus) = view.restore_focus.take() {
                            focus.focus(window, cx);
                        }
                    } else {
                        view.error = if banner.is_empty() { err } else { banner };
                        view.failed_change = Some(FailedChange {
                            app_id: id.clone(),
                            change: retry_change,
                        });
                        view.restore_focus = None;
                    }
                    view.finish_reload();
                    cx.notify();
                    return;
                }
                if view.faillock.as_ref().is_some_and(|status| status.locked) {
                    view.check_faillock(false, cx)
                }
                if let Some(text) = message
                    && (all || view.selected.as_ref() == Some(&id))
                {
                    view.say(text, cx)
                }
                if global && matches!(view.page, SettingsPage::General | SettingsPage::Extensions) {
                    view.load_global(window, cx)
                }
                if reload && view.selected.as_ref() == Some(&id) {
                    view.load_selection(id, window, cx)
                }
                if refresh {
                    view.refresh(full, window, cx)
                }
                if folder || all {
                    view.folders = None;
                    view.folder_refresh_pending = true;
                    view.load_folders(cx);
                }
                if recent {
                    view.load_recent_files(cx);
                    if let Some(files) = &view.files {
                        files.update(cx, |card, cx| card.load_status(window, cx));
                    }
                }
                view.finish_reload();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
