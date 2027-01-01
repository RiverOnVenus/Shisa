//! Restore hidden windows panel (`--restore-windows`).

use crate::backend::SettingsBackend;
use crate::format::{format_lock_refusals, icon_pixels};
use crate::i18n::t;
use crate::icons::ResolvedIcon;
use crate::state::{InstalledApp, LockRefusalSummary};
use crate::theme::palette;
use crate::ui::components::{floating_banner, window_frame};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use shisa_core::i18n::Language;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod state;
mod view;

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

        let root = div()
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .flex()
            .flex_col()
            .bg(p.card)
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
            });
        window_frame(p, window, cx, root)
    }
}
