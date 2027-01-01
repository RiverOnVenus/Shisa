//! shisa-agent: the desktop session agent and tray icon.
//!
//! Registers with shisad on the system bus so state changes reach this user,
//! coordinates window concealment, media muting, notification hiding, folder
//! unlocking, and clipboard/recent-files privacy extensions through a single
//! owner event loop.

use ksni::blocking::TrayMethods;
use shisa_core::{i18n, notifications, recent_files};
use std::sync::Arc;
use tracing::error;

mod actions;
mod cli;
mod clipboard;
mod coordinator;
mod folders;
mod lock_ops;
mod media;
mod portable;
mod privacy;
mod reconcile;
mod runtime;
mod settings_launch;
mod tray;
mod tray_state;
mod ui_watch;
mod window;
mod workers;

use actions::{ActionSender, Mailbox};
use cli::{Mode, USAGE, parse_mode};
use coordinator::InternalEvent;
use runtime::{run_coordinator, spawn_system_bus_watcher};
use tray_state::{LockRefusalSummary, TrayState};
use ui_watch::UiWatcher;
use workers::{PrivacyWorkerHandle, Workers};

#[cfg(test)]
use actions::{
    ACTION_QUEUE_CAPACITY, Action, ActionLane, RecvItem, RestoreGate, TRUSTED_ACTION_RESERVE,
};
#[cfg(test)]
use ksni::{Tray, menu::MenuItem};
#[cfg(test)]
use lock_ops::{complete_lock_all, lock_notification, lock_report};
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
use std::sync::{Mutex, mpsc};
#[cfg(test)]
use std::time::{Duration, Instant};
#[cfg(test)]
use tray_state::{
    FAILLOCK_NOTIFY_COOLDOWN, FaillockNotifier, LOCKED_ICON, MIXED_RING_STEPS, OFFLINE_ICON,
    RESTORABLE_ICON, TicketCounts, TicketPoll, TrayCell, apply_hidden_windows, apply_state_change,
    apply_ticket_poll, hold_ticket_grant, mixed_ring_icon, mixed_ring_step, needs_ticket_poll,
    publish_ticket_state, ticket_poll, ticketed_counts, update_refusal_summary,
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

    let mailbox = Arc::new(Mailbox::<InternalEvent>::default());
    let bus_actions = ActionSender::untrusted(&mailbox);
    let trusted_actions = ActionSender::trusted(&mailbox);
    let tray_actions = ActionSender::trusted(&mailbox);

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

    let _ui_watcher = {
        let mailbox = mailbox.clone();
        UiWatcher::start(move |language| {
            mailbox.send_internal(InternalEvent::LanguageChanged(language));
        })
    };

    let privacy = PrivacyWorkerHandle::start(mailbox.clone());

    let (_session, backend) =
        match window::start(bus_actions, trusted_actions, Arc::new(privacy.clone())) {
            Some((session, backend)) => {
                privacy.initialize(true, backend.is_some());
                (Some(session), backend)
            }
            None => {
                privacy.initialize(false, false);
                (None, None)
            }
        };

    let workers = Workers::start(mailbox.clone(), backend, privacy);

    if let Err(e) = spawn_system_bus_watcher(mailbox.clone()) {
        error!("system bus: {e}");
        return std::process::ExitCode::FAILURE;
    }

    run_coordinator(mailbox, &handle, workers);
}
