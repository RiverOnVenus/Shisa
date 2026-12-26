//! Restore hidden windows panel (`--restore-windows`).

use crate::assets::{ICON_CHEVRON_RIGHT, ICON_CLOSE, ICON_GEAR};
use crate::backend::SettingsBackend;
use crate::format::{format_faillock_banner, format_lock_refusals, icon_pixels};
use crate::i18n::{t, t_args};
use crate::icons::ResolvedIcon;
use crate::state::{ADMIN_USER, InstalledApp, LockRefusalSummary};
use crate::theme::{
    LINE_XL, MONO_FONT, ShisaPalette, TEXT_MD, TEXT_SM, TEXT_XL, TEXT_XS, palette, tabular_nums,
};
use crate::ui::components::{
    action_button, card_list, floating_banner, icon_button, prefrow, text_button, window_frame,
};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use shisa_core::i18n::Language;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

const INSTALLED_AGE: Duration = Duration::from_secs(30);
const INSTALLED_RETRY: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const LOADING_DELAY: Duration = Duration::from_millis(120);
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(25);
pub(crate) const WAIT_MAX_ATTEMPTS: usize = 120;
const AUTO_CLOSE_DELAY: Duration = Duration::from_millis(560);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenAppRow {
    pub id: String,
    pub count: u32,
    pub name: String,
    pub icon: String,
    pub needs_auth: Option<bool>,
}

pub type OpenSettingsCallback =
    Arc<dyn Fn() -> crate::backend::BoxFuture<'static, Result<(), String>> + Send + Sync>;
type InstalledRead = futures_util::future::Shared<Task<()>>;

struct Snapshot {
    has_folders: Result<bool, String>,
    counts: Result<HashMap<String, u32>, String>,
    protected: Option<Vec<shisa_core::dbus::AppRow>>,
    refusals: Option<Option<LockRefusalSummary>>,
    agent_missing: bool,
}

impl Snapshot {
    async fn read(backend: &dyn SettingsBackend) -> Self {
        let (counts, protected, refusals, folders) = futures_util::join!(
            backend.hidden_apps(),
            backend.list_apps(),
            backend.refusals_since_lock(),
            backend.has_folders(),
        );
        let agent_missing = counts.is_err() && !backend.agent_status().await.unwrap_or(false);
        Self {
            has_folders: folders,
            counts,
            protected: protected.ok(),
            refusals: refusals.ok(),
            agent_missing,
        }
    }
}

fn protection_status(
    previous: Option<bool>,
    protected: Option<&[shisa_core::dbus::AppRow]>,
    has_folders: &Result<bool, String>,
    background: bool,
) -> Option<bool> {
    let known = match (protected, has_folders) {
        (Some(rows), Ok(folders)) => Some(!rows.is_empty() || *folders),
        (Some(rows), Err(_)) if !rows.is_empty() => Some(true),
        (None, Ok(true)) => Some(true),
        _ => None,
    };
    match known {
        Some(value) => Some(value),
        None if background => previous,
        None => None,
    }
}

pub struct RestoreView {
    backend: Arc<dyn SettingsBackend>,
    open_settings_cb: OpenSettingsCallback,
    lang: Language,
    focus_handle: FocusHandle,
    close_focus: FocusHandle,
    scroll_handle: ScrollHandle,
    pub rows: Vec<HiddenAppRow>,
    icons: HashMap<String, Option<ResolvedIcon>>,
    icon_size: u32,
    pub loading: bool,
    pub loading_shown: bool,
    pub opening: Option<String>,
    pub busy_lock: bool,
    pub agent_missing: bool,
    pub has_protected: Option<bool>,
    pub folders_failed: bool,
    pub refusals: Option<LockRefusalSummary>,
    installed_index: Option<HashMap<String, InstalledApp>>,
    installed_next_try: Option<Instant>,
    installed_in_flight: Option<InstalledRead>,
    pub notice: String,
    pub error: String,
    keyboard_mode: bool,
    selected_index: usize,
    refreshing: bool,
    generation: u64,
    auto_close_task: Option<Task<()>>,
    _loading_timer: Option<Task<()>>,
    _poll_task: Task<()>,
    _activation_sub: Subscription,
    /// Exposed for tests that inject shorter wait/close timers.
    pub wait_interval: Duration,
    pub auto_close_delay: Duration,
}

