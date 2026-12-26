use super::controls::{column, label, sub};
use super::*;

fn title_drag(event: &MouseDownEvent, window: &mut Window, _: &mut App) {
    if event.click_count == 2 {
        window.zoom_window();
    } else {
        window.start_window_move();
    }
}

fn nav_row(id: impl Into<ElementId>, active: bool, colors: ShisaPalette) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(30.0))
        .pl(px(7.0))
        .pr(px(8.0))
        .gap(px(8.0))
        .items_center()
        .text_color(colors.fg_2)
        .cursor_pointer()
        .when(active, |row| {
            row.bg(colors.card)
                .text_color(colors.fg)
                .font_weight(FontWeight::MEDIUM)
                .shadow(colors.seg_shadow())
        })
        .when(!active, |row| {
            row.hover(move |style| style.bg(colors.pill).text_color(colors.fg))
                .active(move |style| style.bg(colors.pill_active))
        })
        .focus_visible(move |style| style.border_1().border_color(colors.accent))
}

impl SettingsView {
    pub(super) fn health(&self) -> (&'static str, HealthLevel) {
        match (self.daemon, self.agent) {
            (false, false) => ("health.bothOff", HealthLevel::Bad),
            (false, true) => ("health.daemonOff", HealthLevel::Warn),
            (true, false) => ("health.agentOff", HealthLevel::Warn),
            _ if self.missing_password() => ("health.password", HealthLevel::Warn),
            _ if self.locked_out() => ("health.faillock", HealthLevel::Warn),
            _ if self.mismatch() => ("health.version", HealthLevel::Warn),
            _ if let Some(warning) = self.folder_warning() => (warning, HealthLevel::Warn),
            _ => ("health.ok", HealthLevel::Ok),
        }
    }

    fn health_row(&self, colors: ShisaPalette) -> Stateful<Div> {
        let (key, level) = self.health();
        let (color, dot, halo) = match level {
            HealthLevel::Ok => (colors.muted, colors.green, colors.green_soft),
            HealthLevel::Warn => (colors.amber, colors.amber, colors.amber_soft),
            HealthLevel::Bad => (colors.red, colors.red, colors.red_soft),
        };
        let mut lines = vec![
            t(
                self.lang,
                if self.daemon {
                    "daemon.online"
                } else {
                    "daemon.offline"
                },
            ),
            t(
                self.lang,
                if self.agent {
                    "agent.online"
                } else {
                    "agent.offline"
                },
            ),
        ];
        if let Some(warning) = self.folder_warning() {
            lines.push(t(self.lang, warning));
        }
        for (show, key) in [
            (!self.agent, "agent.hint.off"),
            (
                self.daemon && self.missing_password(),
                "health.hint.password",
            ),
            (self.daemon && self.locked_out(), "health.hint.faillock"),
            (self.mismatch(), "health.hint.version"),
        ] {
            if show {
                lines.push(t(self.lang, key))
            }
        }
        div()
            .id("health")
            .flex()
            .items_center()
            .gap(px(8.0))
            .px(px(7.0))
            .h(px(26.0))
            .mt(px(3.0))
            .text_size(TEXT_SM)
            .text_color(color)
            .tooltip(move |window, cx| Tooltip::new(lines.join("\n")).build(window, cx))
            .child(status_dot(7.0, dot, Some(halo)))
            .child(div().truncate().child(t(self.lang, key)))
    }

    pub(super) fn visible(&self, cx: &App) -> Vec<&AppEntry> {
        let query = self.search.read(cx).value();
        self.apps
            .iter()
            .filter(|app| matches(app, &query, self.filter))
            .collect()
    }

    fn focus_index(&self, apps: &[&AppEntry]) -> usize {
        [&self.roving, &self.selected]
            .into_iter()
            .find_map(|id| apps.iter().position(|app| Some(&app.id) == id.as_ref()))
            .unwrap_or(0)
    }

