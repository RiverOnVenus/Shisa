//! `io.github.RiverOnVenus.Shisa.Manager` D-Bus interface implementation.

use super::clients::{SettingsClients, name_has_owner};
use super::desktop_cache::{
    InstalledCache, ResolvedCache, clear_installed_refresh, clear_resolved_refresh, fill_installed,
    lookup_installed, lookup_resolved, rebuild_installed, rebuild_resolved, resolve_row,
};
use super::workers::{Limits, Slot, Waiting, WorkerPool, register_waiter};
use super::{FOLDER_COMMIT, Shared, caller_uid, lock_folders, state_changed};
use crate::activity;
use crate::diag::{self, Diag};
use crate::events::{Event, Events};
use crate::folders;
use crate::policy::{Change, NotificationHidingMode};
use futures_channel::oneshot;
use shisa_core::config::{MAX_PROTECTED_PATHS, valid_app_id};
use shisa_core::dbus::{
    AgentSnapshot, AppConfigSnapshot, AppStatus, DaemonDiagnostics, FaillockInfo, FolderStatus,
    GlobalConfigSnapshot, INTERFACE, InstalledAppRow, LaunchHistory, LockRefusalReport,
    OBJECT_PATH, POLKIT_FOLDER_PROTECT, POLKIT_FOLDER_REMOVE, POLKIT_FOLDER_UNLOCK, POLKIT_LAUNCH,
    ResolvedApp, UnhideResult,
};
use shisa_core::error::{ErrorCode, ShisaError, ShisaResult};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tracing::debug;
use zbus::Connection as AsyncConnection;
use zbus::message::Header;

/// Bus unique names do not repeat within one bus, so a connection's uid is
/// stable. The cap keeps short-lived clients from growing the map forever.
const UID_CACHE_CAP: usize = 256;

pub(super) struct ManagerIface {
    pub(super) folder_versions: Arc<Mutex<HashMap<u32, u64>>>,
    pub(super) folders: folders::Client,
    pub(super) installed: InstalledCache,
    pub(super) resolved: ResolvedCache,
    pub(super) uids: Arc<Mutex<HashMap<String, u32>>>,
    pub(super) activity: Arc<activity::Log>,
    pub(super) diag: Arc<Diag>,
    pub(super) state: Shared,
    pub(super) agents: Arc<Mutex<HashMap<u32, String>>>,
    pub(super) settings: Arc<Mutex<SettingsClients>>,
    pub(super) events: Arc<Events>,
    pub(super) waiting: Waiting,
    pub(super) limits: Arc<Mutex<Limits>>,
    pub(super) workers: Arc<WorkerPool>,
    /// Serializes a lock with the commit of an authenticated settings
    /// change. Both sides take this before the state lock.
    pub(super) commit: Arc<Mutex<()>>,
}

#[zbus::interface(name = "io.github.RiverOnVenus.Shisa.Manager")]
impl ManagerIface {
    async fn has_folders(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<bool, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        self.folders
            .registered(uid)
            .map_err(|error| ShisaError::new(ErrorCode::IoFailed, error.to_string()))
    }

    async fn list_folders(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<Vec<FolderStatus>, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if matches!(self.folders.registered(uid), Ok(false)) {
            return Ok(Vec::new());
        }
        let folders = self.folders.clone();
        self.blocking(uid, move || folders.request(uid, "list", ""))
            .await?
    }

