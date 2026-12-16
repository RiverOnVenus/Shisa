use super::controls::{column, group, label, sub};
use super::*;

impl SettingsView {
    fn app_header(&self, app: &AppEntry, narrow: bool, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        let protected = self.config.ready && app.protected;
        let inactive = app
            .paths
            .iter()
            .filter(|path| !app.effective.contains(path))
            .count();
        let mut info = column()
            .child(label(app.name.clone(), colors.fg).truncate())
            .child(
                sub(app.id.clone(), colors.muted)
                    .mt(px(2.0))
                    .line_height(px(18.0)),
            );
        if protected && app.effective.is_empty() {
            info = info.child(sub(t(lang, "app.paths.noneEffective"), colors.red));
        } else if protected && inactive > 0 {
            info = info.child(sub(
                t_args(
                    lang,
                    "app.inactive.count",
                    &[("count", &inactive.to_string())],
                ),
                colors.amber,
            ));
        }
        let unlocked = app.unlocked;
        let row = prefrow(false, narrow, colors)
            .min_h(px(51.0))
            .gap(px(13.0))
            .when(
                self.icons.get(&app.icon).is_some_and(Option::is_some),
                |row| row.child(self.icon(app, 22.0)),
            )
            .child(info)
            .when(protected, |row| {
                row.child(
                    group(narrow)
                        .child(status_dot(
                            6.0,
                            if unlocked { colors.green } else { colors.fg_2 },
                            unlocked.then_some(colors.green_soft),
                        ))
                        .child(
                            div()
                                .text_size(TEXT_SM)
                                .text_color(if unlocked { colors.green } else { colors.muted })
                                .child(t(
                                    lang,
                                    if unlocked {
                                        "app.state.unlocked"
                                    } else {
                                        "app.state.locked"
                                    },
                                )),
                        )
                        .child(action_button(
                            "ticket",
                            t(
                                lang,
                                if unlocked {
                                    "app.lockNow"
                                } else {
                                    "app.unlockNow"
                                },
                            ),
                            false,
                            colors,
                            cx.listener(move |view, _, window, cx| {
                                view.change(
                                    if unlocked {
                                        Change::Revoke
                                    } else {
                                        Change::Unlock
                                    },
                                    window,
                                    cx,
                                )
                            }),
                        )),
                )
            });
        card_list(colors).child(row)
    }

    fn protection_rows(
        &self,
        mut card: Div,
        narrow: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        let config = &self.config;
        card = card.child(
            prefrow(true, narrow || self.custom_grace, colors)
                .min_h(px(48.0))
                .pt(px(8.0))
                .pb(px(6.0))
                .child(column().child(label(t(lang, "app.grace.name"), colors.fg)))
                .child(self.grace_picker(false, narrow, window, cx)),
        );
        let mut relock = div()
            .flex()
            .items_center()
            .child(label(t(lang, "app.relock.name"), colors.fg));
        if config.relock > 0 {
            relock = relock.child(self.help(
                "relock",
                if config.grace == 0 {
                    &["app.relock.authOnly"]
                } else {
                    &["app.relock.help", "app.relock.warn"]
                },
                cx,
            ));
        }
        card = card.child(
            prefrow(true, narrow, colors)
                .min_h(px(51.0))
                .child(column().child(relock))
                .child(
                    group(narrow)
                        .mt(px(10.0))
                        .relative()
                        .top(px(1.0))
                        .child(segmented_control(
                            "relock",
                            relock_presets(lang),
                            Some(config.relock),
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
                            row.child(sub(
                                format!("{} {}", config.relock, t(lang, "common.seconds")),
                                colors.muted,
                            ))
                        }),
                ),
        );
        let Some(settings) = &config.notifications else {
            return card;
        };
        let mode = settings.mode;
        let mut name = div()
            .flex()
            .items_center()
            .child(label(t(lang, "app.notifications.name"), colors.fg));
        if mode != NotificationMode::Off {
            let note = if mode == NotificationMode::Always {
                "app.notifications.note.always"
            } else {
                "app.notifications.note.withWindows"
            };
            name = name.child(self.help(
                "notifications",
                &["app.notifications.help", note, "app.notifications.warn"],
                cx,
            ));
        }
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
        card.child(
            prefrow(true, narrow, colors)
                .min_h(px(51.0))
                .child(column().child(name).when(!settings.recognized, |col| {
                    col.child(sub(t(lang, "app.notifications.unconfirmed"), colors.amber))
                }))
                .child(
                    segmented_control(
                        "notifications",
                        options,
                        Some(mode),
                        false,
                        false,
                        colors,
                        cx.listener(move |view, value, window, cx| {
                            if *value != mode {
                                view.change(Change::Notifications(*value), window, cx)
                            }
                        }),
                    )
                    .mt(px(10.0))
                    .relative()
                    .top(px(1.0))
                    .when(narrow, |control| control.w_full()),
                ),
        )
    }