    fn nav_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let apps = self.visible(cx);
        let count = apps.len();
        if count == 0 {
            return;
        }
        let current = self.focus_index(&apps);
        let next = match event.keystroke.key.as_str() {
            "down" => (current + 1) % count,
            "up" => (current + count - 1) % count,
            "home" => 0,
            "end" => count - 1,
            _ => return,
        };
        self.roving = Some(apps[next].id.clone());
        self.sidebar_scroll.scroll_to_item(next + 3);
        cx.stop_propagation();
        cx.notify();
    }

    fn sidebar(&self, window: &Window, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        let header = div()
            .flex()
            .flex_none()
            .h(px(48.0))
            .items_center()
            .pl(px(16.0))
            .gap(px(7.0))
            .text_size(TEXT_LG)
            .font_weight(FontWeight::SEMIBOLD)
            .on_mouse_down(MouseButton::Left, title_drag)
            .child(shisa_logo(colors))
            .child("Shisa");
        let filters = vec![
            (SidebarFilter::All, t(lang, "filters.all")),
            (SidebarFilter::Protected, t(lang, "filters.protected")),
            (SidebarFilter::Unlocked, t(lang, "filters.unlocked")),
        ];
        let mut list = div()
            .id("sidebar")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .px(px(12.0))
            .pb(px(10.0))
            .overflow_y_scroll()
            .track_scroll(&self.sidebar_scroll)
            .child(shisa_input(&self.search, TEXT_SM, true, colors, window, cx).flex_none())
            .child(
                segmented_control(
                    "filter",
                    filters,
                    Some(self.filter),
                    None,
                    false,
                    false,
                    false,
                    true,
                    colors,
                    cx.listener(|view, filter, _, cx| {
                        view.filter = *filter;
                        view.sidebar_scroll.set_offset(Point::default());
                        cx.notify();
                    }),
                )
                .mt(px(10.0))
                .mb(px(12.0)),
            )
            .child(
                div()
                    .flex_none()
                    .pl(px(7.0))
                    .mb(px(4.0))
                    .text_size(TEXT_XS)
                    .line_height(px(15.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.muted)
                    .child(t(lang, "sidebar.apps")),
            );
        let mut counts = HashMap::new();
        for app in &self.apps {
            *counts.entry(&app.name).or_insert(0) += 1;
        }
        let visible = self.visible(cx);
        let focused = self.focus_index(&visible);
        if visible.is_empty() && self.apps_ready {
            let search_empty = self.search.read(cx).value().is_empty();
            let no_protected = self.filter == SidebarFilter::Protected
                && search_empty
                && !self.has_protected_apps();
            let filtered = self.filter != SidebarFilter::All || !search_empty;
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .mt(px(18.0))
                    .text_size(TEXT_SM)
                    .text_color(colors.muted)
                    .child(t(
                        lang,
                        if no_protected {
                            "sidebar.empty.protected"
                        } else if filtered {
                            "sidebar.empty.match"
                        } else {
                            "sidebar.empty.none"
                        },
                    ))
                    .when(no_protected, |empty| {
                        empty.child(
                            text_button(
                                "sidebar-choose-apps",
                                t(lang, "sidebar.empty.choose"),
                                false,
                                colors,
                                cx.listener(|view, _, window, cx| {
                                    view.focus_app_chooser(window, cx)
                                }),
                            )
                            .test_support(),
                        )
                    })
                    .when(filtered && !no_protected, |empty| {
                        empty.child(text_button(
                            "clear-filter",
                            t(lang, "sidebar.empty.clear"),
                            false,
                            colors,
                            cx.listener(|view, _, window, cx| {
                                view.filter = SidebarFilter::All;
                                view.search
                                    .update(cx, |state, cx| state.set_value("", window, cx));
                                cx.notify();
                            }),
                        ))
                    }),
            );
        }
        let scale = window.scale_factor();
        let mut top = 0.0_f32;
        for (index, app) in visible.into_iter().enumerate() {
            let duplicate = counts[&app.name] > 1;
            let bottom = top + if duplicate { 38.0 } else { 30.0 };
            let height = ((bottom * scale).round() - (top * scale).round()) / scale;
            top = bottom;
            let id = app.id.clone();
            let tip = t(
                lang,
                if app.unlocked {
                    "dot.unlocked"
                } else {
                    "dot.locked"
                },
            );
            list = list.child(
                nav_row(
                    SharedString::from(format!("app-{id}")),
                    self.selected.as_ref() == Some(&id),
                    colors,
                )
                .test_support()
                .h(px(height))
                .when(index == focused, |row| {
                    row.track_focus(&self.list_focus)
                        .tab_stop(true)
                        .on_key_down(cx.listener(Self::nav_key))
                })
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.list_focus.focus(window, cx);
                    view.select(id.clone(), window, cx);
                }))
                .child(self.icon(app, 16.0))
                .child(
                    column()
                        .child(div().truncate().child(app.name.clone()))
                        .when(duplicate, |text| {
                            text.child(
                                div()
                                    .text_size(TEXT_XS)
                                    .line_height(px(15.0))
                                    .truncate()
                                    .text_color(colors.muted)
                                    .child(app.id.clone()),
                            )
                        }),
                )
                .when(app.protected, |row| {
                    row.child(
                        status_dot(
                            6.0,
                            if app.unlocked {
                                colors.green
                            } else {
                                colors.fg_2
                            },
                            app.unlocked.then_some(colors.green_soft),
                        )
                        .id(("state", index))
                        .mr(px(3.0))
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
                    )
                }),
            );
        }
        let footer = div()
            .flex()
            .flex_col()
            .flex_none()
            .pt(px(8.5))
            .pb(px(10.5))
            .px(px(11.0))
            .border_t_1()
            .border_color(colors.line_2)
            .child(
                nav_row("general", self.page == SettingsPage::General, colors)
                    .test_support()
                    .focusable()
                    .tab_stop(true)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.navigate(SettingsPage::General, window, cx)
                    }))
                    .child(svg().path(ICON_GEAR).size(px(16.0)).text_color(colors.fg_2))
                    .child(t(lang, "sidebar.general")),
            )
            .child(
                nav_row("extensions", self.page == SettingsPage::Extensions, colors)
                    .test_support()
                    .focusable()
                    .tab_stop(true)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.navigate(SettingsPage::Extensions, window, cx)
                    }))
                    .child(
                        svg()
                            .path(ICON_EXTENSIONS)
                            .size(px(16.0))
                            .text_color(colors.fg_2),
                    )
                    .child(t(lang, "sidebar.extensions")),
            )
            .child(self.health_row(colors));
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(220.0))
            .bg(colors.bg)
            .border_r_1()
            .border_color(colors.line)
            .child(header)
            .child(list)
            .child(footer)
    }

    fn top(&self, narrow: bool, window: &Window, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        let enabled = self.daemon
            && (self.apps.iter().any(|app| app.protected) || self.has_folders == Some(true));
        let tip = if !self.daemon {
            t(lang, "daemon.offline")
        } else if let Some(warning) = self.folder_warning() {
            if enabled {
                format!("{}\n{}", t(lang, warning), t(lang, "top.lockAllHint"))
            } else {
                t(lang, warning)
            }
        } else if enabled {
            t(lang, "top.lockAllHint")
        } else if self.has_folders.is_none() {
            t(lang, "folder.loading")
        } else {
            t(lang, "top.lockAllNone")
        };
        let lock_all_pending = self
            .pending_global()
            .filter(|pending| matches!(pending.control, PendingControl::LockAll));
        let mut bar = div()
            .flex()
            .flex_none()
            .h(px(48.0))
            .items_center()
            .gap(px(if narrow { 8.0 } else { 10.0 }))
            .pl(px(if narrow { 20.0 } else { 28.0 }))
            .pr(px(12.0))
            .border_b_1()
            .border_color(colors.line_2);
        if self.page == SettingsPage::App {
            if let Some(app) = self.current() {
                let duplicate = self.is_duplicate_name(&app.name);
                let protected = self.config.ready && app.protected;
                let unlocked = app.unlocked;
                let ticket_pending = self.pending_for_app().filter(|pending| {
                    matches!(
                        pending.control,
                        PendingControl::Unlock | PendingControl::Revoke
                    )
                });
                bar = bar
                    .child(
                        div()
                            .id("app-header-title")
                            .test_support()
                            .flex()
                            .items_center()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .gap(px(10.0))
                            .on_mouse_down(MouseButton::Left, title_drag)
                            .when(
                                self.icons.get(&app.icon).is_some_and(Option::is_some),
                                |el| el.child(self.icon(app, 24.0)),
                            )
                            .child(
                                div()
                                    .text_size(if narrow { TEXT_XL } else { TEXT_TITLE })
                                    .line_height(if narrow { LINE_XL } else { LINE_TITLE })
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors.fg)
                                    .truncate()
                                    .child(app.name.clone()),
                            )
                            .when(duplicate, |el| {
                                el.child(
                                    div()
                                        .id("header-app-id")
                                        .test_support()
                                        .font(mono_font(cx))
                                        .text_size(TEXT_XS)
                                        .text_color(colors.muted)
                                        .truncate()
                                        .child(app.id.clone()),
                                )
                            }),
                    )
                    .when(protected, |bar| {
                        bar.child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(6.0))
                                .child(status_dot(
                                    6.0,
                                    if unlocked { colors.green } else { colors.fg_2 },
                                    unlocked.then_some(colors.green_soft),
                                ))
                                .child(
                                    div()
                                        .text_size(TEXT_SM)
                                        .whitespace_nowrap()
                                        .text_color(if unlocked {
                                            colors.green
                                        } else {
                                            colors.muted
                                        })
                                        .child(t(
                                            lang,
                                            if unlocked {
                                                "app.state.unlocked"
                                            } else {
                                                "app.state.locked"
                                            },
                                        )),
                                )
                                .when_some(ticket_pending, |el, pending| {
                                    el.child(inline_progress(
                                        "saving-indicator",
                                        self.pending_status(pending),
                                        colors,
                                    ))
                                })
                                .child(
                                    action_button(
                                        "ticket",
                                        t(
                                            lang,
                                            if unlocked {
                                                "app.lockNow"
                                            } else {
                                                "app.unlockNow"
                                            },
                                        ),
                                        self.busy,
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
                                    )
                                    .test_support(),
                                ),
                        )
                        .child(div().w(px(1.0)).h(px(16.0)).flex_none().bg(colors.line))
                    });
            } else {
                bar = bar.child(
                    div()
                        .flex()
                        .items_center()
                        .flex_1()
                        .h_full()
                        .min_w_0()
                        .text_size(TEXT_TITLE)
                        .line_height(LINE_TITLE)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.fg)
                        .on_mouse_down(MouseButton::Left, title_drag)
                        .child(t(lang, "crumb.apps")),
                );
            }
        } else {
            let title = match self.page {
                SettingsPage::General => t(lang, "crumb.general"),
                SettingsPage::Extensions => t(lang, "crumb.extensions"),
                SettingsPage::Activity => t(lang, "crumb.activity"),
                SettingsPage::App => unreachable!(),
            };
            bar = bar
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_1()
                        .h_full()
                        .min_w_0()
                        .gap(px(8.0))
                        .on_mouse_down(MouseButton::Left, title_drag)
                        .child(
                            div()
                                .text_size(TEXT_SM)
                                .text_color(colors.muted)
                                .child(t(lang, "crumb.settings")),
                        )
                        .child(
                            div()
                                .text_size(TEXT_SM)
                                .text_color(colors.muted)
                                .opacity(0.6)
                                .child("/"),
                        )
                        .child(
                            div()
                                .text_size(TEXT_TITLE)
                                .line_height(LINE_TITLE)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(colors.fg)
                                .truncate()
                                .child(title),
                        ),
                )
                .when(
                    matches!(self.page, SettingsPage::General | SettingsPage::Extensions),
                    |top| {
                        top.child(
                            shisa_input(&self.settings_search, TEXT_SM, true, colors, window, cx)
                                .w(px(220.0))
                                .min_w(px(120.0))
                                .mr(px(4.0)),
                        )
                    },
                );
        }
        bar.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.0))
                .when_some(lock_all_pending, |actions, pending| {
                    actions.child(
                        inline_progress("saving-indicator", self.pending_status(pending), colors)
                            .mr(px(4.0)),
                    )
                })
                .when(
                    self.page != SettingsPage::App
                        || self.current().is_some()
                        || self.has_folders != Some(false),
                    |actions| {
                        actions.child(
                            icon_button(
                                "lock-all",
                                ICON_LOCK,
                                px(16.0),
                                tip,
                                !enabled || self.busy,
                                colors,
                                cx.listener(|view, _, window, cx| {
                                    view.change(Change::LockAll, window, cx)
                                }),
                            )
                            .test_support(),
                        )
                    },
                )
                .child(icon_button(
                    "minimize",
                    ICON_MINIMIZE,
                    px(14.0),
                    t(lang, "top.minimize"),
                    false,
                    colors,
                    |_, window, _| window.minimize_window(),
                ))
                .child(
                    icon_button(
                        "close",
                        ICON_CLOSE,
                        px(16.0),
                        t(lang, "top.close"),
                        false,
                        colors,
                        |_, window, _| window.remove_window(),
                    )
                    .ml(px(8.0)),
                ),
        )
    }

    fn activity_page(&self, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        if self.activity_error {
            return div().text_center().text_color(colors.muted).child(t(
                lang,
                if self.daemon {
                    "activity.note.old"
                } else {
                    "activity.note.offline"
                },
            ));
        }
        let counts = self.counts;
        let summary = t_args(
            lang,
            "activity.summary",
            &[
                ("requests", &counts.requests.to_string()),
                ("allowed", &counts.allowed.to_string()),
                ("denied", &counts.denied.to_string()),
                (
                    "launchWord",
                    plural(lang, counts.requests, "launch", "launches"),
                ),
            ],
        );
        let header = div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .mx(px(2.0))
            .mt(px(2.0))
            .mb(px(10.0))
            .child(
                div()
                    .flex_1()
                    .font_features(tabular_nums())
                    .text_color(colors.muted)
                    .child(summary),
            )
            .child(segmented_control(
                "activity",
                vec![
                    (ActivityFilter::All, t(lang, "activity.all")),
                    (ActivityFilter::Denied, t(lang, "activity.denied")),
                ],
                Some(self.activity_filter),
                None,
                false,
                false,
                false,
                false,
                colors,
                cx.listener(|view, filter, _, cx| {
                    view.activity_filter = *filter;
                    cx.notify()
                }),
            ));
        let mut list = div().flex().flex_col();
        let now = now_unix_ms();
        let mut empty = true;
        for row in self.activity.iter().rev() {
            let outcome = outcome_class(&row.kind);
            if self.activity_filter == ActivityFilter::Denied && outcome != OutcomeClass::Bad {
                continue;
            }
            let color = match outcome {
                OutcomeClass::Ok => colors.green,
                OutcomeClass::Bad => colors.red,
                OutcomeClass::Wait => colors.amber,
            };
            let app = self.apps.iter().find(|app| app.id == row.app);
            let id = row.app.clone();
            let name = app
                .map(|app| app.name.clone())
                .unwrap_or_else(|| id.clone());
            let obvious = matches!(row.kind.as_str(), "granted" | "asked" | "denied");
            list = list.child(
                setting_row(false)
                    .px(px(8.0))
                    .mx(px(-8.0))
                    .id(("launch", row.id as usize))
                    .when(self.fresh.contains(&row.id), |item| {
                        item.bg(colors.accent_fresh)
                    })
                    .when_some(app, |item, app| {
                        item.focusable()
                            .tab_stop(true)
                            .cursor_pointer()
                            .hover(move |style| style.bg(colors.pill))
                            .tooltip(move |window, cx| {
                                Tooltip::new(t(lang, "activity.open")).build(window, cx)
                            })
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.select(id.clone(), window, cx)
                            }))
                            .child(self.icon(app, 22.0))
                    })
                    .child(
                        column()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        label(name, colors.fg)
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate(),
                                    )
                                    .child(
                                        sub(ago(row.at, now, lang), colors.muted)
                                            .mt(px(0.0))
                                            .font_features(tabular_nums())
                                            .flex_none(),
                                    ),
                            )
                            .child(sub(detail(row, now, lang), colors.muted)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(6.0))
                            .text_size(TEXT_SM)
                            .text_color(color)
                            .max_w(relative(0.52))
                            .when(!obvious, |text| text.child(kind_text(&row.kind, lang)))
                            .child(
                                div()
                                    .text_color(if obvious { color } else { colors.muted })
                                    .child(reason_text(&row.kind, lang)),
                            ),
                    ),
            );
            empty = false;
        }
        if empty {
            list = list.child(setting_row(false).child(sub(
                t(
                    lang,
                    if self.activity.is_empty() {
                        "activity.empty.none"
                    } else {
                        "activity.empty.denied"
                    },
                ),
                colors.muted,
            )));
        }
        div().child(header).child(list)
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        if self.icon_size != icon_pixels(window.scale_factor()) {
            self.load_icons(window.scale_factor(), cx)
        }
        let narrow = window.viewport_size().width
            <= px(860.0) + window.client_inset().unwrap_or_default() * 2.0;
        let page = match self.page {
            SettingsPage::App => self.detail_page(narrow, window, cx),
            SettingsPage::General => self.general_page(narrow, window, cx),
            SettingsPage::Extensions => self.extensions_page(narrow, cx),
            SettingsPage::Activity => self.activity_page(cx),
        };
        let content = div()
            .flex()
            .flex_col()
            .min_w_0()
            .flex_1()
            .bg(colors.card)
            .child(self.top(narrow, window, cx))
            .child(
                div()
                    .id("content")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .pt(px(if narrow { 12.0 } else { 20.0 }))
                    .px(px(if narrow { 20.0 } else { 28.0 }))
                    .pb(px(28.0))
                    .child(page.w_full().max_w(px(680.0)).mx_auto()),
            );
        let error = !self.error.is_empty();
        let retry: Option<BannerAction> = (error && self.failed_change.is_some()).then(|| {
            (
                t(self.lang, "common.retry"),
                Box::new(cx.listener(|view, _, window, cx| view.retry_failed(window, cx)))
                    as Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
            )
        });
        let root = div()
            .relative()
            .flex()
            .size_full()
            .line_height(px(19.0))
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key != "escape" {
                    return;
                }
                if view.hint.is_some() {
                    view.close_hint(window, cx);
                    cx.stop_propagation();
                } else if let Some(files) = &view.files
                    && files.read(cx).confirming
                {
                    files.update(cx, |card, cx| card.cancel_confirm(window, cx));
                } else {
                    for state in [&view.search, &view.settings_search] {
                        if state.read(cx).focus_handle(cx).is_focused(window) {
                            state.update(cx, |input, cx| input.replace_all("", window, cx));
                        }
                    }
                }
            }))
            .child(self.sidebar(window, cx))
            .child(content)
            .when(error || !self.toast.is_empty(), |root| {
                root.child(floating_banner(
                    if error {
                        self.error.clone()
                    } else {
                        self.toast.clone()
                    },
                    error,
                    t(self.lang, "common.close"),
                    retry,
                    px(236.0),
                    colors,
                    cx.listener(|view, _, _, cx| {
                        view.error.clear();
                        view.failed_change = None;
                        cx.notify();
                    }),
                ))
            });
        window_frame(colors, window, cx, root)
    }
}
