//! Extensions page collapsible file-changes card driven by unified
//! `ModuleFileStatus` reports from registered privacy modules.

use crate::assets::ICON_CHEVRON_DOWN;
use crate::backend::SettingsBackend;
use crate::i18n::{t, t_args};
use crate::theme::{TEXT_SM, TEXT_XS, mono_font, palette, tabular_nums};
use crate::ui::components::{disclosure_body, setting_row};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use shisa_core::i18n::Language;
use shisa_core::privacy::ModuleFileStatus;
use std::sync::Arc;
use std::time::Duration;

const POLL_INTERVAL: Duration = Duration::from_secs(6);
const GSETTINGS_TARGET_ID: &str = "gsettings/remember-recent-files";

pub struct FileChangesCard {
    backend: Arc<dyn SettingsBackend>,
    lang: Language,
    pub modules: Vec<ModuleFileStatus>,
    pub open: bool,
    pub confirming: bool,
    pub working: bool,
    pub status_error: String,
    pub action_error: String,
    pub restored: bool,
    reading: Option<Task<()>>,
    action_focus: FocusHandle,
    cancel_focus: FocusHandle,
    _poll_task: Task<()>,
    _activation_sub: Subscription,
}

impl FileChangesCard {
    pub fn new(
        backend: Arc<dyn SettingsBackend>,
        lang: Language,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let poll_task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let ok = this
                    .update_in(cx, |card, window, cx| card.load_status(window, cx))
                    .is_ok();
                if !ok {
                    break;
                }
            }
        });

        let activation_sub = cx.observe_window_activation(window, |card, window, cx| {
            if window.is_window_active() {
                card.load_status(window, cx);
            }
        });

        let mut card = Self {
            backend,
            lang,
            modules: Vec::new(),
            open: false,
            confirming: false,
            working: false,
            status_error: String::new(),
            action_error: String::new(),
            restored: false,
            reading: None,
            action_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            _poll_task: poll_task,
            _activation_sub: activation_sub,
        };
        card.load_status(window, cx);
        card
    }

    pub fn set_language(&mut self, lang: Language, cx: &mut Context<Self>) {
        self.lang = lang;
        cx.notify();
    }

    pub fn toggle_open(&mut self, cx: &mut Context<Self>) {
        self.open = !self.open;
        cx.notify();
    }

    pub fn module(&self, id: &str) -> Option<&ModuleFileStatus> {
        self.modules.iter().find(|entry| entry.module_id == id)
    }

    pub fn can_undo(&self) -> bool {
        self.modules.iter().all(|entry| entry.error.is_empty())
            && self.modules.iter().any(|entry| entry.pending)
    }

    fn module_name(&self, entry: &ModuleFileStatus) -> String {
        match self.lang {
            Language::ZhCn if !entry.name_zh.is_empty() => entry.name_zh.clone(),
            Language::En if !entry.name_en.is_empty() => entry.name_en.clone(),
            _ if !entry.name_en.is_empty() => entry.name_en.clone(),
            _ => entry.module_id.clone(),
        }
    }

    fn target_label(&self, target: &str) -> String {
        if target == GSETTINGS_TARGET_ID {
            t(self.lang, "fileChanges.recent.gsettings")
        } else {
            target.to_owned()
        }
    }

    fn summary_part(&self, entry: &ModuleFileStatus) -> Option<String> {
        if entry.item_count == 0 {
            return None;
        }
        let count = entry.item_count.to_string();
        let key = if entry.item_unit == "apps" {
            "fileChanges.summary.apps"
        } else {
            "fileChanges.summary.settings"
        };
        Some(t_args(self.lang, key, &[("count", &count)]))
    }

    fn row_count_text(&self, entry: &ModuleFileStatus) -> Option<String> {
        if entry.item_count == 0 {
            return None;
        }
        let count = entry.item_count.to_string();
        let key = if entry.item_unit == "apps" {
            "fileChanges.notifications.count"
        } else {
            "fileChanges.recent.count"
        };
        Some(t_args(self.lang, key, &[("count", &count)]))
    }

    fn summary_text(&self) -> Option<String> {
        let parts: Vec<String> = self
            .modules
            .iter()
            .filter_map(|entry| self.summary_part(entry))
            .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    fn searchable_text(&self) -> (Vec<String>, Vec<String>) {
        let mut header = vec![
            t(self.lang, "fileChanges.title"),
            t(self.lang, "fileChanges.action"),
        ];
        if let Some(summary) = self.summary_text() {
            header.push(summary);
        }
        if self.confirming {
            header.extend(
                [
                    "fileChanges.confirmTitle",
                    "fileChanges.effects",
                    "fileChanges.cancel",
                    "fileChanges.confirm",
                ]
                .map(|key| t(self.lang, key)),
            );
        }
        let any_pending = self.modules.iter().any(|entry| entry.pending);
        if self.restored && !any_pending {
            header.push(t(self.lang, "fileChanges.restored"));
        }
        if !self.status_error.is_empty() || !self.action_error.is_empty() {
            header.push(t(self.lang, "fileChanges.error"));
        }

        let mut body = Vec::new();
        for entry in &self.modules {
            body.push(self.module_name(entry));
            if entry.targets.is_empty() {
                body.push(t(self.lang, "fileChanges.recent.none"));
            } else {
                body.extend(entry.targets.iter().map(|target| self.target_label(target)));
            }
            if let Some(count) = self.row_count_text(entry) {
                body.push(count);
            }
        }
        (header, body)
    }

    pub fn matches_query(&self, needle: &str) -> bool {
        if needle.is_empty() {
            return true;
        }
        let (header, body) = self.searchable_text();
        header
            .iter()
            .chain(body.iter())
            .any(|text| text.to_lowercase().contains(needle))
    }

    pub fn reveal_for_query(&mut self, needle: &str, cx: &mut Context<Self>) {
        let open = if needle.is_empty() {
            false
        } else {
            let (_, body) = self.searchable_text();
            body.iter().any(|text| text.to_lowercase().contains(needle))
        };
        if self.open != open {
            self.open = open;
            cx.notify();
        }
    }

    pub fn load_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.reading.is_some() || self.working || self.confirming {
            return;
        }
        let backend = self.backend.clone();
        self.reading = Some(cx.spawn_in(window, async move |this, cx| {
            let result = backend.file_changes_status().await;
            let _ = this.update(cx, |card, cx| {
                card.reading = None;
                let mut changed = false;
                match result {
                    Ok(modules) => {
                        let error = modules
                            .iter()
                            .find(|entry| !entry.error.is_empty())
                            .map(|entry| entry.error.clone())
                            .unwrap_or_default();
                        if card.status_error != error {
                            card.status_error = error;
                            changed = true;
                        }
                        if card.modules != modules {
                            card.modules = modules;
                            changed = true;
                        }
                    }
                    Err(err) => {
                        if !card.modules.is_empty() {
                            card.modules.clear();
                            changed = true;
                        }
                        if card.status_error != err {
                            card.status_error = err;
                            changed = true;
                        }
                    }
                }
                if changed {
                    cx.notify();
                }
            });
        }));
    }

    pub fn start_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.working || self.confirming || !self.can_undo() {
            return;
        }
        self.reading = None;
        self.restored = false;
        self.action_error.clear();
        self.confirming = true;
        // Focus Cancel first so an accidental Enter press cancels instead of running undo.
        self.cancel_focus.focus(window, cx);
        cx.notify();
    }

    pub fn cancel_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.confirming || self.working {
            return;
        }
        self.confirming = false;
        self.action_focus.focus(window, cx);
        cx.notify();
    }

    pub fn apply_undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.working || !self.confirming || !self.can_undo() {
            return;
        }
        self.working = true;
        self.action_error.clear();
        cx.notify();

        let backend = self.backend.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = backend.undo_file_changes().await;
            let _ = this.update_in(cx, |card, window, cx| {
                match res {
                    Ok(()) => {
                        card.restored = true;
                        for entry in &mut card.modules {
                            entry.pending = false;
                            entry.item_count = 0;
                            if entry.item_unit != "apps" {
                                entry.targets.clear();
                            }
                        }
                    }
                    Err(err) => {
                        card.action_error = err;
                    }
                }
                card.working = false;
                card.confirming = false;
                card.load_status(window, cx);
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for FileChangesCard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let lang = self.lang;
        let can_undo = self.can_undo();
        let summary = self.summary_text();
        let show_restored = self.restored && !can_undo;
        let err_detail = if !self.action_error.is_empty() {
            Some(self.action_error.clone())
        } else if !self.status_error.is_empty() {
            Some(self.status_error.clone())
        } else {
            None
        };

        let header_btn_disabled = self.working || self.confirming || !can_undo;
        let undo_button = div()
            .id("file-changes-undo")
            .test_support()
            .track_focus(&self.action_focus)
            .tab_stop(!header_btn_disabled)
            .focus_visible(move |style| style.border_color(p.accent))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .h(px(28.0))
            .px(px(11.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .text_size(TEXT_SM)
            .text_color(p.fg_2)
            .shadow(p.action_shadow())
            .whitespace_nowrap()
            .when(header_btn_disabled, |this| this.opacity(0.5))
            .when(!header_btn_disabled, |this| {
                this.cursor_pointer()
                    .hover(move |s| s.border_color(p.muted).bg(p.pill).text_color(p.fg))
                    .active(move |s| s.bg(p.pill_active))
                    .on_click(cx.listener(|card, _, window, cx| {
                        cx.stop_propagation();
                        card.start_confirm(window, cx);
                    }))
            })
            .child(t(lang, "fileChanges.action"));

        let chev = svg()
            .path(ICON_CHEVRON_DOWN)
            .size(px(16.0))
            .flex_none()
            .text_color(p.muted)
            .when(self.open, |this| {
                this.with_transformation(Transformation::rotate(percentage(0.5)))
            });

        let mut panel = div().flex_none().flex().flex_col().child(
            setting_row(false)
                .id("file-changes-toggle")
                .test_support()
                .px(px(8.0))
                .mx(px(-8.0))
                .focusable()
                .tab_stop(true)
                .focus_visible(move |style| style.bg(p.accent_ring))
                .cursor_pointer()
                .hover(move |s| s.bg(p.pill))
                .active(move |s| s.bg(p.pill_active))
                .on_click(cx.listener(|card, _, _, cx| card.toggle_open(cx)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.fg)
                                .child(t(lang, "fileChanges.title")),
                        )
                        .when_some(summary, |row, text| {
                            row.child(
                                div()
                                    .truncate()
                                    .text_size(TEXT_SM)
                                    .font_features(tabular_nums())
                                    .text_color(p.muted)
                                    .child(text),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(8.0))
                        .child(undo_button)
                        .child(chev),
                ),
        );

        if self.open {
            let mut body = disclosure_body(p);
            for entry in &self.modules {
                let row_id = SharedString::from(format!("file-changes-{}-row", entry.module_id));
                let title = self.module_name(entry);
                let targets: Vec<String> = entry
                    .targets
                    .iter()
                    .map(|target| self.target_label(target))
                    .collect();
                let count_text = self.row_count_text(entry);

                body = body.child(
                    setting_row(false)
                        .id(row_id)
                        .test_support()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().text_color(p.fg).child(title))
                                .when(targets.is_empty(), |this| {
                                    this.child(
                                        div()
                                            .mt(px(3.0))
                                            .text_size(TEXT_SM)
                                            .text_color(p.muted)
                                            .child(t(lang, "fileChanges.recent.none")),
                                    )
                                })
                                .children(targets.into_iter().map(|target| {
                                    div()
                                        .mt(px(3.0))
                                        .font(mono.clone())
                                        .text_size(TEXT_XS)
                                        .text_color(p.muted)
                                        .child(target)
                                })),
                        )
                        .when_some(count_text, |this, text| {
                            this.child(
                                div()
                                    .ml_auto()
                                    .whitespace_nowrap()
                                    .text_size(TEXT_SM)
                                    .font_features(tabular_nums())
                                    .text_color(p.muted)
                                    .child(text),
                            )
                        }),
                );
            }
            panel = panel.child(body);
        }

        if show_restored {
            panel = panel.child(
                div()
                    .mt(px(6.0))
                    .text_size(TEXT_SM)
                    .text_color(p.muted)
                    .child(t(lang, "fileChanges.restored")),
            );
        }

        if let Some(detail) = err_detail {
            let tip: SharedString = detail.into();
            panel = panel.child(
                div()
                    .id("file-changes-error")
                    .mt(px(6.0))
                    .text_size(TEXT_SM)
                    .text_color(crate::theme::mix(p.red, 0.72, p.fg))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(t(lang, "fileChanges.error")),
            );
        }

        if self.confirming {
            panel = panel.child(
                div()
                    .mt(px(10.0))
                    .border_1()
                    .border_color(p.red_confirm_border)
                    .bg(p.red_confirm_bg)
                    .pt(px(12.0))
                    .px(px(14.0))
                    .pb(px(12.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .mb(px(4.0))
                            .text_size(TEXT_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .child(t(lang, "fileChanges.confirmTitle")),
                    )
                    .child(
                        div()
                            .mb(px(12.0))
                            .text_size(TEXT_SM)
                            .line_height(px(18.0))
                            .text_color(p.fg_2)
                            .child(t(lang, "fileChanges.effects")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_end()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("file-changes-cancel")
                                    .track_focus(&self.cancel_focus)
                                    .tab_stop(!self.working)
                                    .focus_visible(move |style| style.bg(p.accent_ring))
                                    .h(px(26.0))
                                    .px(px(10.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(TEXT_SM)
                                    .text_color(p.ctl_fg)
                                    .when(self.working, |this| this.opacity(0.4))
                                    .when(!self.working, |this| {
                                        this.cursor_pointer()
                                            .hover(move |s| s.bg(p.pill).text_color(p.fg))
                                            .on_click(cx.listener(|card, _, window, cx| {
                                                card.cancel_confirm(window, cx);
                                            }))
                                    })
                                    .child(t(lang, "fileChanges.cancel")),
                            )
                            .child(
                                div()
                                    .id("file-changes-confirm")
                                    .focusable()
                                    .tab_stop(!self.working)
                                    .focus_visible(move |style| style.border_color(p.red))
                                    .h(px(26.0))
                                    .px(px(10.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .border_1()
                                    .border_color(p.red_danger_border)
                                    .bg(p.red_soft)
                                    .text_size(TEXT_SM)
                                    .text_color(p.red_danger_text)
                                    .when(self.working, |this| this.opacity(0.5))
                                    .when(!self.working, |this| {
                                        this.cursor_pointer()
                                            .hover(move |s| s.border_color(p.red))
                                            .on_click(cx.listener(|card, _, window, cx| {
                                                card.apply_undo(window, cx);
                                            }))
                                    })
                                    .child(t(lang, "fileChanges.confirm")),
                            ),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|card, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key.as_str() == "escape" && card.confirming && !card.working {
                    card.cancel_confirm(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(panel)
    }
}
