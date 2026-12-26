//! Extensions page collapsible file-changes card for undoing configuration edits.

use crate::assets::ICON_CHEVRON_DOWN;
use crate::backend::SettingsBackend;
use crate::i18n::{t, t_args};
use crate::state::{NotificationStatus, RecentFilesStatus};
use crate::theme::{MONO_FONT, TEXT_SM, TEXT_XS, palette, tabular_nums};
use crate::ui::components::{card_list, prefrow};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use shisa_core::i18n::Language;
use std::sync::Arc;
use std::time::Duration;

const POLL_INTERVAL: Duration = Duration::from_secs(6);

pub struct FileChangesCard {
    backend: Arc<dyn SettingsBackend>,
    lang: Language,
    pub status: Option<NotificationStatus>,
    pub recent: Option<RecentFilesStatus>,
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
            status: None,
            recent: None,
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

    pub fn can_undo(&self) -> bool {
        let notifications = self
            .status
            .as_ref()
            .is_some_and(|s| s.undo_pending && s.config_error.is_none());
        let recent = self.recent.as_ref().is_some_and(|s| s.pending);
        notifications || recent
    }

    fn summary_text(&self) -> Option<String> {
        let mut parts = Vec::new();
        let pending_apps = self.status.as_ref().map(|s| s.apps.len()).unwrap_or(0);
        if pending_apps > 0 {
            let count = pending_apps.to_string();
            parts.push(t_args(
                self.lang,
                "fileChanges.summary.apps",
                &[("count", &count)],
            ));
        }
        if let Some(recent) = &self.recent {
            let count = recent.files.len() + usize::from(recent.gsettings);
            if count > 0 {
                let count_str = count.to_string();
                parts.push(t_args(
                    self.lang,
                    "fileChanges.summary.settings",
                    &[("count", &count_str)],
                ));
            }
        }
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
        let notifications_pending = self.status.as_ref().is_some_and(|s| s.undo_pending);
        let recent_pending = self.recent.as_ref().is_some_and(|s| s.pending);
        if self.restored && !notifications_pending && !recent_pending {
            header.push(t(self.lang, "fileChanges.restored"));
        }
        if !self.status_error.is_empty() || !self.action_error.is_empty() {
            header.push(t(self.lang, "fileChanges.error"));
        }

        let path = self
            .status
            .as_ref()
            .and_then(|s| s.config_path.as_deref())
            .unwrap_or("$XDG_CONFIG_HOME/plasmanotifyrc");
        let count_str = self
            .status
            .as_ref()
            .map(|s| s.apps.len())
            .unwrap_or(0)
            .to_string();
        let mut body = vec![
            t(self.lang, "fileChanges.notifications.name"),
            path.to_owned(),
        ];
        if count_str != "0" {
            body.push(t_args(
                self.lang,
                "fileChanges.notifications.count",
                &[("count", &count_str)],
            ));
        }
        if let Some(recent) = &self.recent {
            body.push(t(self.lang, "fileChanges.recent.name"));
            body.extend(recent.files.iter().cloned());
            if recent.gsettings {
                body.push(t(self.lang, "fileChanges.recent.gsettings"));
            }
            let count = recent.files.len() + usize::from(recent.gsettings);
            if count > 0 {
                let count_str = count.to_string();
                body.push(t_args(
                    self.lang,
                    "fileChanges.recent.count",
                    &[("count", &count_str)],
                ));
            } else {
                body.push(t(self.lang, "fileChanges.recent.none"));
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
            let (notifications, recent) =
                futures_util::join!(backend.notification_status(), backend.recent_files_status());
            let _ = this.update(cx, |card, cx| {
                card.reading = None;
                let mut changed = false;
                match notifications {
                    Ok(status) => {
                        let error = status.config_error.clone().unwrap_or_default();
                        if card.status_error != error {
                            card.status_error = error;
                            changed = true;
                        }
                        if card.status.as_ref() != Some(&status) {
                            card.status = Some(status);
                            changed = true;
                        }
                    }
                    Err(err) => {
                        if card.status.is_some() {
                            card.status = None;
                            changed = true;
                        }
                        if card.status_error != err {
                            card.status_error = err;
                            changed = true;
                        }
                    }
                }
                match recent {
                    Ok(status) => {
                        if card.recent != status {
                            card.recent = status;
                            changed = true;
                        }
                    }
                    Err(err) => {
                        if card.recent.is_some() {
                            card.recent = None;
                            changed = true;
                        }
                        if card.status_error.is_empty() && card.status_error != err {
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
                        if let Some(ref mut s) = card.status {
                            s.undo_pending = false;
                            s.apps.clear();
                        }
                        if let Some(ref mut recent) = card.recent {
                            recent.pending = false;
                            recent.files.clear();
                            recent.gsettings = false;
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
        let lang = self.lang;
        let can_undo = self.can_undo();
        let pending_apps = self.status.as_ref().map(|s| s.apps.len()).unwrap_or(0);
        let config_path = self
            .status
            .as_ref()
            .and_then(|s| s.config_path.clone())
            .unwrap_or_else(|| "$XDG_CONFIG_HOME/plasmanotifyrc".to_owned());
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
            .h(px(26.0))
            .px(px(10.0))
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

        let mut panel = card_list(p).child(
            prefrow(false, false, p)
                .id("file-changes-toggle")
                .test_support()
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
            panel = panel.child(
                prefrow(true, false, p)
                    .id("file-changes-notifications-row")
                    .test_support()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.fg)
                                    .child(t(lang, "fileChanges.notifications.name")),
                            )
                            .child(
                                div()
                                    .mt(px(3.0))
                                    .font_family(MONO_FONT)
                                    .text_size(TEXT_XS)
                                    .text_color(p.muted)
                                    .child(config_path),
                            ),
                    )
                    .when(pending_apps > 0, |this| {
                        let count_str = pending_apps.to_string();
                        this.child(
                            div()
                                .ml_auto()
                                .whitespace_nowrap()
                                .text_size(TEXT_SM)
                                .font_features(tabular_nums())
                                .text_color(p.muted)
                                .child(t_args(
                                    lang,
                                    "fileChanges.notifications.count",
                                    &[("count", &count_str)],
                                )),
                        )
                    }),
            );

            if let Some(recent) = &self.recent {
                let recent_count = recent.files.len() + usize::from(recent.gsettings);
                let count_str = recent_count.to_string();
                panel = panel.child(
                    prefrow(true, false, p)
                        .id("file-changes-recent-row")
                        .test_support()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.fg)
                                        .child(t(lang, "fileChanges.recent.name")),
                                )
                                .when(recent.files.is_empty() && !recent.gsettings, |this| {
                                    this.child(
                                        div()
                                            .mt(px(3.0))
                                            .text_size(TEXT_SM)
                                            .text_color(p.muted)
                                            .child(t(lang, "fileChanges.recent.none")),
                                    )
                                })
                                .children(recent.files.iter().map(|path| {
                                    div()
                                        .mt(px(3.0))
                                        .font_family(MONO_FONT)
                                        .text_size(TEXT_XS)
                                        .text_color(p.muted)
                                        .child(path.clone())
                                }))
                                .when(recent.gsettings, |this| {
                                    this.child(
                                        div()
                                            .mt(px(3.0))
                                            .font_family(MONO_FONT)
                                            .text_size(TEXT_XS)
                                            .text_color(p.muted)
                                            .child(t(lang, "fileChanges.recent.gsettings")),
                                    )
                                }),
                        )
                        .when(recent_count > 0, |this| {
                            this.child(
                                div()
                                    .ml_auto()
                                    .whitespace_nowrap()
                                    .text_size(TEXT_SM)
                                    .font_features(tabular_nums())
                                    .text_color(p.muted)
                                    .child(t_args(
                                        lang,
                                        "fileChanges.recent.count",
                                        &[("count", &count_str)],
                                    )),
                            )
                        }),
                );
            }
        }

        if show_restored {
            panel = panel.child(
                div()
                    .border_t_1()
                    .border_color(p.line_2)
                    .px(px(14.0))
                    .py(px(7.0))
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
                    .border_t_1()
                    .border_color(p.line_2)
                    .px(px(14.0))
                    .py(px(7.0))
                    .text_size(TEXT_SM)
                    .text_color(crate::theme::mix(p.red, 0.72, p.fg))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(t(lang, "fileChanges.error")),
            );
        }

        if self.confirming {
            panel = panel.child(
                div()
                    .border_t_1()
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
