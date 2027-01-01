//! Tray icon projection state, ticket accounting, and refusal summary helpers.

use crate::actions::ActionSender;
use ksni::blocking::Handle;
use shisa_core::dbus::{AppStatus, FaillockInfo, LockRefusalReport};
use shisa_core::desktop::{Env, display_names};
use shisa_core::i18n::{Language, faillock_lockout_text};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tracing::debug;

pub(crate) const OFFLINE_ICON: &str = "shisa-tray-offline-symbolic";
/// Used while at least one concealed window would ask for the app-lock
/// password to restore it.
pub(crate) const LOCKED_ICON: &str = "shisa-tray-locked-symbolic";
/// Used while a protected app can appear without the app-lock password
/// within its grace period, whether its window is concealed or not.
pub(crate) const RESTORABLE_ICON: &str = "shisa-tray-restorable-symbolic";
/// The split ring has an amber arc of N of these steps. The icons come from
/// `data/icons/generate-mixed-rings.sh`, which must use the same count.
pub(crate) const MIXED_RING_STEPS: usize = 8;

/// Cooldown between `pam_faillock` lockout popups so repeated clicks on a
/// locked app do not spam desktop notifications.
pub(crate) const FAILLOCK_NOTIFY_COOLDOWN: Duration = Duration::from_secs(30);

/// How long a ticket grant may take to show its window. One revision load can
/// wait up to `SCRIPT_START_TIMEOUT` (3 seconds) for the script
/// acknowledgement. The hold covers that wait so the ring keeps its color
/// during a restore. A hidden report that brings the window back ends it sooner.
pub(crate) const TICKET_GRANT_HOLD: Duration = Duration::from_secs(4);

/// The amber share of a split ring, in steps of `MIXED_RING_STEPS`, for
/// `locked` concealed apps that need the password and `free` apps that are
/// password-free. Both arcs keep at least one step, so the smaller group
/// never disappears from the ring. `None` means one color covers it all.
pub(crate) fn mixed_ring_step(locked: usize, free: usize) -> Option<usize> {
    if locked == 0 || free == 0 {
        return None;
    }
    let total = locked + free;
    // Round half up to the nearest step without floating point.
    let step = (free * MIXED_RING_STEPS * 2 + total) / (total * 2);
    Some(step.clamp(1, MIXED_RING_STEPS - 1))
}

pub(crate) fn mixed_ring_icon(step: usize) -> String {
    format!("shisa-tray-mixed-{step}-symbolic")
}

/// Rate-limits `pam_faillock` lockout notifications across launch refusals,
/// tray unlock failures, and folder unlock failures. Owned exclusively by the
/// coordinator. Resets immediately once the lockout clears.
#[derive(Default)]
pub(crate) struct FaillockNotifier {
    last_notified: Option<Instant>,
}

impl FaillockNotifier {
    pub(crate) fn maybe_message(
        &mut self,
        info: FaillockInfo,
        now: Instant,
        language: Language,
    ) -> Option<String> {
        let Some(message) = faillock_lockout_text(info, language) else {
            self.last_notified = None;
            return None;
        };
        if self
            .last_notified
            .is_some_and(|prev| now.saturating_duration_since(prev) < FAILLOCK_NOTIFY_COOLDOWN)
        {
            return None;
        }
        self.last_notified = Some(now);
        Some(message)
    }
}

/// Ticket state read from the daemon: concealed apps and every protected app
/// that still has a valid launch ticket.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TicketCounts {
    /// Concealed apps with a valid ticket, so restoring one asks no password.
    pub(crate) hidden: usize,
    /// Every protected app with a valid ticket, concealed or not. A launch,
    /// or an app's own tray reopen, within the grace period asks no password,
    /// so the ring leaves the safe state even when nothing is concealed.
    pub(crate) total: usize,
}

/// Refused launches since the last global lock, cached for the tray tooltip.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LockRefusalSummary {
    pub(crate) generation: u64,
    pub(crate) count: u64,
    /// Raw app ids from shisad, used to skip redundant desktop-entry lookups.
    pub(crate) app_ids: Vec<String>,
    /// Resolved display names for the tooltip.
    pub(crate) app_names: Vec<String>,
}

/// Pure view projection published one-way from the coordinator to `ksni`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TraySnapshot {
    pub(crate) protected_count: usize,
    pub(crate) has_folders: bool,
    pub(crate) hidden_windows: ((u64, u64), HashMap<String, u32>),
    pub(crate) ticketed: Option<TicketCounts>,
    pub(crate) last_lock: Option<String>,
    pub(crate) refusals: LockRefusalSummary,
    pub(crate) offline: bool,
    pub(crate) ticket_grants: HashMap<String, Instant>,
    pub(crate) language: Language,
}

