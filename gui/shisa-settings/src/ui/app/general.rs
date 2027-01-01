use super::controls::{column, group, label, strong_label, sub};
use super::*;
use crate::ui::diagnostics::{diagnostics_searchable_text, render_diagnostics_card};

impl SettingsView {
    pub(super) fn missing_password(&self) -> bool {
        self.diag.as_ref().is_some_and(|diag| !diag.admin_ready)
    }

    pub(super) fn locked_out(&self) -> bool {
        self.faillock
            .as_ref()
            .is_some_and(|status| status.known && status.locked)
    }

    pub(super) fn mismatch(&self) -> bool {
        self.diag
            .as_ref()
            .is_some_and(|diag| diag.version != self.backend.app_version())
    }

    pub(super) fn language(&mut self, lang: Language, window: &mut Window, cx: &mut Context<Self>) {
        if self.lang == lang {
            return;
        }
        if let Err(err) = self.backend.set_ui_language(lang) {
            self.error = err;
            cx.notify();
            return;
        }
        self.lang = lang;
        window.set_window_title(&t(lang, "app.title"));
        for (input, key) in [
            (&self.search, "sidebar.search"),
            (&self.settings_search, "top.search"),
            (&self.path, "app.path.placeholder"),
        ] {
            input.update(cx, |state, cx| {
                state.set_placeholder(t(lang, key), window, cx)
            });
        }
        if let Some(files) = &self.files {
            files.update(cx, |card, cx| card.set_language(lang, cx));
        }
        self.search_settings(cx);
        cx.notify();
    }

    pub(super) fn search_settings(&mut self, cx: &mut Context<Self>) {
        let needle = self.settings_search.read(cx).value().trim().to_lowercase();
        let help_candidates: &[(&'static str, &'static str)] = match self.page {
            SettingsPage::General => &[
                ("unlock_all", "general.unlockAll.note"),
                ("clear", "general.clear.note"),
                ("timeout", "general.timeout.note"),
            ],
            SettingsPage::Extensions => &[
                ("folder", "folder.note"),
                ("recent", "recent.note"),
                ("clipboard", "general.clipboard.note"),
            ],
            _ => &[],
        };
        if self.page == SettingsPage::General {
            let (_, body) =
                diagnostics_searchable_text(self.lang, self.diag.as_ref(), self.faillock.as_ref());
            self.diag_open = !needle.is_empty() && body.contains(&needle);
        }
        if self.page == SettingsPage::Extensions
            && let Some(files) = &self.files
        {
            files.update(cx, |card, cx| card.reveal_for_query(&needle, cx));
        }
        let matched_help = (!needle.is_empty())
            .then(|| {
                help_candidates
                    .iter()
                    .find(|(_, key)| t(self.lang, key).to_lowercase().contains(&needle))
                    .map(|(id, _)| *id)
            })
            .flatten();
        self.pinned = matched_help.is_some();
        self.hint = matched_help;
        self.scroll.set_offset(Point::default());
        cx.notify();
    }

    pub(super) fn reveal_diagnostics_match(&mut self, cx: &App) {
        if self.page != SettingsPage::General || self.diag_open {
            return;
        }
        let needle = self.settings_search.read(cx).value().trim().to_lowercase();
        if !needle.is_empty() {
            let (_, body) =
                diagnostics_searchable_text(self.lang, self.diag.as_ref(), self.faillock.as_ref());
            self.diag_open = body.contains(&needle);
        }
    }

