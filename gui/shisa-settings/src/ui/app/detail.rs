use super::controls::{column, group, label, strong_label, sub};
use super::*;

impl SettingsView {
    fn path_warning(&self, app: &AppEntry, cx: &Context<Self>) -> Option<Div> {
        let protected = self.config.ready && app.protected;
        if !protected {
            return None;
        }
        let colors = palette(cx);
        let lang = self.lang;
        let inactive = app
            .paths
            .iter()
            .filter(|path| !app.effective.contains(path))
            .count();
        if app.effective.is_empty() {
            Some(
                notice_card(colors).child(
                    prefrow(false, false, colors)
                        .child(sub(t(lang, "app.paths.noneEffective"), colors.red).mt(px(0.0))),
                ),
            )
        } else if inactive > 0 {
            Some(
                notice_card(colors).child(
                    prefrow(false, false, colors).child(
                        sub(
                            t_args(
                                lang,
                                "app.inactive.count",
                                &[("count", &inactive.to_string())],
                            ),
                            colors.amber,
                        )
                        .mt(px(0.0)),
                    ),
                ),
            )
        } else {
            None
        }
    }

    fn protection_section(&self, narrow: bool, window: &Window, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        let config = &self.config;
        let mut section = section_block(false, colors)
            .child(section_heading(t(lang, "app.section.policy"), colors))
            .child(
                setting_row(narrow || self.custom_grace || config.grace_until_lock.is_some())
                    .child(column().child(label(t(lang, "app.grace.name"), colors.fg)))
                    .child(self.grace_picker(false, narrow, window, cx)),
            );
        let relock_keys: &[&str] = if config.grace == 0 && !config.grace_until_lock.unwrap_or(false)
        {
            &["app.relock.authOnly"]
        } else {
            &["app.relock.help", "app.relock.warn"]
        };
        let mut relock = div()
            .flex()
            .items_center()
            .child(label(t(lang, "app.relock.name"), colors.fg));
        if config.relock > 0 {
            relock = relock.child(self.help("relock", relock_keys, cx));
        }
        let relock_pending = self
            .pending_for_app()
            .and_then(|pending| match pending.control {
                PendingControl::Relock(value) => Some((value, pending)),
                _ => None,
            });
        section = section.child(
            setting_row(narrow).child(column().child(relock)).child(
                group(narrow)
                    .child(segmented_control(
                        "relock",
                        relock_presets(lang),
                        Some(config.relock),
                        relock_pending.map(|(value, _)| value),
                        self.busy,
                        false,
                        false,
                        false,
                        colors,
                        cx.listener(|view, value, window, cx| {
                            if *value != view.config.relock {
                                view.change(Change::Relock(*value), window, cx)
                            }
                        }),
                    ))
                    .when(!is_relock_preset(config.relock), |row| {
                        row.child(
                            sub(
                                format!("{} {}", config.relock, t(lang, "common.seconds")),
                                colors.muted,
                            )
                            .mt(px(0.0))
                            .font_features(tabular_nums()),
                        )
                    })
                    .when_some(relock_pending, |row, (_, pending)| {
                        row.child(inline_progress(
                            "saving-indicator",
                            self.pending_status(pending),
                            colors,
                        ))
                    }),
            ),
        );
        let Some(settings) = &config.notifications else {
            return section;
        };
        let mode = settings.mode;
        let note = if mode == NotificationMode::Always {
            "app.notifications.note.always"
        } else {
            "app.notifications.note.withWindows"
        };
        let notification_keys: &[&str] =
            &["app.notifications.help", note, "app.notifications.warn"];
        let mut name = div()
            .flex()
            .items_center()
            .child(label(t(lang, "app.notifications.name"), colors.fg));
        if mode != NotificationMode::Off {
            name = name.child(self.help("notifications", notification_keys, cx));
        }
        let notifications_pending =
            self.pending_for_app()
                .and_then(|pending| match pending.control {
                    PendingControl::Notifications(value) => Some((value, pending)),
                    _ => None,
                });
        let options = vec![
            (NotificationMode::Off, t(lang, "app.notifications.mode.off")),
            (
                NotificationMode::WithWindows,
                t(lang, "app.notifications.mode.withWindows"),
            ),
            (
                NotificationMode::Always,
                t(lang, "app.notifications.mode.always"),
            ),
        ];
        section.child(
            setting_row(narrow)
                .child(column().child(name).when(!settings.recognized, |col| {
                    col.child(sub(t(lang, "app.notifications.unconfirmed"), colors.amber))
                }))
                .child(
                    group(narrow)
                        .child(segmented_control(
                            "notifications",
                            options,
                            Some(mode),
                            notifications_pending.map(|(value, _)| value),
                            self.busy,
                            false,
                            false,
                            false,
                            colors,
                            cx.listener(move |view, value, window, cx| {
                                if *value != mode {
                                    view.change(Change::Notifications(*value), window, cx)
                                }
                            }),
                        ))
                        .when_some(notifications_pending, |row, (_, pending)| {
                            row.child(inline_progress(
                                "saving-indicator",
                                self.pending_status(pending),
                                colors,
                            ))
                        }),
                ),
        )
    }

