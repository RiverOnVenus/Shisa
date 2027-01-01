//! Lock, unlock, hide, restore, and desktop-notification helpers.

use crate::actions::RestoreRequest;
use crate::reconcile::restore_with;
use crate::tray_state::{FaillockNotifier, LOCKED_ICON, TrayState, text};
use crate::window::{NoReport, SharedBackend, WindowReport};
use crate::{media, notifications};
use ksni::blocking::Handle;
use shisa_core::dbus::{
    LOCK_CONFIRMED, LOCK_NO_LAYER, LOCK_PARTIAL, LOCK_UNCONFIRMED, ManagerProxyBlocking,
    WindowLockReport,
};
use shisa_core::error::{ShisaError, ShisaResult};
use shisa_core::i18n::{self, Language, lock_report_text};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};
use zbus::blocking::Connection;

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

pub(crate) fn daemon_reads() -> zbus::Result<Connection> {
    zbus::blocking::connection::Builder::system()?
        .method_timeout(DAEMON_READ_TIMEOUT)
        .build()
}

pub(crate) fn name_has_owner(conn: &Connection, name: &str) -> bool {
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

pub(crate) fn lock(app: &str) -> zbus::Result<()> {
    let conn = Connection::system()?;
    ManagerProxyBlocking::new(&conn)?.lock(app)
}

pub(crate) fn complete_lock_all(
    lock: impl FnOnce() -> ShisaResult<()>,
    check: impl FnOnce() -> WindowLockReport,
    reply: Option<futures_channel::oneshot::Sender<ShisaResult<WindowLockReport>>>,
    notify_report: impl FnOnce(&WindowLockReport),
    notify_failure: impl FnOnce(&ShisaError),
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

pub(crate) fn notify_lock_failure(handle: &Handle<TrayState>, error: &ShisaError) {
    let language = i18n::current();
    let translated = i18n::error_code_text(error.code, language).unwrap_or(error.detail.as_str());
    let message = match language {
        Language::ZhCn => format!("全局锁定未完成：{translated}"),
        Language::En => format!("Lock incomplete: {translated}"),
    };
    notify_lock(handle, &message, None, false, NOTIFY_PROBLEM_TIMEOUT_MS);
}

/// The compositor reported that the last window of a protected app closed.
/// Drop the app's window permission while keeping its ticket, so a reopen
/// within the grace period still asks no password. `Hide` is a no-op when
/// the app has no permission. The daemon's `StateChanged` that follows
/// makes the window layer apply the new state.
pub(crate) fn hide_after_window_close(app: &str) {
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
pub(crate) fn notify_lock_result(
    handle: &Handle<TrayState>,
    dnd_hinted: &AtomicBool,
    report: &WindowLockReport,
) {
    let language = i18n::current();
    let concealed = report.hidden > 0;
    let text = lock_notification(report, language, notifications::coverage(), || {
        should_hint_dnd(dnd_hinted)
    });
    let timeout = if report.status == LOCK_CONFIRMED {
        NOTIFY_TIMEOUT_MS
    } else {
        NOTIFY_PROBLEM_TIMEOUT_MS
    };
    notify_lock(handle, &text.summary, text.hint, concealed, timeout);
}

/// The D-Bus shape of one check: status, backend generation, matched and
/// concealed windows, and the apps with a window that stayed visible.
pub(crate) fn lock_report(
    generation: u64,
    check: Result<WindowReport, NoReport>,
) -> WindowLockReport {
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
            WindowLockReport {
                status,
                generation,
                matched: report.matched as u64,
                hidden: report.hidden as u64,
                missed: report.missed,
            }
        }
        Err(NoReport::Unconfirmed) => WindowLockReport {
            status: LOCK_UNCONFIRMED,
            generation,
            matched: 0,
            hidden: 0,
            missed: Vec::new(),
        },
        Err(NoReport::NoWindowLayer) => WindowLockReport {
            status: LOCK_NO_LAYER,
            generation,
            matched: 0,
            hidden: 0,
            missed: Vec::new(),
        },
    }
}

/// One lock result. `hint` is advice for the notification popup only: the
/// tray tooltip keeps `summary`, because it stays on screen long after the
/// popup that the hint explains has expired.
pub(crate) struct LockNotification {
    pub(crate) summary: String,
    pub(crate) hint: Option<&'static str>,
}

pub(crate) fn lock_notification(
    report: &WindowLockReport,
    language: Language,
    coverage: notifications::Coverage,
    should_hint_dnd: impl FnOnce() -> bool,
) -> LockNotification {
    use notifications::Coverage::{Complete, Disabled, Partial, Unconfirmed};
    let hint = match (report.hidden, coverage, language) {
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
pub(crate) fn notify(message: &str, timeout_ms: i32, icon: &str) -> bool {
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
pub(crate) fn hint_relock_once() {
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
pub(crate) fn maybe_notify_faillock(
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
pub(crate) fn unlock(
    request: &RestoreRequest,
    backend: &SharedBackend,
    faillock_notifier: &Mutex<FaillockNotifier>,
) {
    let app = request.app.as_str();
    let result = (|| -> zbus::Result<bool> {
        let conn = Connection::system()?;
        let manager = ManagerProxyBlocking::new(&conn)?;
        if manager
            .get_agent_snapshot()?
            .window_allowed
            .iter()
            .any(|id| id == app)
        {
            return Ok(false);
        }
        if !request.is_current() {
            return Ok(false);
        }
        let unhide = manager.unhide(app)?;
        if unhide.restored {
            info!(app, "window permission restored from its current ticket");
            return Ok(false);
        }
        if !request.is_current() {
            return Ok(false);
        }
        manager.unlock_if_current(app, (unhide.user_generation, unhide.app_generation))?;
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
