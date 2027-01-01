//! Tray icon state, ticket accounting, post-lock refusal summary, and watchers.

use crate::actions::ActionSender;
use crate::lock_ops::daemon_reads;
use ksni::blocking::Handle;
use shisa_core::dbus::{AppStatus, FaillockInfo, LockRefusalReport, ManagerProxyBlocking};
use shisa_core::desktop::{Env, display_names};
use shisa_core::i18n::{self, Language, faillock_lockout_text};
use std::collections::HashMap;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};
use tracing::debug;
use zbus::blocking::Connection;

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

/// Rate-limits `pam_faillock` lockout notifications across launch refusals and
/// tray unlock failures. Resets immediately once the lockout clears.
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
    /// deadline for its hidden report. The daemon allows the window at the
    /// same time as the ticket, but KWin reports it hidden until it applies
    /// the change, so ticket reads keep the previous ring color while the
    /// window is still coming back.
    pub(crate) ticket_grants: HashMap<String, Instant>,
    /// The interface language, re-read while the tray runs.
    pub(crate) language: Language,
    pub(crate) actions: ActionSender,
}

impl TrayState {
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

/// Where the tray state lives. The agent uses the ksni handle. Tests use a
/// plain mutex, so the ticket-lock paths below run on real threads without a
/// StatusNotifier host.
pub(crate) trait TrayCell {
    /// Run `f` on the tray state. `None` means the tray has shut down.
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

/// Follow the language the settings window saves. The preference is a small
/// file, so re-reading it every couple of seconds is cheaper than a watcher
/// and still makes a change visible without restarting the tray.
pub(crate) fn watch_language(handle: Handle<TrayState>) -> ! {
    let mut shown = i18n::current();
    loop {
        thread::sleep(Duration::from_secs(2));
        let now = i18n::current();
        if now != shown {
            shown = now;
            let _ = handle.update(|tray| tray.language = now);
        }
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

/// What one ticket poll should show. `Skip` keeps the last value because
/// shisad is offline, `Confirmed` replaces it with the daemon's ticket
/// counts, and `Unconfirmed` is a read that did not come back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TicketPoll {
    Skip,
    Confirmed(TicketCounts),
    Unconfirmed,
}

/// Decide the tray's ticket state for one poll. Kept apart from the loop so
/// the decisions can be tested without a live agent. The loop only asks for
/// a poll when a read is needed, so a missing read means the daemon did not
/// answer.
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

/// Reads the daemon's ticket state after a hidden-window report. The action
/// thread uses it to publish the new hidden set together with its ticket
/// counts, so a hide that is still ticketed goes straight to amber instead
/// of showing the blue unconfirmed fallback until the next poll.
#[derive(Default)]
pub(crate) struct TicketReader(Option<Connection>);

impl TicketReader {
    /// The daemon's ticket counts for the current hidden set. `None` means
    /// the daemon could not be asked, which keeps the tray on the unconfirmed
    /// fallback, the same decision `ticket_poll` makes.
    pub(crate) fn read(&mut self, hidden: &HashMap<String, u32>) -> Option<TicketCounts> {
        if self.0.is_none() {
            // This read runs on the action thread, which also serves the tray
            // and the restore panel, under the same lock as the ticket poll
            // and the refresh. The connection's default timeout would hold
            // all of them for seconds when shisad hangs.
            self.0 = daemon_reads().ok();
        }
        let apps = self
            .0
            .as_ref()
            .and_then(|conn| ManagerProxyBlocking::new(conn).ok())
            .and_then(|manager| manager.list_apps().ok());
        if apps.is_none() {
            // Reconnect on the next read: the bus may have restarted.
            self.0 = None;
        }
        apps.map(|apps| ticketed_counts(&apps, hidden))
    }
}

/// Publish a script's hidden-window report together with the ticket counts
/// read after it arrived. Both fields change in one update so the ring goes
/// from green straight to amber when the hidden app still has a ticket,
/// instead of showing the blue unconfirmed fallback first. `None` for the
/// counts means the daemon could not be asked and keeps that fallback.
pub(crate) fn apply_hidden_windows(
    tray: &mut TrayState,
    version: (u64, u64),
    counts: HashMap<String, u32>,
    ticketed: Option<TicketCounts>,
) -> bool {
    if version <= tray.hidden_windows.0 {
        return false;
    }
    // A report that no longer lists the granted app means its window came
    // back (or closed), so the grant's hold has served its purpose.
    let now = Instant::now();
    tray.ticket_grants
        .retain(|app, until| now < *until && counts.contains_key(app));
    tray.hidden_windows = (version, counts);
    publish_ticket_state(tray, ticketed);
    true
}

/// Apply a script's hidden-window report with the ticket counts `read` takes
/// for it. An older or repeated report is dropped before the read.
///
/// The ticket lock covers the read and the update, so a concurrent refresh or
/// poll cannot interleave a count taken from older daemon state (BP-16 in
/// docs/bug-properties.md). The read stays outside the tray update because
/// that closure holds the tray's state lock.
pub(crate) fn report_hidden_windows(
    tray: &impl TrayCell,
    ticket_sync: &Mutex<()>,
    version: (u64, u64),
    counts: HashMap<String, u32>,
    read: impl FnOnce(&HashMap<String, u32>) -> Option<TicketCounts>,
) {
    let _sync = ticket_sync.lock().unwrap();
    let fresh = tray
        .update(|tray| version > tray.hidden_windows.0)
        .unwrap_or(false);
    if !fresh {
        return;
    }
    let ticketed = read(&counts);
    let _ = tray.update(|tray| apply_hidden_windows(tray, version, counts, ticketed));
}

/// Remember a ticket grant that should bring its window back. Only an app the
/// script still reports hidden needs the hold: a grant for a window that is
/// already visible changes no concealed state.
pub(crate) fn hold_ticket_grant(tray: &mut TrayState, app: &str, now: Instant) {
    if tray.hidden_windows.1.contains_key(app) {
        tray.ticket_grants
            .insert(app.to_string(), now + TICKET_GRANT_HOLD);
    }
}

/// Apply one daemon ticket report. A grant that should bring a concealed
/// window back starts a hold, and a revoked ticket ends any hold for that app:
/// a lock's confirmed zero count must reach the ring at once.
pub(crate) fn apply_state_change(tray: &mut TrayState, app: &str, unlocked: bool, now: Instant) {
    if unlocked {
        hold_ticket_grant(tray, app, now);
    } else {
        tray.ticket_grants.remove(app);
    }
}

/// Publish a ticket state read from the daemon. While a grant is expected to
/// bring a concealed window back, the ring keeps its previous color: the
/// ticket exists before KWin reports the window shown, so counting it now
/// would flash amber. A confirmed drop still applies when the concealed count
/// falls or every ticket is gone, because a revocation or a lock can only
/// move the ring toward the locked state. An unrelated ticket expiring while
/// the grant is pending does not interrupt the hold.
pub(crate) fn publish_ticket_state(tray: &mut TrayState, ticketed: Option<TicketCounts>) {
    let now = Instant::now();
    tray.ticket_grants.retain(|_, until| now < *until);
    let dropped = matches!(
        (ticketed, tray.ticketed),
        (Some(next), Some(current))
            if next.hidden < current.hidden || (next.total == 0 && current.total > 0)
    );
    if dropped || tray.ticket_grants.is_empty() {
        tray.ticketed = ticketed;
    }
}

/// Apply one background ticket poll. Runs under the ticket lock, so the
/// count was read against the same hidden set that is still current.
pub(crate) fn apply_ticket_poll(tray: &mut TrayState, poll: TicketPoll) {
    match poll {
        TicketPoll::Skip => {}
        TicketPoll::Confirmed(ticketed) => publish_ticket_state(tray, Some(ticketed)),
        TicketPoll::Unconfirmed => publish_ticket_state(tray, None),
    }
}

/// Whether the background poll needs to read the daemon. A concealed window
/// always needs a read, and so does any ticket count until a read confirms
/// that no protected app has one. A missing count is unconfirmed, not zero.
pub(crate) fn needs_ticket_poll(
    hidden: &HashMap<String, u32>,
    ticketed: Option<TicketCounts>,
) -> bool {
    !hidden.is_empty() || ticketed.is_none_or(|counts| counts.total > 0)
}

/// Interpret a `RefusalsSinceLock` call. A transient bus error returns `None`
/// so the tray keeps its last known value instead of clearing it.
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

/// Read the post-lock refusal summary under the ticket lock and publish it to
/// the tray when it changed. Desktop display names are resolved outside the
/// tray lock and only when the refused app list changed.
pub(crate) fn sync_refusals(
    tray: &impl TrayCell,
    ticket_sync: &Mutex<()>,
    read: impl FnOnce() -> Option<LockRefusalReport>,
    resolve: impl FnOnce(&[String]) -> Vec<String>,
) {
    let _sync = ticket_sync.lock().unwrap();
    let Some(LockRefusalReport {
        generation,
        count,
        app_ids,
    }) = read()
    else {
        return;
    };
    let current = tray.update(|tray| {
        (
            tray.refusals.generation,
            tray.refusals.count,
            tray.refusals.app_ids.clone(),
            tray.refusals.app_names.clone(),
        )
    });
    let Some((cur_gen, cur_count, cur_ids, cur_names)) = current else {
        return;
    };
    if (generation, count) == (cur_gen, cur_count) && app_ids == cur_ids {
        return;
    }
    let app_names = if count == 0 || app_ids.is_empty() {
        Vec::new()
    } else if app_ids == cur_ids && !cur_names.is_empty() {
        cur_names
    } else {
        resolve(&app_ids)
    };
    let _ = tray.update(|tray| {
        tray.refusals = LockRefusalSummary {
            generation,
            count,
            app_ids,
            app_names,
        };
    });
}

/// Keep the ticket state fresh. A ticket expiring is a lazy check with no
/// signal, so the tray would keep showing a password-free state after the
/// grace period ended. Two seconds matches the language watcher and the
/// restore panel's poll. The bus call runs while a window is hidden, while a
/// ticket is still counted, or until the first read confirms there is none.
pub(crate) fn watch_ticket_state(handle: Handle<TrayState>, ticket_sync: &Mutex<()>) {
    let mut connection: Option<Connection> = None;
    loop {
        thread::sleep(Duration::from_secs(2));
        let poll = poll_tickets(&handle, ticket_sync, || {
            if connection.is_none() {
                connection = daemon_reads().ok();
            }
            connection
                .as_ref()
                .map(|conn| ManagerProxyBlocking::new(conn).and_then(|manager| manager.list_apps()))
        });
        match poll {
            None => return,
            // A failed read is not proof that a ticket is still valid. The
            // tray dropped to the unconfirmed state, so reconnect next tick.
            Some(TicketPoll::Unconfirmed) => connection = None,
            Some(TicketPoll::Confirmed(_)) => {
                // While windows are hidden or tickets are active, also refresh
                // the post-lock refusal summary so refused launches on already
                // running apps (which do not emit LaunchRefused) reach the
                // tray tooltip promptly.
                sync_refusals(
                    &handle,
                    ticket_sync,
                    || {
                        connection
                            .as_ref()
                            .and_then(|conn| ManagerProxyBlocking::new(conn).ok())
                            .and_then(|manager| read_refusals(manager.refusals_since_lock()))
                    },
                    resolve_app_names,
                );
            }
            Some(TicketPoll::Skip) => {}
        }
    }
}

/// One background ticket poll. `read` asks the daemon and runs only when a
/// read is needed and shisad is online. `None` means the tray shut down.
///
/// The read and the update happen under the same lock the refresh and the
/// hidden report use, so a count taken before a lock or unlock cannot land
/// after a fresher one (BP-16 in docs/bug-properties.md).
pub(crate) fn poll_tickets(
    tray: &impl TrayCell,
    ticket_sync: &Mutex<()>,
    read: impl FnOnce() -> Option<zbus::Result<Vec<AppStatus>>>,
) -> Option<TicketPoll> {
    let _sync = ticket_sync.lock().unwrap();
    let (hidden, offline, ticketed) =
        tray.update(|tray| (tray.hidden_windows.1.clone(), tray.offline, tray.ticketed))?;
    // A missing count is unconfirmed, not zero, so it also needs a read.
    if !needs_ticket_poll(&hidden, ticketed) {
        return Some(TicketPoll::Skip);
    }
    let read = if offline { None } else { read() };
    let poll = ticket_poll(&hidden, offline, read);
    if poll != TicketPoll::Skip {
        tray.update(|tray| apply_ticket_poll(tray, poll))?;
    }
    Some(poll)
}