    fn coverage(&self, app: &AppEntry, narrow: bool, window: &Window, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        let protected = self.config.protected;
        let mono = mono_font(cx);
        let mut rows = disclosure_body(colors);
        rows = rows.child(
            setting_row(narrow).child(
                column()
                    .child(label(t(lang, "app.id.name"), colors.fg))
                    .child(
                        div()
                            .id("coverage-app-id")
                            .test_support()
                            .mt(px(3.0))
                            .font(mono.clone())
                            .text_size(TEXT_XS)
                            .text_color(colors.muted)
                            .child(app.id.clone()),
                    ),
            ),
        );
        if protected {
            let autostart_keys: &[&str] = &["app.autostart.warn"];
            let autostart_pending =
                self.pending_for_app()
                    .and_then(|pending| match pending.control {
                        PendingControl::Autostart(value) => Some((value, pending)),
                        _ => None,
                    });
            rows = rows
                .child(
                    setting_row(narrow)
                        .child(column().child(label(t(lang, "app.customRelock"), colors.fg)))
                        .child(self.number(&self.relock, "common.seconds", window, cx)),
                )
                .child(
                    setting_row(narrow)
                        .child(
                            column().child(
                                div()
                                    .flex()
                                    .items_center()
                                    .child(label(t(lang, "app.autostart.name"), colors.fg))
                                    .child(self.help("autostart", autostart_keys, cx)),
                            ),
                        )
                        .child(
                            group(narrow)
                                .child(segmented_control(
                                    "autostart",
                                    vec![
                                        (false, t(lang, "app.autostart.prompt")),
                                        (true, t(lang, "app.autostart.allow")),
                                    ],
                                    Some(self.config.autostart),
                                    autostart_pending.map(|(value, _)| value),
                                    self.busy,
                                    false,
                                    false,
                                    false,
                                    colors,
                                    cx.listener(|view, value, window, cx| {
                                        if *value != view.config.autostart {
                                            view.change(Change::Autostart(*value), window, cx);
                                        }
                                    }),
                                ))
                                .when_some(autostart_pending, |row, (_, pending)| {
                                    row.child(inline_progress(
                                        "saving-indicator",
                                        self.pending_status(pending),
                                        colors,
                                    ))
                                }),
                        ),
                );
        }
        let paths_pending = self
            .pending_for_app()
            .filter(|pending| matches!(pending.control, PendingControl::Paths));
        let mut paths = column().child(label(t(lang, "app.paths.name"), colors.fg));
        if !protected && let Some(resolved) = &self.resolved {
            if resolved.is_empty() {
                paths = paths.child(sub(t(lang, "app.coverage.empty"), colors.muted))
            }
            for path in resolved {
                paths = paths.child(
                    sub(path.clone(), colors.muted)
                        .font(mono.clone())
                        .text_size(TEXT_XS),
                )
            }
        }
        for note in &self.notes {
            paths = paths.child(sub(note.clone(), colors.red))
        }
        rows = rows.child(setting_row(narrow).child(paths).when_some(
            paths_pending,
            |row, pending| {
                row.child(inline_progress(
                    "saving-indicator",
                    self.pending_status(pending),
                    colors,
                ))
            },
        ));
        if !protected {
            return rows;
        }
        for (index, path) in app.paths.iter().enumerate() {
            let inactive = !app.effective.contains(path);
            let keep = app.paths.len() <= 1;
            let remove = path.clone();
            rows = rows.child(
                setting_row(false)
                    .min_h(px(36.0))
                    .py(px(5.0))
                    .child(
                        column()
                            .child(
                                div()
                                    .font(mono.clone())
                                    .text_size(TEXT_XS)
                                    .line_height(px(16.0))
                                    .child(path.clone()),
                            )
                            .when(inactive, |col| {
                                col.child(sub(t(lang, "app.path.inactive"), colors.red))
                            }),
                    )
                    .child(danger_text_button(
                        ("remove", index),
                        t(lang, "common.remove"),
                        keep || self.busy,
                        keep.then(|| t(lang, "app.path.keep").into()),
                        colors,
                        cx.listener(move |view, _, window, cx| {
                            if let Some(app) = view.current() {
                                let paths: Vec<_> = app
                                    .paths
                                    .iter()
                                    .filter(|path| **path != remove)
                                    .cloned()
                                    .collect();
                                if !paths.is_empty() {
                                    view.change(Change::Paths(paths), window, cx)
                                }
                            }
                        }),
                    )),
            );
        }
        rows.child(
            setting_row(false)
                .child(
                    column()
                        .when(app.paths.is_empty(), |col| {
                            col.child(sub(t(lang, "app.path.none"), colors.muted))
                        })
                        .child(shisa_input(&self.path, TEXT_SM, true, colors, window, cx)),
                )
                .child(action_button(
                    "add-path",
                    t(lang, "common.add"),
                    self.busy || self.path.read(cx).value().trim().is_empty(),
                    colors,
                    cx.listener(|view, _, window, cx| view.add_path(window, cx)),
                )),
        )
    }