    async fn folder(
        &self,
        action: &str,
        path: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<(), ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if uid == 0 || !folders::valid_path(path) {
            return Err(ShisaError::new(
                ErrorCode::FolderInvalidPath,
                "invalid folder path or account",
            ));
        }
        let permission = match action {
            "protect" => Some(POLKIT_FOLDER_PROTECT),
            "unlock" => Some(POLKIT_FOLDER_UNLOCK),
            "unprotect" => Some(POLKIT_FOLDER_REMOVE),
            "lock" => None,
            _ => {
                return Err(ShisaError::from_code(ErrorCode::FolderUnknownAction));
            }
        };
        let version = self
            .folder_versions
            .lock()
            .unwrap()
            .get(&uid)
            .copied()
            .unwrap_or(0);
        let generation = self.state.lock().unwrap().settings_revocation(uid);
        if let Some(permission) = permission {
            let sender = hdr
                .sender()
                .ok_or_else(|| ShisaError::from_code(ErrorCode::NoSender))?;
            self.prompt(uid, sender.to_string(), path, permission, (0, 0))
                .await?;
        }
        let state = self.state.clone();
        let versions = self.folder_versions.clone();
        let folders = self.folders.clone();
        let action = action.to_owned();
        let path = path.to_owned();
        let result = self
            .blocking(uid, move || {
                let _commit = FOLDER_COMMIT.lock().unwrap();
                {
                    let mut versions = versions.lock().unwrap();
                    let current = versions.entry(uid).or_default();
                    if permission.is_some()
                        && (*current != version
                            || state.lock().unwrap().settings_revocation(uid) != generation)
                    {
                        return Err(ShisaError::from_code(ErrorCode::LockedBeforeAuthComplete));
                    }
                    *current += 1;
                }
                folders.request(uid, &action, &path).map(|_| ())
            })
            .await?;
        let agent = self.agents.lock().unwrap().get(&uid).cloned();
        if let Some(agent) = agent {
            let _ = conn
                .emit_signal(
                    Some(agent.as_str()),
                    OBJECT_PATH,
                    INTERFACE,
                    "FoldersChanged",
                    &(),
                )
                .await;
        }
        result
    }

