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

use ksni::blocking::{Handle, TrayMethods};
#[cfg(test)]
use ksni::{Tray, menu::MenuItem};
use shisa_core::dbus::{
    AppRow, BUS_NAME, FaillockRow, INTERFACE, LOCK_CONFIRMED, LOCK_NO_LAYER, LOCK_PARTIAL,
    LOCK_UNCONFIRMED, LockRefusals, LockReport, ManagerProxyBlocking, SETTINGS_BUS_NAME,
    SETTINGS_INTERFACE, SETTINGS_PATH, method_absent, service_absent,
};
use shisa_core::desktop::{Env, display_names};
use shisa_core::i18n::{self, Language, faillock_lockout_text, lock_report_text};
use std::collections::HashMap;
use std::env;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, error, info, warn};
use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::message::Type;

mod actions;
mod clipboard;
mod folders;
mod media;
mod notifications;
mod portable;
mod recent_files;
mod reconcile;
mod tray;
mod window;

use actions::{
    ACTION_QUEUE_CAPACITY, Action, ActionSender, QueueState, RestoreRequest,
    TRUSTED_ACTION_RESERVE, dispatch_actions,
};
use reconcile::{RefreshQueue, check_lock, restore_with};

#[cfg(test)]
mod races;
#[cfg(test)]
mod tray_properties;

use window::{NoReport, SharedBackend, WindowReport};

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
const NOTIFY_HINT_TIMEOUT_MS: i32 = 4_000;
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
    has_folders: bool,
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
    display_names(ids, &Env::current())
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

/// What the process arguments ask for. The agent has no argument of its own,
/// so an unknown one must stop here instead of starting a tray that could
/// take the window bus name from the real agent.
#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Agent,
    Notifications(Vec<String>),
    RecentFiles(Vec<String>),
    Usage,
}

const USAGE: &str = "Usage: shisa-agent\n       shisa-agent notifications status [--format=toml]\n       shisa-agent notifications reset --apply\n       shisa-agent recent-files sync\n       shisa-agent recent-files status --format=toml";

