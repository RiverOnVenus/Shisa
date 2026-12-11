//! shisa-agent: the tray icon.
//!
//! Registers with shisad on the system bus so state changes reach this user,
//! and shows whether shisad is reachable. Authentication no longer goes
//! through this process: shisad asks polkit, and the desktop's own agent
//! shows the dialog.
//!
//! The tray lets the user drop tickets and open the settings window.
//! When shisad restarts or goes away the agent keeps running, marks itself
//! offline and registers again.

use futures_channel::oneshot;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Category, Status, Tray};
use shisa_core::dbus::{
    AppRow, BUS_NAME, FaillockRow, INTERFACE, LOCK_CONFIRMED, LOCK_NO_LAYER, LOCK_PARTIAL,
    LOCK_UNCONFIRMED, LockRefusals, LockReport, ManagerProxyBlocking, method_absent,
};
use shisa_core::desktop::{Env, display_name};
use shisa_core::i18n::{
    self, Language, faillock_lockout_text, lock_refusals_text, lock_report_text,
};
use std::collections::HashMap;
use std::env;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, error, info, warn};
use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::message::Type;

mod clipboard;
mod media;
mod notifications;
mod portable;
mod window;

#[cfg(test)]
mod races;
#[cfg(test)]
mod tray_properties;

use window::{NoReport, SharedBackend, WindowReport};

/// What a menu entry asks the worker thread to do.
enum Action {
    LockAll,
    /// A caller needs the report for this check, not only the notification.
    VerifyLockReport(oneshot::Sender<LockReport>),
    Unlock(window::RestoreRequest),
    /// The last window of a protected app closed. The agent drops its window
    /// permission while keeping its ticket.
    AppWindowClosed(String),
    HiddenWindows((u64, u64), HashMap<String, u32>),
    OpenSettings,
    OpenRestore,
}

/// Bound the work that session-bus clients can leave waiting behind a slow
/// ticket read or authentication prompt. KWin reports, tray actions, and the
/// session-bus methods share one queue, and the untrusted methods may not
/// take the slots reserved for the other two.
const ACTION_QUEUE_CAPACITY: usize = 64;
/// Slots the untrusted session-bus methods cannot occupy, so a tray click or
/// a KWin close report still reaches the action loop during a flood.
const TRUSTED_ACTION_RESERVE: usize = 8;

/// A sender that admits work against a shared queued-action count. The
/// channel's own bound is the hard cap, and the count is released when the
/// action loop takes an action.
#[derive(Clone)]
pub(crate) struct ActionSender {
    tx: SyncSender<Action>,
    queued: Arc<Mutex<usize>>,
    limit: usize,
}

impl ActionSender {
    pub(crate) fn new(tx: SyncSender<Action>, queued: Arc<Mutex<usize>>, limit: usize) -> Self {
        Self { tx, queued, limit }
    }

    pub(crate) fn send(&self, action: Action) -> Result<(), &'static str> {
        // The check and the claim happen under one lock, so an untrusted
        // flood cannot race past its limit and take a reserved slot. The
        // channel's own bound is the hard cap.
        {
            let mut queued = self.queued.lock().unwrap();
            if *queued >= self.limit {
                return Err("too many pending window actions");
            }
            *queued += 1;
        }
        match self.tx.try_send(action) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                *self.queued.lock().unwrap() -= 1;
                Err("too many pending window actions")
            }
            Err(TrySendError::Disconnected(_)) => {
                *self.queued.lock().unwrap() -= 1;
                Err("window action loop stopped")
            }
        }
    }
}

const OFFLINE_ICON: &str = "shisa-tray-offline-symbolic";
/// Used while at least one concealed window would ask for the app-lock
/// password to restore it.
const LOCKED_ICON: &str = "shisa-tray-locked-symbolic";
/// Used while a protected app can appear without the app-lock password
/// within its grace period, whether its window is concealed or not.
const RESTORABLE_ICON: &str = "shisa-tray-restorable-symbolic";
/// The split ring has an amber arc of N of these steps. The icons come from
/// `data/icons/generate-mixed-rings.sh`, which must use the same count.
const MIXED_RING_STEPS: usize = 8;

/// The amber share of a split ring, in steps of `MIXED_RING_STEPS`, for
/// `locked` concealed apps that need the password and `free` apps that are
/// password-free. Both arcs keep at least one step, so the smaller group
/// never disappears from the ring. `None` means one color covers it all.
fn mixed_ring_step(locked: usize, free: usize) -> Option<usize> {
    if locked == 0 || free == 0 {
        return None;
    }
    let total = locked + free;
    // Round half up to the nearest step without floating point.
    let step = (free * MIXED_RING_STEPS * 2 + total) / (total * 2);
    Some(step.clamp(1, MIXED_RING_STEPS - 1))
}

fn mixed_ring_icon(step: usize) -> String {
    format!("shisa-tray-mixed-{step}-symbolic")
}
const NOTIFY_SERVICE: &str = "org.freedesktop.Notifications";
/// How long one read of the daemon may take on the action thread, which also
/// serves the tray menu and the restore panel. A hung shisad must not hold
/// those behind a call that zbus never times out on its own.
const DAEMON_READ_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the desktop keeps a lock result notification on screen. A
/// result that still needs attention stays longer.
const NOTIFY_TIMEOUT_MS: i32 = 5_000;
const NOTIFY_PROBLEM_TIMEOUT_MS: i32 = 8_000;
/// A focus-loss hide is silent by design, so the first one explains where
/// the window went. Later hides stay quiet: the user opted into the feature
/// and the tray icon already shows the locked state.
static RELOCK_HINTED: AtomicBool = AtomicBool::new(false);
/// Bound the retries for a notification service that is not delivering the
/// hint. Three attempts cover a startup race without spawning a thread for
/// every hide while DND or a broken service suppresses the popup.
static RELOCK_HINT_ATTEMPTS: AtomicU8 = AtomicU8::new(0);
const RELOCK_HINT_MAX_ATTEMPTS: u8 = 3;
/// Cooldown between `pam_faillock` lockout popups so repeated clicks on a
/// locked app do not spam desktop notifications.
const FAILLOCK_NOTIFY_COOLDOWN: Duration = Duration::from_secs(30);

/// Rate-limits `pam_faillock` lockout notifications across launch refusals and
/// tray unlock failures. Resets immediately once the lockout clears.
#[derive(Default)]
struct FaillockNotifier {
    last_notified: Option<Instant>,
}

impl FaillockNotifier {
    fn maybe_message(
        &mut self,
        row: FaillockRow,
        now: Instant,
        language: Language,
    ) -> Option<String> {
        let Some(message) = faillock_lockout_text(row, language) else {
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
struct TicketCounts {
    /// Concealed apps with a valid ticket, so restoring one asks no password.
    hidden: usize,
    /// Every protected app with a valid ticket, concealed or not. A launch,
    /// or an app's own tray reopen, within the grace period asks no password,
    /// so the ring leaves the safe state even when nothing is concealed.
    total: usize,
}

/// Refused launches since the last global lock, cached for the tray tooltip.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LockRefusalSummary {
    generation: u64,
    count: u64,
    /// Raw app ids from shisad, used to skip redundant desktop-entry lookups.
    app_ids: Vec<String>,
    /// Resolved display names for the tooltip.
    app_names: Vec<String>,
}

struct TrayState {
    protected_count: usize,
    hidden_windows: ((u64, u64), HashMap<String, u32>),
    /// Apps with a valid launch ticket. `None` means no daemon read has
    /// confirmed it, and the tray keeps a non-green state while nothing is
    /// concealed.
    ticketed: Option<TicketCounts>,
    last_lock: Option<String>,
    refusals: LockRefusalSummary,
    offline: bool,
    /// Ticket grants expected to bring a concealed window back, with the
    /// deadline for its hidden report. The daemon allows the window at the
    /// same time as the ticket, but KWin reports it hidden until it applies
    /// the change, so ticket reads keep the previous ring color while the
    /// window is still coming back.
    ticket_grants: HashMap<String, Instant>,
    /// The interface language, re-read while the tray runs.
    language: Language,
    actions: ActionSender,
}

impl TrayState {
    fn hidden_count(&self) -> u64 {
        self.hidden_windows
            .1
            .values()
            .map(|&count| u64::from(count))
            .sum()
    }

    /// Concealed apps whose restore would ask for the app-lock password.
    fn locked_app_count(&self, counts: TicketCounts) -> usize {
        let hidden_apps = self.hidden_windows.1.values().filter(|&&n| n > 0).count();
        hidden_apps.saturating_sub(counts.hidden)
    }
}

/// Where the tray state lives. The agent uses the ksni handle. Tests use a
/// plain mutex, so the ticket-lock paths below run on real threads without a
/// StatusNotifier host.
trait TrayCell {
    /// Run `f` on the tray state. `None` means the tray has shut down.
    fn update<R>(&self, f: impl FnOnce(&mut TrayState) -> R) -> Option<R>;
}

impl TrayCell for Handle<TrayState> {
    fn update<R>(&self, f: impl FnOnce(&mut TrayState) -> R) -> Option<R> {
        Handle::update(self, f)
    }
}

/// The daemon reads a refresh and a restore make. Tests answer them from a
/// fake daemon that can pause between calls.
trait DaemonReads {
    fn list_apps(&self) -> zbus::Result<Vec<AppRow>>;
    fn relock_seconds(&self) -> zbus::Result<Vec<(String, u64)>>;
    fn window_states(&self) -> zbus::Result<Vec<String>>;
    fn refusals_since_lock(&self) -> zbus::Result<LockRefusals>;
}

impl DaemonReads for ManagerProxyBlocking<'_> {
    fn list_apps(&self) -> zbus::Result<Vec<AppRow>> {
        ManagerProxyBlocking::list_apps(self)
    }

    fn relock_seconds(&self) -> zbus::Result<Vec<(String, u64)>> {
        ManagerProxyBlocking::relock_seconds(self)
    }

    fn window_states(&self) -> zbus::Result<Vec<String>> {
        ManagerProxyBlocking::window_states(self)
    }

    fn refusals_since_lock(&self) -> zbus::Result<LockRefusals> {
        ManagerProxyBlocking::refusals_since_lock(self)
    }
}

/// Pick between the two texts for the interface language.
fn text(language: Language, zh: &'static str, en: &'static str) -> &'static str {
    match language {
        Language::ZhCn => zh,
        Language::En => en,
    }
}

/// Follow the language the settings window saves. The preference is a small
/// file, so re-reading it every couple of seconds is cheaper than a watcher
/// and still makes a change visible without restarting the tray.
fn watch_language(handle: Handle<TrayState>) -> ! {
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
fn ticketed_counts(apps: &[AppRow], hidden: &HashMap<String, u32>) -> TicketCounts {
    let mut counts = TicketCounts::default();
    for (id, unlocked, _, _) in apps {
        if !*unlocked {
            continue;
        }
        counts.total += 1;
        if hidden.contains_key(id) {
            counts.hidden += 1;
        }
    }
    counts
}

/// What one ticket poll should show. `Skip` keeps the last value because
/// shisad is offline, `Confirmed` replaces it with the daemon's ticket
/// counts, and `Unconfirmed` is a read that did not come back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TicketPoll {
    Skip,
    Confirmed(TicketCounts),
    Unconfirmed,
}

