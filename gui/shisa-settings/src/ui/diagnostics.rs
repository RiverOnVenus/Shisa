//! General page collapsible diagnostics card.

use crate::assets::ICON_CHEVRON_DOWN;
use crate::format::{ago, duration, format_faillock_remaining};
use crate::i18n::{plural, t, t_args};
use crate::state::{DiagInfo, FaillockStatus, now_unix_ms};
use crate::theme::{MONO_FONT, ShisaPalette, TEXT_SM, TEXT_XS, tabular_nums};
use crate::ui::components::{action_button, card_list, prefrow};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use shisa_core::i18n::Language;

fn uptime(diag: &DiagInfo, now: i64, lang: Language) -> String {
    let elapsed = duration(now.saturating_sub(diag.started), lang);
    let reloaded = if diag.reloaded > 0 {
        t_args(
            lang,
            "diag.reloaded.at",
            &[("ago", &ago(diag.reloaded, now, lang))],
        )
    } else {
        t(lang, "diag.reloaded.never")
    };
    t_args(
        lang,
        "diag.uptime",
        &[("duration", &elapsed), ("reloaded", &reloaded)],
    )
}

fn coverage(diag: &DiagInfo, lang: Language) -> String {
    t_args(
        lang,
        "diag.apps.sub",
        &[
            ("apps", &diag.apps.to_string()),
            ("marked", &diag.marked.to_string()),
            ("appWord", plural(lang, diag.apps, "app", "apps")),
            ("pathWord", plural(lang, diag.marked, "path", "paths")),
        ],
    )
}

pub fn diagnostics_searchable_text(
    lang: Language,
    diag: Option<&DiagInfo>,
    faillock: Option<&FaillockStatus>,
) -> (String, String) {
    let now = now_unix_ms();
    let mut header = t(lang, "diag.title");
    let mut body = t(lang, "diag.view");

    if let Some(d) = diag {
        if d.config_failed > 0 {
            let ago_str = ago(d.config_failed, now, lang);
            header.push(' ');
            header.push_str(&t_args(lang, "diag.configFailed.sub", &[("ago", &ago_str)]));
        }
        if d.failed > 0 {
            let ago_str = ago(d.failed, now, lang);
            header.push(' ');
            header.push_str(&t_args(lang, "diag.last.failed", &[("ago", &ago_str)]));
        }
        body.push_str(&format!(" shisad {} {} ", d.version, uptime(d, now, lang)));
        body.push_str(&t(lang, "diag.apps.name"));
        body.push(' ');
        body.push_str(&coverage(d, lang));
        if !d.config.is_empty() {
            body.push(' ');
            body.push_str(&t(lang, "diag.config"));
            body.push(' ');
            body.push_str(&d.config);
        }
        if let Some(f) = faillock
            && f.known
            && f.locked
        {
            body.push(' ');
            body.push_str(&t(lang, "diag.faillock.name"));
            let rem = format_faillock_remaining(f.remaining_seconds, lang);
            body.push(' ');
            body.push_str(&t_args(
                lang,
                "diag.faillock.locked",
                &[("remaining", &rem)],
            ));
        }
    } else {
        body.push(' ');
        body.push_str(&t(lang, "diag.unavailable"));
    }
    (header.to_lowercase(), body.to_lowercase())
}

pub fn render_diagnostics_card(
    lang: Language,
    diag: Option<&DiagInfo>,
    faillock: Option<&FaillockStatus>,
    open: bool,
    p: ShisaPalette,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_view_activity: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let now = now_unix_ms();
    let narrow = false;
    let faillock_locked = faillock.is_some_and(|f| f.known && f.locked);

    let mut summary_who = div().flex_1().min_w_0().flex().flex_col().child(
        div()
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.fg)
            .child(t(lang, "diag.title")),
    );

    if let Some(d) = diag {
        if d.config_failed > 0 {
            let ago_str = ago(d.config_failed, now, lang);
            summary_who = summary_who.child(
                div()
                    .mt(px(3.0))
                    .text_size(TEXT_SM)
                    .font_features(tabular_nums())
                    .text_color(p.red)
                    .child(t_args(lang, "diag.configFailed.sub", &[("ago", &ago_str)])),
            );
        }
        if d.failed > 0 {
            let ago_str = ago(d.failed, now, lang);
            summary_who = summary_who.child(
                div()
                    .mt(px(3.0))
                    .text_size(TEXT_SM)
                    .font_features(tabular_nums())
                    .text_color(p.red)
                    .child(t_args(lang, "diag.last.failed", &[("ago", &ago_str)])),
            );
        }
    }

    let chev = svg()
        .path(ICON_CHEVRON_DOWN)
        .size(px(16.0))
        .flex_none()
        .ml_auto()
        .text_color(p.muted)
        .when(open, |this| {
            this.with_transformation(Transformation::rotate(percentage(0.5)))
        });

    let mut list = card_list(p).child(
        prefrow(false, narrow, p)
            .id("diag-toggle")
            .focusable()
            .tab_stop(true)
            .focus_visible(move |style| style.bg(p.accent_ring))
            .cursor_pointer()
            .hover(move |s| s.bg(p.pill))
            .active(move |s| s.bg(p.pill_active))
            .on_click(on_toggle)
            .child(summary_who)
            .child(chev),
    );

    if open {
        list = list.child(prefrow(true, narrow, p).child(action_button(
            "diag-view-activity",
            t(lang, "diag.view"),
            false,
            p,
            on_view_activity,
        )));

        if let Some(d) = diag {
            list = list.child(
                prefrow(true, narrow, p).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .font_features(tabular_nums())
                                .text_color(p.fg)
                                .child(format!("shisad {}", d.version)),
                        )
                        .child(
                            div()
                                .mt(px(3.0))
                                .text_size(TEXT_SM)
                                .font_features(tabular_nums())
                                .text_color(p.muted)
                                .child(uptime(d, now, lang)),
                        ),
                ),
            );

            list = list.child(
                prefrow(true, narrow, p).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.fg)
                                .child(t(lang, "diag.apps.name")),
                        )
                        .child(
                            div()
                                .mt(px(3.0))
                                .text_size(TEXT_SM)
                                .font_features(tabular_nums())
                                .text_color(p.muted)
                                .child(coverage(d, lang)),
                        ),
                ),
            );

            if !d.config.is_empty() {
                list = list.child(
                    prefrow(true, narrow, p).child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.fg)
                                    .child(t(lang, "diag.config")),
                            )
                            .child(
                                div()
                                    .mt(px(3.0))
                                    .font_family(MONO_FONT)
                                    .text_size(TEXT_XS)
                                    .text_color(p.muted)
                                    .child(d.config.clone()),
                            ),
                    ),
                );
            }

            if faillock_locked && let Some(f) = faillock {
                let remaining = format_faillock_remaining(f.remaining_seconds, lang);
                list = list.child(
                    prefrow(true, narrow, p).child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.fg)
                                    .child(t(lang, "diag.faillock.name")),
                            )
                            .child(
                                div()
                                    .mt(px(3.0))
                                    .text_size(TEXT_SM)
                                    .font_features(tabular_nums())
                                    .text_color(p.red)
                                    .child(t_args(
                                        lang,
                                        "diag.faillock.locked",
                                        &[("remaining", &remaining)],
                                    )),
                            ),
                    ),
                );
            }
        } else {
            list = list.child(
                prefrow(true, narrow, p).child(
                    div()
                        .text_size(TEXT_SM)
                        .text_color(p.muted)
                        .child(t(lang, "diag.unavailable")),
                ),
            );
        }
    }

    list
}