    pub(super) fn critical_notices(&self, mut page: Div, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        let notice = |name: &str, text: String| {
            column()
                .child(label(t(lang, name), colors.amber).font_weight(FontWeight::MEDIUM))
                .child(sub(text, colors.fg_2))
        };
        if self.missing_password() {
            let text = format!(
                "{} sudo passwd {ADMIN_USER}{}",
                t(lang, "password.sub"),
                t(lang, "password.after")
            );
            page = page.child(
                notice_card(colors).child(
                    prefrow(false, false, colors)
                        .id("password-notice")
                        .test_support()
                        .child(notice("password.name", text))
                        .child(
                            action_button(
                                "password-recheck",
                                t(lang, "password.recheck"),
                                false,
                                colors,
                                cx.listener(|view, _, _, cx| view.diagnostics(true, cx)),
                            )
                            .test_support(),
                        ),
                ),
            );
        }
        if self.locked_out()
            && let Some(status) = &self.faillock
        {
            let summary = format_faillock_retry(status.remaining_seconds, lang);
            let details_text = t_args(
                lang,
                if status.failures > 0 && status.deny > 0 {
                    "faillock.details.counts"
                } else {
                    "faillock.details.generic"
                },
                &[
                    ("user", ADMIN_USER),
                    ("failures", &status.failures.to_string()),
                    ("deny", &status.deny.to_string()),
                ],
            );
            let reset_cmd = format!("sudo faillock --user {ADMIN_USER} --reset");
            let mut card = notice_card(colors).child(
                prefrow(false, false, colors)
                    .id("faillock-notice")
                    .test_support()
                    .child(notice("faillock.name", summary))
                    .child(
                        group(false)
                            .child(
                                text_button(
                                    "faillock-details-toggle",
                                    t(
                                        lang,
                                        if self.faillock_details {
                                            "faillock.details.hide"
                                        } else {
                                            "faillock.details.show"
                                        },
                                    ),
                                    false,
                                    colors,
                                    cx.listener(|view, _, _, cx| {
                                        view.faillock_details = !view.faillock_details;
                                        cx.notify();
                                    }),
                                )
                                .test_support(),
                            )
                            .child(
                                action_button(
                                    "faillock-recheck",
                                    t(lang, "faillock.recheck"),
                                    false,
                                    colors,
                                    cx.listener(|view, _, _, cx| view.check_faillock(true, cx)),
                                )
                                .test_support(),
                            ),
                    ),
            );
            if self.faillock_details {
                card = card.child(
                    prefrow(true, false, colors)
                        .id("faillock-details")
                        .test_support()
                        .child(
                            column()
                                .child(sub(details_text, colors.fg_2).mt(px(0.0)))
                                .child(
                                    div()
                                        .mt(px(4.0))
                                        .font(mono_font(cx))
                                        .text_size(TEXT_XS)
                                        .text_color(colors.fg)
                                        .child(reset_cmd),
                                ),
                        ),
                );
            }
            page = page.child(card);
        }
        page
    }

    fn notices(&self, mut page: Div, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        page = self.critical_notices(page, cx);
        if self.mismatch()
            && let Some(diag) = &self.diag
        {
            let text = t_args(
                lang,
                "version.sub",
                &[
                    ("daemon", &diag.version),
                    ("app", &self.backend.app_version()),
                ],
            );
            page = page.child(
                notice_card(colors).child(
                    prefrow(false, false, colors).child(
                        column()
                            .child(
                                label(t(lang, "version.name"), colors.amber)
                                    .font_weight(FontWeight::MEDIUM),
                            )
                            .child(sub(text, colors.fg_2)),
                    ),
                ),
            );
        }
        page
    }