    async fn list_apps(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<Vec<AppStatus>, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().list_apps(uid, Instant::now()))
    }

    /// The caller's recent launch decisions, oldest first, and the totals
    /// since the daemon started: requests, allowed, denied.
    async fn recent_launches(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<LaunchHistory, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.activity.recent(uid))
    }

    /// Refused launches of the caller's apps since their last global lock.
    async fn refusals_since_lock(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<LockRefusalReport, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.activity.refusals_since_lock(uid))
    }

    /// The running daemon's own numbers, and whether the app-lock account has
    /// a password yet. The app and path counts are the caller's own.
    async fn diagnostics(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<DaemonDiagnostics, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        let (apps, marked, known_name) = {
            let state = self.state.lock().unwrap();
            let user = state.policy().users.get(&uid);
            let apps = user.map(|u| u.apps.len() as u64).unwrap_or(0);
            let marked = user
                .map(|u| u.apps.iter().map(|a| a.effective.len() as u64).sum())
                .unwrap_or(0);
            let name = user.map(|u| u.name.clone());
            (apps, marked, name)
        };
        // The account lookup and the /etc/shadow read block like any file
        // access, so both run on a worker rather than the bus executor. A
        // user with no policy file still gets the path it would have.
        let (admin_ready, name) = self
            .blocking(uid, move || {
                let name = known_name.or_else(|| shisa_core::users::name(uid));
                (diag::admin_ready(), name)
            })
            .await?;
        // Only this account's own failure is reported. Another account's
        // file does not make this caller's configuration unreadable, and
        // treating the daemon-wide timestamp as the caller's would tell a
        // user with no config that theirs is broken.
        let (config_path, config_failed_ms) = match &name {
            Some(n) => (self.diag.config_path(n), self.diag.config_failed_for(n)),
            None => (String::new(), 0),
        };
        Ok(DaemonDiagnostics {
            version: self.diag.version().to_string(),
            started_ms: self.diag.started(),
            reloaded_ms: self.diag.reloaded(),
            failed_ms: self.diag.failed(),
            apps,
            marked,
            config_path,
            admin_ready,
            config_failed_ms,
        })
    }

    async fn lock(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<(), ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        let global = app_id.is_empty();
        // The app id becomes a key in the revocation map. Refuse garbage the
        // same way Hide and Unhide do instead of storing an arbitrary string.
        if !global && !valid_app_id(app_id) {
            return Err(ShisaError::new(
                ErrorCode::InvalidAppId,
                format!("invalid app id {app_id:?}"),
            ));
        }
        let (cleared, destinations) = {
            // The same mutex a settings change holds while it checks the
            // locked set and before it writes. The state clear and the
            // settings invalidation are one step for that check.
            let _commit = self.commit.lock().unwrap();
            let cleared = {
                let mut state = self.state.lock().unwrap();
                if global {
                    let cleared = state.clear_tickets(uid);
                    state.invalidate_settings(uid);
                    self.activity.note_global_lock(uid);
                    cleared
                } else {
                    state.lock_app(uid, app_id).into_iter().collect()
                }
            };
            let destinations = if global {
                // A settings window's polkit decision belongs to its
                // process. Ask it to exit so the decision cannot be used
                // after this hand-over (docs/subsystems/authentication.md).
                self.settings.lock().unwrap().invalidate(uid)
            } else {
                Vec::new()
            };
            (cleared, destinations)
        };
        let agent = self.agents.lock().unwrap().get(&uid).cloned();
        if global
            && let Some(agent) = agent.as_deref()
            && let Err(e) = conn
                .emit_signal(Some(agent), OBJECT_PATH, INTERFACE, "GlobalLocked", &())
                .await
        {
            debug!("GlobalLocked: {e}");
        }
        if let Some(agent) = agent.as_deref() {
            for app in cleared {
                state_changed(conn, agent, app, false).await;
            }
        }
        for dest in destinations {
            if let Err(e) = conn
                .emit_signal(
                    Some(dest.as_str()),
                    OBJECT_PATH,
                    INTERFACE,
                    "SettingsLocked",
                    &(),
                )
                .await
            {
                debug!("SettingsLocked: {e}");
            }
        }
        if global && !matches!(self.folders.registered(uid), Ok(false)) {
            let folders = self.folders.clone();
            let result = self
                .blocking(uid, move || lock_folders(&folders, uid))
                .await?;
            if let Some(agent) = agent.as_deref()
                && let Err(e) = conn
                    .emit_signal(Some(agent), OBJECT_PATH, INTERFACE, "FoldersChanged", &())
                    .await
            {
                debug!("FoldersChanged: {e}");
            }
            result?;
        }
        Ok(())
    }

    /// Drop one app's window permission but keep its ticket. The session
    /// agent's focus-loss timer calls this, and the `StateChanged` that
    /// follows makes the window layer conceal the window. The signal carries
    /// the ticket state, which the hide does not change. An empty app id is
    /// not accepted: only `Lock` acts on every app.
    async fn hide(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<(), ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if !valid_app_id(app_id) {
            return Err(ShisaError::new(
                ErrorCode::InvalidAppId,
                format!("invalid app id {app_id:?}"),
            ));
        }
        let (hidden, unlocked) = {
            let mut state = self.state.lock().unwrap();
            let hidden = state.hide_app(uid, app_id);
            let unlocked = state.has_ticket(uid, app_id, Instant::now());
            (hidden, unlocked)
        };
        let agent = self.agents.lock().unwrap().get(&uid).cloned();
        if let (Some(app), Some(agent)) = (hidden, agent) {
            state_changed(conn, &agent, app, unlocked).await;
        }
        Ok(())
    }

    /// Restore a hidden app's window permission without another prompt when
    /// its ticket is still valid. False means the ticket is gone or expired,
    /// so the caller has to authenticate with `Unlock` first.
    async fn unhide(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<UnhideResult, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if !valid_app_id(app_id) {
            return Err(ShisaError::new(
                ErrorCode::InvalidAppId,
                format!("invalid app id {app_id:?}"),
            ));
        }
        let mut state = self.state.lock().unwrap();
        let restored = state.unhide_app(uid, app_id, Instant::now());
        let (user_generation, app_generation) = state.revocation(uid, app_id);
        Ok(UnhideResult {
            restored,
            user_generation,
            app_generation,
        })
    }

    /// Authenticate for an app and leave a ticket, as `shisa unlock` does.
    async fn unlock(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<(), ShisaError> {
        self.authenticate(app_id, None, hdr, conn).await
    }

    /// Authenticate like `Unlock`, but refuse the request when the lock
    /// generations the caller read before it decided to authenticate are no
    /// longer current. A session-agent restore pins them, so a lock that
    /// starts while the restore waits in its queue cannot leave the ticket
    /// that lock was meant to revoke.
    async fn unlock_if_current(
        &self,
        app_id: &str,
        generations: (u64, u64),
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<(), ShisaError> {
        self.authenticate(app_id, Some(generations), hdr, conn)
            .await
    }

    /// Installed applications for the settings list: id, name, icon.
    async fn list_installed(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<Vec<InstalledAppRow>, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if let Some(hit) = lookup_installed(&self.installed, uid) {
            if hit.refresh {
                self.refresh_installed(uid);
            }
            return Ok(hit.value.as_ref().clone());
        }
        let installed = self.installed.clone();
        let resolved = self.resolved.clone();
        let rows = self
            .blocking(uid, move || fill_installed(&installed, &resolved, uid))
            .await??;
        Ok(rows.as_ref().clone())
    }

    /// Resolved paths and the caveats that go with them.
    async fn resolve_app(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<ResolvedApp, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if let Some(hit) = lookup_resolved(&self.resolved, uid, app_id) {
            if hit.refresh {
                self.refresh_resolved(uid, app_id.to_string());
            }
            return Ok(hit.value);
        }
        let installed = self.installed.clone();
        let resolved = self.resolved.clone();
        let app_id = app_id.to_string();
        let (result, refresh) = self
            .blocking(uid, move || {
                resolve_row(&installed, &resolved, uid, &app_id)
            })
            .await?;
        if let Some(app) = refresh {
            self.refresh_resolved(uid, app);
        }
        result
    }

    /// Caller's global settings snapshot (`a{sv}`).
    async fn get_global_config(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<GlobalConfigSnapshot, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().global_config_snapshot(uid))
    }

    /// Caller's effective per-app settings snapshot (`a{sv}`).
    async fn get_app_config(
        &self,
        app_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<AppConfigSnapshot, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if !app_id.is_empty() && !valid_app_id(app_id) {
            return Err(ShisaError::new(
                ErrorCode::InvalidAppId,
                format!("invalid app id {app_id:?}"),
            ));
        }
        Ok(self.state.lock().unwrap().app_config_snapshot(uid, app_id))
    }

    /// Atomic policy and window snapshot for the session agent.
    async fn get_agent_snapshot(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<AgentSnapshot, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self
            .state
            .lock()
            .unwrap()
            .agent_snapshot(uid, Instant::now()))
    }

    async fn disable_notification_hiding(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<(), ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        let sender = hdr
            .sender()
            .ok_or_else(|| ShisaError::from_code(ErrorCode::NoSender))?
            .to_string();
        self.change(uid, "", Change::DisableNotificationHiding, sender)
            .await
    }

    /// Current `pam_faillock` lockout state for `shisa-lock`. Runs on the
    /// blocking worker pool because reading `/etc/security/faillock.conf` and
    /// `/var/run/faillock/shisa-lock` touches the filesystem.
    async fn faillock_status(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<FaillockInfo, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        self.blocking(uid, || crate::faillock::read_admin_status().into_info())
            .await
    }

    /// The generation a settings window records around its signal
    /// subscription and registration. A lock in that gap has no registered
    /// destination to signal, but changes the generation.
    async fn settings_generation(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<u64, ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        Ok(self.state.lock().unwrap().settings_revocation(uid))
    }

    /// Mark an app as protected or not. The change only happens after the
    /// user authenticated (docs/subsystems/configuration.md), which the event loop arranges.
    async fn set_protected(
        &self,
        app_id: &str,
        on: bool,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<(), ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if !valid_app_id(app_id) {
            return Err(ShisaError::new(
                ErrorCode::InvalidAppId,
                format!("invalid app id {app_id:?}"),
            ));
        }
        let sender = hdr
            .sender()
            .ok_or_else(|| ShisaError::from_code(ErrorCode::NoSender))?
            .to_string();
        self.change(uid, app_id, Change::Protected(on), sender)
            .await
    }

    /// Change one option. An empty app id addresses the user's global
    /// settings. Supported keys: grace_seconds, grace_until_lock,
    /// unlock_all_on_auth, autostart, paths, relock_after_unfocus_seconds,
    /// notification_hiding, clear_on_screen_lock, clear_clipboard_on_lock,
    /// disable_recent_files, prompt_timeout_seconds.
    /// `notification_hiding`
    /// takes "off", "with_windows", or "always" and writes both stored flags.
    async fn set_option(
        &self,
        app_id: &str,
        key: &str,
        value: zbus::zvariant::Value<'_>,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<(), ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if !app_id.is_empty() && !valid_app_id(app_id) {
            return Err(ShisaError::new(
                ErrorCode::InvalidAppId,
                format!("invalid app id {app_id:?}"),
            ));
        }
        // An empty app id means the global settings, so the key has to match:
        // otherwise the authentication box would name one app while the change
        // lands in the global section (docs/subsystems/configuration.md).
        let global_only = matches!(
            key,
            "unlock_all_on_auth"
                | "clear_on_screen_lock"
                | "clear_clipboard_on_lock"
                | "disable_recent_files"
                | "prompt_timeout_seconds"
        );
        let app_only = matches!(
            key,
            "autostart" | "paths" | "relock_after_unfocus_seconds" | "notification_hiding"
        );
        if (app_id.is_empty() && app_only) || (!app_id.is_empty() && global_only) {
            return Err(ShisaError::new(
                ErrorCode::OptionScopeMismatch,
                format!(
                    "option {key} does not apply to {}",
                    if app_id.is_empty() {
                        "the global settings"
                    } else {
                        "an application"
                    }
                ),
            ));
        }
        let change = parse_option(key, &value)?;
        crate::load::check_range(&change)?;
        // An option of an app the user does not protect would fail after the
        // authentication. Refuse it before the box names an app that cannot
        // take the change.
        if !app_id.is_empty() && !self.state.lock().unwrap().is_protected(uid, app_id) {
            return Err(ShisaError::new(
                ErrorCode::AppNotProtected,
                format!("{app_id} is not protected"),
            ));
        }
        let sender = hdr
            .sender()
            .ok_or_else(|| ShisaError::from_code(ErrorCode::NoSender))?
            .to_string();
        self.change(uid, app_id, change, sender).await
    }

    async fn register_agent(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<(), ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        let sender = hdr
            .sender()
            .ok_or_else(|| ShisaError::from_code(ErrorCode::NoSender))?
            .to_string();
        self.agents.lock().unwrap().insert(uid, sender);
        debug!(uid, "agent registered");
        Ok(())
    }

    /// Register this connection as a settings window. A global lock or screen
    /// lock sends `SettingsLocked` here so the window can exit and end
    /// polkit's process-keyed retained authorization.
    async fn register_settings(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<(), ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        let sender = hdr
            .sender()
            .ok_or_else(|| ShisaError::from_code(ErrorCode::NoSender))?
            .to_string();
        let known = self.settings.lock().unwrap().senders(uid);
        let mut disconnected = HashSet::new();
        for name in known {
            if name_has_owner(conn, &name).await == Some(false) {
                disconnected.insert(name);
            }
        }
        let _commit = self.commit.lock().unwrap();
        let mut settings = self.settings.lock().unwrap();
        settings.prune(uid, &disconnected);
        if !settings.register(uid, sender) {
            return Err(ShisaError::from_code(ErrorCode::TooManySettingsClients));
        }
        debug!(uid, "settings window registered");
        Ok(())
    }
}