pub(crate) struct TrayState {
    pub(crate) protected_count: usize,
    pub(crate) has_folders: bool,
    pub(crate) hidden_windows: ((u64, u64), HashMap<String, u32>),
    /// Apps with a valid launch ticket. `None` means no daemon read has
    /// confirmed it, and the tray keeps a non-green state while nothing is
    /// concealed.
    pub(crate) ticketed: Option<TicketCounts>,
    pub(crate) last_lock: Option<String>,
    pub(crate) refusals: LockRefusalSummary,
    pub(crate) offline: bool,
    /// Ticket grants expected to bring a concealed window back, with the
    /// deadline for its hidden report.
    pub(crate) ticket_grants: HashMap<String, Instant>,
    /// The interface language pushed by the coordinator.
    pub(crate) language: Language,
    pub(crate) actions: ActionSender,
}

impl TrayState {
    pub(crate) fn apply_snapshot(&mut self, snapshot: &TraySnapshot) {
        self.protected_count = snapshot.protected_count;
        self.has_folders = snapshot.has_folders;
        self.hidden_windows = snapshot.hidden_windows.clone();
        self.ticketed = snapshot.ticketed;
        self.last_lock = snapshot.last_lock.clone();
        self.refusals = snapshot.refusals.clone();
        self.offline = snapshot.offline;
        self.ticket_grants = snapshot.ticket_grants.clone();
        self.language = snapshot.language;
    }

    pub(crate) fn hidden_count(&self) -> u64 {
        self.hidden_windows
            .1
            .values()
            .map(|&count| u64::from(count))
            .sum()
    }

    /// Concealed apps whose restore would ask for the app-lock password.
    pub(crate) fn locked_app_count(&self, counts: TicketCounts) -> usize {
        let hidden_apps = self.hidden_windows.1.values().filter(|&&n| n > 0).count();
        hidden_apps.saturating_sub(counts.hidden)
    }
}

/// Sink for one-way coordinator tray projections. Production uses `ksni`'s
/// `Handle<TrayState>`; tests use a plain mutex.
pub(crate) trait TrayCell {
    fn update<R>(&self, f: impl FnOnce(&mut TrayState) -> R) -> Option<R>;
}

impl TrayCell for Handle<TrayState> {
    fn update<R>(&self, f: impl FnOnce(&mut TrayState) -> R) -> Option<R> {
        Handle::update(self, f)
    }
}

/// Pick between the two texts for the interface language.
pub(crate) fn text(language: Language, zh: &'static str, en: &'static str) -> &'static str {
    match language {
        Language::ZhCn => zh,
        Language::En => en,
    }
}

/// Count the daemon's tickets against the apps the script reports hidden.
/// `total` covers every protected app, because a ticket with no concealed
/// window still makes a launch or a tray reopen password-free.
pub(crate) fn ticketed_counts(apps: &[AppStatus], hidden: &HashMap<String, u32>) -> TicketCounts {
    let mut counts = TicketCounts::default();
    for app in apps {
        if !app.unlocked {
            continue;
        }
        counts.total += 1;
        if hidden.contains_key(&app.id) {
            counts.hidden += 1;
        }
    }
    counts
}

/// What one ticket check should show. `Skip` keeps the last value because
/// shisad is offline, `Confirmed` replaces it with the daemon's ticket
/// counts, and `Unconfirmed` is a read that did not come back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TicketPoll {
    Skip,
    Confirmed(TicketCounts),
    Unconfirmed,
}

/// Decide the tray's ticket state for one daemon read.
pub(crate) fn ticket_poll(
    hidden: &HashMap<String, u32>,
    offline: bool,
    read: Option<zbus::Result<Vec<AppStatus>>>,
) -> TicketPoll {
    if offline {
        return TicketPoll::Skip;
    }
    match read {
        Some(Ok(apps)) => TicketPoll::Confirmed(ticketed_counts(&apps, hidden)),
        Some(Err(_)) | None => TicketPoll::Unconfirmed,
    }
}

/// Remember a ticket grant that should bring its window back. Only an app the
/// script still reports hidden needs the hold: a grant for a window that is
/// already visible changes no concealed state.
pub(crate) fn hold_ticket_grant_map(
    hidden: &HashMap<String, u32>,
    ticket_grants: &mut HashMap<String, Instant>,
    app: &str,
    now: Instant,
) {
    if hidden.contains_key(app) {
        ticket_grants.insert(app.to_string(), now + TICKET_GRANT_HOLD);
    }
}

/// Apply one daemon `StateChanged` signal to the ticket-grant hold map.
pub(crate) fn apply_state_change_map(
    hidden: &HashMap<String, u32>,
    ticket_grants: &mut HashMap<String, Instant>,
    app: &str,
    unlocked: bool,
    now: Instant,
) {
    if unlocked {
        hold_ticket_grant_map(hidden, ticket_grants, app, now);
    } else {
        ticket_grants.remove(app);
    }
}