    pub(super) fn detail_page(&self, narrow: bool, window: &Window, cx: &Context<Self>) -> Div {
        let lang = self.lang;
        let colors = palette(cx);
        let mut page = self.critical_notices(
            div()
                .flex()
                .flex_col()
                .gap(px(if narrow { 12.0 } else { 20.0 })),
            cx,
        );
        if self.apps_ready && !self.apps.is_empty() && !self.has_protected_apps() {
            page = page.child(
                master_box(colors).child(
                    prefrow(false, narrow, colors)
                        .id("onboarding-card")
                        .test_support()
                        .child(
                            column()
                                .child(strong_label(
                                    t(lang, "onboarding.noProtected.title"),
                                    colors.fg,
                                ))
                                .child(sub(t(lang, "onboarding.noProtected.sub"), colors.muted)),
                        )
                        .child(
                            action_button(
                                "choose-apps",
                                t(lang, "onboarding.noProtected.action"),
                                false,
                                colors,
                                cx.listener(|view, _, window, cx| {
                                    view.focus_app_chooser(window, cx)
                                }),
                            )
                            .test_support(),
                        ),
                ),
            );
        }
        let Some(app) = self.current() else {
            return if self.apps_ready {
                page.text_center()
                    .text_color(colors.muted)
                    .child(t(lang, "app.none"))
            } else {
                page.child(skeleton_card(colors))
            };
        };
        if let Some(warning) = self.path_warning(app, cx) {
            page = page.child(warning);
        }
        if !self.activity_error
            && let Some(row) = self
                .activity
                .iter()
                .rev()
                .find(|row| row.app == app.id && outcome_class(&row.kind) == OutcomeClass::Bad)
        {
            let detail = format!(
                "{} · {}",
                ago(row.at, now_unix_ms(), lang),
                reason_text(&row.kind, lang)
            );
            page = page.child(
                master_box(colors).child(
                    prefrow(false, narrow, colors).child(
                        column()
                            .child(
                                label(t(lang, "app.failure"), colors.fg)
                                    .font_weight(FontWeight::MEDIUM),
                            )
                            .child(sub(detail, colors.muted).font_features(tabular_nums())),
                    ),
                ),
            );
        }
        if !self.config.ready {
            return page.child(skeleton_card(colors));
        }
        let protected = self.config.protected;
        let blocked = !protected && self.resolved.as_ref().is_some_and(Vec::is_empty);
        let protect_pending = self
            .pending_for_app()
            .filter(|pending| matches!(pending.control, PendingControl::Protect(_)));
        let master = master_box(colors).child(
            prefrow(false, narrow, colors)
                .min_h(px(if narrow { 42.0 } else { 48.0 }))
                .py(px(if narrow { 8.0 } else { 12.0 }))
                .px(px(16.0))
                .child(
                    column()
                        .child(strong_label(t(lang, "app.protect.name"), colors.fg))
                        .when(blocked, |col| {
                            col.child(sub(t(lang, "app.protect.nopath"), colors.amber))
                        }),
                )
                .child(
                    group(false)
                        .when_some(protect_pending, |row, pending| {
                            row.child(inline_progress(
                                "saving-indicator",
                                self.pending_status(pending),
                                colors,
                            ))
                        })
                        .child(shisa_switch(
                            "protect",
                            protected,
                            protect_pending.is_some(),
                            blocked || self.busy,
                            blocked.then(|| t(lang, "app.protect.nopath").into()),
                            colors,
                            cx.listener(move |view, _, window, cx| {
                                view.change(Change::Protect(!protected), window, cx)
                            }),
                        )),
                ),
        );
        page = page.child(master);
        if protected {
            page = page.child(self.protection_section(narrow, window, cx));
        }
        let toggle = setting_row(false)
            .id("advanced")
            .test_support()
            .px(px(8.0))
            .mx(px(-8.0))
            .cursor_pointer()
            .focusable()
            .tab_stop(true)
            .hover(move |style| style.bg(colors.pill))
            .focus_visible(move |style| style.bg(colors.accent_ring))
            .on_click(cx.listener(|view, _, _, cx| {
                view.advanced = !view.advanced;
                view.reveal_advanced = view.advanced;
                cx.notify();
            }))
            .child(
                label(
                    t(
                        lang,
                        if protected {
                            "app.advanced"
                        } else {
                            "app.coverage.name"
                        },
                    ),
                    colors.fg,
                )
                .font_weight(FontWeight::MEDIUM),
            )
            .child(
                svg()
                    .path(ICON_CHEVRON_DOWN)
                    .ml_auto()
                    .size(px(16.0))
                    .text_color(colors.muted)
                    .when(self.advanced, |icon| {
                        icon.with_transformation(Transformation::rotate(percentage(0.5)))
                    }),
            );
        let weak = cx.entity().downgrade();
        let advanced_section = section_block(protected, colors)
            .when(protected, |s| s.pt(px(12.0)))
            .child(toggle)
            .when(self.advanced, |section| {
                section.child(
                    self.coverage(app, narrow, window, cx)
                        .on_children_prepainted(
                            move |bounds: Vec<Bounds<Pixels>>,
                                  window: &mut Window,
                                  cx: &mut App| {
                                let _ = weak.update(cx, |view, cx| {
                                    if !view.reveal_advanced {
                                        return;
                                    }
                                    view.reveal_advanced = false;
                                    if let Some(first) = bounds.first() {
                                        let visible_bottom =
                                            window.viewport_size().height - px(16.0);
                                        if first.bottom() > visible_bottom {
                                            let mut offset = view.scroll.offset();
                                            offset.y -= first.bottom() - visible_bottom;
                                            view.scroll.set_offset(offset);
                                            cx.notify();
                                        }
                                    }
                                });
                            },
                        ),
                )
            });
        page.child(advanced_section)
    }
}