impl ManagerIface {
    /// Run filesystem and NSS work off the zbus executor thread. A method
    /// that blocks there also holds up the reply for every other call on the
    /// connection, including the `caller_uid` lookup. The slot bounds how
    /// many workers one user can hold.
    async fn blocking<T: Send + 'static>(
        &self,
        uid: u32,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> ShisaResult<T> {
        let slot = Slot::acquire(self.limits.clone(), uid)
            .ok_or_else(|| ShisaError::from_code(ErrorCode::TooManyRequests))?;
        let (tx, rx) = oneshot::channel();
        self.workers.run(Box::new(move || {
            let _slot = slot;
            let _ = tx.send(work());
        }))?;
        rx.await
            .map_err(|_| ShisaError::new(ErrorCode::WorkerFailed, "worker exited"))
    }

    fn refresh_installed(&self, uid: u32) {
        let Some(slot) = Slot::acquire(self.limits.clone(), uid) else {
            clear_installed_refresh(&self.installed, uid);
            return;
        };
        let installed = self.installed.clone();
        let resolved = self.resolved.clone();
        if self
            .workers
            .run(Box::new(move || {
                let _slot = slot;
                let _ = rebuild_installed(&installed, &resolved, uid);
            }))
            .is_err()
        {
            clear_installed_refresh(&self.installed, uid);
        }
    }

