//! GPUI view rendering for the restore hidden-windows panel.

use super::RestoreView;
use crate::assets::{ICON_CHEVRON_RIGHT, ICON_CLOSE, ICON_GEAR};
use crate::i18n::{t, t_args};
use crate::icons::ResolvedIcon;
use crate::theme::{
    LINE_XL, ShisaPalette, TEXT_MD, TEXT_SM, TEXT_XL, TEXT_XS, mono_font, tabular_nums,
};
use crate::ui::components::{action_button, icon_button, setting_row, text_button};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::HashMap;

impl RestoreView {
    pub(super) fn render_top_bar(
        &self,
        p: ShisaPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lang = self.lang;
        div()
            .id("restore-top")
            .h(px(48.0))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.0))
            .pl(px(20.0))
            .pr(px(10.0))
            .border_b_1()
            .border_color(p.line_2)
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

    pub(super) fn render_body(&self, p: ShisaPalette, cx: &mut Context<Self>) -> Stateful<Div> {
        let lang = self.lang;
        let mut container = div()
            .id("restore-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pt(px(14.0))
            .px(px(18.0))
            .pb(px(18.0))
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
                                .text_size(TEXT_XS)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.muted)
                                .child(t(lang, "restore.loading")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(self.skeleton_row(p))
                                .child(self.skeleton_row(p)),
                        ),
                );
            }
            return container;
        }

        if self.agent_missing {
            return container.child(self.render_agent_missing(p, cx));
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
            return container.child(self.render_empty(p, cx));
        }

        container.child(self.render_rows(p, cx))
    }

    fn render_agent_missing(&self, p: ShisaPalette, cx: &mut Context<Self>) -> Div {
        let lang = self.lang;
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
                            cx.listener(|view, _, window, cx| view.open_settings(window, cx)),
                        )
                        .h(px(30.0))
                        .px(px(10.0)),
                    ),
            )
    }

    fn render_empty(&self, p: ShisaPalette, cx: &mut Context<Self>) -> Div {
        let lang = self.lang;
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
        blank.child(actions)
    }

    fn render_rows(&self, p: ShisaPalette, cx: &mut Context<Self>) -> Div {
        let lang = self.lang;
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
        let mono = mono_font(cx);
        let mut list = div()
            .id("restore-list")
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(2.0))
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

            let row_el = setting_row(false)
                .id(SharedString::from(format!("restore-row-{}", row.id)))
                .w_full()
                .px(px(10.0))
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
                                    .font(mono.clone())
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

        section.child(list)
    }

    fn skeleton_row(&self, p: ShisaPalette) -> Div {
        setting_row(false)
            .child(div().size(px(22.0)).bg(p.line_2).flex_none())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .child(div().w(px(92.0)).h(px(10.0)).bg(p.line_2))
                    .child(div().w(px(140.0)).h(px(9.0)).bg(p.line_2)),
            )
    }
}
