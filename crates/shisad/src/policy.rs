//! Policy, tickets, instances and the exec decision (docs/subsystems/launch-gate.md, docs/subsystems/authentication.md).
//!
//! Nothing here touches the system directly. Process facts come through
//! [`Procs`] and time is passed in, so the whole decision is unit tested.

use crate::procfs::{FileId, ProcId, Procs};
use shisa_core::dbus::{AgentSnapshot, AppConfigSnapshot, AppStatus, GlobalConfigSnapshot};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Used when an app has no per-app entry (shown by `app_config` for apps the
/// user has not protected yet) and for a user without a config file.
pub const DEFAULT_GRACE: Duration = Duration::from_secs(shisa_core::config::DEFAULT_GRACE_SECONDS);
pub const DEFAULT_PROMPT_TIMEOUT: Duration =
    Duration::from_secs(shisa_core::config::DEFAULT_PROMPT_TIMEOUT_SECONDS);
/// Autostart launches count as exempt for this long after the session began
/// (docs/subsystems/launch-gate.md).
pub const AUTOSTART_WINDOW: Duration = Duration::from_secs(30);
/// How far up the process tree the instance check walks.
const MAX_ANCESTORS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grace {
    Timed(Duration),
    UntilLock,
}

impl Grace {
    pub fn is_zero(self) -> bool {
        matches!(self, Grace::Timed(duration) if duration.is_zero())
    }

    pub fn is_until_lock(self) -> bool {
        matches!(self, Grace::UntilLock)
    }

    pub fn as_secs_or(self, fallback: u64) -> u64 {
        match self {
            Grace::Timed(duration) => duration.as_secs(),
            Grace::UntilLock => fallback,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub grace: Grace,
    pub also_unlocked: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AppPolicy {
    pub id: String,
    pub grace: Grace,
    pub autostart: bool,
    /// How long an allowed window may sit unfocused before it is hidden.
    /// Zero turns this off (docs/subsystems/window-management.md).
    pub relock: Duration,
    /// Hide the app's desktop notifications while its windows are hidden.
    /// The session agent applies it (docs/subsystems/window-management.md).
    pub hide_notifications: bool,
    /// Hide the app's desktop notifications regardless of window visibility.
    /// Both flags set is read as Always.
    pub mute_notifications: bool,
    /// Paths from the config, including ones that could not be marked.
    pub paths: Vec<PathBuf>,
    /// The subset of `paths` that was marked at the last load. What the
    /// settings window shows as actually in effect.
    pub effective: Vec<PathBuf>,
    pub files: Vec<FileId>,
}

#[derive(Debug, Clone)]
pub struct UserPolicy {
    pub name: String,
    pub prompt_timeout: Duration,
    /// Grace policy for apps without their own entry, shown by `app_config`
    /// and `grace_until_lock` for apps the user has not protected yet.
    pub global_grace: Grace,
    /// Grant tickets for every other protected app (except apps set to prompt
    /// every time) whenever any protected app authenticates.
    pub unlock_all_on_auth: bool,
    /// Drop the user's tickets when the screen locks (docs/subsystems/launch-gate.md, docs/subsystems/configuration.md).
    pub clear_on_lock: bool,
    /// Clear the current clipboard and Klipper history after a global lock.
    pub clear_clipboard_on_lock: bool,
    /// Stop KDE and GTK from recording recent files and locations.
    pub disable_recent_files: bool,
    pub apps: Vec<AppPolicy>,
}

/// The three notification-hiding choices of one app. Off is stored as both
/// flags false, With windows as `hide_notifications`, and Always as
/// `mute_notifications`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationHidingMode {
    Off,
    WithWindows,
    Always,
}

/// A settings change, authenticated before it is written (docs/subsystems/configuration.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Protected(bool),
    /// Grace period of one app, or of the user when the app id is empty.
    Grace(u64),
    /// Keep tickets valid until locked for one app, or globally when app id is empty.
    GraceUntilLock(bool),
    /// Unlock every other protected app (except zero-grace apps) when any app authenticates.
    UnlockAllOnAuth(bool),
    Autostart(bool),
    Paths(Vec<PathBuf>),
    ClearOnLock(bool),
    ClearClipboardOnLock(bool),
    DisableRecentFiles(bool),
    PromptTimeout(u64),
    /// Unfocus relock delay of one app, zero turns it off.
    Relock(u64),
    /// One app's notification-hiding mode.
    NotificationHiding(NotificationHidingMode),
    DisableNotificationHiding,
}

#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub users: HashMap<u32, UserPolicy>,
}

impl Policy {
    pub fn files(&self) -> HashSet<FileId> {
        let apps = self.users.values().flat_map(|u| &u.apps);
        apps.flat_map(|a| a.files.iter().copied()).collect()
    }

    fn app(&self, uid: u32, id: &str) -> Option<&AppPolicy> {
        self.users.get(&uid)?.apps.iter().find(|a| a.id == id)
    }
}

/// Why an exec request was answered the way it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The file is not a protected path of anyone.
    Unprotected,
    /// The caller's user does not protect this app.
    OtherUser,
    /// The caller already runs the app's own image.
    SelfExec,
    /// The caller descends from a running instance of the app.
    Instance,
    /// A valid ticket covered the launch.
    Ticket,
    /// The session just started and the app allows autostart launches.
    Autostart,
    /// The caller vanished before it could be identified.
    CallerGone,
    /// No ticket. The request has to be authenticated.
    NeedAuth,
}

impl Why {
    pub fn allows(self) -> bool {
        !matches!(self, Why::CallerGone | Why::NeedAuth)
    }
}

/// Answer to one exec request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub why: Why,
    /// Set for [`Why::NeedAuth`]: the user to authenticate and the app to
    /// issue the ticket for.
    pub auth: Option<(u32, String)>,
    /// The caller's user and the app of this user the decision was about,
    /// when it could name one. The activity log shows only the caller's own
    /// launches, so a decision about another user's app carries neither.
    pub uid: Option<u32>,
    pub app: Option<String>,
    /// Set for [`Why::NeedAuth`]: the lock generations at the moment the
    /// request was decided, so a lock that starts before the answer cannot
    /// be mistaken for one that started after the request.
    pub revocation: Option<(u64, u64)>,
    /// Tickets that disappeared while answering this request: a one-shot
    /// ticket consumed by the launch, or an expired ticket found in the
    /// table. The session agent has to be told those apps are locked again.
    pub lost_tickets: Vec<String>,
}

impl Decision {
    fn allow(why: Why) -> Self {
        Decision {
            why,
            auth: None,
            uid: None,
            app: None,
            revocation: None,
            lost_tickets: Vec::new(),
        }
    }

    fn allow_app(uid: u32, app: &str, why: Why) -> Self {
        Decision {
            why,
            auth: None,
            uid: Some(uid),
            app: Some(app.to_string()),
            revocation: None,
            lost_tickets: Vec::new(),
        }
    }

    /// Like [`allow_app`](Self::allow_app) for a caller that already owns the
    /// id, so the hot ticket path does not clone it twice.
    fn allow_app_owned(uid: u32, app: String, why: Why) -> Self {
        Decision {
            why,
            auth: None,
            uid: Some(uid),
            app: Some(app),
            revocation: None,
            lost_tickets: Vec::new(),
        }
    }
}

#[derive(Clone)]
struct Ticket {
    /// `None` means the ticket stays valid until manually locked, cleared on
    /// screen lock, invalidated by a policy change, or dropped on restart.
    expires: Option<Instant>,
    /// Issued with a grace period of 0: covers one launch only.
    one_shot: bool,
}

impl Ticket {
    fn valid_at(&self, now: Instant) -> bool {
        self.expires.is_none_or(|expires| expires > now)
    }

    fn longer_than(&self, other: &Ticket) -> bool {
        match (self.expires, other.expires) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(a), Some(b)) => a >= b,
        }
    }
}

/// What asking for a ticket found.
enum TicketUse {
    None,
    /// A valid ticket covered the launch. `one_shot` means the lookup
    /// consumed it, so the app is locked again.
    Valid {
        one_shot: bool,
    },
    /// A ticket was there but had expired. It is removed and the app is
    /// locked.
    Expired,
}

/// What a successful authentication is for. A held exec is allowed by the
/// event loop right away, while `shisa unlock` needs a ticket for a later
/// launch.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GrantUse {
    ForLater,
    HeldExec,
}

/// One app that protects a file, as stored in the file index. The app is
/// named by its position in `UserPolicy::apps`, so a decision does not need
/// to search the user's app list by id.
#[derive(Clone, Copy, PartialEq, Eq)]
struct AppRef {
    uid: u32,
    app: usize,
}

type AppPaths = (Vec<String>, Vec<String>);

#[derive(Clone, Default)]
pub struct State {
    policy: Policy,
    /// Every marked file and the apps that protect it, so [`decide`]
    /// (Self::decide) does not scan the policy for each exec. Rebuilt by
    /// [`set_policy`](Self::set_policy).
    file_apps: HashMap<FileId, Vec<AppRef>>,
    /// App id to its position in `UserPolicy::apps`, per user.
    app_index: HashMap<u32, HashMap<String, usize>>,
    /// Pre-formatted `(paths, effective)` strings aligned with `UserPolicy::apps`.
    app_paths: HashMap<u32, Vec<AppPaths>>,
    tickets: HashMap<u32, HashMap<String, Ticket>>,
    instances: HashMap<u32, HashMap<String, Vec<ProcId>>>,
    /// Apps whose windows may stay visible. Unlike tickets, this survives the
    /// grace period. A screen lock, a manual `Lock`, or a focus-loss hide
    /// clears it, and an authenticated launch or window activation sets it
    /// (docs/subsystems/window-management.md).
    window_allowed: HashMap<u32, HashSet<String>>,
    /// When the user's graphical session began, for the autostart window.
    session_start: HashMap<u32, Instant>,
    /// Bumped whenever a lock takes this user's tickets and window
    /// permission. A request that was already waiting records the value it
    /// started under and must not commit after a change, or an answer to a
    /// prompt that began before the lock would reopen what the lock closed
    /// (docs/subsystems/authentication.md).
    revocations: HashMap<u32, u64>,
    /// The same for one app, so locking one app does not refuse an
    /// authentication that is waiting for another.
    app_revocations: HashMap<u32, HashMap<String, u64>>,
    /// Settings authorization is process-scoped, independently of whether a
    /// screen lock clears launch tickets. A lock must still refuse a settings
    /// change that began before the desktop changed hands.
    settings_revocations: HashMap<u32, u64>,
}

impl State {
    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// Replace the policy and forget state of apps that are no longer in it.
    pub fn set_policy(&mut self, policy: Policy) {
        let _ = self.install_policy(policy);
    }