    fn refresh_resolved(&self, uid: u32, app_id: String) {
        let Some(slot) = Slot::acquire(self.limits.clone(), uid) else {
            clear_resolved_refresh(&self.resolved, uid);
            return;
        };
        let installed = self.installed.clone();
        let resolved = self.resolved.clone();
        if self
            .workers
            .run(Box::new(move || {
                let _slot = slot;
                let _ = rebuild_resolved(&installed, &resolved, uid, &app_id);
            }))
            .is_err()
        {
            clear_resolved_refresh(&self.resolved, uid);
        }
    }

    /// The body of `Unlock` and `UnlockIfCurrent`. A pinned request carries
    /// the lock generations its caller read before it decided to
    /// authenticate, and is refused when those are no longer current. Both
    /// paths capture the generation under the mutex a lock takes, before the
    /// request can wait, so a lock that starts after this point makes the
    /// answer fail at commit time instead of leaving a ticket the user
    /// already revoked.
    async fn authenticate(
        &self,
        app_id: &str,
        pin: Option<(u64, u64)>,
        hdr: Header<'_>,
        conn: &AsyncConnection,
    ) -> Result<(), ShisaError> {
        let uid = self.caller_uid(conn, &hdr).await?;
        if !valid_app_id(app_id) {
            return Err(ShisaError::new(
                ErrorCode::InvalidAppId,
                format!("invalid app id {app_id:?}"),
            ));
        }
        if !self.state.lock().unwrap().is_protected(uid, app_id) {
            return Err(ShisaError::new(
                ErrorCode::AppNotProtected,
                format!("{app_id} is not protected"),
            ));
        }
        let sender = hdr
            .sender()
            .ok_or_else(|| ShisaError::from_code(ErrorCode::NoSender))?
            .to_string();
        let revocation = {
            let _commit = self.commit.lock().unwrap();
            let current = self.state.lock().unwrap().revocation(uid, app_id);
            if pin.is_some_and(|seen| seen != current) {
                return Err(ShisaError::from_code(ErrorCode::LockedBeforeAuthStart));
            }
            current
        };
        self.prompt(uid, sender, app_id, POLKIT_LAUNCH, revocation)
            .await
    }

