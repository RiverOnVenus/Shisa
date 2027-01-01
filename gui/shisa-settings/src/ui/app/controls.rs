use super::*;

pub(super) fn label(text: String, color: Hsla) -> Div {
    div()
        .font_weight(FontWeight::NORMAL)
        .text_color(color)
        .child(text)
}

pub(super) fn strong_label(text: String, color: Hsla) -> Div {
    div()
        .text_size(TEXT_LG)
        .line_height(px(20.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(text)
}

pub(super) fn sub(text: String, color: Hsla) -> Div {
    div()
        .mt(px(3.0))
        .text_size(TEXT_SM)
        .line_height(px(17.0))
        .text_color(color)
        .child(text)
}

pub(super) fn column() -> Div {
    div().flex().flex_col().flex_1().min_w_0()
}

pub(super) fn group(narrow: bool) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .when(narrow, |row| row.w_full().flex_wrap())
}

impl SettingsView {
    pub(super) fn input_event(
        &mut self,
        field: Field,
        state: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        let value = state.read(cx).value();
        if matches!(event, InputEvent::Change) {
            if field == Field::SettingsSearch {
                self.search_settings(cx);
            } else if field == Field::Search {
                self.sidebar_scroll.set_offset(Point::default());
            }
            return;
        }
        if !matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
            return;
        }
        if field == Field::Path && matches!(event, InputEvent::PressEnter { .. }) {
            self.add_path(window, cx);
            return;
        }
        let (previous, force_apply, limits, change): (u64, bool, _, fn(u64) -> Change) = match field
        {
            Field::Grace
                if self.config.ready
                    && self.config.protected
                    && self.custom_grace
                    && self.page == SettingsPage::App =>
            {
                (
                    self.config.grace,
                    self.config.grace_until_lock.unwrap_or(false),
                    0..=31536000,
                    Change::Grace,
                )
            }
            Field::Relock if self.config.ready && self.config.protected && self.advanced => {
                (self.config.relock, false, 0..=86400, Change::Relock)
            }
            Field::DefaultGrace | Field::Timeout if self.page == SettingsPage::General => {
                let Some(global) = &self.global else { return };
                if field == Field::Timeout {
                    (global.prompt_timeout, false, 5..=85, Change::Timeout)
                } else if self.custom_default {
                    (
                        global.grace,
                        global.grace_until_lock.unwrap_or(false),
                        0..=31536000,
                        Change::DefaultGrace,
                    )
                } else {
                    return;
                }
            }
            _ => return,
        };
        if let Ok(seconds) = value.trim().parse::<u64>()
            && limits.contains(&seconds)
            && (seconds != previous || force_apply)
            && !self.busy
        {
            self.change(change(seconds), window, cx);
        } else if value.as_ref() != previous.to_string() {
            state.update(cx, |input, cx| {
                input.set_value(previous.to_string(), window, cx)
            });
        }
    }

    pub(super) fn add_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(app) = self.current() else { return };
        let path = self.path.read(cx).value();
        let path = path.trim();
        if self.busy || !app.protected || path.is_empty() || app.paths.iter().any(|old| old == path)
        {
            return;
        }
        if !path.starts_with('/') {
            self.error = t(self.lang, "app.addPath.absolute");
            cx.notify();
            return;
        }
        let mut paths = app.paths.clone();
        paths.push(path.to_owned());
        self.path
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.change(Change::Paths(paths), window, cx);
    }

    pub(super) fn hide_hint(&mut self, cx: &mut Context<Self>) {
        self.hint = None;
        self.pinned = false;
        cx.notify();
    }

    pub(super) fn close_hint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.hint.take() {
            self.pinned = false;
            if let Some(focus) = self.help_focus.get(id) {
                focus.focus(window, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn help(
        &self,
        id: &'static str,
        keys: &[&str],
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let active = self.hint == Some(id);
        let lines = keys.iter().map(|key| t(self.lang, key)).collect();
        let focus = self
            .help_focus
            .get(id)
            .expect("help id registered in SettingsView::help_focus");
        let bounds_map = self.help_bounds.clone();
        help_popover(
            id,
            active,
            lines,
            focus,
            palette(cx),
            cx.listener(move |view, _, window, cx| {
                if let Some(focus) = view.help_focus.get(id) {
                    focus.focus(window, cx);
                }
                if view.pinned && view.hint == Some(id) {
                    view.hide_hint(cx)
                } else {
                    view.hint = Some(id);
                    view.pinned = true;
                    cx.notify()
                }
            }),
            cx.listener(move |view, hovered, _, cx| {
                if !view.pinned && (*hovered || view.hint == Some(id)) {
                    view.hint = hovered.then_some(id);
                    cx.notify();
                }
            }),
            move |bounds, _, _| {
                bounds_map.borrow_mut().insert(id, bounds);
            },
        )
        .when(active, |element| {
            element.on_mouse_down_out(cx.listener(|view, _, _, cx| view.hide_hint(cx)))
        })
    }

    pub(super) fn number(
        &self,
        state: &Entity<InputState>,
        unit: &str,
        window: &Window,
        cx: &App,
    ) -> Div {
        let colors = palette(cx);
        group(false)
            .font_features(tabular_nums())
            .child(shisa_input(state, TEXT_SM, false, colors, window, cx).w(px(76.0)))
            .child(
                div()
                    .text_size(TEXT_SM)
                    .text_color(colors.muted)
                    .child(t(self.lang, unit)),
            )
    }

    pub(super) fn grace_picker(
        &self,
        global: bool,
        narrow: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum GraceChoice {
            Timed(u64),
            UntilLock,
            Custom,
        }

        let colors = palette(cx);
        let (seconds, grace_until_lock, custom, field) = if global {
            let g = self.global.as_ref().unwrap();
            (
                g.grace,
                g.grace_until_lock,
                self.custom_default,
                &self.default_grace,
            )
        } else {
            (
                self.config.grace,
                self.config.grace_until_lock,
                self.custom_grace,
                &self.grace,
            )
        };
        let until_lock = grace_until_lock.unwrap_or(false);
        let pending = if global {
            self.pending_global()
                .and_then(|pending| match pending.control {
                    PendingControl::DefaultGrace(value) => Some((
                        if is_preset(value) {
                            GraceChoice::Timed(value)
                        } else {
                            GraceChoice::Custom
                        },
                        pending,
                    )),
                    PendingControl::DefaultGraceUntilLock => {
                        Some((GraceChoice::UntilLock, pending))
                    }
                    _ => None,
                })
        } else {
            self.pending_for_app()
                .and_then(|pending| match pending.control {
                    PendingControl::Grace(value) => Some((
                        if is_preset(value) {
                            GraceChoice::Timed(value)
                        } else {
                            GraceChoice::Custom
                        },
                        pending,
                    )),
                    PendingControl::GraceUntilLock => Some((GraceChoice::UntilLock, pending)),
                    _ => None,
                })
        };
        let pending_option = pending.map(|(choice, _)| choice);
        let mut options: Vec<_> = grace_presets(self.lang)
            .into_iter()
            .map(|(value, label)| (GraceChoice::Timed(value), label))
            .collect();
        if grace_until_lock.is_some() {
            options.push((GraceChoice::UntilLock, t(self.lang, "grace.untilLock")));
        }
        options.push((GraceChoice::Custom, t(self.lang, "general.custom")));
        let selected = if custom {
            GraceChoice::Custom
        } else if until_lock {
            GraceChoice::UntilLock
        } else {
            GraceChoice::Timed(seconds)
        };
        group(narrow || custom)
            .child(segmented_control(
                "grace",
                options,
                Some(selected),
                pending_option,
                self.busy,
                false,
                false,
                false,
                colors,
                cx.listener(move |view, choice: &GraceChoice, window, cx| {
                    if view.busy {
                        return;
                    }
                    let is_custom = *choice == GraceChoice::Custom;
                    if global {
                        view.custom_default = is_custom
                    } else {
                        view.custom_grace = is_custom
                    }
                    match *choice {
                        GraceChoice::Custom => {}
                        GraceChoice::UntilLock => {
                            if !until_lock {
                                view.change(
                                    if global {
                                        Change::DefaultGraceUntilLock
                                    } else {
                                        Change::GraceUntilLock
                                    },
                                    window,
                                    cx,
                                );
                            }
                        }
                        GraceChoice::Timed(value) => {
                            if until_lock || value != seconds {
                                view.change(
                                    if global {
                                        Change::DefaultGrace(value)
                                    } else {
                                        Change::Grace(value)
                                    },
                                    window,
                                    cx,
                                );
                            }
                        }
                    }
                    cx.notify();
                }),
            ))
            .when(custom, |row| {
                row.child(self.number(field, "common.seconds", window, cx))
            })
            .when_some(pending, |row, (_, pending)| {
                row.child(inline_progress(
                    "saving-indicator",
                    self.pending_status(pending),
                    colors,
                ))
            })
    }

    pub(super) fn icon(&self, app: &AppEntry, size: f32) -> Div {
        div().size(px(size)).flex_none().when_some(
            self.icons.get(&app.icon).and_then(Option::as_ref),
            |slot, icon| {
                slot.child(
                    img(icon.clone().into_image_source())
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
            },
        )
    }
}