    /// Replace the policy and return tickets removed because the app's
    /// effective grace period changed.
    pub fn install_policy(&mut self, policy: Policy) -> Vec<(u32, String)> {
        let previous = std::mem::replace(&mut self.policy, policy);
        self.rebuild_indexes();
        let policy = &self.policy;
        let mut revoked = Vec::new();
        self.tickets.retain(|uid, apps| {
            apps.retain(|id, _| {
                let Some(app) = policy.app(*uid, id) else {
                    return false;
                };
                if previous
                    .app(*uid, id)
                    .is_some_and(|old| old.grace == app.grace)
                {
                    return true;
                }
                revoked.push((*uid, id.clone()));
                false
            });
            !apps.is_empty()
        });
        self.instances.retain(|uid, apps| {
            apps.retain(|id, _| policy.app(*uid, id).is_some());
            !apps.is_empty()
        });
        // An app the user stopped protecting must not keep its windows
        // hidden or its window permission.
        self.window_allowed.retain(|uid, apps| {
            apps.retain(|app| policy.app(*uid, app).is_some());
            !apps.is_empty()
        });
        revoked
    }

    /// Build the file, app-id and path-string indexes from the installed policy.
    fn rebuild_indexes(&mut self) {
        let mut file_apps: HashMap<FileId, Vec<AppRef>> = HashMap::new();
        let mut app_index: HashMap<u32, HashMap<String, usize>> =
            HashMap::with_capacity(self.policy.users.len());
        let mut app_paths: HashMap<u32, Vec<AppPaths>> =
            HashMap::with_capacity(self.policy.users.len());
        for (&uid, user) in &self.policy.users {
            let mut index = HashMap::with_capacity(user.apps.len());
            let mut formatted = Vec::with_capacity(user.apps.len());
            for (app, entry) in user.apps.iter().enumerate() {
                index.insert(entry.id.clone(), app);
                formatted.push((
                    entry
                        .paths
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect(),
                    entry
                        .effective
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect(),
                ));
                for &file in &entry.files {
                    let refs = file_apps.entry(file).or_default();
                    // A path list can name the same inode twice. Keep one
                    // entry per app, as the old per-app scan did.
                    let app = AppRef { uid, app };
                    if refs.last() != Some(&app) {
                        refs.push(app);
                    }
                }
            }
            app_index.insert(uid, index);
            app_paths.insert(uid, formatted);
        }
        self.file_apps = file_apps;
        self.app_index = app_index;
        self.app_paths = app_paths;
    }

    /// The app entry an index value points at. The two are rebuilt together
    /// and the policy cannot change in between.
    fn app_ref(&self, app: AppRef) -> &AppPolicy {
        &self.policy.users[&app.uid].apps[app.app]
    }

    /// The lock generations a request started under: the user's lock, and
    /// the lock of this app. A request compares these with the current
    /// values before it commits.
    pub fn revocation(&self, uid: u32, app: &str) -> (u64, u64) {
        (
            self.revocations.get(&uid).copied().unwrap_or(0),
            self.app_revocations
                .get(&uid)
                .and_then(|apps| apps.get(app))
                .copied()
                .unwrap_or(0),
        )
    }

    pub fn settings_revocation(&self, uid: u32) -> u64 {
        self.settings_revocations.get(&uid).copied().unwrap_or(0)
    }

    pub fn invalidate_settings(&mut self, uid: u32) {
        *self.settings_revocations.entry(uid).or_insert(0) += 1;
    }

    /// Name and wait limit of a user that has a policy.
    pub fn prompt_timeout(&self, uid: u32) -> Option<Duration> {
        self.policy.users.get(&uid).map(|u| u.prompt_timeout)
    }

    pub fn is_protected(&self, uid: u32, app: &str) -> bool {
        self.app_index
            .get(&uid)
            .is_some_and(|apps| apps.contains_key(app))
    }