/// Split the arguments before any connection is opened. `None` for the
/// program name is already consumed by the caller. Everything that is not
/// `notifications` or `recent-files` becomes `Usage`, never the agent: `shisa-agent --help`
/// once started a second tray that took over the window bus name.
fn parse_mode(mut args: impl Iterator<Item = std::ffi::OsString>) -> std::io::Result<Mode> {
    match args.next() {
        None => Ok(Mode::Agent),
        Some(command) if command == "notifications" || command == "recent-files" => {
            let recent = command == "recent-files";
            let options = args
                .map(|arg| {
                    arg.into_string()
                        .map_err(|_| std::io::Error::other("arguments must be UTF-8"))
                })
                .collect::<std::io::Result<Vec<_>>>()?;
            if recent {
                Ok(Mode::RecentFiles(options))
            } else {
                Ok(Mode::Notifications(options))
            }
        }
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
        Mode::RecentFiles(args) => {
            return match recent_files::command(&args) {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("recent-files: {error}");
                    std::process::ExitCode::FAILURE
                }
            };
        }
        Mode::Agent => {}
    }

    let (actions_tx, actions_rx) = mpsc::sync_channel(ACTION_QUEUE_CAPACITY);
    let queued = Arc::<Mutex<QueueState>>::default();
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
    let faillock_notifier: Arc<Mutex<FaillockNotifier>> = Arc::default();
    let tray = TrayState {
        protected_count: 0,
        has_folders: false,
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
        let dnd_hinted = AtomicBool::new(false);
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

    let conn = match daemon_reads() {
        Ok(conn) => conn,
        Err(e) => {
            error!("system bus: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    {
        let conn = conn.clone();
        thread::Builder::new()
            .name("recent-files".into())
            .spawn(move || {
                if let Err(error) = recent_files::sync_from_daemon(&conn) {
                    debug!("recent-files settings: {error}");
                }
            })
            .expect("recent-files thread");
    }

    let session = window::start(&backend, tracker.clone(), bus_actions, trusted_actions);
    if session.is_some() {
        media::start();
        folders::start(faillock_notifier.clone());
        thread::Builder::new()
            .name("settings-prewarm".into())
            .spawn(prewarm_settings)
            .expect("settings-prewarm thread");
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

    let refresh = RefreshQueue::start(
        conn.clone(),
        handle.clone(),
        backend,
        tracker,
        ticket_sync.clone(),
    );
    // One connection carries everything: the registration, the signals shisad
    // sends to this unique name, and the checks on shisad's bus name.
    {
        let conn = conn.clone();
        let handle = handle.clone();
        let ticket_sync = ticket_sync.clone();
        let refresh = refresh.clone();
        let faillock_notifier = faillock_notifier.clone();
        thread::Builder::new()
            .name("signals".into())
            .spawn(move || {
                signal_loop(
                    &conn,
                    &handle,
                    &ticket_sync,
                    &refresh,
                    &queued,
                    &faillock_notifier,
                )
            })
            .expect("signals thread");
    }
    supervise(&conn, &handle, &refresh);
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
fn supervise(conn: &Connection, handle: &Handle<TrayState>, refresh: &RefreshQueue) -> ! {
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
                    refresh.request(false);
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
    ticket_sync: &Mutex<()>,
    refresh: &RefreshQueue,
    queued: &Mutex<QueueState>,
    faillock_notifier: &Mutex<FaillockNotifier>,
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
        if member == "FoldersChanged" {
            folders::sync_folders();
            refresh.request(false);
        }
        if member == "GlobalLocked" {
            queued.lock().unwrap().invalidate_restores();
            folders::sync_folders();
            refresh.request(false);
            let Ok(manager) = ManagerProxyBlocking::new(conn) else {
                continue;
            };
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
        if member == "StateChanged" {
            // A grant that brings a concealed window back shows it within a
            // script poll and at most one revision load. Hold the ring's
            // previous color until the hidden report confirms the restore.
            if let Ok((app, unlocked)) = message.body().deserialize::<(String, bool)>() {
                let _ =
                    handle.update(|tray| apply_state_change(tray, &app, unlocked, Instant::now()));
            }
            refresh.request(false);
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
            let refresh = refresh.clone();
            thread::spawn(move || {
                for delay in [Duration::from_millis(300), Duration::from_millis(1200)] {
                    thread::sleep(delay);
                    refresh.request(true);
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

fn action_loop(
    rx: Receiver<Action>,
    queued: Arc<Mutex<QueueState>>,
    backend: &SharedBackend,
    handle: &Handle<TrayState>,
    dnd_hinted: &AtomicBool,
    ticket_sync: &Mutex<()>,
    faillock_notifier: &Mutex<FaillockNotifier>,
) {
    let mut tickets = TicketReader::default();
    let mut settings = SettingsClient::default();
    dispatch_actions(
        rx,
        &queued,
        |request| unlock(request, backend, faillock_notifier),
        |action| {
            match action {
                Action::LockAll => {
                    complete_lock_all(
                        || lock("").map_err(|error| error.to_string()),
                        || check_lock(backend),
                        None,
                        |report| notify_lock_result(handle, dnd_hinted, report),
                        |error| notify_lock_failure(handle, error),
                    );
                }
                Action::LockAllWithReply(reply) => {
                    complete_lock_all(
                        || lock("").map_err(|error| error.to_string()),
                        || check_lock(backend),
                        Some(reply),
                        |report| notify_lock_result(handle, dnd_hinted, report),
                        |error| notify_lock_failure(handle, error),
                    );
                }
                Action::VerifyLockReport(reply) => {
                    let report = check_lock(backend);
                    // The caller gets its report before the notification, which
                    // can wait on a desktop notification service that stopped
                    // answering.
                    let _ = reply.send(report.clone());
                    notify_lock_result(handle, dnd_hinted, &report);
                }
                Action::Unlock(_) => unreachable!(),
                Action::AppWindowClosed(app) => hide_after_window_close(&app),
                Action::HiddenWindows(version, counts) => {
                    report_hidden_windows(handle, ticket_sync, version, counts, |hidden| {
                        tickets.read(hidden)
                    });
                }
                Action::OpenSettings => open_settings(backend, &mut settings, false),
                Action::OpenRestore => open_settings(backend, &mut settings, true),
            }
        },
    );
}

fn daemon_reads() -> zbus::Result<Connection> {
    zbus::blocking::connection::Builder::system()?
        .method_timeout(DAEMON_READ_TIMEOUT)
        .build()
}

fn lock(app: &str) -> zbus::Result<()> {
    let conn = Connection::system()?;
    ManagerProxyBlocking::new(&conn)?.lock(app)
}

fn complete_lock_all(
    lock: impl FnOnce() -> Result<(), String>,
    check: impl FnOnce() -> LockReport,
    reply: Option<futures_channel::oneshot::Sender<Result<LockReport, String>>>,
    notify_report: impl FnOnce(&LockReport),
    notify_failure: impl FnOnce(&str),
) {
    let result = lock().map(|()| check());
    if let Some(reply) = reply {
        let _ = reply.send(result.clone());
    }
    match &result {
        Ok(report) => notify_report(report),
        Err(error) => notify_failure(error),
    }
}

fn notify_lock_failure(handle: &Handle<TrayState>, error: &str) {
    let language = i18n::current();
    let message = match language {
        Language::ZhCn => format!("全局锁定未完成：{}", i18n::error_text(error, language)),
        Language::En => format!("Lock incomplete: {error}"),
    };
    notify_lock(handle, &message, None, false, NOTIFY_PROBLEM_TIMEOUT_MS);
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
        let conn = daemon_reads()?;
        ManagerProxyBlocking::new(&conn)?.hide(app)
    })();
    match result {
        Ok(()) => debug!(app, "last window closed, dropped window permission"),
        Err(e) => warn!("hide after window close ({app}): {e}"),
    }
}

/// Run the window check. `None` from the closure means the check could not
/// run: the system bus or the daemon failed, or an unlock raced the check.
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
        (_, Partial, Language::ZhCn) => {
            Some("仅部分受保护应用已开启通知隐藏。开启勿扰时，已开启应用的新通知仍会进入通知历史。")
        }
        (_, Partial, Language::En) => Some(
            "Only some protected apps have notification hiding enabled. During Do Not Disturb, notifications from those apps still appear in history.",
        ),
        (_, Unconfirmed, Language::ZhCn) => {
            Some("未能确认通知隐藏状态，受保护应用的通知可能仍然可见。")
        }
        (_, Unconfirmed, Language::En) => Some(
            "Notification hiding could not be confirmed. Protected apps’ notifications may still be visible.",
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
    match shisa_core::dbus::notify(message, timeout_ms, icon) {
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
            Language::ZhCn => "窗口失焦后已隐藏，左键托盘图标可恢复。",
            Language::En => "Window hidden on focus loss. Left-click the tray icon to restore.",
        };
        if !notify(message, NOTIFY_HINT_TIMEOUT_MS, LOCKED_ICON) {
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
/// the grace period has run out. The unlock pins the lock generations the
/// ticket check read, so a lock that invalidates this restore after that
/// check still refuses the ticket instead of granting the one it revoked.
fn unlock(
    request: &RestoreRequest,
    backend: &SharedBackend,
    faillock_notifier: &Mutex<FaillockNotifier>,
) {
    let app = request.app.as_str();
    let result = (|| -> zbus::Result<bool> {
        let conn = Connection::system()?;
        let manager = ManagerProxyBlocking::new(&conn)?;
        if manager.window_states()?.iter().any(|id| id == app) {
            return Ok(false);
        }
        if !request.is_current() {
            return Ok(false);
        }
        let (restored, generations) = manager.unhide(app)?;
        if restored {
            info!(app, "window permission restored from its current ticket");
            return Ok(false);
        }
        if !request.is_current() {
            return Ok(false);
        }
        manager.unlock_if_current(app, generations)?;
        Ok(true)
    })();
    if !request.is_current() {
        return;
    }
    match result {
        Ok(authenticated) => {
            if authenticated {
                info!(app, "unlock authenticated");
            }
            restore_window(app, backend);
        }
        Err(e) => {
            warn!("unlock: {e}");
            if let Ok(conn) = daemon_reads()
                && let Ok(manager) = ManagerProxyBlocking::new(&conn)
            {
                maybe_notify_faillock(&manager, faillock_notifier, false);
            }
        }
    }
}

fn restore_window(app: &str, backend: &SharedBackend) {
    let confirmed = (|| -> Option<bool> {
        let conn = daemon_reads().ok()?;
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

const DISPLAY_ENV_KEYS: [&str; 3] = ["WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY"];
const SETTINGS_ACTIVATE_TIMEOUT: Duration = Duration::from_secs(1);
/// Delay the background settings prewarm briefly so it does not compete with
/// early graphical-session startup and lets the compositor export display vars.
const SETTINGS_PREWARM_DELAY: Duration = Duration::from_millis(1500);

/// Copy only display variables the agent lacks, skipping the systemd user
/// manager query entirely when every display variable is already present.
fn missing_display_env(
    present: impl Fn(&str) -> bool,
    read_manager: impl FnOnce() -> Vec<String>,
) -> Vec<(String, String)> {
    if DISPLAY_ENV_KEYS.iter().all(|key| present(key)) {
        return Vec::new();
    }
    select_display_vars(read_manager(), present)
}

/// The display variables the systemd user manager knows about and this
/// process lacks.
///
/// A user unit can start before the compositor exports `WAYLAND_DISPLAY` or
/// `DISPLAY` to the manager, so the agent's own environment may not have
/// them. The GPUI settings window cannot open without one, so the missing
/// values are copied from the manager onto the child.
fn display_env_with(session: Option<&Connection>) -> Vec<(String, String)> {
    missing_display_env(
        |key| env::var_os(key).is_some(),
        || manager_environment_on(session),
    )
}

/// The whole environment the session's systemd user manager exports.
#[cfg(test)]
fn manager_environment() -> Vec<String> {
    manager_environment_on(None)
}

fn manager_environment_on(session: Option<&Connection>) -> Vec<String> {
    let owned;
    let connection = match session {
        Some(conn) => conn,
        None => {
            let Ok(conn) = Connection::session() else {
                return Vec::new();
            };
            owned = conn;
            &owned
        }
    };
    let Ok(manager) = Proxy::new(
        connection,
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
    variables
        .into_iter()
        .filter_map(|entry| {
            entry
                .split_once('=')
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
        })
        .filter(|(key, _)| DISPLAY_ENV_KEYS.contains(&key.as_str()) && !present(key))
        .collect()
}

fn has_graphical_display(missing: &[(String, String)], present: impl Fn(&str) -> bool) -> bool {
    ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .any(|key| present(key) || missing.iter().any(|(name, _)| name == key))
}

fn settings_session_connection() -> zbus::Result<Connection> {
    zbus::blocking::connection::Builder::session()?
        .method_timeout(SETTINGS_ACTIVATE_TIMEOUT)
        .build()
}

/// Reuses one session-bus connection on the action thread for activating an
/// already resident settings process and querying missing display variables.
#[derive(Default)]
struct SettingsClient(Option<Connection>);

impl SettingsClient {
    fn connection(&mut self) -> Option<&Connection> {
        if self.0.is_none() {
            self.0 = settings_session_connection().ok();
        }
        self.0.as_ref()
    }

    fn activate_existing(&mut self, restore: bool) -> bool {
        let Some(connection) = self.connection() else {
            return false;
        };
        match connection.call_method(
            Some(SETTINGS_BUS_NAME),
            SETTINGS_PATH,
            Some(SETTINGS_INTERFACE),
            "Activate",
            &(restore,),
        ) {
            Ok(_) => true,
            Err(error) => {
                if !service_absent(&error) {
                    self.0 = None;
                }
                false
            }
        }
    }
}

/// The absolute settings path keeps a user-writable directory earlier in PATH
/// from supplying the launcher. `SHISA_SETTINGS_BIN` overrides it for
/// development. Arch, Fedora, and Debian install the settings binary and
/// systemd-run at these paths.
fn settings_binary() -> std::path::PathBuf {
    env::var_os("SHISA_SETTINGS_BIN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/usr/bin/shisa-settings".into())
}

fn spawn_settings_process(
    bin: &std::path::Path,
    extra_args: &[&str],
    missing: Vec<(String, String)>,
) -> std::io::Result<std::process::Child> {
    // The agent's user unit is a cgroup. Stopping or restarting it would kill
    // every process in that group, including an open settings window. A
    // transient scope gives the window its own lifetime, so the user can
    // keep reading the health line while the agent is down.
    let mut settings = Command::new("/usr/bin/systemd-run");
    settings
        .args(["--user", "--scope", "--collect", "--quiet", "--"])
        .arg(bin)
        .args(extra_args)
        .envs(missing);
    settings.spawn()
}

/// Start a resident settings process with no window after graphical-session
/// startup so the first tray click skips process launch, font scanning, and
/// initial bus setup.
fn prewarm_settings() {
    thread::sleep(SETTINGS_PREWARM_DELAY);
    if env::var_os("SHISA_NO_PREWARM").is_some() {
        return;
    }
    let bin = settings_binary();
    if !bin.is_file() {
        return;
    }
    let Ok(connection) = settings_session_connection() else {
        return;
    };
    if !name_has_owner(&connection, "org.freedesktop.systemd1")
        || name_has_owner(&connection, SETTINGS_BUS_NAME)
    {
        return;
    }
    let missing = display_env_with(Some(&connection));
    if !has_graphical_display(&missing, |key| env::var_os(key).is_some()) {
        return;
    }
    match spawn_settings_process(&bin, &["--background"], missing) {
        Ok(mut child) => {
            debug!("settings prewarmed");
            let _ = child.wait();
        }
        Err(e) => debug!("settings prewarm: {e}"),
    }
}

/// The tray brings an already open settings window forward. Wayland ignores
/// the toolkit's focus request without an activation token, so ask the
/// backend for it, the same way it restores an app. Two tries cover a window
/// that is still being created.
fn raise_settings(backend: &SharedBackend) {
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

fn open_settings(backend: &SharedBackend, settings_client: &mut SettingsClient, restore: bool) {
    if settings_client.activate_existing(restore) {
        info!("settings activated");
        if !restore {
            raise_settings(backend);
        }
        return;
    }
    let bin = settings_binary();
    let missing = display_env_with(settings_client.connection());
    if !missing.is_empty() {
        debug!(
            keys = missing.len(),
            "settings: display env from the user manager"
        );
    }
    let args: &[&str] = if restore { &["--restore-windows"] } else { &[] };
    match spawn_settings_process(&bin, args, missing) {
        // The agent outlives every settings process, so each launch that
        // nobody waits for stays a zombie. A second instance exits at once
        // after forwarding activation over D-Bus, so the count grows quickly.
        Ok(child) => {
            info!("settings opened");
            if !restore {
                raise_settings(backend);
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
            (
                vec!["recent-files", "sync"],
                Mode::RecentFiles(vec!["sync".into()]),
            ),
            (
                vec!["recent-files", "status", "--format=toml"],
                Mode::RecentFiles(vec!["status".into(), "--format=toml".into()]),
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
            ActionSender::new(
                tx,
                Arc::<Mutex<QueueState>>::default(),
                ACTION_QUEUE_CAPACITY,
            ),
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
        let queued = Arc::<Mutex<QueueState>>::default();
        let actions = ActionSender::new(tx, queued.clone(), 1);
        assert!(actions.send(Action::OpenSettings).is_ok());
        assert_eq!(
            actions.send(Action::OpenRestore),
            Err("too many pending window actions")
        );
        assert!(matches!(requests.recv(), Ok(Action::OpenSettings)));
        queued.lock().unwrap().pending -= 1;
        assert!(actions.send(Action::OpenRestore).is_ok());
    }

    #[test]
    fn a_delayed_lock_failure_notifies_once_after_the_settings_window_exits() {
        let (reply, wait) = futures_channel::oneshot::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let notices = Arc::new(Mutex::new(Vec::new()));
        let worker_notices = notices.clone();
        let worker = std::thread::spawn(move || {
            complete_lock_all(
                move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Err("folder service unavailable".to_string())
                },
                || panic!("window check must not run after a failed lock"),
                Some(reply),
                |_| panic!("a failed lock has no window report"),
                |error| {
                    worker_notices.lock().unwrap().push(error.to_string());
                },
            );
        });
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(wait);
        release_tx.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(
            *notices.lock().unwrap(),
            vec!["folder service unavailable".to_string()]
        );
    }

    #[test]
    fn a_completed_lock_checks_windows_once_and_replies_once() {
        let (reply, wait) = futures_channel::oneshot::channel();
        let mut checks = 0;
        let mut notices = 0;
        complete_lock_all(
            || Ok(()),
            || {
                checks += 1;
                (LOCK_CONFIRMED, 1, 2, 2, Vec::new())
            },
            Some(reply),
            |report| {
                assert_eq!(report.2, 2);
                notices += 1;
            },
            |_| panic!("a completed lock must not report failure"),
        );
        let result = futures_lite::future::block_on(wait).unwrap();
        assert_eq!(result.unwrap().2, 2);
        assert_eq!((checks, notices), (1, 1));
    }

    #[test]
    fn the_tray_keeps_a_reserve_when_bus_callers_fill_the_queue() {
        let (tx, requests) = mpsc::sync_channel(ACTION_QUEUE_CAPACITY);
        let queued = Arc::<Mutex<QueueState>>::default();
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
            queued.lock().unwrap().pending -= 1;
        }
    }

    #[test]
    fn tray_menu_offers_restore_lock_and_settings() {
        let (actions, requests) = tray_action_channel();
        let mut tray = TrayState {
            hidden_windows: ((1, 1), HashMap::from([("org.kde.kate".into(), 2)])),
            ticketed: None,
            protected_count: 2,
            has_folders: false,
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
            has_folders: false,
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
        let folder_only = TrayState {
            has_folders: true,
            ..tray
        };
        assert!(
            matches!(&folder_only.menu()[1], MenuItem::Standard(item) if item.enabled && item.label.contains("文件夹"))
        );
    }

    #[test]
    fn lock_all_names_an_offline_daemon_in_the_tray_menu() {
        let (actions, _requests) = tray_action_channel();
        let tray = TrayState {
            hidden_windows: Default::default(),
            ticketed: None,
            protected_count: 2,
            has_folders: false,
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
            has_folders: false,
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
            has_folders: false,
            last_lock: None,
            refusals: LockRefusalSummary::default(),
            offline: false,
            ticket_grants: Default::default(),
            language: Language::ZhCn,
            actions,
        };
        let description = tray.tool_tip().description;
        assert!(description.contains("已隐藏 3 个窗口"));
        assert!(description.contains("其中 1 个应用可免密恢复"));
        assert!(description.contains("另有 1 个应用处于免密期"));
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
                .contains("2 apps can restore without a password")
        );
    }

    #[test]
    fn the_tray_tooltip_explains_a_password_free_ticket_without_hidden_windows() {
        let mut tray = tray_without_hidden();
        tray.ticketed = Some(TicketCounts {
            hidden: 0,
            total: 1,
        });
        assert!(tray.tool_tip().description.contains("1 个应用处于免密期"));
        tray.language = Language::En;
        assert!(
            tray.tool_tip()
                .description
                .contains("1 app in grace period")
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
            has_folders: false,
            last_lock: None,
            refusals: LockRefusalSummary::default(),
            offline: false,
            ticket_grants: Default::default(),
            language: Language::ZhCn,
            actions,
        };
        let description = tray.tool_tip().description;
        assert!(description.contains("已隐藏 2 个窗口"));
        assert!(description.contains("恢复凭证状态未确认"));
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
            has_folders: false,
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
            "已锁定。已隐藏 2 个窗口。"
        );
        assert_eq!(
            lock_notification(
                &reports[1],
                Language::En,
                notifications::Coverage::Complete,
                || true
            )
            .summary,
            "Locked. Hid 2 windows."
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
        assert!(text(Disabled).summary.contains("已隐藏 2"));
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
    fn complete_display_env_skips_manager_query() {
        let mut queried = false;
        let missing = missing_display_env(
            |_| true,
            || {
                queried = true;
                vec!["WAYLAND_DISPLAY=wayland-1".to_string()]
            },
        );
        assert!(missing.is_empty());
        assert!(!queried);

        let mut queried_when_missing = false;
        let missing = missing_display_env(
            |key| key != "WAYLAND_DISPLAY",
            || {
                queried_when_missing = true;
                vec![
                    "WAYLAND_DISPLAY=wayland-1".to_string(),
                    "DISPLAY=:0".to_string(),
                ]
            },
        );
        assert!(queried_when_missing);
        assert_eq!(
            missing,
            vec![("WAYLAND_DISPLAY".to_string(), "wayland-1".to_string())]
        );
    }

    #[test]
    fn graphical_display_check_covers_local_and_copied_vars() {
        assert!(!has_graphical_display(&[], |_| false));
        assert!(has_graphical_display(&[], |key| key == "WAYLAND_DISPLAY"));
        assert!(has_graphical_display(
            &[("DISPLAY".to_string(), ":0".to_string())],
            |_| false,
        ));
        assert!(!has_graphical_display(
            &[("XAUTHORITY".to_string(), "/tmp/xauth".to_string())],
            |_| false,
        ));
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