/// Decide the tray's ticket state for one poll. Kept apart from the loop so
/// the decisions can be tested without a live agent. The loop only asks for
/// a poll when a read is needed, so a missing read means the daemon did not
/// answer.
fn ticket_poll(
    hidden: &HashMap<String, u32>,
    offline: bool,
    read: Option<zbus::Result<Vec<AppRow>>>,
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
struct TicketReader(Option<Connection>);

impl TicketReader {
    /// The daemon's ticket counts for the current hidden set. `None` means
    /// the daemon could not be asked, which keeps the tray on the unconfirmed
    /// fallback, the same decision `ticket_poll` makes.
    fn read(&mut self, hidden: &HashMap<String, u32>) -> Option<TicketCounts> {
        if self.0.is_none() {
            // This read runs on the action thread, which also serves the tray
            // and the restore panel, under the same lock as the ticket poll
            // and the refresh. The connection's default timeout would hold
            // all of them for seconds when shisad hangs.
            self.0 = zbus::blocking::connection::Builder::system()
                .and_then(|builder| builder.method_timeout(DAEMON_READ_TIMEOUT).build())
                .ok();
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
fn apply_hidden_windows(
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
fn report_hidden_windows(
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

/// How long a ticket grant may take to show its window. One revision load can
/// wait up to `SCRIPT_START_TIMEOUT` (3 seconds) for the script
/// acknowledgement. The hold covers that wait so the ring keeps its color
/// during a restore. A hidden report that brings the window back ends it sooner.
const TICKET_GRANT_HOLD: Duration = Duration::from_secs(4);

/// Remember a ticket grant that should bring its window back. Only an app the
/// script still reports hidden needs the hold: a grant for a window that is
/// already visible changes no concealed state.
fn hold_ticket_grant(tray: &mut TrayState, app: &str, now: Instant) {
    if tray.hidden_windows.1.contains_key(app) {
        tray.ticket_grants
            .insert(app.to_string(), now + TICKET_GRANT_HOLD);
    }
}

/// Apply one daemon ticket report. A grant that should bring a concealed
/// window back starts a hold, and a revoked ticket ends any hold for that app:
/// a lock's confirmed zero count must reach the ring at once.
fn apply_state_change(tray: &mut TrayState, app: &str, unlocked: bool, now: Instant) {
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
fn publish_ticket_state(tray: &mut TrayState, ticketed: Option<TicketCounts>) {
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
fn apply_ticket_poll(tray: &mut TrayState, poll: TicketPoll) {
    match poll {
        TicketPoll::Skip => {}
        TicketPoll::Confirmed(ticketed) => publish_ticket_state(tray, Some(ticketed)),
        TicketPoll::Unconfirmed => publish_ticket_state(tray, None),
    }
}

/// Whether the background poll needs to read the daemon. A concealed window
/// always needs a read, and so does any ticket count until a read confirms
/// that no protected app has one. A missing count is unconfirmed, not zero.
fn needs_ticket_poll(hidden: &HashMap<String, u32>, ticketed: Option<TicketCounts>) -> bool {
    !hidden.is_empty() || ticketed.is_none_or(|counts| counts.total > 0)
}

/// Interpret a `RefusalsSinceLock` call. An older daemon that predates the
/// method reports no summary; any other bus error returns `None` so the tray
/// keeps its last known value instead of clearing it on a transient failure.
fn read_refusals(result: zbus::Result<LockRefusals>) -> Option<LockRefusals> {
    match result {
        Ok(refusals) => Some(refusals),
        Err(error) if method_absent(&error) => Some((0, 0, Vec::new())),
        Err(error) => {
            debug!("refusals since lock: {error}");
            None
        }
    }
}

fn resolve_app_names(ids: &[String]) -> Vec<String> {
    let env = Env::current();
    ids.iter().map(|id| display_name(id, &env)).collect()
}

/// Read the post-lock refusal summary under the ticket lock and publish it to
/// the tray when it changed. Desktop display names are resolved outside the
/// tray lock and only when the refused app list changed.
fn sync_refusals(
    tray: &impl TrayCell,
    ticket_sync: &Mutex<()>,
    read: impl FnOnce() -> Option<LockRefusals>,
    resolve: impl FnOnce(&[String]) -> Vec<String>,
) {
    let _sync = ticket_sync.lock().unwrap();
    let Some((generation, count, app_ids)) = read() else {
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
fn watch_ticket_state(handle: Handle<TrayState>, ticket_sync: &Mutex<()>) {
    let mut connection: Option<Connection> = None;
    loop {
        thread::sleep(Duration::from_secs(2));
        let poll = poll_tickets(&handle, ticket_sync, || {
            if connection.is_none() {
                connection = Connection::system().ok();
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
fn poll_tickets(
    tray: &impl TrayCell,
    ticket_sync: &Mutex<()>,
    read: impl FnOnce() -> Option<zbus::Result<Vec<AppRow>>>,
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

impl Tray for TrayState {
    fn id(&self) -> String {
        "shisa-agent".into()
    }

    fn title(&self) -> String {
        "Shisa".into()
    }

    fn category(&self) -> Category {
        Category::SystemServices
    }

    fn status(&self) -> Status {
        if self.offline {
            Status::NeedsAttention
        } else {
            Status::Active
        }
    }

    fn icon_name(&self) -> String {
        if self.offline {
            return OFFLINE_ICON.into();
        }
        if let Some(counts) = self.ticketed
            && let Some(step) = mixed_ring_step(self.locked_app_count(counts), counts.total)
        {
            return mixed_ring_icon(step);
        }
        match self.ticketed {
            Some(counts) if counts.total > 0 => RESTORABLE_ICON,
            _ if self.hidden_count() > 0 => LOCKED_ICON,
            Some(_) => "shisa-tray-symbolic",
            None => RESTORABLE_ICON,
        }
        .into()
    }

    fn attention_icon_name(&self) -> String {
        OFFLINE_ICON.into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let mut description = if self.offline {
            text(
                self.language,
                "shisad 不在线，保护暂停",
                "shisad is offline, protection paused",
            )
            .to_string()
        } else {
            match (self.protected_count, self.language) {
                (1, Language::ZhCn) => "1 个应用受保护".to_string(),
                (count, Language::ZhCn) => format!("{count} 个应用受保护"),
                (1, Language::En) => "1 app protected".to_string(),
                (count, Language::En) => format!("{count} apps protected"),
            }
        };
        if let Some(last_lock) = &self.last_lock {
            description.push_str(&match self.language {
                Language::ZhCn => format!("\n上次上锁：{last_lock}"),
                Language::En => format!("\nLast lock: {last_lock}"),
            });
        }
        if !self.offline
            && let Some(refusals) =
                lock_refusals_text(self.refusals.count, &self.refusals.app_names, self.language)
        {
            description.push('\n');
            description.push_str(&refusals);
        }
        let hidden = self.hidden_count();
        if hidden > 0 {
            description.push_str(&match (hidden, self.language) {
                (1, Language::ZhCn) => "\nShisa 已隐藏 1 个窗口".to_string(),
                (hidden, Language::ZhCn) => format!("\nShisa 已隐藏 {hidden} 个窗口"),
                (1, Language::En) => "\nShisa hid 1 window".to_string(),
                (hidden, Language::En) => format!("\nShisa hid {hidden} windows"),
            });
            match self.ticketed {
                Some(counts) if counts.hidden > 0 => {
                    description.push_str(&match (counts.hidden, self.language) {
                        (1, Language::ZhCn) => "\n其中 1 个应用可免密还原".to_string(),
                        (counts, Language::ZhCn) => format!("\n其中 {counts} 个应用可免密还原"),
                        (1, Language::En) => {
                            "\n1 app can restore without the app-lock password".to_string()
                        }
                        (counts, Language::En) => {
                            format!("\n{counts} apps can restore without the app-lock password")
                        }
                    });
                }
                Some(_) => {
                    description.push_str(text(
                        self.language,
                        "\n恢复需要应用锁密码",
                        "\nRestoring asks for the app-lock password",
                    ));
                }
                // `None` means no daemon read has confirmed the ticket state.
                // Saying the password is required would turn an unknown state
                // into a claim the tray cannot support.
                None => {
                    description.push_str(text(
                        self.language,
                        "\n还原凭证状态未确认",
                        "\nThe restore ticket state is unconfirmed",
                    ));
                }
            }
            if let Some(counts) = self.ticketed {
                let others = counts.total.saturating_sub(counts.hidden);
                if others > 0 {
                    description.push_str(&match (others, self.language) {
                        (1, Language::ZhCn) => {
                            "\n另有 1 个应用可在宽限期内免密启动".to_string()
                        }
                        (others, Language::ZhCn) => {
                            format!("\n另有 {others} 个应用可在宽限期内免密启动")
                        }
                        (1, Language::En) => {
                            "\n1 more app can launch without the app-lock password in its grace period"
                                .to_string()
                        }
                        (others, Language::En) => {
                            format!(
                                "\n{others} more apps can launch without the app-lock password in their grace period"
                            )
                        }
                    });
                }
            }
        } else {
            match self.ticketed {
                Some(counts) if counts.total > 0 => {
                    description.push_str(&match (counts.total, self.language) {
                        (1, Language::ZhCn) => {
                            "\n1 个应用可在宽限期内免密启动".to_string()
                        }
                        (counts, Language::ZhCn) => {
                            format!("\n{counts} 个应用可在宽限期内免密启动")
                        }
                        (1, Language::En) => {
                            "\n1 app can launch without the app-lock password in its grace period"
                                .to_string()
                        }
                        (counts, Language::En) => {
                            format!(
                                "\n{counts} apps can launch without the app-lock password in their grace period"
                            )
                        }
                    });
                }
                // No concealed window and no confirmed read. The ring stays
                // out of the safe state, and the tooltip says why.
                None => {
                    description.push_str(text(
                        self.language,
                        "\n免密状态未确认",
                        "\nThe password-free state is unconfirmed",
                    ));
                }
                Some(_) => {}
            }
        }
        ksni::ToolTip {
            icon_name: self.icon_name(),
            title: "Shisa".into(),
            description,
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        if let Err(error) = self.actions.send(Action::OpenRestore) {
            warn!("tray: {error}");
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        use ksni::menu::MenuItem::Separator;
        let send = |action: fn() -> Action| -> Box<dyn Fn(&mut TrayState) + Send> {
            let actions = self.actions.clone();
            Box::new(move |_this: &mut TrayState| {
                if let Err(error) = actions.send(action()) {
                    warn!("tray: {error}");
                }
            })
        };
        // A disabled row that only says "Lock protected apps" leaves the
        // reason to the tooltip. The menu is read on its own, so the reason
        // belongs in the label.
        let lock_label = if self.offline {
            text(
                self.language,
                "锁定受保护应用（离线）",
                "Lock protected apps (offline)",
            )
        } else if self.protected_count == 0 {
            text(self.language, "没有受保护的应用", "No protected apps")
        } else {
            text(self.language, "锁定受保护应用", "Lock protected apps")
        };
        vec![
            StandardItem {
                label: text(self.language, "恢复窗口…", "Restore windows…").into(),
                activate: send(|| Action::OpenRestore),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: lock_label.into(),
                enabled: !self.offline && self.protected_count > 0,
                activate: send(|| Action::LockAll),
                ..Default::default()
            }
            .into(),
            Separator,
            StandardItem {
                label: text(self.language, "打开设置", "Open settings").into(),
                activate: send(|| Action::OpenSettings),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// What the process arguments ask for. The agent has no argument of its own,
/// so an unknown one must stop here instead of starting a tray that could
/// take the window bus name from the real agent.
#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Agent,
    Notifications(Vec<String>),
    Usage,
}

const USAGE: &str = "Usage: shisa-agent\n       shisa-agent notifications status [--format=toml]\n       shisa-agent notifications reset --apply";

/// Split the arguments before any connection is opened. `None` for the
/// program name is already consumed by the caller. Everything that is not
/// `notifications` becomes `Usage`, never the agent: `shisa-agent --help`
/// once started a second tray that took over the window bus name.
fn parse_mode(mut args: impl Iterator<Item = std::ffi::OsString>) -> std::io::Result<Mode> {
    match args.next() {
        None => Ok(Mode::Agent),
        Some(command) if command == "notifications" => args
            .map(|arg| {
                arg.into_string()
                    .map_err(|_| std::io::Error::other("arguments must be UTF-8"))
            })
            .collect::<std::io::Result<Vec<_>>>()
            .map(Mode::Notifications),
        Some(_) => Ok(Mode::Usage),
    }
}

fn main() -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .without_time()
        .init();

    let mode = match parse_mode(std::env::args_os().skip(1)) {
        Ok(mode) => mode,
        Err(error) => {
            eprintln!("shisa-agent: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    match mode {
        Mode::Usage => {
            eprintln!("{USAGE}");
            return std::process::ExitCode::FAILURE;
        }
        Mode::Notifications(args) => {
            return match notifications::command(&args) {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("notifications: {error}");
                    std::process::ExitCode::FAILURE
                }
            };
        }
        Mode::Agent => {}
    }

    let (actions_tx, actions_rx) = mpsc::sync_channel(ACTION_QUEUE_CAPACITY);
    let queued = Arc::new(Mutex::new(0));
    let bus_actions = ActionSender::new(
        actions_tx.clone(),
        queued.clone(),
        ACTION_QUEUE_CAPACITY - TRUSTED_ACTION_RESERVE,
    );
    let trusted_actions =
        ActionSender::new(actions_tx.clone(), queued.clone(), ACTION_QUEUE_CAPACITY);
    let tray_actions = ActionSender::new(actions_tx, queued.clone(), ACTION_QUEUE_CAPACITY);
    // The backend is filled once the session connection is up. The action
    // thread uses it to bring windows back after an unlock and to bring an
    // already open settings window to the front. The tracker is shared with
    // the window service and the refresh.
    let backend = SharedBackend::default();
    let tracker: Arc<Mutex<window::Tracker>> = Arc::default();
    // Serializes every read of the daemon's ticket state with the tray update
    // that publishes it. Without it, a read taken before a lock or unlock
    // could land after a fresher read and leave the ring on the wrong color
    // until the next poll (docs/subsystems/window-management.md).
    let ticket_sync: Arc<Mutex<()>> = Arc::default();
    // Two refreshes must read and publish in the same order. This serializes
    // whole refreshes, while ticket_sync stays scoped to the count publish so
    // a slow window-state sync cannot block the ticket poll or a KWin report.
    let refresh_sync: Arc<Mutex<()>> = Arc::default();
    let faillock_notifier: Arc<Mutex<FaillockNotifier>> = Arc::default();
    let tray = TrayState {
        protected_count: 0,
        hidden_windows: Default::default(),
        ticketed: None,
        last_lock: None,
        refusals: LockRefusalSummary::default(),
        offline: true,
        ticket_grants: Default::default(),
        language: i18n::current(),
        actions: tray_actions,
    };
    // The user unit starts with the graphical session, which can precede
    // plasmashell registering the StatusNotifierWatcher. Treat a missing
    // watcher as offline and let ksni register once it appears, rather than
    // failing the process on that startup race.
    let handle = match tray.assume_sni_available(true).spawn() {
        Ok(handle) => handle,
        Err(e) => {
            error!("tray: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    {
        let handle = handle.clone();
        thread::Builder::new()
            .name("language".into())
            .spawn(move || watch_language(handle))
            .expect("language thread");
    }
    {
        let handle = handle.clone();
        let ticket_sync = ticket_sync.clone();
        thread::Builder::new()
            .name("tickets".into())
            .spawn(move || watch_ticket_state(handle, &ticket_sync))
            .expect("ticket thread");
    }
    {
        let backend = backend.clone();
        let handle = handle.clone();
        let dnd_hinted = Arc::new(AtomicBool::new(false));
        let ticket_sync = ticket_sync.clone();
        let queued = queued.clone();
        let faillock_notifier = faillock_notifier.clone();
        thread::Builder::new()
            .name("actions".into())
            .spawn(move || {
                action_loop(
                    actions_rx,
                    queued,
                    &backend,
                    &handle,
                    &dnd_hinted,
                    &ticket_sync,
                    &faillock_notifier,
                )
            })
            .expect("actions thread");
    }

    let conn = match Connection::system() {
        Ok(conn) => conn,
        Err(e) => {
            error!("system bus: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };

    let session = window::start(&backend, tracker.clone(), bus_actions, trusted_actions);
    if session.is_some() {
        media::start();
    }

    // A window that lost focus longer than its app's delay is hidden
    // without dropping the app's ticket. The timer only asks shisad to hide
    // it; the StateChanged that follows makes the backend hide it.
    {
        let conn = conn.clone();
        let tracker = tracker.clone();
        thread::Builder::new()
            .name("relock".into())
            .spawn(move || relock_loop(&conn, &tracker))
            .expect("relock thread");
    }

    // One connection carries everything: the registration, the signals shisad
    // sends to this unique name, and the checks on shisad's bus name.
    {
        let conn = conn.clone();
        let handle = handle.clone();
        let backend = backend.clone();
        let tracker = tracker.clone();
        let ticket_sync = ticket_sync.clone();
        let refresh_sync = refresh_sync.clone();
        let faillock_notifier = faillock_notifier.clone();
        thread::Builder::new()
            .name("signals".into())
            .spawn(move || {
                signal_loop(
                    &conn,
                    &handle,
                    &backend,
                    &tracker,
                    &ticket_sync,
                    &refresh_sync,
                    &faillock_notifier,
                )
            })
            .expect("signals thread");
    }
    supervise(
        &conn,
        &handle,
        &backend,
        &tracker,
        &ticket_sync,
        &refresh_sync,
    );
}

/// The bus says when shisad's name gets or loses its owner.
fn owner_changes(conn: &Connection) -> zbus::Result<MessageIterator> {
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender("org.freedesktop.DBus")?
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg(0, BUS_NAME)?
        .build();
    MessageIterator::for_match_rule(rule, conn, None)
}

/// Register whenever shisad appears, and say so when it goes away. The bus
/// announces both, so the loop sleeps in between. Without that signal it
/// falls back to asking every few seconds.
fn supervise(
    conn: &Connection,
    handle: &Handle<TrayState>,
    backend: &SharedBackend,
    tracker: &Arc<Mutex<window::Tracker>>,
    ticket_sync: &Mutex<()>,
    refresh_sync: &Arc<Mutex<()>>,
) -> ! {
    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let subscribed = match owner_changes(conn) {
        Ok(stream) => thread::Builder::new()
            .name("owner".into())
            .spawn(move || {
                for message in stream {
                    if message.is_err() || wake_tx.send(()).is_err() {
                        break;
                    }
                }
            })
            .is_ok(),
        Err(e) => {
            warn!("cannot watch shisad's bus name, polling instead: {e}");
            false
        }
    };
    // A registration is repeated now and then in case shisad lost it.
    let mut interval = if subscribed {
        Duration::from_secs(60)
    } else {
        Duration::from_secs(3)
    };
    let mut online = false;
    loop {
        // Each pass follows an owner change or the timer, and registers
        // again: a restarted shisad starts with an empty registry.
        let present = name_has_owner(conn, BUS_NAME);
        if present {
            match ManagerProxyBlocking::new(conn).and_then(|manager| manager.register_agent()) {
                Ok(()) => {
                    if !online {
                        info!("registered with shisad");
                        online = true;
                        let _ = handle.update(|tray| tray.offline = false);
                    }
                    if let Ok(manager) = ManagerProxyBlocking::new(conn) {
                        refresh(
                            handle,
                            &manager,
                            backend,
                            tracker,
                            ticket_sync,
                            refresh_sync,
                        );
                    }
                }
                Err(e) => warn!("register: {e}"),
            }
        } else if !present && online {
            info!("shisad is gone");
            online = false;
            let _ = handle.update(|tray| {
                tray.offline = true;
                tray.refusals = LockRefusalSummary::default();
            });
        }
        match wake_rx.recv_timeout(interval) {
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                interval = Duration::from_secs(3);
                thread::sleep(interval);
            }
        }
    }
}

fn name_has_owner(conn: &Connection, name: &str) -> bool {
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &(name,),
    )
    .ok()
    .and_then(|reply| reply.body().deserialize::<bool>().ok())
    .unwrap_or(false)
}

/// Handle the signals shisad sends to this agent. Runs for the life of the
/// process: the connection to the bus stays up across shisad restarts.
fn signal_loop(
    conn: &Connection,
    handle: &Handle<TrayState>,
    backend: &SharedBackend,
    tracker: &Arc<Mutex<window::Tracker>>,
    ticket_sync: &Arc<Mutex<()>>,
    refresh_sync: &Arc<Mutex<()>>,
    faillock_notifier: &Arc<Mutex<FaillockNotifier>>,
) {
    // One worker for the whole life of the process. The thread that receives
    // the signals must not scan the desktop files itself.
    let portable = portable::PortableStops::start();
    let rule = match MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(BUS_NAME)
        .and_then(|rule| rule.interface(INTERFACE))
        .map(|rule| rule.build())
    {
        Ok(rule) => rule,
        Err(e) => {
            error!("match rule: {e}");
            std::process::exit(1);
        }
    };
    let mut signals = match MessageIterator::for_match_rule(rule, conn, None) {
        Ok(signals) => signals,
        Err(e) => {
            // Without the match the tray would keep claiming online while no
            // StateChanged arrives. Exit so the user unit retries with a
            // fresh connection, and let systemd's start limit stop a
            // persistent policy denial instead of running signal-less.
            error!("signals: {e}");
            std::process::exit(1);
        }
    };
    for message in &mut signals {
        let message = match message {
            Ok(message) => message,
            Err(e) => {
                // A lagging receiver must not end the loop: the tray would
                // keep claiming to be online while no state change ever
                // arrives. A closed connection is different. The rest of
                // the agent keeps using it, so exit and let the user unit
                // start a process with a fresh connection and subscriptions.
                if conn.is_closed() {
                    error!("system bus connection closed, restarting the agent");
                    std::process::exit(1);
                }
                warn!("signal stream: {e}");
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        let Some(member) = message.header().member().map(|m| m.as_str().to_string()) else {
            continue;
        };
        if member == "GlobalLocked"
            && let Ok(manager) = ManagerProxyBlocking::new(conn)
        {
            sync_refusals(
                handle,
                ticket_sync,
                || Some(read_refusals(manager.refusals_since_lock()).unwrap_or((0, 0, Vec::new()))),
                resolve_app_names,
            );
            match manager.clear_clipboard_on_lock() {
                Ok(true) => clipboard::clear_session_clipboard(),
                Ok(false) => {}
                // An older daemon cannot send this signal, so a failed read
                // here is unexpected and should stay out of the lock result.
                Err(error) => debug!("clipboard cleanup setting: {error}"),
            }
        }
        if member == "StateChanged"
            && let Ok(manager) = ManagerProxyBlocking::new(conn)
        {
            // A grant that brings a concealed window back shows it within a
            // script poll and at most one revision load. Hold the ring's
            // previous color until the hidden report confirms the restore.
            if let Ok((app, unlocked)) = message.body().deserialize::<(String, bool)>() {
                let _ =
                    handle.update(|tray| apply_state_change(tray, &app, unlocked, Instant::now()));
            }
            refresh(
                handle,
                &manager,
                backend,
                tracker,
                ticket_sync,
                refresh_sync,
            );
        }
        if member == "LaunchRefused"
            && let Ok((app,)) = message.body().deserialize::<(String,)>()
        {
            // The denied exec leaves Portable's controller and an empty
            // sandbox alive. Stop it so a retry can execute the target again.
            // The signal arrives on the system bus and the controller is on
            // the session bus.
            portable.stop(&app);
            if let Ok(manager) = ManagerProxyBlocking::new(conn) {
                sync_refusals(
                    handle,
                    ticket_sync,
                    || read_refusals(manager.refusals_since_lock()),
                    resolve_app_names,
                );
                maybe_notify_faillock(&manager, faillock_notifier, true);
            }
        }
        if member == "SessionUnlocked" {
            // KWin drops the window changes the script makes while the lock
            // screen is still up. The unlock hint arrives a moment before
            // the surface is gone, so reapply after a short wait,
            // twice to cover a slower fade.
            info!("screen unlocked, reapplying window permissions");
            let backend = backend.clone();
            let handle = handle.clone();
            let tracker = tracker.clone();
            let conn = conn.clone();
            let ticket_sync = ticket_sync.clone();
            let refresh_sync = refresh_sync.clone();
            thread::spawn(move || {
                for delay in [Duration::from_millis(300), Duration::from_millis(1200)] {
                    thread::sleep(delay);
                    if let Ok(manager) = ManagerProxyBlocking::new(&conn) {
                        refresh(
                            &handle,
                            &manager,
                            &backend,
                            &tracker,
                            &ticket_sync,
                            &refresh_sync,
                        );
                    }
                    if let Some(backend) = backend.lock().unwrap().as_mut() {
                        backend.reapply();
                    }
                }
            });
        }
    }
    // The stream ends only when the system bus connection closes. The
    // supervisor and the focus reporter still hold that connection, so this
    // process cannot recover on its own. Exit with a failure so the user
    // unit restarts it with new connections and match rules.
    error!("signal stream ended, restarting the agent");
    std::process::exit(1);
}

fn refresh(
    handle: &Handle<TrayState>,
    manager: &ManagerProxyBlocking<'_>,
    backend: &SharedBackend,
    tracker: &Arc<Mutex<window::Tracker>>,
    ticket_sync: &Mutex<()>,
    refresh_sync: &Mutex<()>,
) {
    refresh_with(
        handle,
        manager,
        backend,
        tracker,
        (ticket_sync, refresh_sync),
        |read, protected, allowed| {
            media::publish(read, protected, allowed);
            notifications::sync(read, protected, allowed, manager);
        },
    );
}

/// Read the daemon and apply its state to the tray, the window layer, and the
/// notifications. `publish` hands the window state to the notification layer.
/// The agent passes `notifications::sync`. Tests pass a recorder so the lock
/// and read-number ordering can run against a fake daemon.
fn refresh_with(
    tray: &impl TrayCell,
    manager: &impl DaemonReads,
    backend: &SharedBackend,
    tracker: &Mutex<window::Tracker>,
    (ticket_sync, refresh_sync): (&Mutex<()>, &Mutex<()>),
    publish: impl FnOnce(u64, &[String], &[String]),
) {
    // Two refreshes must read and publish in the same order. Serialize the
    // whole sequence, and keep ticket_sync only around the count publication
    // so a slow window-state sync cannot block the ticket poll or a KWin
    // report.
    let _refresh = refresh_sync.lock().unwrap();
    let apps = {
        // Publish the protected and ticket counts under the ticket lock, from
        // one daemon read, before the window-state sync. A failed WindowStates
        // call must not leave the tray's lock action disabled with a stale
        // zero. The lock keeps a read taken before a lock or unlock from
        // landing after a fresher read.
        let _sync = ticket_sync.lock().unwrap();
        let Ok(apps) = manager.list_apps() else {
            return;
        };
        let _ = tray.update(|tray| {
            let ticketed = ticketed_counts(&apps, &tray.hidden_windows.1);
            tray.protected_count = apps.len();
            publish_ticket_state(tray, Some(ticketed));
        });
        apps
    };
    sync_refusals(
        tray,
        ticket_sync,
        || read_refusals(manager.refusals_since_lock()),
        resolve_app_names,
    );
    // The unfocus delays change with the settings, which a `StateChanged`
    // does not cover. Read them on every refresh. A failed call keeps the
    // last good map: a transient bus error is not a reason to drop the clock
    // of every app.
    match manager.relock_seconds() {
        Ok(relock) => {
            tracker.lock().unwrap().relock = relock.into_iter().collect();
        }
        Err(e) => warn!("relock seconds: {e}"),
    }
    // Hide or show the windows of the protected apps to match the window
    // state shisad just reported. Locks and activations land here. The
    // window state is separate from the tickets, so an expiring ticket does
    // not hide a window that is still in use.
    let protected: Vec<String> = apps.iter().map(|(id, _, _, _)| id.clone()).collect();
    // A failed call is not "nothing is allowed". Keep the window layer as it
    // is rather than hiding every protected window on a transient error.
    let mut backend = backend.lock().unwrap();
    let allowed = match manager.window_states() {
        Ok(allowed) => {
            let read = notifications::next_read();
            // A window that is not allowed any more is hidden. A relock clock
            // started before the lock must not survive it, or it would hide
            // the window again shortly after the user unlocks and shows it.
            tracker.lock().unwrap().retain_allowed(&allowed);
            if let Some(backend) = backend.as_mut() {
                backend.refresh(&protected, &allowed);
            }
            (read, allowed)
        }
        Err(e) => {
            warn!("window states: {e}");
            return;
        }
    };
    drop(backend);
    // Notifications follow the window state. This runs after the windows,
    // outside the backend lock, because each write starts kwriteconfig6. The
    // read number keeps a restore that read earlier from undoing it.
    let (read, allowed) = allowed;
    publish(read, &protected, &allowed);
}

fn action_loop(
    rx: Receiver<Action>,
    queued: Arc<Mutex<usize>>,
    backend: &SharedBackend,
    handle: &Handle<TrayState>,
    dnd_hinted: &AtomicBool,
    ticket_sync: &Mutex<()>,
    faillock_notifier: &Arc<Mutex<FaillockNotifier>>,
) {
    let mut tickets = TicketReader::default();
    for action in rx {
        *queued.lock().unwrap() -= 1;
        match action {
            Action::LockAll => match lock("") {
                Ok(()) => {
                    notify_lock_result(handle, dnd_hinted, &check_lock(backend));
                }
                Err(e) => {
                    let language = i18n::current();
                    let message = match language {
                        Language::ZhCn => format!("锁定受保护应用失败：{e}"),
                        Language::En => format!("Locking protected apps failed: {e}"),
                    };
                    notify_lock(handle, &message, None, false, NOTIFY_PROBLEM_TIMEOUT_MS);
                }
            },
            Action::VerifyLockReport(reply) => {
                let report = check_lock(backend);
                // The caller gets its report before the notification, which
                // can wait on a desktop notification service that stopped
                // answering.
                let _ = reply.send(report.clone());
                notify_lock_result(handle, dnd_hinted, &report);
            }
            Action::Unlock(request) => unlock(&request.app, backend, faillock_notifier),
            Action::AppWindowClosed(app) => hide_after_window_close(&app),
            Action::HiddenWindows(version, counts) => {
                report_hidden_windows(handle, ticket_sync, version, counts, |hidden| {
                    tickets.read(hidden)
                });
            }
            Action::OpenSettings => open_settings(backend, false),
            Action::OpenRestore => open_settings(backend, true),
        }
    }
}

fn lock(app: &str) -> zbus::Result<()> {
    let conn = Connection::system()?;
    ManagerProxyBlocking::new(&conn)?.lock(app)
}

/// The compositor reported that the last window of a protected app closed.
/// Drop the app's window permission while keeping its ticket, so a reopen
/// within the grace period still asks no password. `Hide` is a no-op when
/// the app has no permission. The daemon's `StateChanged` that follows
/// makes the window layer apply the new state.
fn hide_after_window_close(app: &str) {
    let result = (|| -> zbus::Result<()> {
        // Keep a hung shisad from holding the action thread, which also
        // serves the tray menu and restores.
        let conn = zbus::blocking::connection::Builder::system()?
            .method_timeout(DAEMON_READ_TIMEOUT)
            .build()?;
        ManagerProxyBlocking::new(&conn)?.hide(app)
    })();
    match result {
        Ok(()) => debug!(app, "last window closed, dropped window permission"),
        Err(e) => warn!("hide after window close ({app}): {e}"),
    }
}

/// Run the window check. `None` from the closure means the check could not
/// run: the system bus or the daemon failed, or an unlock raced the check.
fn check_lock(backend: &SharedBackend) -> LockReport {
    let (generation, check) = (|| -> Option<(u64, Result<WindowReport, NoReport>)> {
        let mut backend = backend.lock().unwrap();
        // No backend means the agent has no window layer at all, for example
        // because the session has no runtime directory. Say so instead of
        // reporting a state that was never checked.
        let Some(backend) = backend.as_mut() else {
            return Some((0, Err(NoReport::NoWindowLayer)));
        };
        // The daemon reads stay short so a hung shisad does not hold the
        // action thread and the caller's report.
        let conn = zbus::blocking::connection::Builder::system()
            .ok()?
            .method_timeout(DAEMON_READ_TIMEOUT)
            .build()
            .ok()?;
        let manager = ManagerProxyBlocking::new(&conn).ok()?;
        let protected = manager
            .list_apps()
            .ok()?
            .into_iter()
            .map(|row| row.0)
            .collect::<Vec<_>>();
        let allowed = manager.window_states().ok()?;
        if !allowed.is_empty() {
            return None;
        }
        let check = backend.verify(&protected, &allowed);
        // An unlock can complete while the backend is applying the check.
        if !manager.window_states().ok()?.is_empty() {
            return None;
        }
        Some(check)
    })()
    .unwrap_or((0, Err(NoReport::Unconfirmed)));
    lock_report(generation, check)
}

/// Put a check's result in the tray and a notification. The report caller
/// sends the result over the bus before this runs.
fn notify_lock_result(handle: &Handle<TrayState>, dnd_hinted: &AtomicBool, report: &LockReport) {
    let language = i18n::current();
    let concealed = report.3 > 0;
    let text = lock_notification(report, language, notifications::coverage(), || {
        should_hint_dnd(dnd_hinted)
    });
    let timeout = if report.0 == LOCK_CONFIRMED {
        NOTIFY_TIMEOUT_MS
    } else {
        NOTIFY_PROBLEM_TIMEOUT_MS
    };
    notify_lock(handle, &text.summary, text.hint, concealed, timeout);
}

/// The D-Bus shape of one check: status, backend generation, matched and
/// concealed windows, and the apps with a window that stayed visible.
fn lock_report(generation: u64, check: Result<WindowReport, NoReport>) -> LockReport {
    match check {
        Ok(report) => {
            // A report that matched more windows than it concealed is not a
            // confirmation even when no app was named: an app id that cannot
            // be put in the missed list still leaves its window visible.
            let status = if !report.missed.is_empty() {
                LOCK_PARTIAL
            } else if report.matched == report.hidden {
                LOCK_CONFIRMED
            } else {
                LOCK_UNCONFIRMED
            };
            (
                status,
                generation,
                report.matched as u64,
                report.hidden as u64,
                report.missed,
            )
        }
        Err(NoReport::Unconfirmed) => (LOCK_UNCONFIRMED, generation, 0, 0, Vec::new()),
        Err(NoReport::NoWindowLayer) => (LOCK_NO_LAYER, generation, 0, 0, Vec::new()),
    }
}

/// One lock result. `hint` is advice for the notification popup only: the
/// tray tooltip keeps `summary`, because it stays on screen long after the
/// popup that the hint explains has expired.
struct LockNotification {
    summary: String,
    hint: Option<&'static str>,
}

fn lock_notification(
    report: &LockReport,
    language: Language,
    coverage: notifications::Coverage,
    should_hint_dnd: impl FnOnce() -> bool,
) -> LockNotification {
    use notifications::Coverage::{Complete, Disabled, Partial, Unconfirmed};
    let hint = match (report.3, coverage, language) {
        (0, _, _) | (_, Complete, _) => None,
        (_, Disabled, _) if !should_hint_dnd() => None,
        (_, Disabled, Language::ZhCn) => Some("可开启勿扰以减少通知弹窗。新通知仍会进入通知历史。"),
        (_, Disabled, Language::En) => Some(
            "Consider Do Not Disturb to silence popups. New notifications still appear in history.",
        ),
        (_, Partial, Language::ZhCn) => Some(
            "仅部分受保护应用开启了通知隐藏或静音。勿扰期间，这些应用的新通知仍会出现在通知历史中。",
        ),
        (_, Partial, Language::En) => Some(
            "Only some protected apps have notification hiding or muting enabled. During Do Not Disturb, their new notifications still appear in history.",
        ),
        (_, Unconfirmed, Language::ZhCn) => {
            Some("未能确认通知隐藏或静音状态。受保护应用的通知可能仍然可见。")
        }
        (_, Unconfirmed, Language::En) => Some(
            "Notification hiding or muting could not be confirmed. Protected apps’ notifications may still be visible.",
        ),
    };
    LockNotification {
        summary: lock_report_text(report, language),
        hint,
    }
}

fn notify_lock(
    handle: &Handle<TrayState>,
    summary: &str,
    hint: Option<&str>,
    concealed: bool,
    timeout_ms: i32,
) {
    let mut message = summary.to_string();
    if let Some(hint) = hint {
        message.push('\n');
        message.push_str(hint);
    }
    info!("{message}");
    let _ = handle.update(|tray| tray.last_lock = Some(summary.to_string()));
    let icon = if concealed {
        LOCKED_ICON
    } else {
        "shisa-tray-symbolic"
    };
    notify(&message, timeout_ms, icon);
}

/// Send one notification. Lock results are confirmations with no action,
/// and every lock gets its own popup so a repeated lock is confirmed again
/// after the previous result has expired. The focus-loss hint shares this
/// path.
fn notify(message: &str, timeout_ms: i32, icon: &str) -> bool {
    let result = (|| -> zbus::Result<u32> {
        // A hung notification service must not hold the action thread after
        // the lock result is already known.
        let conn = zbus::blocking::connection::Builder::session()?
            .method_timeout(Duration::from_millis(750))
            .build()?;
        let proxy = Proxy::new(
            &conn,
            NOTIFY_SERVICE,
            "/org/freedesktop/Notifications",
            NOTIFY_SERVICE,
        )?;
        let hints = HashMap::<String, zbus::zvariant::Value>::new();
        let id = proxy.call(
            "Notify",
            &(
                "Shisa",
                0u32,
                icon,
                "Shisa",
                message,
                Vec::<String>::new(),
                hints,
                timeout_ms,
            ),
        )?;
        Ok(id)
    })();
    match result {
        Ok(_) => true,
        Err(e) => {
            warn!("notification: {e}");
            false
        }
    }
}

/// Explain the first focus-loss hide. The relock loop must not block on a
/// notification service that stopped answering, so the send runs on its own
/// thread. The flag is released when the notification cannot be delivered,
/// and a later hide tries again.
fn hint_relock_once() {
    if RELOCK_HINTED.swap(true, Ordering::Relaxed) {
        return;
    }
    if RELOCK_HINT_ATTEMPTS.fetch_add(1, Ordering::Relaxed) >= RELOCK_HINT_MAX_ATTEMPTS {
        // Stop spawning a thread per hide for a service that is not going to
        // show the hint. The flag stays set, so later hides stay silent.
        return;
    }
    thread::spawn(|| {
        // Do Not Disturb means the notification would be suppressed. Release
        // the one-time flag so a later hide can explain itself once DND is
        // off, instead of spending the hint on an invisible popup.
        if do_not_disturb() == Some(true) {
            RELOCK_HINTED.store(false, Ordering::Relaxed);
            return;
        }
        let message = match i18n::current() {
            Language::ZhCn => "窗口失焦后已自动隐藏。左键点击 Shisa 托盘图标可以打开恢复面板。",
            Language::En => {
                "The window was hidden after losing focus. Left-click the Shisa tray icon to open the restore panel."
            }
        };
        if !notify(message, NOTIFY_PROBLEM_TIMEOUT_MS, LOCKED_ICON) {
            RELOCK_HINTED.store(false, Ordering::Relaxed);
        }
    });
}

/// Plasma's effective Do Not Disturb state, read from the notification
/// service. `None` means the property is absent, the service is not running,
/// or the session bus is unavailable.
fn do_not_disturb() -> Option<bool> {
    // A hung plasmashell can still own the name, so the property read gets a
    // short timeout instead of the connection's default 25 seconds. The lock
    // notification must not wait on a desktop that stopped answering.
    let conn = zbus::blocking::connection::Builder::session()
        .ok()?
        .method_timeout(Duration::from_millis(750))
        .build()
        .ok()?;
    // Reading the property can activate the notification service and block
    // when plasmashell is not running. The name check keeps a lock from
    // waiting on that.
    if !name_has_owner(&conn, NOTIFY_SERVICE) {
        return None;
    }
    let reply = conn
        .call_method(
            Some(NOTIFY_SERVICE),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(NOTIFY_SERVICE, "Inhibited"),
        )
        .ok()?;
    let value = reply
        .body()
        .deserialize::<zbus::zvariant::OwnedValue>()
        .ok()?;
    bool::try_from(value).ok()
}

/// Whether to add the Do Not Disturb reminder. A known false is worth saying
/// on every lock. An unknown state is Plasma-specific, so remind once per
/// session instead of on every lock.
fn should_hint_dnd(shown: &AtomicBool) -> bool {
    match do_not_disturb() {
        Some(true) => false,
        Some(false) => true,
        None => !shown.swap(true, Ordering::Relaxed),
    }
}

/// Notify the desktop when a refused launch or failed unlock happened while
/// `shisa-lock` is locked by `pam_faillock`. `async_send` moves the D-Bus
/// notification call off the signal loop so a stalled notification daemon
/// cannot block incoming `shisad` signals.
fn maybe_notify_faillock(
    manager: &ManagerProxyBlocking<'_>,
    notifier: &Mutex<FaillockNotifier>,
    async_send: bool,
) {
    let Ok(row) = manager.faillock_status() else {
        return;
    };
    let message = notifier
        .lock()
        .unwrap()
        .maybe_message(row, Instant::now(), i18n::current());
    let Some(message) = message else {
        return;
    };
    if async_send {
        thread::spawn(move || {
            notify(&message, NOTIFY_PROBLEM_TIMEOUT_MS, LOCKED_ICON);
        });
    } else {
        notify(&message, NOTIFY_PROBLEM_TIMEOUT_MS, LOCKED_ICON);
    }
}

/// Show one hidden app again from the tray. A valid ticket from the last
/// authentication is enough, so the desktop's polkit box only appears once
/// the grace period has run out. The action thread is separate, so the menu
/// stays responsive while the box waits.
fn unlock(app: &str, backend: &SharedBackend, faillock_notifier: &Mutex<FaillockNotifier>) {
    let result = (|| -> zbus::Result<bool> {
        let conn = Connection::system()?;
        let manager = ManagerProxyBlocking::new(&conn)?;
        if manager.window_states()?.iter().any(|id| id == app) {
            return Ok(false);
        }
        // Restore the window from its current ticket when possible.
        match manager.unhide(app) {
            Ok(true) => {
                info!(app, "window permission restored from its current ticket");
                return Ok(false);
            }
            Ok(false) => {}
            Err(e) => return Err(e),
        }
        manager.unlock(app)?;
        Ok(true)
    })();
    match result {
        Ok(authenticated) => {
            if authenticated {
                info!(app, "unlock authenticated");
            }
            restore_window(app, backend);
        }
        Err(e) => {
            warn!("unlock: {e}");
            if let Ok(conn) = zbus::blocking::connection::Builder::system()
                .and_then(|builder| builder.method_timeout(DAEMON_READ_TIMEOUT).build())
                && let Ok(manager) = ManagerProxyBlocking::new(&conn)
            {
                maybe_notify_faillock(&manager, faillock_notifier, false);
            }
        }
    }
}

fn restore_window(app: &str, backend: &SharedBackend) {
    let confirmed = (|| -> Option<bool> {
        let conn = Connection::system().ok()?;
        let manager = ManagerProxyBlocking::new(&conn).ok()?;
        restore_with(app, &manager, backend, |read, protected, allowed| {
            media::publish(read, protected, allowed);
            notifications::sync(read, protected, allowed, &manager)
        })
    })();
    if confirmed != Some(true) {
        notify(
            text(
                i18n::current(),
                "窗口恢复未确认",
                "Window restore was not confirmed",
            ),
            NOTIFY_PROBLEM_TIMEOUT_MS,
            "shisa-tray-symbolic",
        );
    }
}

/// Read the protected apps and the window state under the backend lock, bring
/// `app`'s window back, and hand both reads to `publish`. `None` means a read
/// failed or there is no window layer.
///
/// The restore publishes the protected apps it read together with the
/// allowance. A newer read number replaces an older one whole, so a refresh
/// that found a newly protected app and lost the race to this restore cannot
/// leave that app out (BP-46 in docs/bug-properties.md). Unhide sends no
/// StateChanged, so no later refresh would repair it.
fn restore_with(
    app: &str,
    manager: &impl DaemonReads,
    backend: &SharedBackend,
    publish: impl FnOnce(u64, &[String], &[String]),
) -> Option<bool> {
    let (read, protected, allowed, shown) = {
        let mut backend = backend.lock().unwrap();
        let backend = backend.as_mut()?;
        let protected = manager
            .list_apps()
            .ok()?
            .into_iter()
            .map(|row| row.0)
            .collect::<Vec<_>>();
        let allowed = manager.window_states().ok()?;
        let read = notifications::next_read();
        let shown =
            allowed.iter().any(|id| id == app) && backend.restore(&protected, &allowed, app);
        (read, protected, allowed, shown)
    };
    // Publish outside the backend lock: the notification writes start
    // kwriteconfig6. The policy is read under the notification journal lock.
    publish(read, &protected, &allowed);
    Some(shown)
}

/// Hide an app whose window sat unfocused longer than its configured delay.
/// This drops the window permission but keeps the app's ticket, so restoring
/// the window inside the grace period does not ask for authentication again.
/// The StateChanged that follows makes the backend hide the window.
fn relock_loop(conn: &Connection, tracker: &Arc<Mutex<window::Tracker>>) -> ! {
    loop {
        // Short enough that the immediate preset feels immediate, cheap
        // enough to leave running.
        thread::sleep(Duration::from_millis(250));
        let due = tracker.lock().unwrap().take_due(Instant::now());
        if due.is_empty() {
            continue;
        }
        let Ok(manager) = ManagerProxyBlocking::new(conn) else {
            continue;
        };
        for app in due {
            if !tracker.lock().unwrap().may_relock(&app) {
                continue;
            }
            info!(%app, "window sat unfocused, hiding it");
            let hidden = match manager.hide(&app) {
                Ok(()) => true,
                Err(e) => {
                    warn!("relock {app}: {e}");
                    false
                }
            };
            if hidden {
                hint_relock_once();
            }
        }
    }
}

/// The display variables the systemd user manager knows about and this
/// process lacks.
///
/// A user unit can start before the compositor exports `WAYLAND_DISPLAY` or
/// `DISPLAY` to the manager, so the agent's own environment may not have
/// them. The settings window is GTK and aborts during startup without one
/// (`gtk::rt::init` fails), so the missing values are copied from the manager
/// onto the child.
fn display_env() -> Vec<(String, String)> {
    select_display_vars(manager_environment(), |key| env::var_os(key).is_some())
}

/// The whole environment the session's systemd user manager exports.
fn manager_environment() -> Vec<String> {
    let Ok(connection) = Connection::session() else {
        return Vec::new();
    };
    let Ok(manager) = Proxy::new(
        &connection,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    ) else {
        return Vec::new();
    };
    manager
        .get_property::<Vec<String>>("Environment")
        .unwrap_or_default()
}

/// Keep the manager's display variables that `present` does not already
/// report.
fn select_display_vars(
    variables: Vec<String>,
    present: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    const KEYS: [&str; 3] = ["WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY"];
    variables
        .into_iter()
        .filter_map(|entry| {
            entry
                .split_once('=')
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
        })
        .filter(|(key, _)| KEYS.contains(&key.as_str()) && !present(key))
        .collect()
}

fn open_settings(backend: &SharedBackend, restore: bool) {
    // The absolute settings path keeps a user-writable directory earlier in
    // PATH from supplying the launcher. SHISA_SETTINGS_BIN overrides it for
    // development. Arch, Fedora, and Debian install the settings binary and
    // systemd-run at these paths.
    let bin = env::var_os("SHISA_SETTINGS_BIN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/usr/bin/shisa-settings".into());
    let missing = display_env();
    if !missing.is_empty() {
        debug!(
            keys = missing.len(),
            "settings: display env from the user manager"
        );
    }
    // The agent's user unit is a cgroup. Stopping or restarting it would kill
    // every process in that group, including an open settings window. A
    // transient scope gives the window its own lifetime, so the user can
    // keep reading the health line while the agent is down.
    let mut settings = Command::new("/usr/bin/systemd-run");
    settings
        .args(["--user", "--scope", "--collect", "--quiet", "--"])
        .arg(bin);
    if restore {
        settings.arg("--restore-windows");
    }
    settings.envs(missing);
    match settings.spawn() {
        // The agent outlives every settings process, so each launch that
        // nobody waits for stays a zombie. A second instance exits at once
        // under Tauri's single-instance plugin, so the count grows quickly.
        Ok(child) => {
            info!("settings opened");
            // The tray brings an already open settings window forward. Wayland
            // ignores the toolkit's focus request without an activation token,
            // so ask the backend for it, the same way it restores an
            // app. Two tries cover a window that is still being created.
            if !restore {
                let backend = backend.clone();
                thread::spawn(move || {
                    for delay in [Duration::from_millis(300), Duration::from_millis(900)] {
                        thread::sleep(delay);
                        if let Some(backend) = backend.lock().unwrap().as_mut() {
                            backend.activate(BUS_NAME);
                        }
                    }
                });
            }
            thread::spawn(move || {
                let mut child = child;
                let _ = child.wait();
            });
        }
        Err(e) => error!("settings: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_notifications_subcommand_reaches_the_agent() {
        use std::ffi::OsString;

        let cases = [
            (vec![], Mode::Agent),
            (vec!["notifications"], Mode::Notifications(vec![])),
            (
                vec!["notifications", "status", "--format=toml"],
                Mode::Notifications(vec!["status".into(), "--format=toml".into()]),
            ),
            (vec!["--help"], Mode::Usage),
            (vec!["status"], Mode::Usage),
        ];
        for (args, expected) in cases {
            let parsed = parse_mode(args.clone().into_iter().map(OsString::from)).unwrap();
            assert_eq!(parsed, expected, "arguments {args:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_notifications_argument_that_is_not_utf8_is_refused() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let args = [
            OsString::from("notifications"),
            OsString::from_vec(vec![0xff]),
        ];
        assert!(parse_mode(args.into_iter()).is_err());
    }

    fn tray_action_channel() -> (ActionSender, Receiver<Action>) {
        let (tx, rx) = mpsc::sync_channel(ACTION_QUEUE_CAPACITY);
        (
            ActionSender::new(tx, Arc::new(Mutex::new(0)), ACTION_QUEUE_CAPACITY),
            rx,
        )
    }

    #[test]
    fn a_launch_refused_body_deserializes_to_the_app() {
        let message = zbus::Message::signal("/Test", "io.Test", "LaunchRefused")
            .unwrap()
            .build(&("app",))
            .unwrap();
        assert_eq!(
            message.body().deserialize::<(String,)>().unwrap(),
            ("app".to_string(),)
        );
    }

    #[test]
    fn faillock_notifier_rate_limits_and_resets_when_cleared() {
        let mut notifier = FaillockNotifier::default();
        let locked = (true, true, 3, 3, 420);
        let unlocked = (true, false, 0, 3, 0);
        let t0 = Instant::now();

        let first = notifier.maybe_message(locked, t0, Language::ZhCn);
        assert!(first.as_deref().is_some_and(|m| m.contains("pam_faillock")));
        assert_eq!(
            notifier.maybe_message(locked, t0 + Duration::from_secs(10), Language::ZhCn),
            None
        );
        assert!(
            notifier
                .maybe_message(
                    locked,
                    t0 + FAILLOCK_NOTIFY_COOLDOWN + Duration::from_secs(1),
                    Language::En
                )
                .as_deref()
                .is_some_and(|m| m.contains("sudo faillock --user shisa-lock --reset"))
        );
        assert_eq!(
            notifier.maybe_message(
                unlocked,
                t0 + FAILLOCK_NOTIFY_COOLDOWN + Duration::from_secs(2),
                Language::En
            ),
            None
        );
        // Clearing the lockout lets a subsequent lockout notify immediately.
        assert!(
            notifier
                .maybe_message(
                    locked,
                    t0 + FAILLOCK_NOTIFY_COOLDOWN + Duration::from_secs(3),
                    Language::En
                )
                .is_some()
        );
    }

    #[test]
    fn the_action_queue_refuses_work_when_it_is_full() {
        let (tx, requests) = mpsc::sync_channel(1);
        let queued = Arc::new(Mutex::new(0));
        let actions = ActionSender::new(tx, queued.clone(), 1);
        assert!(actions.send(Action::OpenSettings).is_ok());
        assert_eq!(
            actions.send(Action::OpenRestore),
            Err("too many pending window actions")
        );
        assert!(matches!(requests.recv(), Ok(Action::OpenSettings)));
        *queued.lock().unwrap() -= 1;
        assert!(actions.send(Action::OpenRestore).is_ok());
    }

    #[test]
    fn the_tray_keeps_a_reserve_when_bus_callers_fill_the_queue() {
        let (tx, requests) = mpsc::sync_channel(ACTION_QUEUE_CAPACITY);
        let queued = Arc::new(Mutex::new(0));
        let bus = ActionSender::new(
            tx.clone(),
            queued.clone(),
            ACTION_QUEUE_CAPACITY - TRUSTED_ACTION_RESERVE,
        );
        let tray = ActionSender::new(tx, queued.clone(), ACTION_QUEUE_CAPACITY);
        for _ in 0..(ACTION_QUEUE_CAPACITY - TRUSTED_ACTION_RESERVE) {
            assert!(bus.send(Action::OpenRestore).is_ok());
        }
        assert_eq!(
            bus.send(Action::OpenRestore),
            Err("too many pending window actions")
        );
        assert!(tray.send(Action::LockAll).is_ok());
        for _ in 0..(ACTION_QUEUE_CAPACITY - TRUSTED_ACTION_RESERVE + 1) {
            assert!(requests.try_recv().is_ok());
            *queued.lock().unwrap() -= 1;
        }
    }

    #[test]
    fn tray_menu_offers_restore_lock_and_settings() {
        let (actions, requests) = tray_action_channel();
        let mut tray = TrayState {
            hidden_windows: ((1, 1), HashMap::from([("org.kde.kate".into(), 2)])),
            ticketed: None,
            protected_count: 2,
            last_lock: Some("已收起 2 个窗口".into()),
            refusals: LockRefusalSummary::default(),
            offline: false,
            ticket_grants: Default::default(),
            language: Language::ZhCn,
            actions,
        };
        let menu = tray.menu();
        let [
            MenuItem::Standard(restore),
            MenuItem::Standard(lock_all),
            MenuItem::Separator,
            MenuItem::Standard(settings),
        ] = menu.as_slice()
        else {
            panic!("expected restore, lock all and settings with a separator");
        };

        assert_eq!(lock_all.label, "锁定受保护应用");
        assert!(tray.tool_tip().description.contains("已隐藏 2 个窗口"));
        (restore.activate)(&mut tray);
        assert!(matches!(requests.try_recv(), Ok(Action::OpenRestore)));
        (lock_all.activate)(&mut tray);
        assert!(matches!(requests.try_recv(), Ok(Action::LockAll)));
        (settings.activate)(&mut tray);
        assert!(matches!(requests.try_recv(), Ok(Action::OpenSettings)));
    }

    #[test]
    fn lock_all_is_disabled_without_protected_apps() {
        let (actions, _requests) = tray_action_channel();
        let tray = TrayState {
            hidden_windows: Default::default(),
            ticketed: None,
            protected_count: 0,
            last_lock: None,
            refusals: LockRefusalSummary::default(),
            offline: false,
            ticket_grants: Default::default(),
            language: Language::ZhCn,
            actions,
        };
        let menu = tray.menu();
        let MenuItem::Standard(lock_all) = &menu[1] else {
            panic!("expected lock all");
        };
        assert!(!lock_all.enabled);
        assert!(lock_all.label.contains("没有受保护的应用"));
    }

    #[test]
    fn lock_all_names_an_offline_daemon_in_the_tray_menu() {
        let (actions, _requests) = tray_action_channel();
        let tray = TrayState {
            hidden_windows: Default::default(),
            ticketed: None,
            protected_count: 2,
            last_lock: None,
            refusals: LockRefusalSummary::default(),
            offline: true,
            ticket_grants: Default::default(),
            language: Language::En,
            actions,
        };
        let menu = tray.menu();
        let MenuItem::Standard(lock_all) = &menu[1] else {
            panic!("expected lock all");
        };
        assert!(!lock_all.enabled);
        assert_eq!(lock_all.label, "Lock protected apps (offline)");
    }

    #[test]
    fn the_tray_icon_shows_the_normal_locked_and_password_free_states() {
        let (actions, _requests) = tray_action_channel();
        let mut tray = TrayState {
            hidden_windows: Default::default(),
            ticketed: Some(TicketCounts::default()),
            protected_count: 1,
            last_lock: None,
            refusals: LockRefusalSummary::default(),
            offline: false,
            ticket_grants: Default::default(),
            language: Language::ZhCn,
            actions,
        };
        assert_eq!(tray.icon_name(), "shisa-tray-symbolic");
        // A ticket with no concealed window can still launch or reopen an
        // app without the password, so the ring leaves the safe state.
        tray.ticketed = Some(TicketCounts {
            hidden: 0,
            total: 1,
        });
        assert_eq!(tray.icon_name(), RESTORABLE_ICON);
        // An unconfirmed read keeps the ring out of the safe state too.
        tray.ticketed = None;
        assert_eq!(tray.icon_name(), RESTORABLE_ICON);
        tray.hidden_windows = ((1, 1), HashMap::from([("org.kde.kate".into(), 2)]));
        // A concealed window with no daemon confirmation stays locked.
        assert_eq!(tray.icon_name(), LOCKED_ICON);
        tray.ticketed = Some(TicketCounts::default());
        assert_eq!(tray.icon_name(), LOCKED_ICON);
        // Kate still needs the password while another app is password-free,
        // so the ring splits half blue and half amber.
        tray.ticketed = Some(TicketCounts {
            hidden: 0,
            total: 1,
        });
        assert_eq!(tray.icon_name(), "shisa-tray-mixed-4-symbolic");
        tray.ticketed = Some(TicketCounts {
            hidden: 1,
            total: 1,
        });
        assert_eq!(tray.icon_name(), RESTORABLE_ICON);
        tray.offline = true;
        assert_eq!(tray.icon_name(), OFFLINE_ICON);
    }

    #[test]
    fn the_tray_tooltip_names_the_password_free_hidden_apps() {
        let (actions, _requests) = tray_action_channel();
        let mut tray = TrayState {
            hidden_windows: (
                (1, 1),
                HashMap::from([("org.kde.kate".into(), 2), ("org.kde.okular".into(), 1)]),
            ),
            ticketed: Some(TicketCounts {
                hidden: 1,
                total: 2,
            }),
            protected_count: 2,
            last_lock: None,
            refusals: LockRefusalSummary::default(),
            offline: false,
            ticket_grants: Default::default(),
            language: Language::ZhCn,
            actions,
        };
        let description = tray.tool_tip().description;
        assert!(description.contains("已隐藏 3 个窗口"));
        assert!(description.contains("其中 1 个应用可免密还原"));
        assert!(description.contains("另有 1 个应用可在宽限期内免密启动"));
        tray.ticketed = Some(TicketCounts {
            hidden: 0,
            total: 0,
        });
        assert!(tray.tool_tip().description.contains("恢复需要应用锁密码"));
        tray.language = Language::En;
        tray.ticketed = Some(TicketCounts {
            hidden: 2,
            total: 2,
        });
        assert!(
            tray.tool_tip()
                .description
                .contains("2 apps can restore without the app-lock password")
        );
    }

    #[test]
    fn the_tray_tooltip_explains_a_password_free_ticket_without_hidden_windows() {
        let mut tray = tray_without_hidden();
        tray.ticketed = Some(TicketCounts {
            hidden: 0,
            total: 1,
        });
        assert!(
            tray.tool_tip()
                .description
                .contains("1 个应用可在宽限期内免密启动")
        );
        tray.language = Language::En;
        assert!(
            tray.tool_tip()
                .description
                .contains("1 app can launch without the app-lock password")
        );
        tray.ticketed = None;
        assert!(
            tray.tool_tip()
                .description
                .contains("The password-free state is unconfirmed")
        );
    }

    #[test]
    fn the_tray_tooltip_does_not_claim_a_password_while_the_ticket_state_is_unknown() {
        let (actions, _requests) = tray_action_channel();
        let mut tray = TrayState {
            hidden_windows: ((1, 1), HashMap::from([("org.kde.kate".into(), 2)])),
            ticketed: None,
            protected_count: 1,
            last_lock: None,
            refusals: LockRefusalSummary::default(),
            offline: false,
            ticket_grants: Default::default(),
            language: Language::ZhCn,
            actions,
        };
        let description = tray.tool_tip().description;
        assert!(description.contains("已隐藏 2 个窗口"));
        assert!(description.contains("还原凭证状态未确认"));
        assert!(!description.contains("恢复需要应用锁密码"));
        tray.language = Language::En;
        let description = tray.tool_tip().description;
        assert!(description.contains("The restore ticket state is unconfirmed"));
        assert!(!description.contains("Restoring asks for the app-lock password"));
    }

    #[test]
    fn ticket_counts_separate_hidden_apps_from_all_ticketed_apps() {
        let apps: Vec<AppRow> = vec![
            ("org.kde.kate".into(), true, Vec::new(), Vec::new()),
            ("org.kde.okular".into(), true, Vec::new(), Vec::new()),
            ("org.kde.ark".into(), false, Vec::new(), Vec::new()),
        ];
        let hidden = HashMap::from([("org.kde.kate".into(), 2), ("org.kde.ark".into(), 1)]);
        assert_eq!(
            ticketed_counts(&apps, &hidden),
            TicketCounts {
                hidden: 1,
                total: 2
            }
        );
        assert_eq!(
            ticketed_counts(&apps, &HashMap::new()),
            TicketCounts {
                hidden: 0,
                total: 2
            }
        );
    }

    #[test]
    fn a_ticket_poll_counts_hidden_and_total_tickets() {
        let hidden = HashMap::from([("org.kde.kate".into(), 2)]);
        let apps: Vec<AppRow> = vec![
            ("org.kde.kate".into(), true, Vec::new(), Vec::new()),
            ("org.kde.ark".into(), false, Vec::new(), Vec::new()),
        ];
        // shisad offline: leave the last value alone.
        assert_eq!(ticket_poll(&hidden, true, None), TicketPoll::Skip);
        // A read counts both the concealed and the total ticketed apps.
        assert_eq!(
            ticket_poll(&hidden, false, Some(Ok(apps.clone()))),
            TicketPoll::Confirmed(TicketCounts {
                hidden: 1,
                total: 1
            })
        );
        // With nothing concealed, a read still reports the ticket that keeps
        // a launch password-free.
        assert_eq!(
            ticket_poll(&HashMap::new(), false, Some(Ok(apps))),
            TicketPoll::Confirmed(TicketCounts {
                hidden: 0,
                total: 1
            })
        );
        // A failed or missing read must not claim the password is needed.
        assert_eq!(
            ticket_poll(
                &hidden,
                false,
                Some(Err(zbus::Error::Failure("offline".into())))
            ),
            TicketPoll::Unconfirmed
        );
        assert_eq!(ticket_poll(&hidden, false, None), TicketPoll::Unconfirmed);
    }

    #[test]
    fn the_ticket_poll_stops_only_after_a_confirmed_empty_state() {
        let hidden = HashMap::from([("org.kde.kate".into(), 1)]);
        // A concealed window always needs a read, even with no ticket.
        assert!(needs_ticket_poll(&hidden, Some(TicketCounts::default())));
        // An unconfirmed count is not zero.
        assert!(needs_ticket_poll(&HashMap::new(), None));
        // A valid ticket needs reads until it expires.
        assert!(needs_ticket_poll(
            &HashMap::new(),
            Some(TicketCounts {
                hidden: 0,
                total: 1
            })
        ));
        // Only a confirmed empty state lets the two-second read stop.
        assert!(!needs_ticket_poll(
            &HashMap::new(),
            Some(TicketCounts::default())
        ));
    }

    fn tray_without_hidden() -> TrayState {
        let (actions, _requests) = tray_action_channel();
        TrayState {
            hidden_windows: Default::default(),
            ticketed: Some(TicketCounts::default()),
            protected_count: 1,
            last_lock: None,
            refusals: LockRefusalSummary::default(),
            offline: false,
            ticket_grants: Default::default(),
            language: Language::ZhCn,
            actions,
        }
    }

    #[test]
    fn a_hidden_report_publishes_its_ticket_counts_in_the_same_update() {
        let mut tray = tray_without_hidden();
        let counts = HashMap::from([("org.kde.motrix".into(), 1)]);
        // The focus-loss hide kept the ticket, so the ring goes from green
        // straight to amber instead of showing the unconfirmed blue first.
        assert!(apply_hidden_windows(
            &mut tray,
            (1, 1),
            counts.clone(),
            Some(TicketCounts {
                hidden: 1,
                total: 1,
            })
        ));
        assert_eq!(tray.icon_name(), RESTORABLE_ICON);
        // A report that could not be matched to tickets keeps the fallback,
        // and a stale report changes nothing.
        assert!(apply_hidden_windows(
            &mut tray,
            (1, 2),
            counts.clone(),
            None
        ));
        assert_eq!(tray.icon_name(), LOCKED_ICON);
        assert!(!apply_hidden_windows(
            &mut tray,
            (1, 1),
            counts,
            Some(TicketCounts {
                hidden: 1,
                total: 1,
            })
        ));
        assert_eq!(tray.icon_name(), LOCKED_ICON);
    }

    #[test]
    fn a_ticket_grant_holds_the_previous_color_until_its_window_returns() {
        let mut tray = tray_without_hidden();
        let counts = HashMap::from([("org.kde.motrix".into(), 1), ("org.kde.okular".into(), 1)]);
        // The locked blue before the user authenticates the restore.
        apply_hidden_windows(
            &mut tray,
            (1, 1),
            counts.clone(),
            Some(TicketCounts {
                hidden: 0,
                total: 0,
            }),
        );
        assert_eq!(tray.icon_name(), LOCKED_ICON);
        hold_ticket_grant(&mut tray, "org.kde.motrix", Instant::now());
        // The grant's read would count the app as amber, but KWin still
        // reports its window hidden.
        apply_ticket_poll(
            &mut tray,
            TicketPoll::Confirmed(TicketCounts {
                hidden: 1,
                total: 1,
            }),
        );
        assert_eq!(tray.icon_name(), LOCKED_ICON);
        // Once Motrix returns, its ticket turns half the ring amber while Okular
        // stays hidden and requires authentication.
        apply_hidden_windows(
            &mut tray,
            (1, 2),
            HashMap::from([("org.kde.okular".into(), 1)]),
            Some(TicketCounts {
                hidden: 0,
                total: 1,
            }),
        );
        assert!(tray.ticket_grants.is_empty());
        assert_eq!(tray.icon_name(), "shisa-tray-mixed-4-symbolic");
        apply_ticket_poll(&mut tray, TicketPoll::Confirmed(TicketCounts::default()));
        assert_eq!(tray.icon_name(), LOCKED_ICON);
    }

    #[test]
    fn an_expired_ticket_grant_stops_holding_the_color() {
        let mut tray = tray_without_hidden();
        let counts = HashMap::from([("org.kde.motrix".into(), 1)]);
        apply_hidden_windows(
            &mut tray,
            (1, 1),
            counts,
            Some(TicketCounts {
                hidden: 0,
                total: 0,
            }),
        );
        // The window never came back. The hold expires instead of freezing
        // the color forever.
        tray.ticket_grants.insert(
            "org.kde.motrix".into(),
            Instant::now() - Duration::from_secs(1),
        );
        apply_ticket_poll(
            &mut tray,
            TicketPoll::Confirmed(TicketCounts {
                hidden: 1,
                total: 1,
            }),
        );
        assert_eq!(tray.icon_name(), RESTORABLE_ICON);
    }

    #[test]
    fn a_confirmed_drop_bypasses_a_pending_ticket_grant() {
        let mut tray = tray_without_hidden();
        let counts = HashMap::from([("org.kde.motrix".into(), 1), ("org.kde.okular".into(), 1)]);
        apply_hidden_windows(
            &mut tray,
            (1, 1),
            counts,
            Some(TicketCounts {
                hidden: 1,
                total: 2,
            }),
        );
        assert_eq!(tray.icon_name(), "shisa-tray-mixed-5-symbolic");
        hold_ticket_grant(&mut tray, "org.kde.motrix", Instant::now());
        // The grant's own read is held back.
        apply_ticket_poll(
            &mut tray,
            TicketPoll::Confirmed(TicketCounts {
                hidden: 2,
                total: 2,
            }),
        );
        assert_eq!(tray.icon_name(), "shisa-tray-mixed-5-symbolic");
        // A lock revokes every ticket before the granted window returns. The
        // confirmed drop must reach the ring at once, not after the hold.
        apply_ticket_poll(
            &mut tray,
            TicketPoll::Confirmed(TicketCounts {
                hidden: 0,
                total: 0,
            }),
        );
        assert_eq!(tray.icon_name(), LOCKED_ICON);
    }

    #[test]
    fn a_revoked_ticket_cancels_its_grant_hold() {
        let mut tray = tray_without_hidden();
        let counts = HashMap::from([("org.kde.motrix".into(), 1)]);
        apply_hidden_windows(
            &mut tray,
            (1, 1),
            counts,
            Some(TicketCounts {
                hidden: 0,
                total: 0,
            }),
        );
        apply_state_change(&mut tray, "org.kde.motrix", true, Instant::now());
        assert_eq!(tray.ticket_grants.len(), 1);
        apply_state_change(&mut tray, "org.kde.motrix", false, Instant::now());
        assert!(tray.ticket_grants.is_empty());
        // With the hold gone, the next read applies.
        apply_ticket_poll(
            &mut tray,
            TicketPoll::Confirmed(TicketCounts {
                hidden: 1,
                total: 1,
            }),
        );
        assert_eq!(tray.icon_name(), RESTORABLE_ICON);
    }

    fn report(matched: u32, hidden: u32, missed: &[(&str, u32)]) -> WindowReport {
        WindowReport {
            matched,
            hidden,
            missed: missed
                .iter()
                .map(|(app, count)| ((*app).to_string(), *count))
                .collect(),
        }
    }

    #[test]
    fn the_notification_summary_matches_the_cli_for_the_same_lock_report() {
        let reports = [
            lock_report(1, Ok(report(0, 0, &[]))),
            lock_report(2, Ok(report(2, 2, &[]))),
            lock_report(3, Ok(report(3, 2, &[("shisa.test.missing", 1)]))),
            lock_report(4, Ok(report(2, 1, &[]))),
            lock_report(5, Err(NoReport::Unconfirmed)),
            lock_report(0, Err(NoReport::NoWindowLayer)),
        ];
        for report in &reports {
            for language in [Language::ZhCn, Language::En] {
                let notification =
                    lock_notification(report, language, notifications::Coverage::Disabled, || true);
                assert_eq!(notification.summary, lock_report_text(report, language));
            }
        }
        assert_eq!(
            lock_notification(
                &reports[1],
                Language::ZhCn,
                notifications::Coverage::Complete,
                || true
            )
            .summary,
            "启动已上锁，已收起 2/2 个受保护窗口"
        );
        assert_eq!(
            lock_notification(
                &reports[1],
                Language::En,
                notifications::Coverage::Complete,
                || true
            )
            .summary,
            "Lock applied. Hid 2 of 2 protected windows"
        );
    }

    #[test]
    fn a_lock_report_carries_the_status_and_counts() {
        let full = Ok(report(2, 2, &[]));
        assert_eq!(lock_report(7, full), (LOCK_CONFIRMED, 7, 2, 2, Vec::new()));

        let partial = Ok(report(3, 2, &[("org.kde.kate", 1)]));
        assert_eq!(
            lock_report(8, partial),
            (LOCK_PARTIAL, 8, 3, 2, vec![("org.kde.kate".to_string(), 1)])
        );

        assert_eq!(
            lock_report(9, Err(NoReport::Unconfirmed)),
            (LOCK_UNCONFIRMED, 9, 0, 0, Vec::new())
        );
        assert_eq!(
            lock_report(10, Ok(report(2, 1, &[]))),
            (LOCK_UNCONFIRMED, 10, 2, 1, Vec::new())
        );
        assert_eq!(
            lock_report(0, Err(NoReport::NoWindowLayer)),
            (LOCK_NO_LAYER, 0, 0, 0, Vec::new())
        );
    }

    #[test]
    fn the_dnd_hint_follows_a_lock_that_hid_something() {
        use notifications::Coverage::*;
        let full = lock_report(1, Ok(report(2, 2, &[])));
        let text = |coverage| lock_notification(&full, Language::ZhCn, coverage, || true);
        assert!(text(Disabled).summary.contains("已收起 2"));
        assert!(text(Disabled).hint.unwrap().contains("可开启勿扰"));
        assert!(text(Partial).hint.unwrap().contains("通知历史"));
        assert!(text(Unconfirmed).hint.unwrap().contains("可能仍然可见"));
        assert!(text(Complete).hint.is_none());
        assert!(
            lock_notification(&full, Language::En, Disabled, || false)
                .hint
                .is_none()
        );

        let none = lock_report(2, Ok(report(0, 0, &[])));
        assert!(
            lock_notification(&none, Language::ZhCn, Disabled, || unreachable!())
                .hint
                .is_none()
        );
    }

    #[test]
    fn only_missing_display_vars_are_copied() {
        let variables = vec![
            "WAYLAND_DISPLAY=wayland-1".to_string(),
            "DISPLAY=:0".to_string(),
            "XAUTHORITY=/run/user/1000/xauth".to_string(),
            "LANG=zh_CN.UTF-8".to_string(),
        ];
        let picked = select_display_vars(variables, |key| key == "WAYLAND_DISPLAY");
        assert_eq!(
            picked,
            vec![
                ("DISPLAY".to_string(), ":0".to_string()),
                ("XAUTHORITY".to_string(), "/run/user/1000/xauth".to_string()),
            ]
        );
    }

    // Meaningful only in a desktop session: it checks that the user manager's
    // exported environment reaches the settings process. Without a user
    // manager (CI containers have none) there is nothing to observe, and with
    // an exported WAYLAND_DISPLAY there is nothing to copy. Run it with:
    //   env -u WAYLAND_DISPLAY -u DISPLAY cargo test -p shisa-agent manager
    #[test]
    fn the_manager_supplies_wayland_display_when_the_agent_lacks_it() {
        let variables = manager_environment();
        let manager_exports_it = variables
            .iter()
            .any(|entry| entry.starts_with("WAYLAND_DISPLAY="));
        if env::var_os("WAYLAND_DISPLAY").is_some() || !manager_exports_it {
            return;
        }
        let picked = select_display_vars(variables, |key| env::var_os(key).is_some());
        assert!(
            picked.iter().any(|(key, _)| key == "WAYLAND_DISPLAY"),
            "the user manager did not report WAYLAND_DISPLAY: {picked:?}"
        );
    }

    #[test]
    fn a_complete_environment_gets_nothing() {
        let variables = vec!["WAYLAND_DISPLAY=wayland-1".to_string()];
        assert!(select_display_vars(variables, |_| true).is_empty());
    }

    #[test]
    fn the_tray_tooltip_shows_post_lock_refusals_when_online() {
        let mut tray = tray_without_hidden();
        tray.refusals = LockRefusalSummary {
            generation: 1,
            count: 2,
            app_ids: vec!["com.tencent.WeChat".into(), "org.telegram.desktop".into()],
            app_names: vec!["WeChat".into(), "Telegram".into()],
        };
        assert!(
            tray.tool_tip()
                .description
                .contains("上次锁定后有 2 次被拒绝的访问：WeChat、Telegram")
        );
        tray.language = Language::En;
        assert!(
            tray.tool_tip()
                .description
                .contains("2 refused attempts since last lock: WeChat, Telegram")
        );
        // Offline trays must not claim stale refusal counts from a daemon
        // that is no longer reachable.
        tray.offline = true;
        assert!(!tray.tool_tip().description.contains("refused"));
    }

    #[test]
    fn sync_refusals_caches_names_preserves_on_error_and_clears_on_reset() {
        let tray = Mutex::new(tray_without_hidden());
        let ticket_sync = Mutex::new(());
        let mut resolves = 0;

        sync_refusals(
            &tray,
            &ticket_sync,
            || Some((1, 1, vec!["wechat".into()])),
            |ids| {
                resolves += 1;
                ids.iter().map(|id| id.to_uppercase()).collect()
            },
        );
        assert_eq!(resolves, 1);
        assert_eq!(tray.lock().unwrap().refusals.app_names, vec!["WECHAT"]);

        // Same generation, count and apps: no redundant name resolution.
        sync_refusals(
            &tray,
            &ticket_sync,
            || Some((1, 1, vec!["wechat".into()])),
            |_| {
                resolves += 1;
                Vec::new()
            },
        );
        assert_eq!(resolves, 1);

        // Count increased for the same app list: keep resolved names without
        // walking desktop entries again.
        sync_refusals(
            &tray,
            &ticket_sync,
            || Some((1, 2, vec!["wechat".into()])),
            |_| {
                resolves += 1;
                Vec::new()
            },
        );
        assert_eq!(resolves, 1);
        assert_eq!(tray.lock().unwrap().refusals.count, 2);
        assert_eq!(tray.lock().unwrap().refusals.app_names, vec!["WECHAT"]);

        // Transient bus error keeps the last known summary instead of clearing it.
        sync_refusals(
            &tray,
            &ticket_sync,
            || None,
            |_| {
                resolves += 1;
                Vec::new()
            },
        );
        assert_eq!(tray.lock().unwrap().refusals.count, 2);

        // A new global lock resets the summary to zero.
        sync_refusals(
            &tray,
            &ticket_sync,
            || Some((2, 0, Vec::new())),
            |_| {
                resolves += 1;
                Vec::new()
            },
        );
        assert_eq!(resolves, 1);
        assert_eq!(tray.lock().unwrap().refusals.count, 0);
        assert!(tray.lock().unwrap().refusals.app_names.is_empty());
    }

    #[test]
    fn read_refusals_treats_only_missing_method_as_empty() {
        let call = zbus::Message::method_call("/Test", "RefusalsSinceLock")
            .unwrap()
            .build(&())
            .unwrap();
        let err = |name: &str| {
            let reply = zbus::Message::error(&call.header(), name)
                .unwrap()
                .build(&"test error")
                .unwrap();
            zbus::Error::from(reply)
        };
        assert_eq!(
            read_refusals(Err(err("org.freedesktop.DBus.Error.UnknownMethod"))),
            Some((0, 0, Vec::new()))
        );
        assert_eq!(
            read_refusals(Err(err("org.freedesktop.DBus.Error.TimedOut"))),
            None
        );
    }
}