    fn coverage(&self, app: &AppEntry, narrow: bool, window: &Window, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        let protected = self.config.protected;
        let mut rows = div().flex().flex_col();
        if protected {
            rows = rows
                .child(
                    prefrow(true, narrow, colors)
                        .child(t(lang, "app.customRelock"))
                        .child(self.number(&self.relock, "common.seconds", window, cx)),
                )
                .child(
                    prefrow(true, narrow, colors)
                        .child(
                            column()
                                .child(label(t(lang, "app.autostart.name"), colors.fg))
                                .child(sub(t(lang, "app.autostart.sub"), colors.muted))
                                .child(sub(t(lang, "app.autostart.warn"), colors.amber)),
                        )
                        .child(
                            segmented_control(
                                "autostart",
                                vec![
                                    (false, t(lang, "app.autostart.prompt")),
                                    (true, t(lang, "app.autostart.allow")),
                                ],
                                Some(self.config.autostart),
                                true,
                                false,
                                colors,
                                cx.listener(|view, value, window, cx| {
                                    if *value != view.config.autostart {
                                        view.change(Change::Autostart(*value), window, cx);
                                    }
                                }),
                            )
                            .when(narrow, |control| control.w_full()),
                        ),
                );
        }
        let mut paths = column().child(label(t(lang, "app.paths.name"), colors.fg));
        if !protected && let Some(resolved) = &self.resolved {
            if resolved.is_empty() {
                paths = paths.child(sub(t(lang, "app.coverage.empty"), colors.muted))
            }
            for path in resolved {
                paths = paths.child(
                    sub(path.clone(), colors.muted)
                        .font_family(MONO_FONT)
                        .text_size(TEXT_XS),
                )
            }
        }
        for note in &self.notes {
            paths = paths.child(sub(note.clone(), colors.red))
        }
        rows = rows.child(prefrow(true, narrow, colors).child(paths));
        if !protected {
            return rows;
        }
        for (index, path) in app.paths.iter().enumerate() {
            let inactive = !app.effective.contains(path);
            let keep = app.paths.len() <= 1;
            let remove = path.clone();
            rows = rows.child(
                prefrow(true, false, colors)
                    .child(
                        column()
                            .child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_size(TEXT_SM)
                                    .child(path.clone()),
                            )
                            .when(inactive, |col| {
                                col.child(sub(t(lang, "app.path.inactive"), colors.red))
                            }),
                    )
                    .child(danger_text_button(
                        ("remove", index),
                        t(lang, "common.remove"),
                        keep,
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
            prefrow(true, false, colors)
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
                    self.path.read(cx).value().trim().is_empty(),
                    colors,
                    cx.listener(|view, _, window, cx| view.add_path(window, cx)),
                )),
        )
    }

    pub(super) fn detail_page(&self, narrow: bool, window: &Window, cx: &Context<Self>) -> Div {
        let lang = self.lang;
        let colors = palette(cx);
        let mut page = div().flex().flex_col().pt(px(5.0)).gap(px(14.0));
        let Some(app) = self.current() else {
            return if self.apps_ready {
                page.text_center()
                    .text_color(colors.muted)
                    .child(t(lang, "app.none"))
            } else {
                page.child(skeleton_card(colors))
            };
        };
        page = page.child(self.app_header(app, narrow, cx));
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
                card_list(colors).child(
                    prefrow(false, narrow, colors).child(
                        column()
                            .child(label(t(lang, "app.failure"), colors.fg))
                            .child(sub(detail, colors.muted)),
                    ),
                ),
            );
        }
        if !self.config.ready {
            return page.child(skeleton_card(colors));
        }
        let protected = self.config.protected;
        let blocked = !protected && self.resolved.as_ref().is_some_and(Vec::is_empty);
        let mut card = card_list(colors).child(
            prefrow(false, narrow, colors)
                .child(
                    column()
                        .child(label(t(lang, "app.protect.name"), colors.fg))
                        .when(blocked, |col| {
                            col.child(sub(t(lang, "app.protect.nopath"), colors.amber))
                        }),
                )
                .child(shisa_switch(
                    "protect",
                    protected,
                    blocked,
                    blocked.then(|| t(lang, "app.protect.nopath").into()),
                    colors,
                    cx.listener(move |view, _, window, cx| {
                        view.change(Change::Protect(!protected), window, cx)
                    }),
                )),
        );
        if protected {
            card = self.protection_rows(card, narrow, window, cx);
        }
        let toggle = prefrow(true, false, colors)
            .id("advanced")
            .cursor_pointer()
            .focusable()
            .tab_stop(true)
            .hover(move |style| style.bg(colors.pill))
            .focus_visible(move |style| style.bg(colors.accent_ring))
            .on_click(cx.listener(|view, _, _, cx| {
                view.advanced = !view.advanced;
                cx.notify();
            }))
            .child(label(
                t(
                    lang,
                    if protected {
                        "app.advanced"
                    } else {
                        "app.coverage.name"
                    },
                ),
                colors.fg,
            ))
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
        page.child(card.child(toggle).when(self.advanced, |card| {
            card.child(self.coverage(app, narrow, window, cx).with_animation(
                "coverage-in",
                Animation::new(Duration::from_millis(160)),
                |rows, delta| rows.opacity(delta),
            ))
        }))
    }
}