    async fn prompt(
        &self,
        uid: u32,
        sender: String,
        app_id: &str,
        action: &'static str,
        revocation: (u64, u64),
    ) -> Result<(), ShisaError> {
        let id = self.events.next_id();
        let (tx, rx) = oneshot::channel();
        if !register_waiter(&self.waiting, id, uid, tx) {
            return Err(ShisaError::from_code(ErrorCode::TooManyPendingAuth));
        }
        self.events.push(Event::UnlockRequest {
            id,
            uid,
            action,
            app: app_id.to_string(),
            sender,
            revocation,
        });
        match rx.await {
            Ok(result) => result,
            Err(_) => Err(ShisaError::from_code(ErrorCode::RequestDropped)),
        }
    }

    /// Hand the change to the event loop and wait for the result. The loop
    /// asks the agent to authenticate this one change and then writes the
    /// configuration.
    async fn change(
        &self,
        uid: u32,
        app: &str,
        change: Change,
        sender: String,
    ) -> Result<(), ShisaError> {
        // A lock invalidated this window's retained decision. Refuse the
        // change even if polkit would still answer from it, so a window that
        // missed the signal cannot change protection after the hand-over.
        // The lock generation is read under the same mutex a lock takes, so
        // a lock that starts after this point makes the answer fail at
        // commit time instead of applying a change the user revoked.
        let (revocation, settings_revocation) = {
            let _commit = self.commit.lock().unwrap();
            if self.settings.lock().unwrap().is_locked(uid, &sender) {
                return Err(ShisaError::from_code(ErrorCode::SettingsLocked));
            }
            let state = self.state.lock().unwrap();
            (state.revocation(uid, app), state.settings_revocation(uid))
        };
        let id = self.events.next_id();
        let (tx, rx) = oneshot::channel();
        if !register_waiter(&self.waiting, id, uid, tx) {
            return Err(ShisaError::from_code(ErrorCode::TooManyPendingAuth));
        }
        let request = Event::ChangeRequest {
            id,
            uid,
            app: app.to_string(),
            change,
            sender,
            revocation,
            settings_revocation,
        };
        self.events.push(request);
        match rx.await {
            Ok(result) => result,
            Err(_) => Err(ShisaError::from_code(ErrorCode::RequestDropped)),
        }
    }

    /// The uid behind a bus connection, remembered by the connection's unique
    /// name. The bus alone decides the uid, so the caller cannot claim to be
    /// someone else.
    async fn caller_uid(&self, conn: &AsyncConnection, hdr: &Header<'_>) -> ShisaResult<u32> {
        let sender = hdr
            .sender()
            .ok_or_else(|| ShisaError::from_code(ErrorCode::NoSender))?
            .to_string();
        if let Some(uid) = self.uids.lock().unwrap().get(&sender).copied() {
            return Ok(uid);
        }
        let uid = caller_uid(conn, hdr).await?;
        let mut uids = self.uids.lock().unwrap();
        if uids.len() >= UID_CACHE_CAP && !uids.contains_key(&sender) {
            uids.clear();
        }
        uids.insert(sender, uid);
        Ok(uid)
    }
}