/// Publish a ticket count while respecting active grant holds (BP-14).
pub(crate) fn publish_ticket_state_fields(
    current: &mut Option<TicketCounts>,
    ticket_grants: &mut HashMap<String, Instant>,
    ticketed: Option<TicketCounts>,
    now: Instant,
) {
    ticket_grants.retain(|_, until| now < *until);
    let dropped = matches!(
        (ticketed, *current),
        (Some(next), Some(prev))
            if next.hidden < prev.hidden || (next.total == 0 && prev.total > 0)
    );
    if dropped || ticket_grants.is_empty() {
        *current = ticketed;
    }
}

#[cfg(test)]
pub(crate) fn hold_ticket_grant(tray: &mut TrayState, app: &str, now: Instant) {
    hold_ticket_grant_map(&tray.hidden_windows.1, &mut tray.ticket_grants, app, now);
}

#[cfg(test)]
pub(crate) fn apply_state_change(tray: &mut TrayState, app: &str, unlocked: bool, now: Instant) {
    apply_state_change_map(
        &tray.hidden_windows.1,
        &mut tray.ticket_grants,
        app,
        unlocked,
        now,
    );
}

#[cfg(test)]
pub(crate) fn publish_ticket_state(tray: &mut TrayState, ticketed: Option<TicketCounts>) {
    publish_ticket_state_fields(
        &mut tray.ticketed,
        &mut tray.ticket_grants,
        ticketed,
        Instant::now(),
    );
}

#[cfg(test)]
pub(crate) fn apply_hidden_windows(
    tray: &mut TrayState,
    version: (u64, u64),
    counts: HashMap<String, u32>,
    ticketed: Option<TicketCounts>,
) -> bool {
    if version <= tray.hidden_windows.0 {
        return false;
    }
    let now = Instant::now();
    tray.ticket_grants
        .retain(|app, until| now < *until && counts.contains_key(app));
    tray.hidden_windows = (version, counts);
    publish_ticket_state_fields(&mut tray.ticketed, &mut tray.ticket_grants, ticketed, now);
    true
}

#[cfg(test)]
pub(crate) fn apply_ticket_poll(tray: &mut TrayState, poll: TicketPoll) {
    let now = Instant::now();
    match poll {
        TicketPoll::Skip => {}
        TicketPoll::Confirmed(ticketed) => publish_ticket_state_fields(
            &mut tray.ticketed,
            &mut tray.ticket_grants,
            Some(ticketed),
            now,
        ),
        TicketPoll::Unconfirmed => {
            publish_ticket_state_fields(&mut tray.ticketed, &mut tray.ticket_grants, None, now)
        }
    }
}

/// Whether the coordinator still needs a ticket check. A concealed window
/// always needs checks, and so does any active ticket until a read confirms
/// that no protected app has one. A missing count is unconfirmed, not zero.
pub(crate) fn needs_ticket_poll(
    hidden: &HashMap<String, u32>,
    ticketed: Option<TicketCounts>,
) -> bool {
    !hidden.is_empty() || ticketed.is_none_or(|counts| counts.total > 0)
}

/// Interpret a `RefusalsSinceLock` call. A transient bus error returns `None`
/// so the coordinator keeps its last known value instead of clearing it.
pub(crate) fn read_refusals(result: zbus::Result<LockRefusalReport>) -> Option<LockRefusalReport> {
    match result {
        Ok(refusals) => Some(refusals),
        Err(error) => {
            debug!("refusals since lock: {error}");
            None
        }
    }
}

pub(crate) fn resolve_app_names(ids: &[String]) -> Vec<String> {
    display_names(ids, &Env::current())
}

/// Pure refusal-summary cache updater used by `daemon_io` and unit tests so
/// desktop display names are only resolved when `app_ids` change.
pub(crate) fn update_refusal_summary(
    current: &mut LockRefusalSummary,
    report: Option<LockRefusalReport>,
    resolve: impl FnOnce(&[String]) -> Vec<String>,
) -> bool {
    let Some(LockRefusalReport {
        generation,
        count,
        app_ids,
    }) = report
    else {
        return false;
    };
    if (generation, count) == (current.generation, current.count) && app_ids == current.app_ids {
        return false;
    }
    let app_names = if count == 0 || app_ids.is_empty() {
        Vec::new()
    } else if app_ids == current.app_ids && !current.app_names.is_empty() {
        current.app_names.clone()
    } else {
        resolve(&app_ids)
    };
    *current = LockRefusalSummary {
        generation,
        count,
        app_ids,
        app_names,
    };
    true
}