impl RestoreView {
    pub fn new(
        backend: Arc<dyn SettingsBackend>,
        open_settings_cb: OpenSettingsCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let lang = backend.ui_language();
        window.set_window_title(&t(lang, "restore.title"));
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        let poll_task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let keep_going = this
                    .update_in(cx, |view, window, cx| {
                        view.reload(window, cx);
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        });

        let activation_sub = cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                view.reload(window, cx);
            }
        });

        let mut view = Self {
            backend,
            open_settings_cb,
            lang,
            focus_handle,
            close_focus: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            rows: Vec::new(),
            icons: HashMap::new(),
            icon_size: 0,
            loading: true,
            loading_shown: false,
            opening: None,
            busy_lock: false,
            agent_missing: false,
            has_protected: None,
            folders_failed: false,
            refusals: None,
            installed_index: None,
            installed_next_try: None,
            installed_in_flight: None,
            notice: String::new(),
            error: String::new(),
            keyboard_mode: false,
            selected_index: 0,
            refreshing: false,
            generation: 0,
            auto_close_task: None,
            _loading_timer: None,
            _poll_task: poll_task,
            _activation_sub: activation_sub,
            wait_interval: WAIT_POLL_INTERVAL,
            auto_close_delay: AUTO_CLOSE_DELAY,
        };
        view.load(false, window, cx);
        view
    }

    pub fn language(&self) -> Language {
        self.lang
    }

    pub fn refusal_summary(&self) -> String {
        format_lock_refusals(
            self.refusals.as_ref(),
            self.installed_index.as_ref(),
            self.lang,
        )
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading || self.refreshing || self.opening.is_some() || self.busy_lock {
            return;
        }
        self.refreshing = true;
        self.load(true, window, cx);
    }

    fn fetch_installed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use futures_util::FutureExt;
        if self
            .installed_next_try
            .is_some_and(|next| cx.background_executor().now() < next)
        {
            return;
        }
        if self.installed_in_flight.is_none() {
            let backend = self.backend.clone();
            let read = cx.spawn_in(window, async move |this, cx| {
                let result = backend.list_installed().await;
                let _ = this.update_in(cx, |view, window, cx| {
                    let age = if let Ok(rows) = result {
                        view.installed_index = Some(
                            rows.into_iter()
                                .map(|(id, name, icon)| {
                                    let name = if name.is_empty() { id.clone() } else { name };
                                    (id, InstalledApp { name, icon })
                                })
                                .collect(),
                        );
                        view.apply_installed_names();
                        view.load_row_icons(window.scale_factor(), window, cx);
                        cx.notify();
                        INSTALLED_AGE
                    } else {
                        INSTALLED_RETRY
                    };
                    view.installed_next_try = Some(cx.background_executor().now() + age);
                    view.installed_in_flight = None;
                });
            });
            self.installed_in_flight = Some(read.shared());
        }
    }

    fn apply_installed_names(&mut self) {
        let Some(installed) = self.installed_index.as_ref() else {
            return;
        };
        let selected = self.rows.get(self.selected_index).map(|row| row.id.clone());
        for row in &mut self.rows {
            let Some(app) = installed.get(&row.id) else {
                continue;
            };
            row.name = app.name.clone();
            row.icon = app.icon.clone();
        }
        self.rows
            .sort_by_cached_key(|row| (row.name.to_lowercase(), row.id.clone()));
        self.selected_index = self
            .rows
            .iter()
            .position(|row| Some(&row.id) == selected.as_ref())
            .unwrap_or(0);
    }

    fn load(&mut self, background: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        if !background {
            self.error.clear();
            self._loading_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(LOADING_DELAY).await;
                let _ = this.update(cx, |view, cx| {
                    if view.loading {
                        view.loading_shown = true;
                        cx.notify();
                    }
                });
            }));
        }
        let backend = self.backend.clone();
        self.fetch_installed(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let snapshot = Snapshot::read(backend.as_ref()).await;
            let _ = this.update_in(cx, |view, window, cx| {
                if background {
                    view.refreshing = false
                }
                if generation != view.generation || view.opening.is_some() || view.busy_lock {
                    return;
                }
                view.apply_snapshot(snapshot, background, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_snapshot(
        &mut self,
        snapshot: Snapshot,
        background: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading = false;
        self.loading_shown = false;
        self._loading_timer = None;
        let Ok(counts) = snapshot.counts else {
            if background && !snapshot.agent_missing {
                return;
            }
            self.agent_missing = snapshot.agent_missing;
            self.has_protected = None;
            self.refusals = None;
            self.rows.clear();
            if !self.agent_missing {
                self.error = t(self.lang, "restore.error.read");
            } else if self.error == t(self.lang, "restore.error.read") {
                self.error.clear();
            }
            return;
        };
        self.agent_missing = false;
        if self.error == t(self.lang, "restore.error.read") {
            self.error.clear()
        }
        self.has_protected = protection_status(
            self.has_protected,
            snapshot.protected.as_deref(),
            &snapshot.has_folders,
            background,
        );
        self.folders_failed = snapshot.has_folders.is_err();
        if snapshot.refusals.is_some() || !background {
            self.refusals = snapshot.refusals.flatten();
        }
        let selected = self.rows.get(self.selected_index).map(|row| row.id.clone());
        let previous: HashMap<String, HiddenAppRow> = self
            .rows
            .iter()
            .cloned()
            .map(|row| (row.id.clone(), row))
            .collect();
        let ticketed: Option<HashSet<String>> = snapshot.protected.map(|rows| {
            rows.into_iter()
                .filter(|(_, unlocked, _, _)| *unlocked)
                .map(|(id, _, _, _)| id)
                .collect()
        });
        let mut next_rows: Vec<HiddenAppRow> = counts
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .map(|(id, count)| {
                let app = self.installed_index.as_ref().and_then(|m| m.get(&id));
                let old = previous.get(&id);
                HiddenAppRow {
                    name: app
                        .map(|a| a.name.clone())
                        .or_else(|| old.map(|o| o.name.clone()))
                        .unwrap_or_else(|| id.clone()),
                    icon: app
                        .map(|a| a.icon.clone())
                        .or_else(|| old.map(|o| o.icon.clone()))
                        .unwrap_or_default(),
                    needs_auth: match &ticketed {
                        Some(set) => Some(!set.contains(&id)),
                        None => old.and_then(|o| o.needs_auth),
                    },
                    id,
                    count,
                }
            })
            .collect();
        next_rows.sort_by_cached_key(|row| (row.name.to_lowercase(), row.id.clone()));
        if !next_rows.is_empty() {
            self.auto_close_task = None;
        }
        self.rows = next_rows;
        self.selected_index = self
            .rows
            .iter()
            .position(|row| Some(&row.id) == selected.as_ref())
            .unwrap_or(0);
        self.load_row_icons(window.scale_factor(), window, cx);
    }

    fn load_row_icons(&mut self, scale: f32, window: &mut Window, cx: &mut Context<Self>) {
        let px = icon_pixels(scale);
        if self.icon_size != px {
            self.icons.clear();
            self.icon_size = px;
        }
        let mut names = Vec::new();
        for row in &self.rows {
            if row.icon.is_empty() || self.icons.contains_key(&row.icon) {
                continue;
            }
            self.icons.insert(row.icon.clone(), None);
            names.push(row.icon.clone());
        }
        if names.is_empty() {
            return;
        }
        let backend = self.backend.clone();
        cx.spawn_in(window, async move |this, cx| {
            let loaded = crate::ui::load_icon_batch(backend, names, px).await;
            let _ = this.update(cx, |view, cx| {
                if view.icon_size != px {
                    return;
                }
                view.icons.extend(loaded);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn restore(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.opening.is_some() || self.busy_lock {
            return;
        }
        self.generation += 1;
        self.opening = Some(id.clone());
        self.notice.clear();
        self.error.clear();
        cx.notify();
        let backend = self.backend.clone();
        self.fetch_installed(window, cx);
        let wait_interval = self.wait_interval;
        cx.spawn_in(window, async move |this, cx| {
            let outcome = backend.restore_hidden(id.clone()).await;
            let mut confirmed = false;
            if outcome.is_ok() {
                for _ in 0..WAIT_MAX_ATTEMPTS {
                    if let Ok(counts) = backend.hidden_apps().await
                        && counts.get(&id).copied().unwrap_or(0) == 0
                    {
                        confirmed = true;
                        break;
                    }
                    cx.background_executor().timer(wait_interval).await;
                }
            }
            let snapshot = Snapshot::read(backend.as_ref()).await;
            let failed = !confirmed
                || snapshot
                    .counts
                    .as_ref()
                    .is_ok_and(|counts| counts.get(&id).is_some_and(|count| *count > 0));
            let faillock = if failed {
                backend.faillock_status().await.ok().flatten()
            } else {
                None
            };
            let _ = this.update_in(cx, |view, window, cx| {
                view.apply_snapshot(snapshot, false, window, cx);
                view.opening = None;
                view.focus_handle.focus(window, cx);
                if outcome.is_err() || (failed && !view.agent_missing && view.error.is_empty()) {
                    let banner = format_faillock_banner(faillock.as_ref(), ADMIN_USER, view.lang);
                    view.error = if banner.is_empty() {
                        outcome
                            .err()
                            .filter(|reason| !reason.is_empty())
                            .unwrap_or_else(|| t(view.lang, "restore.error.restore"))
                    } else {
                        banner
                    };
                } else if !view.agent_missing && view.error.is_empty() && view.rows.is_empty() {
                    view.notice = t(view.lang, "restore.restored");
                    view.close_focus.focus(window, cx);
                    let delay = view.auto_close_delay;
                    view.auto_close_task = Some(cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor().timer(delay).await;
                        let _ = this.update_in(cx, |view, window, _| {
                            if view.rows.is_empty() && !view.busy_lock && view.error.is_empty() {
                                window.remove_window();
                            }
                        });
                    }));
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn lock_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy_lock || self.opening.is_some() || self.has_protected != Some(true) {
            return;
        }
        self.generation += 1;
        self.auto_close_task = None;
        self.busy_lock = true;
        self.notice.clear();
        self.error.clear();
        cx.notify();
        let backend = self.backend.clone();
        self.fetch_installed(window, cx);
        let lang = self.lang;
        let wait_interval = self.wait_interval;
        cx.spawn_in(window, async move |this, cx| {
            let result = backend.lock(String::new(), Some(lang)).await;
            if matches!(&result, Ok(Some(report)) if report.wait_for_inventory) {
                for _ in 0..WAIT_MAX_ATTEMPTS {
                    let Ok(counts) = backend.hidden_apps().await else {
                        break;
                    };
                    if counts.values().any(|&count| count > 0) {
                        break;
                    }
                    cx.background_executor().timer(wait_interval).await;
                }
            }
            let snapshot = Snapshot::read(backend.as_ref()).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.apply_snapshot(snapshot, false, window, cx);
                view.busy_lock = false;
                view.focus_handle.focus(window, cx);
                match result {
                    Ok(Some(report)) if view.error.is_empty() => view.notice = report.summary,
                    Err(reason) => {
                        view.error = if reason.is_empty() {
                            t(lang, "restore.error.lock")
                        } else {
                            reason
                        }
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.auto_close_task = None;
        let result = (self.open_settings_cb)();
        cx.spawn_in(window, async move |this, cx| {
            let opened = result.await;
            let _ = this.update_in(cx, |view, window, cx| match opened {
                Ok(()) => window.remove_window(),
                Err(reason) => {
                    view.error = if reason.is_empty() {
                        t(view.lang, "restore.error.settings")
                    } else {
                        reason
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.notice.clear();
        self.load(false, window, cx);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key == "escape" && self.opening.is_none() && !self.busy_lock {
            window.remove_window();
            return;
        }
        if key == "enter"
            && !event.is_held
            && self.focus_handle.is_focused(window)
            && !self.loading
            && self.opening.is_none()
            && !self.busy_lock
            && self.rows.is_empty()
        {
            if self.agent_missing {
                self.retry(window, cx)
            } else {
                self.open_settings(window, cx)
            }
            return;
        }
        if self.opening.is_some() || self.busy_lock || self.rows.is_empty() {
            return;
        }
        let focused = self.focus_handle.is_focused(window);
        self.selected_index = match key {
            "down" | "up" if !focused => 0,
            "down" => (self.selected_index + 1) % self.rows.len(),
            "up" => (self.selected_index + self.rows.len() - 1) % self.rows.len(),
            "home" => 0,
            "end" => self.rows.len() - 1,
            "enter" | "space" if focused && !event.is_held => {
                let id = self.rows[self.selected_index].id.clone();
                self.restore(id, window, cx);
                return;
            }
            _ => return,
        };
        self.focus_handle.focus(window, cx);
        self.keyboard_mode = true;
        self.scroll_handle.scroll_to_item(self.selected_index);
        cx.stop_propagation();
        cx.notify();
    }

    fn render_top_bar(&self, p: ShisaPalette, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.lang;
        div()
            .id("restore-top")
            .h(px(46.0))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.0))
            .pl(px(20.0))
            .pr(px(10.0))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .on_mouse_down(MouseButton::Left, |event, window, _| {
                        if event.click_count == 1 {
                            window.start_window_move();
                        }
                    })
                    .min_w_0()
                    .text_size(TEXT_XL)
                    .line_height(LINE_XL)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.fg)
                    .truncate()
                    .child(t(lang, "restore.title")),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.0))
                    .child(icon_button(
                        "restore-open-settings",
                        ICON_GEAR,
                        px(16.0),
                        t(lang, "restore.settings"),
                        false,
                        p,
                        cx.listener(|view, _, window, cx| view.open_settings(window, cx)),
                    ))
                    .child(
                        icon_button(
                            "restore-close",
                            ICON_CLOSE,
                            px(16.0),
                            t(lang, "top.close"),
                            false,
                            p,
                            |_, window, _| window.remove_window(),
                        )
                        .track_focus(&self.close_focus)
                        .ml(px(8.0)),
                    ),
            )
    }

    fn render_body(&self, p: ShisaPalette, cx: &mut Context<Self>) -> Stateful<Div> {
        let lang = self.lang;
        let mut container = div()
            .id("restore-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pt(px(10.0))
            .px(px(16.0))
            .pb(px(16.0))
            .flex()
            .flex_col();

        if self.loading {
            if self.loading_shown {
                container = container.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .pb(px(6.0))
                                .px(px(2.0))
                                .text_size(TEXT_XS)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.muted)
                                .child(t(lang, "restore.loading")),
                        )
                        .child(
                            card_list(p)
                                .child(self.skeleton_row(false, p))
                                .child(self.skeleton_row(true, p)),
                        ),
                );
            }
            return container;
        }

        if self.agent_missing {
            return container.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .items_center()
                    .px(px(8.0))
                    .py(px(16.0))
                    .child(
                        div()
                            .text_size(TEXT_XL)
                            .line_height(LINE_XL)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .text_center()
                            .child(t(lang, "restore.agentMissing")),
                    )
                    .child(
                        div()
                            .mt(px(8.0))
                            .text_size(TEXT_SM)
                            .text_color(p.muted)
                            .text_center()
                            .child(t(lang, "restore.agentMissing.sub")),
                    )
                    .child(
                        div()
                            .mt(px(20.0))
                            .flex()
                            .gap(px(8.0))
                            .justify_center()
                            .child(
                                action_button(
                                    "restore-retry",
                                    t(lang, "restore.retry"),
                                    false,
                                    p,
                                    cx.listener(|view, _, window, cx| view.retry(window, cx)),
                                )
                                .h(px(30.0))
                                .px(px(12.0))
                                .text_color(p.fg),
                            )
                            .child(
                                text_button(
                                    "restore-agent-settings",
                                    t(lang, "restore.openSettings"),
                                    false,
                                    p,
                                    cx.listener(|view, _, window, cx| {
                                        view.open_settings(window, cx)
                                    }),
                                )
                                .h(px(30.0))
                                .px(px(10.0)),
                            ),
                    ),
            );
        }

        let refusal_text = self.refusal_summary();
        if !refusal_text.is_empty() {
            container = container.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .mt(px(4.0))
                    .mb(px(10.0))
                    .px(px(11.0))
                    .py(px(8.0))
                    .bg(p.amber_soft)
                    .border_1()
                    .border_color(p.amber_border)
                    .text_color(p.fg_2)
                    .text_size(TEXT_SM)
                    .child(div().flex_none().size(px(6.0)).rounded_full().bg(p.amber))
                    .child(div().flex_1().min_w_0().child(refusal_text)),
            );
        }

        if self.folders_failed && !self.rows.is_empty() {
            container = container.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .mb(px(10.0))
                    .px(px(11.0))
                    .py(px(8.0))
                    .bg(p.amber_soft)
                    .border_1()
                    .border_color(p.amber_border)
                    .text_color(p.fg_2)
                    .text_size(TEXT_SM)
                    .child(div().flex_1().min_w_0().child(t(lang, "folder.readError")))
                    .child(
                        text_button(
                            "restore-folder-retry",
                            t(lang, "folder.retryRead"),
                            self.busy_lock || self.opening.is_some(),
                            p,
                            cx.listener(|view, _, window, cx| view.reload(window, cx)),
                        )
                        .test_support(),
                    ),
            );
        }

        if self.rows.is_empty() {
            let restored_label = t(lang, "restore.restored");
            let mut blank = div()
                .flex_1()
                .flex()
                .flex_col()
                .justify_center()
                .items_center()
                .px(px(8.0))
                .py(px(16.0));

            if self.error.is_empty() {
                if self.notice == restored_label {
                    blank = blank.child(
                        div()
                            .text_size(TEXT_XL)
                            .line_height(LINE_XL)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .text_center()
                            .child(self.notice.clone()),
                    );
                } else {
                    blank = blank
                        .child(
                            div()
                                .text_size(TEXT_XL)
                                .line_height(LINE_XL)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.fg)
                                .text_center()
                                .child(t(lang, "restore.empty")),
                        )
                        .child(
                            div()
                                .mt(px(8.0))
                                .text_size(TEXT_SM)
                                .text_color(p.muted)
                                .text_center()
                                .child(if self.has_protected == Some(false) {
                                    t(lang, "restore.empty.none")
                                } else if self.folders_failed {
                                    t(lang, "folder.readError")
                                } else {
                                    t(lang, "restore.empty.sub")
                                }),
                        );
                    if !self.notice.is_empty() {
                        blank = blank.child(
                            div()
                                .mt(px(8.0))
                                .text_size(TEXT_SM)
                                .text_color(p.muted)
                                .text_center()
                                .child(self.notice.clone()),
                        );
                    }
                }
            }

            let mut actions = div().mt(px(20.0)).flex().gap(px(8.0)).justify_center();
            if self.folders_failed {
                actions = actions.child(
                    text_button(
                        "restore-folder-retry",
                        t(lang, "folder.retryRead"),
                        self.busy_lock || self.opening.is_some(),
                        p,
                        cx.listener(|view, _, window, cx| view.reload(window, cx)),
                    )
                    .h(px(30.0))
                    .px(px(10.0))
                    .test_support(),
                );
            }
            actions = actions.child(
                action_button(
                    "restore-empty-settings",
                    t(lang, "restore.openSettings"),
                    false,
                    p,
                    cx.listener(|view, _, window, cx| view.open_settings(window, cx)),
                )
                .h(px(30.0))
                .px(px(12.0))
                .text_color(p.fg),
            );
            if self.has_protected != Some(false) {
                let lock_disabled = self.busy_lock || self.has_protected != Some(true);
                actions = actions.child(
                    text_button(
                        "restore-lock-all",
                        t(lang, "restore.lockAll"),
                        lock_disabled,
                        p,
                        cx.listener(|view, _, window, cx| view.lock_all(window, cx)),
                    )
                    .h(px(30.0))
                    .px(px(10.0)),
                );
            }
            return container.child(blank.child(actions));
        }

        let total: u64 = self.rows.iter().map(|row| u64::from(row.count)).sum();
        let mut name_counts: HashMap<&str, usize> = HashMap::new();
        for row in &self.rows {
            *name_counts.entry(row.name.as_str()).or_insert(0) += 1;
        }

        let mut section = div().min_h_0().flex().flex_col();
        if self.rows.len() > 1 {
            let count_str = total.to_string();
            section = section.child(
                div()
                    .pb(px(6.0))
                    .px(px(2.0))
                    .text_size(TEXT_XS)
                    .font_weight(FontWeight::MEDIUM)
                    .font_features(tabular_nums())
                    .text_color(p.muted)
                    .child(t_args(lang, "restore.windows", &[("count", &count_str)])),
            );
        }

        let busy = self.opening.is_some() || self.busy_lock;
        let mut list = card_list(p)
            .id("restore-list")
            .min_h_0()
            .flex_shrink(1.0)
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle);
        for (idx, row) in self.rows.iter().enumerate() {
            let row_id = row.id.clone();
            let is_opening = self.opening.as_deref() == Some(row.id.as_str());
            let show_id =
                name_counts.get(row.name.as_str()).copied().unwrap_or(0) > 1 && row.id != row.name;
            let count_str = row.count.to_string();
            let state_text = if is_opening {
                t(lang, "restore.waiting")
            } else {
                match row.needs_auth {
                    Some(true) => t_args(lang, "restore.auth", &[("count", &count_str)]),
                    Some(false) => t_args(lang, "restore.ticketed", &[("count", &count_str)]),
                    None => t_args(lang, "restore.windows", &[("count", &count_str)]),
                }
            };
            let icon_src = self
                .icons
                .get(&row.icon)
                .and_then(|opt| opt.clone())
                .map(ResolvedIcon::into_image_source);
            let kbd_selected = self.keyboard_mode && idx == self.selected_index;

            let row_el = prefrow(idx > 0, false, p)
                .id(SharedString::from(format!("restore-row-{}", row.id)))
                .w_full()
                .when(kbd_selected, |this| this.border_2().border_color(p.accent))
                .when(!busy, |this| {
                    this.cursor_pointer()
                        .hover(move |style| style.bg(p.pill))
                        .active(move |style| style.bg(p.pill_active))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.keyboard_mode = false;
                            view.restore(row_id.clone(), window, cx);
                        }))
                })
                .child(match icon_src {
                    Some(src) => img(src)
                        .size(px(22.0))
                        .flex_none()
                        .object_fit(ObjectFit::Contain)
                        .into_any_element(),
                    None => div().size(px(22.0)).flex_none().into_any_element(),
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(TEXT_MD)
                                .text_color(p.fg)
                                .truncate()
                                .child(row.name.clone()),
                        )
                        .when(show_id, |this| {
                            this.child(
                                div()
                                    .id(("restore-app-id", idx))
                                    .test_support()
                                    .font_family(MONO_FONT)
                                    .text_size(TEXT_XS)
                                    .text_color(p.muted)
                                    .truncate()
                                    .child(row.id.clone()),
                            )
                        })
                        .child(
                            div()
                                .mt(px(3.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(TEXT_SM)
                                .font_features(tabular_nums())
                                .text_color(p.muted)
                                .when(is_opening, |this| this.child(Spinner::new().color(p.fg_2)))
                                .child(state_text),
                        ),
                )
                .child(
                    svg()
                        .path(ICON_CHEVRON_RIGHT)
                        .size(px(16.0))
                        .flex_none()
                        .text_color(p.muted),
                );
            list = list.child(row_el);
        }

        container.child(section.child(list))
    }

    fn skeleton_row(&self, border_top: bool, p: ShisaPalette) -> Div {
        prefrow(border_top, false, p)
            .child(
                div()
                    .size(px(22.0))
                    .rounded(px(4.0))
                    .bg(p.line_2)
                    .flex_none(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .child(div().w(px(92.0)).h(px(10.0)).rounded(px(3.0)).bg(p.line_2))
                    .child(div().w(px(140.0)).h(px(9.0)).rounded(px(3.0)).bg(p.line_2)),
            )
    }
}

impl Render for RestoreView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.icon_size != icon_pixels(window.scale_factor()) {
            self.load_row_icons(window.scale_factor(), window, cx);
        }
        let p = palette(cx);
        let lang = self.lang;
        let has_error = !self.error.is_empty();
        let error_text = self.error.clone();

        window_frame(
            p,
            window,
            div()
                .relative()
                .size_full()
                .track_focus(&self.focus_handle)
                .on_key_down(cx.listener(Self::on_key_down))
                .flex()
                .flex_col()
                .bg(p.bg)
                .child(self.render_top_bar(p, cx))
                .child(self.render_body(p, cx))
                .when(has_error, |this| {
                    this.child(floating_banner(
                        error_text,
                        true,
                        t(lang, "common.close"),
                        None,
                        px(16.0),
                        p,
                        cx.listener(|view, _, _, cx| {
                            view.error.clear();
                            cx.notify();
                        }),
                    ))
                }),
        )
    }
}
