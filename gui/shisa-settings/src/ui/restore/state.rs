//! Snapshot reading, refresh/poll scheduling, restore/lock actions, and keyboard navigation.

use super::{
    HiddenAppRow, INSTALLED_AGE, INSTALLED_RETRY, LOADING_DELAY, RestoreView, WAIT_MAX_ATTEMPTS,
};
use crate::backend::SettingsBackend;
use crate::format::{format_faillock_banner, icon_pixels};
use crate::i18n::t;
use crate::state::{ADMIN_USER, InstalledApp, LockRefusalSummary};
use gpui_kit::*;
use std::collections::{HashMap, HashSet};

pub(super) struct Snapshot {
    pub(super) has_folders: Result<bool, String>,
    pub(super) counts: Result<HashMap<String, u32>, String>,
    pub(super) protected: Option<Vec<shisa_core::dbus::AppStatus>>,
    pub(super) refusals: Option<LockRefusalSummary>,
    pub(super) agent_missing: bool,
}

impl Snapshot {
    pub(super) async fn read(backend: &dyn SettingsBackend) -> Self {
        let (counts, protected, refusals, folders) = futures_util::join!(
            backend.hidden_apps(),
            backend.list_apps(),
            backend.refusals_since_lock(),
            backend.has_folders(),
        );
        let agent_missing = counts.is_err() && !backend.agent_status().await.unwrap_or(false);
        Self {
            has_folders: folders,
            counts,
            protected: protected.ok(),
            refusals: refusals.ok(),
            agent_missing,
        }
    }
}

fn protection_status(
    previous: Option<bool>,
    protected: Option<&[shisa_core::dbus::AppStatus]>,
    has_folders: &Result<bool, String>,
    background: bool,
) -> Option<bool> {
    let known = match (protected, has_folders) {
        (Some(rows), Ok(folders)) => Some(!rows.is_empty() || *folders),
        (Some(rows), Err(_)) if !rows.is_empty() => Some(true),
        (None, Ok(true)) => Some(true),
        _ => None,
    };
    match known {
        Some(value) => Some(value),
        None if background => previous,
        None => None,
    }
}

