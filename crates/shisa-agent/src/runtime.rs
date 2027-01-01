//! Long-running agent loops: daemon supervision, signal handling, actions, and focus relock.

use crate::actions::{Action, QueueState, dispatch_actions};
use crate::lock_ops::{
    complete_lock_all, hide_after_window_close, hint_relock_once, lock, maybe_notify_faillock,
    name_has_owner, notify_lock_failure, notify_lock_result, unlock,
};
use crate::reconcile::{RefreshQueue, check_lock};
use crate::settings_launch::{SettingsClient, open_settings};
use crate::tray_state::{
    FaillockNotifier, LockRefusalSummary, TicketReader, TrayState, apply_state_change,
    read_refusals, report_hidden_windows, resolve_app_names, sync_refusals,
};
use crate::window::{self, SharedBackend};
use crate::{clipboard, folders, portable};
use ksni::blocking::Handle;
use shisa_core::dbus::{BUS_NAME, INTERFACE, ManagerProxyBlocking};
use shisa_core::error::{ErrorCode, ShisaError};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, error, info, warn};
use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type;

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
pub(crate) fn supervise(
    conn: &Connection,
    handle: &Handle<TrayState>,
    refresh: &RefreshQueue,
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

/// Handle the signals shisad sends to this agent. Runs for the life of the
/// process: the connection to the bus stays up across shisad restarts.
pub(crate) fn signal_loop(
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
                || Some(read_refusals(manager.refusals_since_lock()).unwrap_or_default()),
                resolve_app_names,
            );
            match manager.get_agent_snapshot() {
                Ok(snapshot) if snapshot.clear_clipboard_on_lock => {
                    clipboard::clear_session_clipboard()
                }
                Ok(_) => {}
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

pub(crate) fn action_loop(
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
            let lock_error = |error: zbus::Error| {
                let code = ErrorCode::from_zbus(&error).unwrap_or(ErrorCode::DbusFailed);
                ShisaError::new(code, error.to_string())
            };
            match action {
                Action::LockAll => {
                    complete_lock_all(
                        || lock("").map_err(lock_error),
                        || check_lock(backend),
                        None,
                        |report| notify_lock_result(handle, dnd_hinted, report),
                        |error| notify_lock_failure(handle, error),
                    );
                }
                Action::LockAllWithReply(reply) => {
                    complete_lock_all(
                        || lock("").map_err(lock_error),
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

/// Hide an app whose window sat unfocused longer than its configured delay.
/// This drops the window permission but keeps the app's ticket, so restoring
/// the window inside the grace period does not ask for authentication again.
/// The StateChanged that follows makes the backend hide the window.
pub(crate) fn relock_loop(conn: &Connection, tracker: &Arc<Mutex<window::Tracker>>) -> ! {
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
