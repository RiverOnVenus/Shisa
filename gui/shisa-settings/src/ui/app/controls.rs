use super::*;

pub(super) fn label(text: String, color: Hsla) -> Div {
    div()
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(text)
}

pub(super) fn sub(text: String, color: Hsla) -> Div {
    div()
        .mt(px(1.0))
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
        let (previous, limits, change): (u64, _, fn(u64) -> Change) = match field {
            Field::Grace
                if self.config.ready
                    && self.config.protected
                    && self.custom_grace
                    && self.page == SettingsPage::App =>
            {
                (self.config.grace, 0..=31536000, Change::Grace)
            }
            Field::Relock if self.config.ready && self.config.protected && self.advanced => {
                (self.config.relock, 0..=86400, Change::Relock)
            }
            Field::DefaultGrace | Field::Timeout if self.page == SettingsPage::General => {
                let Some(global) = &self.global else { return };
                if field == Field::Timeout {
                    (global.prompt_timeout, 5..=85, Change::Timeout)
                } else if self.custom_default {
                    (global.grace, 0..=31536000, Change::DefaultGrace)
                } else {
                    return;
                }
            }
            _ => return,
        };
        if let Ok(seconds) = value.trim().parse::<u64>()
            && limits.contains(&seconds)
            && seconds != previous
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

    fn estimate_help_height(lines: &[String]) -> Pixels {
        let mut total = 24.0_f32;
        for line in lines {
            let units: f32 = line
                .chars()
                .map(|ch| if ch.is_ascii() { 7.2 } else { 13.5 })
                .sum();
            let wrapped = (units / 276.0).ceil().max(1.0);
            total += wrapped * 18.0 + 4.0;
        }
        px(total)
    }

    pub(super) fn help_use_inline(
        &self,
        id: &'static str,
        keys: &[&str],
        window: &Window,
    ) -> bool {
        let lines: Vec<String> = keys.iter().map(|key| t(self.lang, key)).collect();
        let needed = Self::estimate_help_height(&lines) + px(16.0);
        let inset = window.client_inset().unwrap_or_default();
        let Some(bounds) = self.help_bounds.borrow().get(id).copied() else {
            return true;
        };
        bounds.top() - inset < needed
    }

    pub(super) fn help(
        &self,
        id: &'static str,
        keys: &[&str],
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let active = self.hint == Some(id);
        let inline = active && self.help_use_inline(id, keys, window);
        let active_floating = active && !inline;
        let lines = keys.iter().map(|key| t(self.lang, key)).collect();
        let focus = self
            .help_focus
            .get(id)
            .expect("help id registered in SettingsView::help_focus");
        let bounds_map = self.help_bounds.clone();
        help_popover(
            id,
            active_floating,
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

    pub(super) fn inline_help(
        &self,
        id: &'static str,
        keys: &[&str],
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        if self.hint != Some(id) || !self.help_use_inline(id, keys, window) {
            return None;
        }
        let lines = keys.iter().map(|key| t(self.lang, key)).collect();
        Some(inline_help_box(lines, palette(cx)))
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
        let colors = palette(cx);
        let (seconds, custom, field) = if global {
            (
                self.global.as_ref().unwrap().grace,
                self.custom_default,
                &self.default_grace,
            )
        } else {
            (self.config.grace, self.custom_grace, &self.grace)
        };
        let pending = if global {
            self.pending_global().and_then(|pending| match pending.control {
                PendingControl::DefaultGrace(value) => Some((value, pending)),
                _ => None,
            })
        } else {
            self.pending_for_app().and_then(|pending| match pending.control {
                PendingControl::Grace(value) => Some((value, pending)),
                _ => None,
            })
        };
        let pending_option = pending.map(|(value, _)| is_preset(value).then_some(value));
        let mut options: Vec<_> = grace_presets(self.lang)
            .into_iter()
            .map(|(value, label)| (Some(value), label))
            .collect();
        options.push((None, t(self.lang, "general.custom")));
        group(narrow || custom)
            .child(segmented_control(
                "grace",
                options,
                Some((!custom).then_some(seconds)),
                pending_option,
                self.busy,
                false,
                false,
                colors,
                cx.listener(move |view, value: &Option<u64>, window, cx| {
                    if view.busy {
                        return;
                    }
                    if global {
                        view.custom_default = value.is_none()
                    } else {
                        view.custom_grace = value.is_none()
                    }
                    if let Some(value) = *value
                        && value != seconds
                    {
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