    fn global_section(
        &self,
        global: &GlobalConfigState,
        bordered: bool,
        narrow: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        let mut section = section_block(bordered, colors)
            .child(section_heading(t(lang, "general.section.auth"), colors))
            .child(
                setting_row(true)
                    .child(column().child(label(t(lang, "general.grace.name"), colors.fg)))
                    .child(self.grace_picker(true, narrow, window, cx)),
            );
        {
            let unlock_all = global.unlock_all_on_auth;
            let unlock_all_keys: &[&str] = &["general.unlockAll.note"];
            let unlock_all_pending = self
                .pending_global()
                .filter(|pending| matches!(pending.control, PendingControl::UnlockAll(_)));
            section = section.child(
                setting_row(narrow)
                    .child(
                        column().child(
                            div()
                                .flex()
                                .items_center()
                                .child(label(t(lang, "general.unlockAll.name"), colors.fg))
                                .child(self.help("unlock_all", unlock_all_keys, cx)),
                        ),
                    )
                    .child(
                        group(false)
                            .when_some(unlock_all_pending, |row, pending| {
                                row.child(inline_progress(
                                    "saving-indicator",
                                    self.pending_status(pending),
                                    colors,
                                ))
                            })
                            .child(shisa_switch(
                                "unlock-all",
                                unlock_all,
                                unlock_all_pending.is_some(),
                                self.busy,
                                None,
                                colors,
                                cx.listener(move |view, _, window, cx| {
                                    view.change(Change::UnlockAll(!unlock_all), window, cx)
                                }),
                            )),
                    ),
            );
        }
        let clear = global.clear_on_lock;
        let clear_keys: &[&str] = &["general.clear.note"];
        let clear_pending = self
            .pending_global()
            .filter(|pending| matches!(pending.control, PendingControl::Clear(_)));
        section = section.child(
            setting_row(narrow)
                .child(
                    column().child(
                        div()
                            .flex()
                            .items_center()
                            .child(label(t(lang, "general.clear.name"), colors.fg))
                            .child(self.help("clear", clear_keys, cx)),
                    ),
                )
                .child(
                    group(false)
                        .when_some(clear_pending, |row, pending| {
                            row.child(inline_progress(
                                "saving-indicator",
                                self.pending_status(pending),
                                colors,
                            ))
                        })
                        .child(shisa_switch(
                            "clear",
                            clear,
                            clear_pending.is_some(),
                            self.busy,
                            None,
                            colors,
                            cx.listener(move |view, _, window, cx| {
                                view.change(Change::Clear(!clear), window, cx)
                            }),
                        )),
                ),
        );
        let timeout_keys: &[&str] = &["general.timeout.note"];
        let timeout_pending = self
            .pending_global()
            .filter(|pending| matches!(pending.control, PendingControl::Timeout(_)));
        section.child(
            setting_row(narrow)
                .child(
                    column().child(
                        div()
                            .flex()
                            .items_center()
                            .child(label(t(lang, "general.timeout.name"), colors.fg))
                            .child(self.help("timeout", timeout_keys, cx)),
                    ),
                )
                .child(
                    group(narrow)
                        .child(self.number(&self.timeout, "general.timeout.unit", window, cx))
                        .when_some(timeout_pending, |row, pending| {
                            row.child(inline_progress(
                                "saving-indicator",
                                self.pending_status(pending),
                                colors,
                            ))
                        }),
                ),
        )
    }

    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(t(self.lang, "folder.add").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = selection.await;
            let _ = this.update_in(cx, |view, window, cx| {
                if matches!(result, Ok(Ok(None))) {
                    return;
                }
                if let Ok(Ok(Some(paths))) = result
                    && let [selected] = paths.as_slice()
                    && let Some(path) = selected.to_str()
                {
                    view.change(Change::Folder("protect", path.into()), window, cx);
                    return;
                }
                view.error = t(view.lang, "folder.selectError");
                cx.notify();
            });
        })
        .detach();
    }

    fn folder_card(&self, narrow: bool, needle: &str, cx: &Context<Self>) -> Option<Div> {
        let colors = palette(cx);
        let lang = self.lang;
        let folder_keys: &[&str] = &["folder.note"];
        let contains = |text: &str| text.to_lowercase().contains(needle);
        let show_all = needle.is_empty()
            || contains(&t(lang, "folder.title"))
            || contains(&t(lang, "folder.note"))
            || contains(&t(lang, "folder.add"));
        let read_error = t(lang, "folder.readError");
        let retry_read = t(lang, "folder.retryRead");
        let loading = t(lang, "folder.loading");
        let error_matches = show_all || contains(&read_error) || contains(&retry_read);
        let header = setting_row(narrow)
            .child(
                column().child(
                    div()
                        .flex()
                        .items_center()
                        .child(strong_label(t(lang, "folder.title"), colors.fg))
                        .child(self.help("folder", folder_keys, cx)),
                ),
            )
            .child(
                text_button(
                    "folder-add",
                    t(lang, "folder.add"),
                    self.busy || !matches!(self.folders, Some(Ok(_))),
                    colors,
                    cx.listener(|view, _, window, cx| view.choose_folder(window, cx)),
                )
                .test_support(),
            );
        let mut section = section_block(false, colors).child(header);
        let rows = match &self.folders {
            Some(Ok(rows)) => rows,
            Some(Err(_)) => {
                if !error_matches {
                    return None;
                }
                return Some(
                    section.child(
                        setting_row(narrow)
                            .child(column().child(sub(read_error, colors.muted)))
                            .child(
                                text_button(
                                    "folder-retry",
                                    retry_read,
                                    self.busy,
                                    colors,
                                    cx.listener(|view, _, _, cx| view.load_folders(cx)),
                                )
                                .test_support(),
                            ),
                    ),
                );
            }
            None => {
                if !show_all && !contains(&loading) {
                    return None;
                }
                return Some(section.child(setting_row(narrow).child(sub(loading, colors.muted))));
            }
        };
        let mut any = show_all;
        for (index, row) in rows.iter().enumerate() {
            let path = &row.path;
            let (state, action, key) = match row.state.as_str() {
                "locked" => ("folder.locked", "unlock", "folder.unlock"),
                "unlocked" => ("folder.unlocked", "lock", "folder.lock"),
                _ => ("folder.unavailable", "lock", "folder.retry"),
            };
            let state_text = t(lang, state);
            let key_text = t(lang, key);
            let remove_text = t(lang, "folder.remove");
            if !show_all
                && !contains(path)
                && !contains(&state_text)
                && !contains(&key_text)
                && !contains(&remove_text)
            {
                continue;
            }
            any = true;
            let trimmed = path.trim_end_matches('/');
            let (parent, name) = match trimmed.rsplit_once('/') {
                Some((parent, name)) => (format!("{parent}/"), name.to_string()),
                None => (String::new(), path.clone()),
            };
            let expanded = self.expanded_folder.as_deref() == Some(path.as_str());
            let tooltip_path = path.clone();
            let click_path = path.clone();
            let path_el = div()
                .id(("folder-path", index))
                .test_support()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .cursor_pointer()
                .focusable()
                .tab_stop(true)
                .focus_visible(move |style| style.bg(colors.accent_ring))
                .aria_label(path.clone())
                .tooltip(move |window, cx| Tooltip::new(tooltip_path.clone()).build(window, cx))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.expanded_folder =
                        if view.expanded_folder.as_deref() == Some(click_path.as_str()) {
                            None
                        } else {
                            Some(click_path.clone())
                        };
                    cx.notify();
                }))
                .when(expanded, |this| {
                    this.child(
                        div()
                            .min_w_0()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.fg)
                            .child(path.clone()),
                    )
                })
                .when(!expanded, |this| {
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .min_w_0()
                            .w_full()
                            .when(!parent.is_empty(), |row| {
                                row.child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis_middle()
                                        .text_color(colors.muted)
                                        .child(parent),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.fg)
                                    .child(name),
                            ),
                    )
                })
                .child(sub(state_text, colors.muted));
            let target = path.clone();
            let remove = path.clone();
            let folder_pending = self.pending_global().filter(
                |pending| matches!(&pending.control, PendingControl::Folder(p) if p == path),
            );
            let buttons = group(narrow)
                .when_some(folder_pending, |row, pending| {
                    row.child(inline_progress(
                        "saving-indicator",
                        self.pending_status(pending),
                        colors,
                    ))
                })
                .child(
                    text_button(
                        ("folder-toggle", index),
                        t(lang, key),
                        self.busy,
                        colors,
                        cx.listener(move |view, _, window, cx| {
                            view.change(Change::Folder(action, target.clone()), window, cx)
                        }),
                    )
                    .test_support(),
                )
                .child(
                    danger_text_button(
                        ("folder-remove", index),
                        t(lang, "folder.remove"),
                        self.busy,
                        None,
                        colors,
                        cx.listener(move |view, _, window, cx| {
                            view.change(Change::Folder("unprotect", remove.clone()), window, cx)
                        }),
                    )
                    .test_support(),
                );
            section = section.child(setting_row(narrow).child(path_el).child(buttons));
        }
        any.then_some(section)
    }

    pub(super) fn general_page(&self, narrow: bool, window: &Window, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        let needle = self.settings_search.read(cx).value().trim().to_lowercase();
        let contains = |text: &str| text.to_lowercase().contains(&needle);
        let language = contains(&t(lang, "general.language.name"))
            || LANGUAGES.iter().any(|(_, name)| contains(name));
        let mut page = self.notices(div().flex().flex_col().gap(px(20.0)), cx);
        if language {
            let options = LANGUAGES
                .iter()
                .map(|&(lang, name)| (lang, name.to_owned()))
                .collect();
            page = page.child(
                setting_row(narrow)
                    .child(column().child(label(t(lang, "general.language.name"), colors.fg)))
                    .child(group(narrow).child(segmented_control(
                        "language",
                        options,
                        Some(lang),
                        None,
                        false,
                        true,
                        false,
                        false,
                        colors,
                        cx.listener(|view, lang, window, cx| view.language(*lang, window, cx)),
                    ))),
            );
        }
        let mut found = language;
        if let Some(global) = &self.global {
            let hit = [
                "general.grace.name",
                "general.unlockAll.name",
                "general.unlockAll.note",
                "general.clear.name",
                "general.clear.note",
                "general.timeout.name",
                "general.timeout.note",
                "general.timeout.unit",
                "general.custom",
                "grace.untilLock",
            ]
            .iter()
            .any(|key| contains(&t(lang, key)))
                || grace_presets(lang).iter().any(|(_, name)| contains(name))
                || (self.custom_default && contains(&t(lang, "common.seconds")));
            if hit {
                page = page.child(self.global_section(global, found, narrow, window, cx));
                found = true;
            }
        } else if self.error.is_empty() {
            page = page.child(skeleton_card(colors));
        }
        let (header, body) =
            diagnostics_searchable_text(lang, self.diag.as_ref(), self.faillock.as_ref());
        if self.global.is_some() && (header.contains(&needle) || body.contains(&needle)) {
            page = page.child(render_diagnostics_card(
                lang,
                self.diag.as_ref(),
                self.faillock.as_ref(),
                self.diag_open,
                found,
                colors,
                mono_font(cx),
                cx.listener(|view, _, _, cx| {
                    view.diag_open = !view.diag_open;
                    cx.notify();
                }),
                cx.listener(|view, _, window, cx| {
                    view.navigate(SettingsPage::Activity, window, cx)
                }),
            ));
            found = true;
        }
        if !found {
            page = page.child(self.search_empty(cx));
        }
        page
    }

    fn search_empty(&self, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let lang = self.lang;
        div()
            .flex()
            .flex_col()
            .items_center()
            .mt(px(18.0))
            .text_color(colors.muted)
            .child(t(lang, "settings.empty.match"))
            .child(text_button(
                "clear-settings",
                t(lang, "settings.empty.clear"),
                false,
                colors,
                cx.listener(|view, _, window, cx| {
                    view.settings_search
                        .update(cx, |state, cx| state.set_value("", window, cx));
                    view.search_settings(cx);
                }),
            ))
    }

    fn integrations_section(
        &self,
        bordered: bool,
        narrow: bool,
        needle: &str,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let colors = palette(cx);
        let lang = self.lang;
        let contains = |text: &str| text.to_lowercase().contains(needle);
        let recent = self
            .global
            .as_ref()
            .map(|g| g.disable_recent_files)
            .filter(|_| {
                needle.is_empty()
                    || ["recent.title", "recent.note"]
                        .iter()
                        .any(|key| contains(&t(lang, key)))
            });
        let clipboard = self
            .global
            .as_ref()
            .map(|g| g.clipboard_on_lock)
            .filter(|_| {
                needle.is_empty()
                    || ["general.clipboard.name", "general.clipboard.note"]
                        .iter()
                        .any(|key| contains(&t(lang, key)))
            });
        if recent.is_none() && clipboard.is_none() {
            return None;
        }
        let mut section = section_block(bordered, colors).child(section_heading(
            t(lang, "extensions.section.privacy"),
            colors,
        ));
        if let Some(disabled) = recent {
            let recent_keys: &[&str] = &["recent.note"];
            let recent_pending = self
                .pending_global()
                .filter(|pending| matches!(pending.control, PendingControl::RecentFiles(_)));
            section = section.child(
                setting_row(narrow)
                    .child(
                        column().child(
                            div()
                                .flex()
                                .items_center()
                                .child(label(t(lang, "recent.title"), colors.fg))
                                .child(self.help("recent", recent_keys, cx)),
                        ),
                    )
                    .child(
                        group(false)
                            .when_some(recent_pending, |row, pending| {
                                row.child(inline_progress(
                                    "saving-indicator",
                                    self.pending_status(pending),
                                    colors,
                                ))
                            })
                            .child(shisa_switch(
                                "recent-files",
                                disabled,
                                recent_pending.is_some(),
                                self.busy,
                                None,
                                colors,
                                cx.listener(move |view, _, window, cx| {
                                    view.change(Change::RecentFiles(!disabled), window, cx)
                                }),
                            )),
                    ),
            );
        }
        if let Some(clipboard) = clipboard {
            let clipboard_keys: &[&str] = &["general.clipboard.note"];
            let clipboard_pending = self
                .pending_global()
                .filter(|pending| matches!(pending.control, PendingControl::Clipboard(_)));
            section = section.child(
                setting_row(narrow)
                    .child(
                        column().child(
                            div()
                                .flex()
                                .items_center()
                                .child(label(t(lang, "general.clipboard.name"), colors.fg))
                                .child(self.help("clipboard", clipboard_keys, cx)),
                        ),
                    )
                    .child(
                        group(false)
                            .when_some(clipboard_pending, |row, pending| {
                                row.child(inline_progress(
                                    "saving-indicator",
                                    self.pending_status(pending),
                                    colors,
                                ))
                            })
                            .child(shisa_switch(
                                "clipboard",
                                clipboard,
                                clipboard_pending.is_some(),
                                self.busy,
                                None,
                                colors,
                                cx.listener(move |view, _, window, cx| {
                                    view.change(Change::Clipboard(!clipboard), window, cx)
                                }),
                            )),
                    ),
            );
        }
        Some(section)
    }

    pub(super) fn extensions_page(&self, narrow: bool, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let needle = self.settings_search.read(cx).value().trim().to_lowercase();
        let mut page = div().flex().flex_col().gap(px(20.0));
        let mut any = false;
        if let Some(folders) = self.folder_card(narrow, &needle, cx) {
            any = true;
            page = page.child(folders);
        }
        if let Some(integrations) = self.integrations_section(any, narrow, &needle, cx) {
            any = true;
            page = page.child(integrations);
        }
        if let Some(files) = &self.files
            && files.read(cx).matches_query(&needle)
        {
            page = page.child(
                section_block(any, colors)
                    .when(any, |s| s.pt(px(12.0)))
                    .child(files.clone()),
            );
            any = true;
        }
        if any {
            page
        } else {
            page.child(self.search_empty(cx))
        }
    }
}
