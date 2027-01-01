//! Lock, unlock, hide, and desktop-notification helpers.
//!
//! All long-lived mutable state (DND reminder flag, focus-loss hint attempts,
//! faillock cooldown) lives exclusively inside the coordinator; functions in
//! this module are stateless helpers invoked on dedicated I/O workers.

use crate::actions::RestoreRequest;
use crate::tray_state::LOCKED_ICON;
use crate::window::{NoReport, WindowReport};
use shisa_core::dbus::{
    LOCK_CONFIRMED, LOCK_NO_LAYER, LOCK_PARTIAL, LOCK_UNCONFIRMED, ManagerProxyBlocking,
    WindowLockReport,
};
use shisa_core::error::{ShisaError, ShisaResult};
use shisa_core::i18n::{self, Language, lock_report_text};
use shisa_core::notifications;
use std::time::Duration;
use tracing::{debug, info, warn};
use zbus::blocking::Connection;

const NOTIFY_SERVICE: &str = "org.freedesktop.Notifications";
/// How long one read of the daemon may take on background I/O workers.
const DAEMON_READ_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the desktop keeps a lock result notification on screen. A
/// result that still needs attention stays longer.
pub(crate) const NOTIFY_TIMEOUT_MS: i32 = 5_000;
pub(crate) const NOTIFY_PROBLEM_TIMEOUT_MS: i32 = 8_000;
pub(crate) const NOTIFY_HINT_TIMEOUT_MS: i32 = 4_000;
/// Bound retries for a notification service that is not delivering the
/// focus-loss hint.
pub(crate) const RELOCK_HINT_MAX_ATTEMPTS: u8 = 3;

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

pub(crate) fn lock_failure_summary(error: &ShisaError, language: Language) -> String {
    let translated = i18n::error_code_text(error.code, language).unwrap_or(error.detail.as_str());
    match language {
        Language::ZhCn => format!("全局锁定未完成：{translated}"),
        Language::En => format!("Lock incomplete: {translated}"),
    }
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

/// Build and send a lock-result desktop notification, returning the tray
/// summary and whether the one-time unknown-DND fallback hint was consumed.
pub(crate) fn emit_lock_notification(
    report: &WindowLockReport,
    language: Language,
    coverage: notifications::Coverage,
    dnd_hinted_before: bool,
) -> (String, bool) {
    let concealed = report.hidden > 0;
    let mut consumed_unknown_dnd = false;
    let text = lock_notification(report, language, coverage, || {
        let (hint, consumed) = should_hint_dnd(dnd_hinted_before);
        consumed_unknown_dnd = consumed;
        hint
    });
    let timeout = if report.status == LOCK_CONFIRMED {
        NOTIFY_TIMEOUT_MS
    } else {
        NOTIFY_PROBLEM_TIMEOUT_MS
    };
    send_lock_popup(&text.summary, text.hint, concealed, timeout);
    (text.summary, consumed_unknown_dnd)
}

pub(crate) fn send_lock_popup(summary: &str, hint: Option<&str>, concealed: bool, timeout_ms: i32) {
    let mut message = summary.to_string();
    if let Some(hint) = hint {
        message.push('\n');
        message.push_str(hint);
    }
    info!("{message}");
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

/// Deliver the one-time focus-loss explanation popup on a worker thread.
/// Returns `false` when Plasma's Do Not Disturb is active or notification
/// delivery fails, so the coordinator can retry on a later hide.
pub(crate) fn send_relock_hint(language: Language) -> bool {
    if do_not_disturb() == Some(true) {
        return false;
    }
    let message = match language {
        Language::ZhCn => "窗口失焦后已隐藏，左键托盘图标可恢复。",
        Language::En => "Window hidden on focus loss. Left-click the tray icon to restore.",
    };
    notify(message, NOTIFY_HINT_TIMEOUT_MS, LOCKED_ICON)
}

/// Plasma's effective Do Not Disturb state, read from the notification
/// service. `None` means the property is absent, the service is not running,
/// or the session bus is unavailable.
fn do_not_disturb() -> Option<bool> {
    let conn = zbus::blocking::connection::Builder::session()
        .ok()?
        .method_timeout(Duration::from_millis(750))
        .build()
        .ok()?;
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

/// Returns `(should_show_hint, consumed_unknown_dnd_flag)`.
fn should_hint_dnd(already_hinted: bool) -> (bool, bool) {
    match do_not_disturb() {
        Some(true) => (false, false),
        Some(false) => (true, false),
        None if already_hinted => (false, false),
        None => (true, true),
    }
}

pub(crate) enum UnlockOutcome {
    Authorized,
    Invalidated,
    Failed,
}

/// Authenticate or reuse an existing ticket for a window restore, pinning
/// lock generations before calling `UnlockIfCurrent` (BP-60).
pub(crate) fn authenticate_restore(request: &RestoreRequest) -> UnlockOutcome {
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
        return UnlockOutcome::Invalidated;
    }
    match result {
        Ok(authenticated) => {
            if authenticated {
                info!(app, "unlock authenticated");
            }
            UnlockOutcome::Authorized
        }
        Err(e) => {
            warn!("unlock: {e}");
            UnlockOutcome::Failed
        }
    }
}

pub(crate) fn hide_app(conn: &Connection, app: &str, from_window_close: bool) -> bool {
    let result = ManagerProxyBlocking::new(conn).and_then(|manager| manager.hide(app));
    match result {
        Ok(()) => {
            if from_window_close {
                debug!(app, "last window closed, dropped window permission");
            }
            true
        }
        Err(e) => {
            if from_window_close {
                warn!("hide after window close ({app}): {e}");
            } else {
                warn!("relock {app}: {e}");
            }
            false
        }
    }
}