fn parse_option(key: &str, value: &zbus::zvariant::Value<'_>) -> ShisaResult<Change> {
    use zbus::zvariant::Value;
    let invalid = || {
        ShisaError::new(
            ErrorCode::UnsupportedOption,
            format!("unsupported option {key}"),
        )
    };
    let seconds = |value: &Value<'_>| match value {
        Value::U64(v) => Some(*v),
        Value::U32(v) => Some(*v as u64),
        Value::I64(v) if *v >= 0 => Some(*v as u64),
        _ => None,
    };
    match key {
        "grace_seconds" => seconds(value).map(Change::Grace).ok_or_else(invalid),
        "grace_until_lock" => match value {
            Value::Bool(on) => Ok(Change::GraceUntilLock(*on)),
            _ => Err(invalid()),
        },
        "unlock_all_on_auth" => match value {
            Value::Bool(on) => Ok(Change::UnlockAllOnAuth(*on)),
            _ => Err(invalid()),
        },
        "prompt_timeout_seconds" => seconds(value)
            .map(Change::PromptTimeout)
            .ok_or_else(invalid),
        "autostart" => match value {
            Value::Bool(on) => Ok(Change::Autostart(*on)),
            Value::Str(s) => match s.as_str() {
                "allow" => Ok(Change::Autostart(true)),
                "prompt" => Ok(Change::Autostart(false)),
                _ => Err(invalid()),
            },
            _ => Err(invalid()),
        },
        "relock_after_unfocus_seconds" => seconds(value).map(Change::Relock).ok_or_else(invalid),
        "clear_on_screen_lock" => match value {
            Value::Bool(on) => Ok(Change::ClearOnLock(*on)),
            _ => Err(invalid()),
        },
        "clear_clipboard_on_lock" => match value {
            Value::Bool(on) => Ok(Change::ClearClipboardOnLock(*on)),
            _ => Err(invalid()),
        },
        "disable_recent_files" => match value {
            Value::Bool(on) => Ok(Change::DisableRecentFiles(*on)),
            _ => Err(invalid()),
        },
        "notification_hiding" => match value {
            Value::Str(mode) => match mode.as_str() {
                "off" => Ok(Change::NotificationHiding(NotificationHidingMode::Off)),
                "with_windows" => Ok(Change::NotificationHiding(
                    NotificationHidingMode::WithWindows,
                )),
                "always" => Ok(Change::NotificationHiding(NotificationHidingMode::Always)),
                _ => Err(invalid()),
            },
            _ => Err(invalid()),
        },
        "paths" => {
            let Value::Array(array) = value else {
                return Err(invalid());
            };
            if array.len() > MAX_PROTECTED_PATHS {
                return Err(ShisaError::new(
                    ErrorCode::TooManyProtectedPaths,
                    format!("at most {MAX_PROTECTED_PATHS} protected paths"),
                ));
            }
            let mut paths = Vec::new();
            for item in array.iter() {
                let Ok(path) = item.downcast_ref::<&str>() else {
                    return Err(invalid());
                };
                paths.push(std::path::PathBuf::from(path));
            }
            Ok(Change::Paths(paths))
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disable_recent_files_option_parses_a_boolean() {
        let value = zbus::zvariant::Value::from(true);
        assert_eq!(
            parse_option("disable_recent_files", &value).unwrap(),
            Change::DisableRecentFiles(true)
        );
        let value = zbus::zvariant::Value::from(1u64);
        assert!(parse_option("disable_recent_files", &value).is_err());
    }

    #[test]
    fn grace_until_lock_and_unlock_all_options_parse_booleans() {
        let on = zbus::zvariant::Value::from(true);
        assert_eq!(
            parse_option("grace_until_lock", &on).unwrap(),
            Change::GraceUntilLock(true)
        );
        assert_eq!(
            parse_option("unlock_all_on_auth", &on).unwrap(),
            Change::UnlockAllOnAuth(true)
        );
        let wrong = zbus::zvariant::Value::from(1u64);
        assert!(parse_option("grace_until_lock", &wrong).is_err());
        assert!(parse_option("unlock_all_on_auth", &wrong).is_err());
    }
}