impl RestoreView {
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading || self.refreshing || self.opening.is_some() || self.busy_lock {
            return;
        }
        self.refreshing = true;
        self.load(true, window, cx);
    }

    pub(super) fn fetch_installed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use futures_util::FutureExt;
        if self
            .installed_next_try
            .is_some_and(|next| cx.background_executor().now() < next)
        {
            return;
        }
        if self.installed_in_flight.is_none() {
            let backend = self.backend.clone();
            let read = cx.spawn_in(window, async move |this, cx| {
                let result = backend.list_installed().await;
                let _ = this.update_in(cx, |view, window, cx| {
                    let age = if let Ok(rows) = result {
                        view.installed_index = Some(
                            rows.into_iter()
                                .map(|app| {
                                    let name = if app.name.is_empty() {
                                        app.id.clone()
                                    } else {
                                        app.name
                                    };
                                    (
                                        app.id,
                                        InstalledApp {
                                            name,
                                            icon: app.icon,
                                        },
                                    )
                                })
                                .collect(),
                        );
                        view.apply_installed_names();
                        view.load_row_icons(window.scale_factor(), window, cx);
                        cx.notify();
                        INSTALLED_AGE
                    } else {
                        INSTALLED_RETRY
                    };
                    view.installed_next_try = Some(cx.background_executor().now() + age);
                    view.installed_in_flight = None;
                });
            });
            self.installed_in_flight = Some(read.shared());
        }
    }

    fn apply_installed_names(&mut self) {
        let Some(installed) = self.installed_index.as_ref() else {
            return;
        };
        let selected = self.rows.get(self.selected_index).map(|row| row.id.clone());
        for row in &mut self.rows {
            let Some(app) = installed.get(&row.id) else {
                continue;
            };
            row.name = app.name.clone();
            row.icon = app.icon.clone();
        }
        self.rows
            .sort_by_cached_key(|row| (row.name.to_lowercase(), row.id.clone()));
        self.selected_index = self
            .rows
            .iter()
            .position(|row| Some(&row.id) == selected.as_ref())
            .unwrap_or(0);
    }

    pub(super) fn load(&mut self, background: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        if !background {
            self.error.clear();
            self._loading_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(LOADING_DELAY).await;
                let _ = this.update(cx, |view, cx| {
                    if view.loading {
                        view.loading_shown = true;
                        cx.notify();
                    }
                });
            }));
        }
        let backend = self.backend.clone();
        self.fetch_installed(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let snapshot = Snapshot::read(backend.as_ref()).await;
            let _ = this.update_in(cx, |view, window, cx| {
                if background {
                    view.refreshing = false
                }
                if generation != view.generation || view.opening.is_some() || view.busy_lock {
                    return;
                }
                view.apply_snapshot(snapshot, background, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_snapshot(
        &mut self,
        snapshot: Snapshot,
        background: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading = false;
        self.loading_shown = false;
        self._loading_timer = None;
        let Ok(counts) = snapshot.counts else {
            if background && !snapshot.agent_missing {
                return;
            }
            self.agent_missing = snapshot.agent_missing;
            self.has_protected = None;
            self.refusals = None;
            self.rows.clear();
            if !self.agent_missing {
                self.error = t(self.lang, "restore.error.read");
            } else if self.error == t(self.lang, "restore.error.read") {
                self.error.clear();
            }
            return;
        };
        self.agent_missing = false;
        if self.error == t(self.lang, "restore.error.read") {
            self.error.clear()
        }
        self.has_protected = protection_status(
            self.has_protected,
            snapshot.protected.as_deref(),
            &snapshot.has_folders,
            background,
        );
        self.folders_failed = snapshot.has_folders.is_err();
        if snapshot.refusals.is_some() || !background {
            self.refusals = snapshot.refusals;
        }
        let selected = self.rows.get(self.selected_index).map(|row| row.id.clone());
        let previous: HashMap<String, HiddenAppRow> = self
            .rows
            .iter()
            .cloned()
            .map(|row| (row.id.clone(), row))
            .collect();
        let ticketed: Option<HashSet<String>> = snapshot.protected.map(|rows| {
            rows.into_iter()
                .filter(|app| app.unlocked)
                .map(|app| app.id)
                .collect()
        });
        let mut next_rows: Vec<HiddenAppRow> = counts
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .map(|(id, count)| {
                let app = self.installed_index.as_ref().and_then(|m| m.get(&id));
                let old = previous.get(&id);
                HiddenAppRow {
                    name: app
                        .map(|a| a.name.clone())
                        .or_else(|| old.map(|o| o.name.clone()))
                        .unwrap_or_else(|| id.clone()),
                    icon: app
                        .map(|a| a.icon.clone())
                        .or_else(|| old.map(|o| o.icon.clone()))
                        .unwrap_or_default(),
                    needs_auth: match &ticketed {
                        Some(set) => Some(!set.contains(&id)),
                        None => old.and_then(|o| o.needs_auth),
                    },
                    id,
                    count,
                }
            })
            .collect();
        next_rows.sort_by_cached_key(|row| (row.name.to_lowercase(), row.id.clone()));
        if !next_rows.is_empty() {
            self.auto_close_task = None;
        }
        self.rows = next_rows;
        self.selected_index = self
            .rows
            .iter()
            .position(|row| Some(&row.id) == selected.as_ref())
            .unwrap_or(0);
        self.load_row_icons(window.scale_factor(), window, cx);
    }

    pub(super) fn load_row_icons(
        &mut self,
        scale: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let px = icon_pixels(scale);
        if self.icon_size != px {
            self.icons.clear();
            self.icon_size = px;
        }
        let mut names = Vec::new();
        for row in &self.rows {
            if row.icon.is_empty() || self.icons.contains_key(&row.icon) {
                continue;
            }
            self.icons.insert(row.icon.clone(), None);
            names.push(row.icon.clone());
        }
        if names.is_empty() {
            return;
        }
        let backend = self.backend.clone();
        cx.spawn_in(window, async move |this, cx| {
            let loaded = crate::ui::load_icon_batch(backend, names, px).await;
            let _ = this.update(cx, |view, cx| {
                if view.icon_size != px {
                    return;
                }
                view.icons.extend(loaded);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn restore(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.opening.is_some() || self.busy_lock {
            return;
        }
        self.generation += 1;
        self.opening = Some(id.clone());
        self.notice.clear();
        self.error.clear();
        cx.notify();
        let backend = self.backend.clone();
        self.fetch_installed(window, cx);
        let wait_interval = self.wait_interval;
        cx.spawn_in(window, async move |this, cx| {
            let outcome = backend.restore_hidden(id.clone()).await;
            let mut confirmed = false;
            if outcome.is_ok() {
                for _ in 0..WAIT_MAX_ATTEMPTS {
                    if let Ok(counts) = backend.hidden_apps().await
                        && counts.get(&id).copied().unwrap_or(0) == 0
                    {
                        confirmed = true;
                        break;
                    }
                    cx.background_executor().timer(wait_interval).await;
                }
            }
            let snapshot = Snapshot::read(backend.as_ref()).await;
            let failed = !confirmed
                || snapshot
                    .counts
                    .as_ref()
                    .is_ok_and(|counts| counts.get(&id).is_some_and(|count| *count > 0));
            let faillock = if failed {
                backend.faillock_status().await.ok()
            } else {
                None
            };
            let _ = this.update_in(cx, |view, window, cx| {
                view.apply_snapshot(snapshot, false, window, cx);
                view.opening = None;
                view.focus_handle.focus(window, cx);
                if outcome.is_err() || (failed && !view.agent_missing && view.error.is_empty()) {
                    let banner = format_faillock_banner(faillock.as_ref(), ADMIN_USER, view.lang);
                    view.error = if banner.is_empty() {
                        outcome
                            .err()
                            .filter(|reason| !reason.is_empty())
                            .unwrap_or_else(|| t(view.lang, "restore.error.restore"))
                    } else {
                        banner
                    };
                } else if !view.agent_missing && view.error.is_empty() && view.rows.is_empty() {
                    view.notice = t(view.lang, "restore.restored");
                    view.close_focus.focus(window, cx);
                    let delay = view.auto_close_delay;
                    view.auto_close_task = Some(cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor().timer(delay).await;
                        let _ = this.update_in(cx, |view, window, _| {
                            if view.rows.is_empty() && !view.busy_lock && view.error.is_empty() {
                                window.remove_window();
                            }
                        });
                    }));
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn lock_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy_lock || self.opening.is_some() || self.has_protected != Some(true) {
            return;
        }
        self.generation += 1;
        self.auto_close_task = None;
        self.busy_lock = true;
        self.notice.clear();
        self.error.clear();
        cx.notify();
        let backend = self.backend.clone();
        self.fetch_installed(window, cx);
        let lang = self.lang;
        let wait_interval = self.wait_interval;
        cx.spawn_in(window, async move |this, cx| {
            let result = backend.lock(String::new(), Some(lang)).await;
            if matches!(&result, Ok(Some(report)) if report.wait_for_inventory) {
                for _ in 0..WAIT_MAX_ATTEMPTS {
                    let Ok(counts) = backend.hidden_apps().await else {
                        break;
                    };
                    if counts.values().any(|&count| count > 0) {
                        break;
                    }
                    cx.background_executor().timer(wait_interval).await;
                }
            }
            let snapshot = Snapshot::read(backend.as_ref()).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.apply_snapshot(snapshot, false, window, cx);
                view.busy_lock = false;
                view.focus_handle.focus(window, cx);
                match result {
                    Ok(Some(report)) if view.error.is_empty() => view.notice = report.summary,
                    Err(reason) => {
                        view.error = if reason.is_empty() {
                            t(lang, "restore.error.lock")
                        } else {
                            reason
                        }
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.auto_close_task = None;
        let result = (self.open_settings_cb)();
        cx.spawn_in(window, async move |this, cx| {
            let opened = result.await;
            let _ = this.update_in(cx, |view, window, cx| match opened {
                Ok(()) => window.remove_window(),
                Err(reason) => {
                    view.error = if reason.is_empty() {
                        t(view.lang, "restore.error.settings")
                    } else {
                        reason
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.notice.clear();
        self.load(false, window, cx);
        cx.notify();
    }

    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if key == "escape" && self.opening.is_none() && !self.busy_lock {
            window.remove_window();
            return;
        }
        if key == "enter"
            && !event.is_held
            && self.focus_handle.is_focused(window)
            && !self.loading
            && self.opening.is_none()
            && !self.busy_lock
            && self.rows.is_empty()
        {
            if self.agent_missing {
                self.retry(window, cx)
            } else {
                self.open_settings(window, cx)
            }
            return;
        }
        if self.opening.is_some() || self.busy_lock || self.rows.is_empty() {
            return;
        }
        let focused = self.focus_handle.is_focused(window);
        self.selected_index = match key {
            "down" | "up" if !focused => 0,
            "down" => (self.selected_index + 1) % self.rows.len(),
            "up" => (self.selected_index + self.rows.len() - 1) % self.rows.len(),
            "home" => 0,
            "end" => self.rows.len() - 1,
            "enter" | "space" if focused && !event.is_held => {
                let id = self.rows[self.selected_index].id.clone();
                self.restore(id, window, cx);
                return;
            }
            _ => return,
        };
        self.focus_handle.focus(window, cx);
        self.keyboard_mode = true;
        self.scroll_handle.scroll_to_item(self.selected_index);
        cx.stop_propagation();
        cx.notify();
    }
}
