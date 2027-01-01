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

use ksni::blocking::TrayMethods;
use shisa_core::{i18n, notifications, recent_files};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use tracing::{debug, error};

mod actions;
mod cli;
mod clipboard;
mod folders;
mod lock_ops;
mod media;
mod portable;
mod reconcile;
mod runtime;
mod settings_launch;
mod tray;
mod tray_state;
mod window;

use actions::{ACTION_QUEUE_CAPACITY, Action, ActionSender, QueueState, TRUSTED_ACTION_RESERVE};
use cli::{Mode, USAGE, parse_mode};
use lock_ops::{daemon_reads, lock_report, maybe_notify_faillock};
use reconcile::RefreshQueue;
use runtime::{action_loop, relock_loop, signal_loop, supervise};
use tray_state::{
    FaillockNotifier, LOCKED_ICON, LockRefusalSummary, OFFLINE_ICON, RESTORABLE_ICON, TrayCell,
    TrayState, mixed_ring_icon, mixed_ring_step, publish_ticket_state, read_refusals,
    resolve_app_names, sync_refusals, text, ticketed_counts, watch_language, watch_ticket_state,
};
use window::SharedBackend;

#[cfg(test)]
use ksni::{Tray, menu::MenuItem};
#[cfg(test)]
use lock_ops::{complete_lock_all, lock_notification};
#[cfg(test)]
use reconcile::restore_with;
#[cfg(test)]
use settings_launch::{manager_environment, missing_display_env, select_display_vars};
#[cfg(test)]
use shisa_core::dbus::{
    AppStatus, FaillockInfo, LOCK_CONFIRMED, LOCK_NO_LAYER, LOCK_PARTIAL, LOCK_UNCONFIRMED,
    LockRefusalReport, WindowLockReport,
};
#[cfg(test)]
use shisa_core::error::{ErrorCode, ShisaError};
#[cfg(test)]
use shisa_core::i18n::{Language, lock_report_text};
#[cfg(test)]
use std::collections::HashMap;
#[cfg(test)]
use std::env;
#[cfg(test)]
use std::sync::atomic::Ordering;
#[cfg(test)]
use std::sync::mpsc::Receiver;
#[cfg(test)]
use std::time::{Duration, Instant};
#[cfg(test)]
use tray_state::{
    FAILLOCK_NOTIFY_COOLDOWN, MIXED_RING_STEPS, TicketCounts, TicketPoll, apply_hidden_windows,
    apply_state_change, apply_ticket_poll, hold_ticket_grant, needs_ticket_poll, poll_tickets,
    report_hidden_windows, ticket_poll,
};
#[cfg(test)]
use window::{NoReport, WindowReport};

#[cfg(test)]
mod races;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tray_properties;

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