    /// Apps whose windows are allowed to show. This is not the ticket set:
    /// a ticket expiring only means the next launch needs authentication,
    /// while an open window stays usable until a lock or a focus-loss hide.
    pub fn window_allowed(&self, uid: u32) -> Vec<String> {
        self.window_allowed
            .get(&uid)
            .map(|apps| apps.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn is_window_allowed(&self, uid: u32, app: &str) -> bool {
        self.window_allowed
            .get(&uid)
            .is_some_and(|apps| apps.contains(app))
    }

    /// Let this app's windows show until the next lock.
    pub fn allow_window(&mut self, uid: u32, app: &str) {
        if self.is_protected(uid, app) {
            self.window_allowed
                .entry(uid)
                .or_default()
                .insert(app.to_string());
        }
    }

    /// What `ListApps` reports for one user.
    /// App id, ticket state, configured paths and the paths actually marked.
    pub fn list_apps(&self, uid: u32, now: Instant) -> Vec<AppStatus> {
        let Some(user) = self.policy.users.get(&uid) else {
            return Vec::new();
        };
        let tickets = self.tickets.get(&uid);
        let formatted = self.app_paths.get(&uid);
        user.apps
            .iter()
            .enumerate()
            .map(|(idx, a)| {
                let unlocked = tickets
                    .and_then(|apps| apps.get(&a.id))
                    .is_some_and(|t| t.valid_at(now));
                let (configured_paths, effective_paths) =
                    match formatted.and_then(|list| list.get(idx)) {
                        Some((paths, effective)) => (paths.clone(), effective.clone()),
                        None => (
                            a.paths.iter().map(|p| p.display().to_string()).collect(),
                            a.effective
                                .iter()
                                .map(|p| p.display().to_string())
                                .collect(),
                        ),
                    };
                AppStatus {
                    id: a.id.clone(),
                    unlocked,
                    configured_paths,
                    effective_paths,
                }
            })
            .collect()
    }

    /// Global settings snapshot for `GetGlobalConfig` (`a{sv}`).
    pub fn global_config_snapshot(&self, uid: u32) -> GlobalConfigSnapshot {
        let (grace_seconds, clear_on_screen_lock, prompt_timeout_seconds) = self.global_config(uid);
        GlobalConfigSnapshot {
            grace_seconds,
            grace_until_lock: self.grace_until_lock(uid, ""),
            clear_on_screen_lock,
            prompt_timeout_seconds,
            unlock_all_on_auth: self.unlock_all_on_auth(uid),
            clear_clipboard_on_lock: self.clear_clipboard_on_lock(uid),
            disable_recent_files: self.disable_recent_files(uid),
        }
    }

    /// Effective per-app settings snapshot for `GetAppConfig` (`a{sv}`).
    pub fn app_config_snapshot(&self, uid: u32, app: &str) -> AppConfigSnapshot {
        let (grace_seconds, autostart, protected, relock_after_unfocus_seconds) =
            self.app_config(uid, app);
        let notification_hiding = self
            .policy
            .users
            .get(&uid)
            .and_then(|user| {
                self.app_index
                    .get(&uid)
                    .and_then(|apps| apps.get(app))
                    .map(|&index| &user.apps[index])
            })
            .map(|entry| {
                if entry.mute_notifications {
                    "always"
                } else if entry.hide_notifications {
                    "with_windows"
                } else {
                    "off"
                }
            })
            .unwrap_or("off")
            .to_string();
        AppConfigSnapshot {
            grace_seconds,
            grace_until_lock: self.grace_until_lock(uid, app),
            autostart,
            protected,
            relock_after_unfocus_seconds,
            notification_hiding,
        }
    }

    /// Atomic snapshot for the session agent (`GetAgentSnapshot`).
    pub fn agent_snapshot(&self, uid: u32, now: Instant) -> AgentSnapshot {
        let protected_apps = self
            .policy
            .users
            .get(&uid)
            .into_iter()
            .flat_map(|user| &user.apps)
            .map(|app| app.id.clone())
            .collect();
        AgentSnapshot {
            protected_apps,
            window_allowed: self.window_allowed(uid),
            relock_seconds: self.relock_seconds(uid),
            notification_hiding: self.notification_hiding(uid),
            clear_clipboard_on_lock: self.clear_clipboard_on_lock(uid),
            disable_recent_files: self.disable_recent_files(uid),
            next_ticket_expiry_ms: self.next_ticket_expiry_ms(uid, now),
        }
    }

    /// Milliseconds until the user's earliest timed ticket expires, or `-1`
    /// when no timed ticket is valid at `now`.
    pub fn next_ticket_expiry_ms(&self, uid: u32, now: Instant) -> i64 {
        let earliest = self
            .tickets
            .get(&uid)
            .into_iter()
            .flat_map(|apps| apps.values())
            .filter(|ticket| ticket.valid_at(now))
            .filter_map(|ticket| ticket.expires)
            .min();
        match earliest {
            Some(expires) => expires
                .saturating_duration_since(now)
                .as_millis()
                .clamp(1, i64::MAX as u128) as i64,
            None => -1,
        }
    }

    /// Grace period, autostart flag, protection state and unfocus relock
    /// delay for the settings UI.
    pub fn app_config(&self, uid: u32, app: &str) -> (u64, bool, bool, u64) {
        // A user without a config file still gets the defaults the first
        // authentication runs on, otherwise the settings window would claim a
        // grace period of zero.
        let Some(user) = self.policy.users.get(&uid) else {
            return (DEFAULT_GRACE.as_secs(), false, false, 0);
        };
        match self.app_index.get(&uid).and_then(|apps| apps.get(app)) {
            Some(&index) => {
                let entry = &user.apps[index];
                (
                    entry.grace.as_secs_or(DEFAULT_GRACE.as_secs()),
                    entry.autostart,
                    true,
                    entry.relock.as_secs(),
                )
            }
            None => (
                user.global_grace.as_secs_or(DEFAULT_GRACE.as_secs()),
                false,
                false,
                0,
            ),
        }
    }

    /// Whether the effective grace policy for `app` (or the global default
    /// when `app` is empty) keeps tickets valid until locked.
    pub fn grace_until_lock(&self, uid: u32, app: &str) -> bool {
        let Some(user) = self.policy.users.get(&uid) else {
            return false;
        };
        if app.is_empty() {
            return user.global_grace.is_until_lock();
        }
        match self.app_index.get(&uid).and_then(|apps| apps.get(app)) {
            Some(&index) => user.apps[index].grace.is_until_lock(),
            None => user.global_grace.is_until_lock(),
        }
    }

    /// Whether authenticating any protected app also grants tickets for every
    /// other protected app whose grace period is non-zero.
    pub fn unlock_all_on_auth(&self, uid: u32) -> bool {
        self.policy
            .users
            .get(&uid)
            .is_some_and(|user| user.unlock_all_on_auth)
    }

    /// Whether authenticating `app` for `uid` would also issue tickets for at
    /// least one other protected app.
    pub fn would_unlock_others(&self, uid: u32, app: &str) -> bool {
        self.policy.users.get(&uid).is_some_and(|user| {
            user.unlock_all_on_auth
                && user
                    .apps
                    .iter()
                    .any(|other| other.id != app && !other.grace.is_zero())
        })
    }

    /// Per-app unfocus relock delays the window layer has to track. Apps
    /// with the feature off are left out.
    pub fn relock_seconds(&self, uid: u32) -> Vec<(String, u64)> {
        let Some(user) = self.policy.users.get(&uid) else {
            return Vec::new();
        };
        user.apps
            .iter()
            .filter(|a| !a.relock.is_zero())
            .map(|a| (a.id.clone(), a.relock.as_secs()))
            .collect()
    }

    /// Apps whose notifications the window layer hides, with `true` when the
    /// hiding ignores window visibility. Apps with neither flag are omitted.
    /// A hand-edited both-true entry is reported as Always.
    pub fn notification_hiding(&self, uid: u32) -> Vec<(String, bool)> {
        let Some(user) = self.policy.users.get(&uid) else {
            return Vec::new();
        };
        user.apps
            .iter()
            .filter(|a| a.hide_notifications || a.mute_notifications)
            .map(|a| (a.id.clone(), a.mute_notifications))
            .collect()
    }

    /// The user's global settings for the settings window: grace period,
    /// whether the screen lock drops tickets, and the wait limit. A user
    /// without a config file gets the defaults the first authentication runs
    /// on.
    pub fn global_config(&self, uid: u32) -> (u64, bool, u64) {
        let Some(user) = self.policy.users.get(&uid) else {
            return (
                DEFAULT_GRACE.as_secs(),
                true,
                DEFAULT_PROMPT_TIMEOUT.as_secs(),
            );
        };
        (
            user.global_grace.as_secs_or(DEFAULT_GRACE.as_secs()),
            user.clear_on_lock,
            user.prompt_timeout.as_secs(),
        )
    }

    /// Whether a global lock clears the clipboard. A user without a config
    /// file gets the off default.
    pub fn clear_clipboard_on_lock(&self, uid: u32) -> bool {
        self.policy
            .users
            .get(&uid)
            .is_some_and(|user| user.clear_clipboard_on_lock)
    }

    /// Whether recent files and locations recording is disabled. A user
    /// without a config file gets the off default.
    pub fn disable_recent_files(&self, uid: u32) -> bool {
        self.policy
            .users
            .get(&uid)
            .is_some_and(|user| user.disable_recent_files)
    }

    pub fn set_session_start(&mut self, uid: u32, start: Instant) {
        self.session_start.insert(uid, start);
    }

    pub fn session_start(&self, uid: u32) -> Option<Instant> {
        self.session_start.get(&uid).copied()
    }

    /// Drop one app's ticket without touching its window permission. A
    /// changed grace period applies to the next launch, and must not hide a
    /// window that is still in use (docs/subsystems/configuration.md).
    pub fn drop_ticket(&mut self, uid: u32, app: &str) -> bool {
        let Some(apps) = self.tickets.get_mut(&uid) else {
            return false;
        };
        let removed = apps.remove(app).is_some();
        let empty = apps.is_empty();
        if empty {
            self.tickets.remove(&uid);
        }
        removed
    }

    /// Drop one app's ticket and window permission. Returns the app id when
    /// either was there.
    pub fn lock_app(&mut self, uid: u32, app: &str) -> Option<String> {
        // Bump even when nothing is committed: a held launch or a settings
        // change for this app may be waiting with an older generation. Only
        // an app in the policy gets an entry, so a caller cannot grow the
        // map with ids that protect nothing.
        if self.is_protected(uid, app) {
            *self
                .app_revocations
                .entry(uid)
                .or_default()
                .entry(app.to_string())
                .or_insert(0) += 1;
        }
        let ticket = self.drop_ticket(uid, app);
        let window = self
            .window_allowed
            .get_mut(&uid)
            .is_some_and(|apps| apps.remove(app));
        if self
            .window_allowed
            .get(&uid)
            .is_some_and(|apps| apps.is_empty())
        {
            self.window_allowed.remove(&uid);
        }
        (ticket || window).then(|| app.to_string())
    }

    /// Drop one app's window permission but keep its ticket. The focus-loss
    /// timer uses this so that hiding a window does not end the grace period
    /// (docs/subsystems/window-management.md).
    pub fn hide_app(&mut self, uid: u32, app: &str) -> Option<String> {
        let hidden = self
            .window_allowed
            .get_mut(&uid)
            .is_some_and(|apps| apps.remove(app));
        if self
            .window_allowed
            .get(&uid)
            .is_some_and(|apps| apps.is_empty())
        {
            self.window_allowed.remove(&uid);
        }
        hidden.then(|| app.to_string())
    }

    /// Restore a hidden app's window permission while its ticket is valid.
    /// False means the ticket is gone or expired, so the caller has to
    /// authenticate before showing the window.
    pub fn unhide_app(&mut self, uid: u32, app: &str, now: Instant) -> bool {
        if !self.has_ticket(uid, app, now) {
            return false;
        }
        self.allow_window(uid, app);
        true
    }

    /// The screen of this user locked. Drops the tickets unless the user
    /// turned `clear_on_screen_lock` off. Returns the apps that had one.
    pub fn screen_locked(&mut self, uid: u32) -> Vec<String> {
        self.invalidate_settings(uid);
        if self
            .policy
            .users
            .get(&uid)
            .is_some_and(|u| !u.clear_on_lock)
        {
            return Vec::new();
        }
        self.clear_tickets(uid)
    }

    /// Drop every ticket and window permission of a user. Returns the apps
    /// that had either.
    pub fn clear_tickets(&mut self, uid: u32) -> Vec<String> {
        // A lock is a revocation even when there is nothing committed yet.
        // A prompt that started before it must not reopen the app later.
        *self.revocations.entry(uid).or_insert(0) += 1;
        let mut cleared: Vec<String> = self
            .tickets
            .remove(&uid)
            .map(|apps| apps.into_keys().collect())
            .unwrap_or_default();
        // A window can be allowed after its ticket was used up. It still has
        // to disappear when the user locks.
        for app in self.window_allowed.remove(&uid).unwrap_or_default() {
            if !cleared.contains(&app) {
                cleared.push(app);
            }
        }
        cleared
    }

    /// Answer an exec request for `file` made by process `pid` (docs/subsystems/launch-gate.md).
    pub fn decide(&mut self, procs: &impl Procs, file: FileId, pid: i32, now: Instant) -> Decision {
        let Some(protecting) = self.file_apps.get(&file) else {
            return Decision::allow(Why::Unprotected);
        };
        let Some(uid) = procs.uid(pid) else {
            return Decision::allow(Why::CallerGone);
        };
        // Several apps of one user may share a protected path (docs/subsystems/launch-gate.md).
        // They cannot be told apart at exec time, so any of them may allow.
        // Copy the refs into an inline list so the index borrow ends before
        // instances and tickets are touched. A policy that shares one path
        // between more than a handful of apps falls back to the heap.
        const INLINE: usize = 4;
        let count = protecting.iter().filter(|app| app.uid == uid).count();
        let mut inline = [AppRef { uid: 0, app: 0 }; INLINE];
        let mut spill = Vec::new();
        let apps: &[AppRef] = if count <= INLINE {
            let mut n = 0;
            for app in protecting.iter().filter(|app| app.uid == uid) {
                inline[n] = *app;
                n += 1;
            }
            &inline[..n]
        } else {
            spill.extend(protecting.iter().filter(|app| app.uid == uid).copied());
            &spill
        };
        if apps.is_empty() {
            return Decision::allow(Why::OtherUser);
        }
        // Every file of every app is in the index, so the self-exec check
        // does not scan 64 file lists per app.
        if let Some(exe) = procs.exe(pid)
            && let Some(exe_apps) = self.file_apps.get(&exe)
            && let Some(app) = apps.iter().find(|app| exe_apps.contains(app))
        {
            return Decision::allow_app(uid, &self.app_ref(*app).id, Why::SelfExec);
        }
        let chain = ancestors(procs, pid);
        for app in apps {
            let id = &self.policy.users[&uid].apps[app.app].id;
            let Some(list) = self
                .instances
                .get_mut(&uid)
                .and_then(|apps| apps.get_mut(id))
            else {
                continue;
            };
            list.retain(|i| alive(procs, i));
            if list.iter().any(|i| chain.contains(i)) {
                return Decision::allow_app(uid, id, Why::Instance);
            }
        }
        let mut lost = Vec::new();
        for app in apps {
            let app = *app;
            let id = &self.policy.users[&uid].apps[app.app].id;
            match take_ticket(&mut self.tickets, uid, id, now) {
                TicketUse::Valid { one_shot } => {
                    let lost_id = one_shot.then(|| id.clone());
                    let id = id.clone();
                    self.remember_instance(uid, &id, chain.first());
                    // A ticket still authorizes the launch, so the app's
                    // window may show even if focus-loss hiding removed that
                    // permission while the ticket survived
                    // (docs/subsystems/window-management.md).
                    self.allow_window(uid, &id);
                    let mut decision = Decision::allow_app_owned(uid, id, Why::Ticket);
                    if let Some(id) = lost_id {
                        lost.push(id);
                    }
                    decision.lost_tickets = lost;
                    return decision;
                }
                TicketUse::Expired => lost.push(id.clone()),
                TicketUse::None => {}
            }
        }
        let mut decision = if let Some(app) = self.autostart_app(uid, apps, procs, pid, now) {
            let id = self.app_ref(app).id.clone();
            self.remember_instance(uid, &id, chain.first());
            // The policy lets this launch through without a box, so its
            // window may show too.
            self.allow_window(uid, &id);
            Decision::allow_app_owned(uid, id, Why::Autostart)
        } else {
            let first = self.app_ref(apps[0]);
            let id = first.id.clone();
            let revocation = self.revocation(uid, &first.id);
            Decision {
                why: Why::NeedAuth,
                auth: Some((uid, id.clone())),
                uid: Some(uid),
                app: Some(id),
                revocation: Some(revocation),
                lost_tickets: Vec::new(),
            }
        };
        decision.lost_tickets = lost;
        decision
    }

    /// The app whose autostart unit launched this process, if any. See docs/subsystems/launch-gate.md.
    /// The unit name can be forged by the same user, which the settings
    /// UI has to say. Several apps can share a protected path, so the unit
    /// name, not the first app in the list, decides which instance is
    /// registered.
    fn autostart_app(
        &self,
        uid: u32,
        apps: &[AppRef],
        procs: &impl Procs,
        pid: i32,
        now: Instant,
    ) -> Option<AppRef> {
        let start = self.session_start.get(&uid)?;
        if now.saturating_duration_since(*start) >= AUTOSTART_WINDOW {
            return None;
        }
        let cgroup = procs.cgroup(pid)?;
        apps.iter().copied().find(|app| {
            let entry = self.app_ref(*app);
            entry.autostart && autostart_unit_matches(&cgroup, &entry.id)
        })
    }

    fn remember_instance(&mut self, uid: u32, app: &str, me: Option<&ProcId>) {
        let Some(me) = me else {
            return;
        };
        let apps = self.instances.entry(uid).or_default();
        if let Some(list) = apps.get_mut(app) {
            if !list.contains(me) {
                list.push(*me);
            }
        } else {
            apps.insert(app.to_string(), vec![*me]);
        }
    }

    /// Register the process that was just allowed to start as an instance.
    /// Its descendants count as the app while it is alive (docs/subsystems/launch-gate.md).
    pub fn register_instance(&mut self, uid: u32, app: &str, pid: i32, procs: &impl Procs) {
        // An authentication answer can arrive after the app left the policy.
        // The grant is a no-op then, and the answer must not carry an
        // instance over from before the reload.
        if !self.is_protected(uid, app) {
            return;
        }
        if let Some((_, start)) = procs.stat(pid) {
            let me = ProcId { pid, start };
            self.remember_instance(uid, app, Some(&me));
        }
    }

    /// Whether the app has an admitted instance that is still alive. A
    /// refused second launch must not stop a sandbox that is serving it.
    pub fn instance_alive(&self, uid: u32, app: &str, procs: &impl Procs) -> bool {
        self.instances
            .get(&uid)
            .and_then(|apps| apps.get(app))
            .is_some_and(|list| list.iter().any(|instance| alive(procs, instance)))
    }

    /// Issue a ticket after a successful authentication. The grace period
    /// counts from now (docs/subsystems/launch-gate.md). Only an app the user protects has a
    /// ticket: a policy reload between the request and the answer drops it
    /// here instead of leaving one for an app that is no longer listed.
    pub fn grant(&mut self, uid: u32, app: &str, now: Instant) -> Option<Grant> {
        self.grant_with(uid, app, now, GrantUse::ForLater)
    }

    /// A held exec was authenticated. For a zero grace period no ticket is
    /// stored: the event loop allows the waiting exec itself, and a one-shot
    /// ticket left in the table would let a second launch slip through
    /// (docs/subsystems/launch-gate.md).
    pub fn grant_for_held_exec(&mut self, uid: u32, app: &str, now: Instant) -> Option<Grant> {
        self.grant_with(uid, app, now, GrantUse::HeldExec)
    }

    fn grant_with(
        &mut self,
        uid: u32,
        app: &str,
        now: Instant,
        use_case: GrantUse,
    ) -> Option<Grant> {
        let (grace, wait, siblings) = {
            let user = self.policy.users.get(&uid)?;
            let index = *self.app_index.get(&uid)?.get(app)?;
            let entry = user.apps.get(index)?;
            let siblings: Vec<(String, Grace)> = if user.unlock_all_on_auth {
                user.apps
                    .iter()
                    .filter(|other| other.id != app && !other.grace.is_zero())
                    .map(|other| (other.id.clone(), other.grace))
                    .collect()
            } else {
                Vec::new()
            };
            (entry.grace, user.prompt_timeout, siblings)
        };
        let ticket = match grace {
            Grace::UntilLock => Some(Ticket {
                expires: None,
                one_shot: false,
            }),
            Grace::Timed(duration) if duration.is_zero() => match use_case {
                // `shisa unlock` has nothing waiting, so the ticket stays
                // valid for one wait limit and is consumed by the first
                // launch.
                GrantUse::ForLater => Some(Ticket {
                    expires: Some(now + wait),
                    one_shot: true,
                }),
                // The exec that waited for this authentication is allowed by
                // the event loop. A second launch must ask again.
                GrantUse::HeldExec => None,
            },
            Grace::Timed(duration) => Some(Ticket {
                expires: Some(now + duration),
                one_shot: false,
            }),
        };
        if let Some(ticket) = ticket {
            self.tickets
                .entry(uid)
                .or_default()
                .insert(app.to_string(), ticket);
        }
        // The authentication was for this app, so its windows may show even
        // after a zero-grace ticket is used up. Sibling apps unlocked via
        // `unlock_all_on_auth` receive tickets only so hidden windows stay
        // concealed until the user launches or restores them.
        self.allow_window(uid, app);
        let mut also_unlocked = Vec::with_capacity(siblings.len());
        if !siblings.is_empty() {
            let user_tickets = self.tickets.entry(uid).or_default();
            for (sibling_id, sibling_grace) in siblings {
                let next = match sibling_grace {
                    Grace::UntilLock => Ticket {
                        expires: None,
                        one_shot: false,
                    },
                    Grace::Timed(duration) => Ticket {
                        expires: Some(now + duration),
                        one_shot: false,
                    },
                };
                let existing = user_tickets.get(&sibling_id);
                let was_valid = existing.is_some_and(|ticket| ticket.valid_at(now));
                let replace =
                    existing.is_none_or(|ticket| ticket.one_shot || !ticket.longer_than(&next));
                if replace {
                    user_tickets.insert(sibling_id.clone(), next);
                }
                if !was_valid {
                    also_unlocked.push(sibling_id);
                }
            }
        }
        Some(Grant {
            grace,
            also_unlocked,
        })
    }

    pub fn has_ticket(&self, uid: u32, app: &str, now: Instant) -> bool {
        self.tickets
            .get(&uid)
            .and_then(|apps| apps.get(app))
            .is_some_and(|t| t.valid_at(now))
    }

    /// Raw ticket state for the refinement test in `model/`. Not part of the
    /// daemon interface. `None` as the expiry means `Grace::UntilLock`.
    #[cfg(feature = "model")]
    pub fn model_ticket(&self, uid: u32, app: &str) -> Option<(Option<Instant>, bool)> {
        self.tickets
            .get(&uid)
            .and_then(|apps| apps.get(app))
            .map(|ticket| (ticket.expires, ticket.one_shot))
    }

    /// Raw instance identities for the refinement test in `model/`. Not part
    /// of the daemon interface.
    #[cfg(feature = "model")]
    pub fn model_instances(&self, uid: u32, app: &str) -> Vec<(i32, u64)> {
        self.instances
            .get(&uid)
            .and_then(|apps| apps.get(app))
            .map(|list| {
                list.iter()
                    .map(|instance| (instance.pid, instance.start))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Drop expired tickets and instances whose process has exited. Returns
    /// the apps whose ticket expired, so the event loop can tell their
    /// session agent.
    pub fn prune(&mut self, procs: &impl Procs, now: Instant) -> Vec<(u32, String)> {
        let mut expired = Vec::new();
        self.tickets.retain(|uid, apps| {
            apps.retain(|app, ticket| {
                if ticket.valid_at(now) {
                    true
                } else {
                    expired.push((*uid, app.clone()));
                    false
                }
            });
            !apps.is_empty()
        });
        self.instances.retain(|_, apps| {
            apps.retain(|_, list| {
                list.retain(|i| alive(procs, i));
                !list.is_empty()
            });
            !apps.is_empty()
        });
        expired
    }
}

/// Consume a matching ticket. A free function over the ticket map so the
/// caller can hold an app id borrowed from the policy at the same time.
fn take_ticket(
    tickets: &mut HashMap<u32, HashMap<String, Ticket>>,
    uid: u32,
    app: &str,
    now: Instant,
) -> TicketUse {
    let Some(apps) = tickets.get_mut(&uid) else {
        return TicketUse::None;
    };
    match apps.get(app) {
        Some(t) if t.valid_at(now) => {
            let one_shot = t.one_shot;
            if one_shot {
                apps.remove(app);
            }
            TicketUse::Valid { one_shot }
        }
        Some(_) => {
            apps.remove(app);
            TicketUse::Expired
        }
        None => TicketUse::None,
    }
}

/// Whether `cgroup` ends in the autostart unit of `id`. The escaped unit
/// name is built into a stack buffer, so the common decision path does not
/// allocate for it.
fn autostart_unit_matches(cgroup: &str, id: &str) -> bool {
    const SUFFIX: &[u8] = b"/app-";
    let Some(unit) = cgroup.strip_suffix("@autostart.service") else {
        return false;
    };
    let mut expected = [0u8; 512];
    expected[..SUFFIX.len()].copy_from_slice(SUFFIX);
    let Some(len) = escape_unit_into(id, &mut expected[SUFFIX.len()..]) else {
        return cgroup.ends_with(&format!("/app-{}@autostart.service", unit_name_escape(id)));
    };
    unit.as_bytes().ends_with(&expected[..SUFFIX.len() + len])
}

/// systemd's escape rules for a unit name segment, written into `out`.
/// Returns `None` when the buffer is too small.
fn escape_unit_into(id: &str, out: &mut [u8]) -> Option<usize> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut len = 0;
    for (i, b) in id.bytes().enumerate() {
        let plain = b.is_ascii_alphanumeric() || matches!(b, b':' | b'_') || (b == b'.' && i > 0);
        if plain {
            *out.get_mut(len)? = b;
            len += 1;
        } else if b == b'/' {
            *out.get_mut(len)? = b'-';
            len += 1;
        } else {
            let hex = [HEX[usize::from(b >> 4)], HEX[usize::from(b & 0xf)]];
            out.get_mut(len..len + 4)?
                .copy_from_slice(&[b'\\', b'x', hex[0], hex[1]]);
            len += 4;
        }
    }
    Some(len)
}

/// systemd's unit name escaping, which is how a desktop id appears inside
/// `app-<id>@autostart.service`: `firefox-nightly` becomes
/// `firefox\x2dnightly`. Everything but ASCII alphanumerics, ':', '_' and '.'
/// is written as `\xXX`, and so is a leading '.'.
fn unit_name_escape(id: &str) -> String {
    use std::fmt::Write;

    let mut out = String::with_capacity(id.len());
    for (i, b) in id.bytes().enumerate() {
        let plain = b.is_ascii_alphanumeric() || matches!(b, b':' | b'_') || (b == b'.' && i > 0);
        if plain {
            out.push(b as char);
        } else if b == b'/' {
            out.push('-');
        } else {
            let _ = write!(out, "\\x{b:02x}");
        }
    }
    out
}

fn alive(procs: &impl Procs, id: &ProcId) -> bool {
    procs
        .stat(id.pid)
        .is_some_and(|(_, start)| start == id.start)
}

/// The process itself followed by its ancestors, nearest first. Kept on the
/// stack: `decide` runs for every exec and a heap vector would allocate on
/// each one.
struct Chain {
    procs: [ProcId; MAX_ANCESTORS],
    len: usize,
}

impl Chain {
    fn contains(&self, id: &ProcId) -> bool {
        self.procs[..self.len].contains(id)
    }

    fn first(&self) -> Option<&ProcId> {
        (self.len > 0).then(|| &self.procs[0])
    }
}

fn ancestors(procs: &impl Procs, pid: i32) -> Chain {
    let mut chain = Chain {
        procs: [ProcId { pid: 0, start: 0 }; MAX_ANCESTORS],
        len: 0,
    };
    let mut cur = pid;
    while cur > 1 && chain.len < MAX_ANCESTORS {
        let Some((ppid, start)) = procs.stat(cur) else {
            break;
        };
        chain.procs[chain.len] = ProcId { pid: cur, start };
        chain.len += 1;
        cur = ppid;
    }
    chain
}

#[cfg(test)]
mod tests {
    use super::*;

    const UID: u32 = 1000;
    const APP_BIN: FileId = FileId { dev: 1, ino: 10 };
    const APP_ALT: FileId = FileId { dev: 1, ino: 11 };
    const SHARED: FileId = FileId { dev: 1, ino: 20 };
    const SHELL: FileId = FileId { dev: 1, ino: 99 };

    struct Proc {
        uid: u32,
        exe: FileId,
        ppid: i32,
        start: u64,
        cgroup: String,
    }

    #[derive(Default)]
    struct Fake(HashMap<i32, Proc>);

    impl Fake {
        fn add(&mut self, pid: i32, ppid: i32, uid: u32, exe: FileId) {
            let cgroup = format!("0::/user.slice/user-{uid}.slice/session-1.scope");
            self.0.insert(
                pid,
                Proc {
                    uid,
                    exe,
                    ppid,
                    start: pid as u64 * 7,
                    cgroup,
                },
            );
        }
    }

    impl Procs for Fake {
        fn uid(&self, pid: i32) -> Option<u32> {
            self.0.get(&pid).map(|p| p.uid)
        }
        fn exe(&self, pid: i32) -> Option<FileId> {
            self.0.get(&pid).map(|p| p.exe)
        }
        fn stat(&self, pid: i32) -> Option<(i32, u64)> {
            self.0.get(&pid).map(|p| (p.ppid, p.start))
        }
        fn cgroup(&self, pid: i32) -> Option<String> {
            self.0.get(&pid).map(|p| p.cgroup.clone())
        }
    }

    fn app(id: &str, grace: u64, files: &[FileId]) -> AppPolicy {
        AppPolicy {
            id: id.into(),
            grace: Grace::Timed(Duration::from_secs(grace)),
            autostart: false,
            relock: Duration::ZERO,
            hide_notifications: false,
            mute_notifications: false,
            paths: Vec::new(),
            effective: Vec::new(),
            files: files.to_vec(),
        }
    }

    fn state() -> State {
        let mut autostart = app("auto", 300, &[FileId { dev: 1, ino: 40 }]);
        autostart.autostart = true;
        let user = UserPolicy {
            name: "tester".into(),
            prompt_timeout: Duration::from_secs(60),
            global_grace: Grace::Timed(Duration::from_secs(120)),
            unlock_all_on_auth: false,
            clear_on_lock: true,
            clear_clipboard_on_lock: false,
            disable_recent_files: false,
            apps: vec![
                app("app", 300, &[APP_BIN, APP_ALT]),
                app("once", 0, &[FileId { dev: 1, ino: 30 }]),
                app("twin-a", 300, &[SHARED]),
                app("twin-b", 300, &[SHARED]),
                autostart,
            ],
        };
        let mut s = State::default();
        s.set_policy(Policy {
            users: HashMap::from([(UID, user)]),
        });
        s
    }

    /// pid 100 is the user's shell, pid 200 a child of it about to exec.
    fn procs() -> Fake {
        let mut p = Fake::default();
        p.add(100, 1, UID, SHELL);
        p.add(200, 100, UID, SHELL);
        p
    }

    #[test]
    fn unprotected_file_is_allowed() {
        let mut s = state();
        let d = s.decide(&procs(), FileId { dev: 9, ino: 9 }, 200, Instant::now());
        assert_eq!(d.why, Why::Unprotected);
        assert!(d.why.allows());
        assert_eq!(d.auth, None);
    }

    #[test]
    fn other_users_are_not_affected() {
        let mut s = state();
        let mut p = procs();
        p.add(300, 1, 0, SHELL);
        p.add(301, 1, 1001, SHELL);
        assert_eq!(
            s.decide(&p, APP_BIN, 300, Instant::now()).why,
            Why::OtherUser
        );
        assert_eq!(
            s.decide(&p, APP_BIN, 301, Instant::now()).why,
            Why::OtherUser
        );
    }

    #[test]
    fn denied_without_ticket_and_the_app_is_named() {
        let mut s = state();
        let d = s.decide(&procs(), APP_BIN, 200, Instant::now());
        assert_eq!(d.why, Why::NeedAuth);
        assert!(!d.why.allows());
        assert_eq!(d.auth, Some((UID, "app".to_string())));
    }

    #[test]
    fn a_pending_exec_records_the_lock_generation() {
        let mut s = state();
        let d = s.decide(&procs(), APP_BIN, 200, Instant::now());
        assert_eq!(d.revocation, Some(s.revocation(UID, "app")));
        // A lock after the decision changes the generation, so the answer
        // that was already on its way is refused.
        s.clear_tickets(UID);
        assert_ne!(d.revocation, Some(s.revocation(UID, "app")));
    }

    #[test]
    fn vanished_caller_is_denied() {
        let mut s = state();
        let d = s.decide(&procs(), APP_BIN, 555, Instant::now());
        assert_eq!(d.why, Why::CallerGone);
        assert!(!d.why.allows());
        assert_eq!(d.auth, None);
    }

    #[test]
    fn ticket_allows_until_grace_ends() {
        let mut s = state();
        let p = procs();
        let t0 = Instant::now();
        assert_eq!(
            s.grant(UID, "app", t0).map(|g| g.grace),
            Some(Grace::Timed(Duration::from_secs(300)))
        );
        assert!(s.has_ticket(UID, "app", t0));
        let first = s.decide(&p, APP_BIN, 200, t0 + Duration::from_secs(299));
        assert_eq!(first.why, Why::Ticket);
        assert!(first.lost_tickets.is_empty());
        let mut p = p;
        p.add(400, 100, UID, SHELL);
        let expired = s.decide(&p, APP_ALT, 400, t0 + Duration::from_secs(300));
        assert_eq!(expired.why, Why::NeedAuth);
        assert_eq!(expired.lost_tickets, vec!["app".to_string()]);
        assert!(!s.has_ticket(UID, "app", t0 + Duration::from_secs(300)));
    }

    #[test]
    fn has_ticket_expires_at_the_exact_boundary() {
        let mut s = state();
        let t0 = Instant::now();
        assert_eq!(
            s.grant(UID, "app", t0).map(|g| g.grace),
            Some(Grace::Timed(Duration::from_secs(300)))
        );
        assert!(s.has_ticket(UID, "app", t0 + Duration::from_secs(299)));
        // A read must not consume the ticket, so the rejected boundary can be
        // followed by a valid read of the same entry.
        assert!(!s.has_ticket(UID, "app", t0 + Duration::from_secs(300)));
        assert!(s.has_ticket(UID, "app", t0 + Duration::from_secs(299)));
    }

    #[test]
    fn ticket_is_per_app_and_per_user() {
        let mut s = state();
        let t0 = Instant::now();
        s.grant(UID, "app", t0);
        assert_eq!(s.decide(&procs(), SHARED, 200, t0).why, Why::NeedAuth);
        // No policy for the account, or no such app in it: there is nothing
        // an authentication could leave a ticket for.
        assert_eq!(s.grant(1001, "app", t0), None);
        assert_eq!(s.grant(UID, "nope", t0), None);
    }

    #[test]
    fn zero_grace_ticket_covers_one_launch() {
        let mut s = state();
        let mut p = procs();
        p.add(201, 100, UID, SHELL);
        let once = FileId { dev: 1, ino: 30 };
        let t0 = Instant::now();
        assert_eq!(
            s.grant(UID, "once", t0).map(|g| g.grace),
            Some(Grace::Timed(Duration::ZERO))
        );
        let first = s.decide(&p, once, 200, t0);
        assert_eq!(first.why, Why::Ticket);
        assert_eq!(first.lost_tickets, vec!["once".to_string()]);
        let second = s.decide(&p, once, 201, t0);
        assert_eq!(second.why, Why::NeedAuth);
        assert!(second.lost_tickets.is_empty());
        s.grant(UID, "once", t0);
        let late = s.decide(&p, once, 201, t0 + Duration::from_secs(60));
        assert_eq!(late.why, Why::NeedAuth);
        assert_eq!(late.lost_tickets, vec!["once".to_string()]);
    }

    #[test]
    fn a_used_ticket_does_not_hide_an_open_window() {
        let mut s = state();
        let mut p = procs();
        p.add(201, 100, UID, SHELL);
        let once = FileId { dev: 1, ino: 30 };
        let t0 = Instant::now();
        assert_eq!(
            s.grant(UID, "once", t0).map(|g| g.grace),
            Some(Grace::Timed(Duration::ZERO))
        );
        assert!(s.is_window_allowed(UID, "once"));
        let first = s.decide(&p, once, 201, t0);
        assert_eq!(first.why, Why::Ticket);
        assert!(!s.has_ticket(UID, "once", t0));
        // The launch used up the ticket. The window is still in use, so it
        // stays visible through the grace period and the ticket sweep.
        assert!(s.is_window_allowed(UID, "once"));
        s.prune(&p, t0 + Duration::from_secs(3600));
        assert!(s.is_window_allowed(UID, "once"));
    }

    #[test]
    fn a_lock_drops_a_window_permission_without_a_ticket() {
        let mut s = state();
        s.allow_window(UID, "app");
        assert!(s.lock_app(UID, "app").is_some());
        assert!(!s.is_window_allowed(UID, "app"));
        assert!(s.lock_app(UID, "app").is_none());
    }

    #[test]
    fn hiding_keeps_the_ticket_and_unhiding_restores_the_window() {
        let mut s = state();
        let t0 = Instant::now();
        assert_eq!(
            s.grant(UID, "app", t0).map(|g| g.grace),
            Some(Grace::Timed(Duration::from_secs(300)))
        );
        assert_eq!(s.hide_app(UID, "app"), Some("app".to_string()));
        assert!(!s.is_window_allowed(UID, "app"));
        // The focus-loss hide is not a lock: the grace period is untouched.
        assert!(s.has_ticket(UID, "app", t0));
        assert!(s.unhide_app(UID, "app", t0));
        assert!(s.is_window_allowed(UID, "app"));
        // Hiding an app that is not allowed changes nothing.
        s.hide_app(UID, "app");
        assert_eq!(s.hide_app(UID, "app"), None);
    }

    #[test]
    fn unhiding_without_a_ticket_asks_for_authentication() {
        let mut s = state();
        let t0 = Instant::now();
        s.allow_window(UID, "app");
        s.hide_app(UID, "app");
        assert!(!s.unhide_app(UID, "app", t0));
        assert!(!s.is_window_allowed(UID, "app"));
        // An expired ticket is no better than none.
        assert_eq!(
            s.grant(UID, "app", t0).map(|g| g.grace),
            Some(Grace::Timed(Duration::from_secs(300)))
        );
        s.hide_app(UID, "app");
        assert!(!s.unhide_app(UID, "app", t0 + Duration::from_secs(301)));
        assert!(!s.is_window_allowed(UID, "app"));
    }

    #[test]
    fn a_ticket_launch_restores_a_focus_loss_hidden_window() {
        let mut s = state();
        let t0 = Instant::now();
        s.grant(UID, "app", t0);
        s.hide_app(UID, "app");
        assert!(!s.is_window_allowed(UID, "app"));
        // The ticket covers the launch, and launching the app again means it
        // should be visible again.
        assert_eq!(s.decide(&procs(), APP_BIN, 200, t0).why, Why::Ticket);
        assert!(s.is_window_allowed(UID, "app"));
    }

    #[test]
    fn clearing_tickets_reports_apps_whose_window_was_allowed() {
        let mut s = state();
        s.allow_window(UID, "app");
        assert_eq!(s.clear_tickets(UID), vec!["app".to_string()]);
        assert!(!s.is_window_allowed(UID, "app"));
    }

    #[test]
    fn the_screen_lock_hides_a_window_even_without_a_ticket() {
        let mut s = state();
        s.allow_window(UID, "app");
        assert_eq!(s.screen_locked(UID), vec!["app".to_string()]);
        assert!(!s.is_window_allowed(UID, "app"));
    }

    #[test]
    fn unprotecting_an_app_drops_its_window_permission() {
        let mut s = state();
        s.allow_window(UID, "app");
        let mut policy = s.policy().clone();
        policy
            .users
            .get_mut(&UID)
            .unwrap()
            .apps
            .retain(|a| a.id != "app");
        s.set_policy(policy);
        assert!(!s.is_window_allowed(UID, "app"));
    }

    #[test]
    fn prune_reports_expired_tickets() {
        let mut s = state();
        let p = procs();
        let t0 = Instant::now();
        s.grant(UID, "app", t0);
        s.grant(UID, "twin-a", t0);
        let expired = s.prune(&p, t0 + Duration::from_secs(301));
        let mut apps: Vec<&str> = expired
            .iter()
            .map(|(uid, app)| {
                assert_eq!(*uid, UID);
                app.as_str()
            })
            .collect();
        apps.sort();
        assert_eq!(apps, vec!["app", "twin-a"]);
        assert!(s.tickets.is_empty());
    }

    #[test]
    fn prune_keeps_tickets_until_their_expiry() {
        let mut s = state();
        let p = procs();
        let t0 = Instant::now();
        assert_eq!(
            s.grant(UID, "app", t0).map(|g| g.grace),
            Some(Grace::Timed(Duration::from_secs(300)))
        );

        // The housekeeping sweep before expiry keeps the ticket.
        assert!(s.prune(&p, t0 + Duration::from_secs(299)).is_empty());
        assert!(s.has_ticket(UID, "app", t0 + Duration::from_secs(299)));

        // At expiry it is removed and reported.
        assert_eq!(
            s.prune(&p, t0 + Duration::from_secs(300)),
            vec![(UID, "app".to_string())]
        );
        assert!(!s.has_ticket(UID, "app", t0 + Duration::from_secs(300)));
    }

    #[test]
    fn running_app_may_exec_itself_without_ticket() {
        let mut s = state();
        let mut p = procs();
        p.add(500, 1, UID, APP_BIN);
        assert_eq!(
            s.decide(&p, APP_ALT, 500, Instant::now()).why,
            Why::SelfExec
        );
        assert_eq!(s.decide(&p, SHARED, 500, Instant::now()).why, Why::NeedAuth);
    }

    #[test]
    fn descendants_of_an_instance_are_allowed_after_ticket_expiry() {
        let mut s = state();
        let mut p = procs();
        let t0 = Instant::now();
        s.grant(UID, "app", t0);
        assert_eq!(s.decide(&p, APP_BIN, 200, t0).why, Why::Ticket);
        p.add(210, 200, UID, SHELL);
        p.add(211, 210, UID, SHELL);
        let late = t0 + Duration::from_secs(900);
        assert_eq!(s.decide(&p, APP_BIN, 211, late).why, Why::Instance);
        p.add(220, 100, UID, SHELL);
        assert_eq!(s.decide(&p, APP_BIN, 220, late).why, Why::NeedAuth);
    }

    #[test]
    fn instance_ends_with_its_process_and_pid_reuse_does_not_revive_it() {
        let mut s = state();
        let mut p = procs();
        let t0 = Instant::now();
        s.grant(UID, "app", t0);
        assert_eq!(s.decide(&p, APP_BIN, 200, t0).why, Why::Ticket);
        let late = t0 + Duration::from_secs(900);
        p.0.insert(
            200,
            Proc {
                uid: UID,
                exe: SHELL,
                ppid: 100,
                start: 123456,
                cgroup: String::new(),
            },
        );
        p.add(230, 200, UID, SHELL);
        assert_eq!(s.decide(&p, APP_BIN, 230, late).why, Why::NeedAuth);
        s.prune(&p, late);
        assert!(s.instances.is_empty());
        assert!(s.tickets.is_empty());
    }

    #[test]
    fn instance_alive_follows_the_process() {
        let mut s = state();
        let mut p = procs();
        let t0 = Instant::now();
        s.grant(UID, "app", t0);
        assert_eq!(s.decide(&p, APP_BIN, 200, t0).why, Why::Ticket);
        assert!(s.instance_alive(UID, "app", &p));
        assert!(!s.instance_alive(UID, "other", &p));
        // A dead instance is gone even before the periodic prune runs.
        p.0.remove(&200);
        assert!(!s.instance_alive(UID, "app", &p));
    }

    #[test]
    fn apps_sharing_a_path_accept_either_ticket() {
        let mut s = state();
        let t0 = Instant::now();
        s.grant(UID, "twin-b", t0);
        assert_eq!(s.decide(&procs(), SHARED, 200, t0).why, Why::Ticket);
        assert!(
            s.instances
                .get(&UID)
                .is_some_and(|apps| apps.contains_key("twin-b"))
        );
    }

    #[test]
    fn reload_drops_state_of_removed_apps() {
        let mut s = state();
        let p = procs();
        let t0 = Instant::now();
        s.grant(UID, "app", t0);
        s.decide(&p, APP_BIN, 200, t0);
        s.grant(UID, "twin-a", t0);
        let mut policy = s.policy().clone();
        policy
            .users
            .get_mut(&UID)
            .unwrap()
            .apps
            .retain(|a| a.id == "twin-a");
        s.set_policy(policy);
        assert!(!s.is_protected(UID, "app"));
        assert_eq!(s.decide(&p, APP_BIN, 200, t0).why, Why::Unprotected);
        assert_eq!(s.tickets.len(), 1);
        assert!(s.instances.is_empty());
    }

    #[test]
    fn policy_files_returns_every_protected_inode() {
        let mut s = state();
        let mut policy = s.policy().clone();
        policy.users.insert(
            1001,
            UserPolicy {
                name: "other".into(),
                prompt_timeout: Duration::from_secs(60),
                global_grace: Grace::Timed(Duration::from_secs(120)),
                unlock_all_on_auth: false,
                clear_on_lock: true,
                clear_clipboard_on_lock: false,
                disable_recent_files: false,
                apps: vec![app("other", 300, &[FileId { dev: 2, ino: 1 }])],
            },
        );
        s.set_policy(policy);
        assert_eq!(
            s.policy().files(),
            HashSet::from([
                APP_BIN,
                APP_ALT,
                FileId { dev: 1, ino: 30 },
                SHARED,
                FileId { dev: 1, ino: 40 },
                FileId { dev: 2, ino: 1 },
            ])
        );
    }

    #[test]
    fn locking_drops_that_users_tickets_only() {
        let mut s = state();
        let t0 = Instant::now();
        s.grant(UID, "app", t0);
        s.grant(UID, "twin-a", t0);
        let mut cleared = s.clear_tickets(UID);
        cleared.sort();
        assert_eq!(cleared, vec!["app".to_string(), "twin-a".to_string()]);
        assert!(!s.has_ticket(UID, "app", t0));
        assert!(s.clear_tickets(1001).is_empty());
        s.grant(UID, "app", t0);
        assert_eq!(s.lock_app(UID, "app"), Some("app".into()));
        assert_eq!(s.lock_app(UID, "app"), None);
    }

    #[test]
    fn a_lock_starts_a_new_revocation_generation() {
        let mut s = state();
        let before = s.revocation(UID, "app");
        s.grant(UID, "app", Instant::now());
        s.clear_tickets(UID);
        let after = s.revocation(UID, "app");
        assert_ne!(before.0, after.0);
        assert_eq!(before.1, after.1);

        // A lock with nothing committed still invalidates a request that was
        // already waiting for an answer.
        s.clear_tickets(UID);
        assert_ne!(after.0, s.revocation(UID, "app").0);

        // One app's lock leaves another app's generation alone.
        let other = s.revocation(UID, "twin-a");
        s.lock_app(UID, "app");
        assert_eq!(s.revocation(UID, "twin-a"), other);
        assert_ne!(after.1, s.revocation(UID, "app").1);
    }

    #[test]
    fn an_app_generation_survives_unprotecting_and_reprotecting() {
        let mut s = state();
        s.lock_app(UID, "app");
        let locked = s.revocation(UID, "app").1;
        // Remove the app, then put it back. A request that captured the old
        // generation must not match again just because the app returned.
        let mut policy = s.policy().clone();
        let user = policy.users.get_mut(&UID).unwrap();
        let app = user.apps.iter().find(|a| a.id == "app").unwrap().clone();
        user.apps.retain(|a| a.id != "app");
        s.set_policy(policy);
        let mut policy = s.policy().clone();
        policy.users.get_mut(&UID).unwrap().apps.push(app);
        s.set_policy(policy);
        assert_eq!(s.revocation(UID, "app").1, locked);
    }

    #[test]
    fn a_screen_lock_only_starts_a_new_generation_when_it_clears() {
        let mut s = state();
        let before = s.revocation(UID, "app");
        s.policy.users.get_mut(&UID).unwrap().clear_on_lock = false;
        assert!(s.screen_locked(UID).is_empty());
        assert_eq!(s.revocation(UID, "app"), before);

        s.policy.users.get_mut(&UID).unwrap().clear_on_lock = true;
        s.screen_locked(UID);
        assert_ne!(s.revocation(UID, "app").0, before.0);
    }

    #[test]
    fn list_apps_reports_tickets_and_paths() {
        let mut s = state();
        let t0 = Instant::now();
        let mut policy = s.policy().clone();
        let app = &mut policy.users.get_mut(&UID).unwrap().apps[0];
        app.paths = vec!["/usr/bin/app".into(), "/opt/missing".into()];
        app.effective = vec!["/usr/bin/app".into()];
        s.set_policy(policy);
        s.grant(UID, "app", t0);
        let apps = s.list_apps(UID, t0);
        assert_eq!(
            apps[0],
            AppStatus {
                id: "app".to_string(),
                unlocked: true,
                configured_paths: vec!["/usr/bin/app".to_string(), "/opt/missing".to_string()],
                effective_paths: vec!["/usr/bin/app".to_string()],
            }
        );
        assert_eq!(
            apps[1],
            AppStatus {
                id: "once".to_string(),
                unlocked: false,
                configured_paths: vec![],
                effective_paths: vec![],
            }
        );
        assert!(s.list_apps(1001, t0).is_empty());
        assert_eq!(s.app_config(UID, "app"), (300, false, true, 0));
        assert_eq!(s.app_config(UID, "once"), (0, false, true, 0));
        assert_eq!(s.app_config(UID, "absent"), (120, false, false, 0));
        assert_eq!(
            s.app_config(1001, "app"),
            (DEFAULT_GRACE.as_secs(), false, false, 0)
        );
        assert!(s.relock_seconds(UID).is_empty());
    }

    #[test]
    fn list_apps_reports_a_ticket_until_its_strict_expiry() {
        let mut s = state();
        let t0 = Instant::now();
        assert_eq!(
            s.grant(UID, "app", t0).map(|g| g.grace),
            Some(Grace::Timed(Duration::from_secs(300)))
        );
        assert!(s.list_apps(UID, t0 + Duration::from_secs(299))[0].unlocked);
        assert!(!s.list_apps(UID, t0 + Duration::from_secs(300))[0].unlocked);
        // The read does not consume the ticket.
        assert!(s.has_ticket(UID, "app", t0 + Duration::from_secs(299)));
    }

    #[test]
    fn a_grace_change_drops_the_ticket_but_keeps_the_window() {
        let mut s = state();
        let t0 = Instant::now();
        s.grant(UID, "app", t0);
        assert!(s.has_ticket(UID, "app", t0));
        assert!(s.drop_ticket(UID, "app"));
        assert!(!s.has_ticket(UID, "app", t0));
        assert!(s.is_window_allowed(UID, "app"));
    }

    #[test]
    fn reloading_a_changed_grace_drops_the_ticket_and_keeps_the_window() {
        let mut state = state();
        let now = Instant::now();
        state.grant(UID, "app", now).unwrap();
        let mut policy = state.policy().clone();
        policy.users.get_mut(&UID).unwrap().apps[0].grace = Grace::Timed(Duration::from_secs(30));
        assert_eq!(state.install_policy(policy), vec![(UID, "app".into())]);
        assert!(!state.has_ticket(UID, "app", now));
        assert!(state.is_window_allowed(UID, "app"));
    }

    #[test]
    fn changing_default_grace_revokes_only_inherited_tickets() {
        let mut state = state();
        let now = Instant::now();
        let mut policy = state.policy().clone();
        let user = policy.users.get_mut(&UID).unwrap();
        user.apps[0].grace = user.global_grace;
        let other = user.clone();
        policy.users.insert(UID + 1, other);
        state.install_policy(policy.clone());
        state.grant(UID, "app", now).unwrap();
        state.grant(UID, "twin-a", now).unwrap();
        state.grant(UID + 1, "app", now).unwrap();
        assert!(state.install_policy(policy.clone()).is_empty());
        let user = policy.users.get_mut(&UID).unwrap();
        user.global_grace = Grace::Timed(Duration::ZERO);
        user.apps[0].grace = user.global_grace;
        assert_eq!(state.install_policy(policy), vec![(UID, "app".into())]);
        assert!(state.has_ticket(UID, "twin-a", now));
        assert!(state.has_ticket(UID + 1, "app", now));
        assert!(state.is_window_allowed(UID, "app"));
        assert_eq!(
            state
                .decide(&procs(), APP_BIN, 200, now + Duration::from_secs(1))
                .why,
            Why::NeedAuth
        );
    }

    #[test]
    fn relock_seconds_lists_only_apps_with_the_feature_on() {
        let mut s = state();
        let mut policy = s.policy().clone();
        policy.users.get_mut(&UID).unwrap().apps[0].relock = Duration::from_secs(300);
        s.set_policy(policy);
        assert_eq!(s.relock_seconds(UID), vec![("app".to_string(), 300)]);
        assert_eq!(s.app_config(UID, "app").3, 300);
        assert!(s.relock_seconds(1001).is_empty());
    }

    #[test]
    fn notification_hiding_reports_each_mode() {
        let mut s = state();
        assert!(s.notification_hiding(UID).is_empty());

        let mut policy = s.policy().clone();
        let apps = &mut policy.users.get_mut(&UID).unwrap().apps;
        apps[0].hide_notifications = true;
        apps[1].mute_notifications = true;
        apps[2].hide_notifications = true;
        apps[2].mute_notifications = true;
        s.set_policy(policy);

        assert_eq!(
            s.notification_hiding(UID),
            vec![
                ("app".to_string(), false),
                ("once".to_string(), true),
                ("twin-a".to_string(), true),
            ]
        );
        assert!(s.notification_hiding(1001).is_empty());
    }

    #[test]
    fn global_config_reports_the_users_settings_or_the_defaults() {
        let mut s = state();
        assert_eq!(s.global_config(UID), (120, true, 60));
        s.policy.users.get_mut(&UID).unwrap().clear_on_lock = false;
        assert_eq!(s.global_config(UID), (120, false, 60));
        assert_eq!(
            s.global_config(1001),
            (
                DEFAULT_GRACE.as_secs(),
                true,
                DEFAULT_PROMPT_TIMEOUT.as_secs()
            )
        );
        assert!(!s.clear_clipboard_on_lock(UID));
        s.policy
            .users
            .get_mut(&UID)
            .unwrap()
            .clear_clipboard_on_lock = true;
        assert!(s.clear_clipboard_on_lock(UID));
        assert!(!s.clear_clipboard_on_lock(1001));
        assert!(!s.disable_recent_files(UID));
        s.policy.users.get_mut(&UID).unwrap().disable_recent_files = true;
        assert!(s.disable_recent_files(UID));
        assert!(!s.disable_recent_files(1001));
    }

    #[test]
    fn prompt_timeout_reports_the_users_setting_or_none() {
        let s = state();
        assert_eq!(s.prompt_timeout(UID), Some(Duration::from_secs(60)));
        assert_eq!(s.prompt_timeout(1001), None);
    }

    #[test]
    fn autostart_window_allows_only_the_matching_unit() {
        let auto = FileId { dev: 1, ino: 40 };
        let mut s = state();
        let mut p = procs();
        p.add(600, 1, UID, SHELL);
        p.0.get_mut(&600).unwrap().cgroup =
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-auto@autostart.service"
                .into();
        let t0 = Instant::now();
        s.set_session_start(UID, t0);
        assert_eq!(
            s.decide(&p, auto, 600, t0 + Duration::from_secs(5)).why,
            Why::Autostart
        );
        // The instance registered above keeps it working later without a ticket.
        assert_eq!(
            s.decide(&p, auto, 600, t0 + Duration::from_secs(60)).why,
            Why::Instance
        );

        let mut s = state();
        s.set_session_start(UID, t0);
        assert_eq!(
            s.decide(&p, auto, 600, t0 + Duration::from_secs(31)).why,
            Why::NeedAuth
        );
        assert_eq!(
            s.decide(&p, auto, 600, t0 + Duration::from_secs(5)).why,
            Why::Autostart
        );

        // Only the app's own autostart unit counts.
        let mut s = state();
        s.set_session_start(UID, t0);
        p.0.get_mut(&600).unwrap().cgroup =
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-other@autostart.service".into();
        assert_eq!(
            s.decide(&p, auto, 600, t0 + Duration::from_secs(5)).why,
            Why::NeedAuth
        );

        let mut s = state();
        assert_eq!(s.decide(&p, auto, 600, t0).why, Why::NeedAuth);
    }

    #[test]
    fn session_start_round_trips_and_is_absent_for_unknown_users() {
        let mut s = state();
        let t0 = Instant::now();
        assert_eq!(s.session_start(UID), None);
        s.set_session_start(UID, t0);
        assert_eq!(s.session_start(UID), Some(t0));
        let later = t0 + Duration::from_secs(5);
        s.set_session_start(UID, later);
        assert_eq!(s.session_start(UID), Some(later));
        assert_eq!(s.session_start(1001), None);
    }

    #[test]
    fn autostart_unit_names_are_escaped_like_systemd_does() {
        // Seen on a Plasma 6 session: app-kup\x2ddaemon@autostart.service.
        assert_eq!(unit_name_escape("kup-daemon"), "kup\\x2ddaemon");
        assert_eq!(unit_name_escape("org.fcitx.Fcitx5"), "org.fcitx.Fcitx5");
        assert_eq!(unit_name_escape(".hidden app"), "\\x2ehidden\\x20app");

        let file = FileId { dev: 1, ino: 41 };
        let mut dashed = app("fire-fox", 300, &[file]);
        dashed.autostart = true;
        let mut s = state();
        let mut policy = s.policy().clone();
        policy.users.get_mut(&UID).unwrap().apps.push(dashed);
        s.set_policy(policy);
        let mut p = procs();
        p.add(600, 1, UID, SHELL);
        p.0.get_mut(&600).unwrap().cgroup =
            "/user.slice/user-1000.slice/user@1000.service/app.slice/app-fire\\x2dfox@autostart.service".into();
        let t0 = Instant::now();
        s.set_session_start(UID, t0);
        assert_eq!(
            s.decide(&p, file, 600, t0 + Duration::from_secs(5)).why,
            Why::Autostart
        );
    }

    #[test]
    fn autostart_registers_the_app_whose_unit_matched() {
        let a_only = FileId { dev: 1, ino: 51 };
        let b_only = FileId { dev: 1, ino: 52 };
        // B is first and does not allow autostart. A shares the path and
        // does: the instance must belong to A, not to apps[0].
        let b = AppPolicy {
            id: "b".into(),
            grace: Grace::Timed(Duration::ZERO),
            autostart: false,
            relock: Duration::ZERO,
            hide_notifications: false,
            mute_notifications: false,
            paths: Vec::new(),
            effective: Vec::new(),
            files: vec![SHARED, b_only],
        };
        let a = AppPolicy {
            id: "a".into(),
            grace: Grace::Timed(Duration::ZERO),
            autostart: true,
            relock: Duration::ZERO,
            hide_notifications: false,
            mute_notifications: false,
            paths: Vec::new(),
            effective: Vec::new(),
            files: vec![SHARED, a_only],
        };
        let user = UserPolicy {
            name: "u".into(),
            prompt_timeout: Duration::from_secs(60),
            global_grace: Grace::Timed(Duration::ZERO),
            unlock_all_on_auth: false,
            clear_on_lock: true,
            clear_clipboard_on_lock: false,
            disable_recent_files: false,
            apps: vec![b, a],
        };
        let mut s = State::default();
        s.set_policy(Policy {
            users: HashMap::from([(UID, user)]),
        });
        let t0 = Instant::now();
        s.set_session_start(UID, t0);
        let mut p = procs();
        p.add(600, 1, UID, SHELL);
        p.0.get_mut(&600).unwrap().cgroup = "/x/app-a@autostart.service".into();
        assert_eq!(
            s.decide(&p, SHARED, 600, t0 + Duration::from_secs(5)).why,
            Why::Autostart
        );
        // A's own file is covered by A's instance after the window ends.
        assert_eq!(
            s.decide(&p, a_only, 600, t0 + Duration::from_secs(60)).why,
            Why::Instance
        );
        // B's file is not: no instance was registered for B.
        assert_eq!(
            s.decide(&p, b_only, 600, t0 + Duration::from_secs(60)).why,
            Why::NeedAuth
        );
    }

    #[test]
    fn a_held_exec_gets_no_one_shot_ticket() {
        let mut s = state();
        let now = Instant::now();
        // "once" has a zero grace period in the test policy.
        assert_eq!(
            s.grant_for_held_exec(UID, "once", now).map(|g| g.grace),
            Some(Grace::Timed(Duration::ZERO))
        );
        assert!(!s.has_ticket(UID, "once", now));
        // `shisa unlock` has no held exec, so its ticket is for the next launch.
        assert_eq!(
            s.grant(UID, "once", now).map(|g| g.grace),
            Some(Grace::Timed(Duration::ZERO))
        );
        assert!(s.has_ticket(UID, "once", now));
    }

    #[test]
    fn register_instance_makes_descendants_count() {
        let mut s = state();
        let mut p = procs();
        p.add(400, 100, UID, SHELL);
        s.register_instance(UID, "app", 400, &p);
        p.add(500, 400, UID, SHELL);
        assert_eq!(
            s.decide(&p, APP_BIN, 500, Instant::now()).why,
            Why::Instance
        );
    }

    #[test]
    fn register_instance_refuses_an_app_outside_the_policy() {
        let mut s = state();
        s.register_instance(UID, "missing", 100, &procs());
        assert!(!s.instance_alive(UID, "missing", &procs()));
        s.register_instance(UID, "app", 100, &procs());
        assert!(s.instance_alive(UID, "app", &procs()));
    }

    #[test]
    fn the_largest_grace_period_does_not_overflow() {
        let mut s = state();
        let mut policy = s.policy().clone();
        let user = policy.users.get_mut(&UID).unwrap();
        user.global_grace = Grace::Timed(Duration::from_secs(shisa_core::config::MAX_GRACE));
        user.apps[0].grace = Grace::Timed(Duration::from_secs(shisa_core::config::MAX_GRACE));
        s.set_policy(policy);
        let now = Instant::now();
        assert!(s.grant(UID, "app", now).is_some());
        assert!(s.has_ticket(UID, "app", now));
    }

    #[test]
    fn screen_lock_respects_the_user_setting() {
        let now = Instant::now();
        let mut s = state();
        s.grant(UID, "app", now);
        let settings = s.settings_revocation(UID);
        assert_eq!(s.screen_locked(UID), vec!["app".to_string()]);
        assert!(!s.has_ticket(UID, "app", now));
        assert!(s.settings_revocation(UID) > settings);

        let mut policy = s.policy().clone();
        policy.users.get_mut(&UID).unwrap().clear_on_lock = false;
        s.set_policy(policy);
        s.grant(UID, "app", now);
        let settings = s.settings_revocation(UID);
        assert!(s.screen_locked(UID).is_empty());
        assert!(s.has_ticket(UID, "app", now));
        assert!(
            s.settings_revocation(UID) > settings,
            "a screen lock must invalidate settings authorization even when tickets stay"
        );
    }

    #[test]
    fn until_lock_ticket_survives_prune_and_clears_on_lock() {
        let mut s = state();
        let mut policy = s.policy().clone();
        policy.users.get_mut(&UID).unwrap().apps[0].grace = Grace::UntilLock;
        s.set_policy(policy);
        assert!(s.grace_until_lock(UID, "app"));
        assert!(!s.grace_until_lock(UID, ""));
        let t0 = Instant::now();
        let grant = s.grant(UID, "app", t0).unwrap();
        assert_eq!(grant.grace, Grace::UntilLock);
        let far_future = t0 + Duration::from_secs(365 * 24 * 3600);
        assert!(s.has_ticket(UID, "app", far_future));
        assert!(s.list_apps(UID, far_future)[0].unlocked);
        assert!(s.prune(&procs(), far_future).is_empty());
        assert_eq!(
            s.decide(&procs(), APP_BIN, 200, far_future).why,
            Why::Ticket
        );
        // Switching away from UntilLock drops the ticket while keeping window allowance.
        let mut policy = s.policy().clone();
        policy.users.get_mut(&UID).unwrap().apps[0].grace = Grace::Timed(Duration::from_secs(300));
        assert_eq!(s.install_policy(policy), vec![(UID, "app".into())]);
        assert!(!s.has_ticket(UID, "app", far_future));
        assert!(s.is_window_allowed(UID, "app"));
        // Manual lock and screen lock clear an UntilLock ticket.
        let mut policy = s.policy().clone();
        policy.users.get_mut(&UID).unwrap().apps[0].grace = Grace::UntilLock;
        s.set_policy(policy);
        s.grant(UID, "app", t0).unwrap();
        assert_eq!(s.clear_tickets(UID), vec!["app".to_string()]);
        assert!(!s.has_ticket(UID, "app", t0));
        s.grant(UID, "app", t0).unwrap();
        assert_eq!(s.screen_locked(UID), vec!["app".to_string()]);
        assert!(!s.has_ticket(UID, "app", t0));
    }

    #[test]
    fn unlock_all_on_auth_grants_sibling_tickets_without_showing_windows_and_skips_zero_grace() {
        let mut s = state();
        let mut policy = s.policy().clone();
        let user = policy.users.get_mut(&UID).unwrap();
        user.unlock_all_on_auth = true;
        user.apps[2].grace = Grace::UntilLock; // twin-a
        s.set_policy(policy);
        assert!(s.unlock_all_on_auth(UID));
        assert!(s.would_unlock_others(UID, "app"));

        let t0 = Instant::now();
        let grant = s.grant_for_held_exec(UID, "app", t0).unwrap();
        assert_eq!(
            grant.also_unlocked,
            vec![
                "twin-a".to_string(),
                "twin-b".to_string(),
                "auto".to_string()
            ]
        );
        // Authenticated app gets ticket and window allowance.
        assert!(s.has_ticket(UID, "app", t0));
        assert!(s.is_window_allowed(UID, "app"));
        // Positive-grace and UntilLock siblings get tickets but NOT window allowance.
        assert!(s.has_ticket(UID, "twin-a", t0 + Duration::from_secs(3600)));
        assert!(!s.is_window_allowed(UID, "twin-a"));
        assert!(s.has_ticket(UID, "twin-b", t0 + Duration::from_secs(299)));
        assert!(!s.has_ticket(UID, "twin-b", t0 + Duration::from_secs(300)));
        assert!(!s.is_window_allowed(UID, "twin-b"));
        // Zero-grace app ("once") is skipped so its every-launch policy holds.
        assert!(!s.has_ticket(UID, "once", t0));
        assert!(!s.is_window_allowed(UID, "once"));
        // A hidden sibling can unhide without password because it holds a ticket.
        assert!(s.unhide_app(UID, "twin-a", t0));
        assert!(s.is_window_allowed(UID, "twin-a"));
        // Locking one sibling leaves the rest unlocked.
        assert_eq!(s.lock_app(UID, "twin-a"), Some("twin-a".into()));
        assert!(!s.has_ticket(UID, "twin-a", t0));
        assert!(s.has_ticket(UID, "app", t0));
        // Authenticating a zero-grace app still unlocks non-zero siblings while keeping its own zero-grace rule.
        let t1 = t0 + Duration::from_secs(100);
        let grant = s.grant_for_held_exec(UID, "once", t1).unwrap();
        assert!(!s.has_ticket(UID, "once", t1));
        assert_eq!(grant.also_unlocked, vec!["twin-a".to_string()]);
        assert!(s.has_ticket(UID, "twin-a", t1));
        // Already-unlocked timed sibling is extended without emitting a duplicate unlock event.
        assert!(s.has_ticket(UID, "twin-b", t0 + Duration::from_secs(350)));
    }

    #[test]
    fn agent_snapshot_reports_earliest_timed_ticket_expiry() {
        let mut s = state();
        let mut policy = s.policy().clone();
        policy.users.get_mut(&UID).unwrap().apps[0].grace = Grace::Timed(Duration::from_secs(300));
        policy.users.get_mut(&UID).unwrap().apps[2].grace = Grace::Timed(Duration::from_secs(60));
        policy.users.get_mut(&UID).unwrap().apps[3].grace = Grace::UntilLock;
        s.set_policy(policy);

        let t0 = Instant::now();
        assert_eq!(s.agent_snapshot(UID, t0).next_ticket_expiry_ms, -1);

        // Until-lock tickets do not have a timed expiry.
        s.grant(UID, "twin-b", t0).unwrap();
        assert_eq!(s.agent_snapshot(UID, t0).next_ticket_expiry_ms, -1);

        // Timed tickets pick the earliest remaining expiry in milliseconds.
        s.grant(UID, "app", t0).unwrap();
        assert_eq!(s.agent_snapshot(UID, t0).next_ticket_expiry_ms, 300_000);
        s.grant(UID, "twin-a", t0 + Duration::from_secs(10))
            .unwrap();
        assert_eq!(
            s.agent_snapshot(UID, t0 + Duration::from_secs(10))
                .next_ticket_expiry_ms,
            60_000
        );
        // Once the shorter ticket expires, the remaining timed ticket dominates.
        assert_eq!(
            s.agent_snapshot(UID, t0 + Duration::from_secs(70))
                .next_ticket_expiry_ms,
            230_000
        );
        // After all timed tickets expire, only UntilLock remains -> -1.
        assert_eq!(
            s.agent_snapshot(UID, t0 + Duration::from_secs(301))
                .next_ticket_expiry_ms,
            -1
        );
    }
}

#[cfg(test)]
mod properties;
