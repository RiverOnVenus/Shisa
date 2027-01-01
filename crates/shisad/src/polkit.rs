//! Authorization through polkit (docs/subsystems/authentication.md).
//!
//! polkit 127 and 128 abort on a `unix-session` subject (polkit #699), so
//! every check names a process or a bus name instead. For a process outside
//! any session, such as a child of `user@.service`, polkit falls back to the
//! user's graphical session, which is how the desktop agent gets the prompt.

use crate::bus::{MAX_WAITING_AUTH, MAX_WAITING_AUTH_PER_USER};
use crate::events::{Event, Events};
use shisa_core::error::ErrorCode;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, warn};
use zbus::blocking::Proxy;
use zbus::blocking::connection::Builder as ConnectionBuilder;
use zbus::zvariant::Value;

const AUTHORITY: &str = "org.freedesktop.PolicyKit1";
const PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const IFACE: &str = "org.freedesktop.PolicyKit1.Authority";

/// Live launch checks allowed at once. The held-exec limits in the event
/// loop bound requests that wait for an answer; this bounds the threads
/// those requests leave behind when a bus call outlives its deadline.
const MAX_LIVE_LAUNCH_CHECKS: usize = 256;
const MAX_LIVE_LAUNCH_CHECKS_PER_USER: usize = 64;
/// How long a bus call may outlive the request's deadline. The wait table
/// refuses the caller at the deadline plus two seconds; this only keeps a
/// thread that is stuck in a bus call from waiting forever.
const CALL_GRACE: Duration = Duration::from_secs(2);

/// Which concurrency budget a check draws from. Settings changes and
/// explicit unlocks share the wait-table budget; launches have their own
/// limits (docs/subsystems/authentication.md).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Budget {
    Launch,
    Settings,
}

impl Budget {
    fn index(self) -> usize {
        match self {
            Budget::Launch => 0,
            Budget::Settings => 1,
        }
    }

    fn limits(self) -> (usize, usize) {
        match self {
            Budget::Launch => (MAX_LIVE_LAUNCH_CHECKS, MAX_LIVE_LAUNCH_CHECKS_PER_USER),
            Budget::Settings => (MAX_WAITING_AUTH, MAX_WAITING_AUTH_PER_USER),
        }
    }
}

/// The checks whose threads are still running. A request leaves the wait
/// table when its deadline passes, but its polkit thread may still be in a
/// bus call. Keeping the slot until the thread ends counts that work in the
/// same budget, so a stuck bus cannot grow the daemon without bound
/// (docs/subsystems/authentication.md).
#[derive(Clone, Default)]
pub struct Checks(Arc<Mutex<Counts>>);

#[derive(Default)]
struct Counts {
    total: [usize; 2],
    per_uid: HashMap<(Budget, u32), usize>,
}

impl Checks {
    pub fn new() -> Self {
        Self::default()
    }

    fn acquire(&self, budget: Budget, uid: u32) -> Option<Guard> {
        let (max_total, max_user) = budget.limits();
        let mut counts = self.0.lock().unwrap();
        let index = budget.index();
        let key = (budget, uid);
        let mine = counts.per_uid.get(&key).copied().unwrap_or(0);
        if counts.total[index] >= max_total || mine >= max_user {
            return None;
        }
        counts.total[index] += 1;
        *counts.per_uid.entry(key).or_default() += 1;
        Some(Guard {
            checks: self.clone(),
            budget,
            uid,
        })
    }
}

/// One live check's place in a budget, released when the last thread that
/// uses it ends.
struct Guard {
    checks: Checks,
    budget: Budget,
    uid: u32,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut counts = self.checks.0.lock().unwrap();
        let index = self.budget.index();
        counts.total[index] = counts.total[index].saturating_sub(1);
        let key = (self.budget, self.uid);
        if let Some(mine) = counts.per_uid.get_mut(&key) {
            *mine = mine.saturating_sub(1);
            if *mine == 0 {
                counts.per_uid.remove(&key);
            }
        }
    }
}

pub enum Subject {
    /// The calling process, by pid and start time so a reused pid cannot be
    /// substituted.
    Process { pid: u32, start: u64 },
    /// A client on the system bus, by its unique name.
    BusName(String),
}

/// One authorization check handed to [`spawn`].
pub struct Request {
    pub id: u64,
    pub events: Arc<Events>,
    pub uid: u32,
    pub app: String,
    pub action: &'static str,
    pub unlock_all: bool,
    pub subject: Subject,
    pub deadline: Instant,
}

/// Ask polkit to authorize the request's action for its user, prompting the
/// user if allowed. The outcome arrives as an [`Event`] for the request's
/// id. The check is cancelled when its deadline passes. A check that cannot
/// get a live slot is refused at once instead of starting another thread.
pub fn spawn(checks: &Checks, budget: Budget, request: Request) {
    let Some(guard) = checks.acquire(budget, request.uid) else {
        debug!(id = request.id, "polkit: all checks are busy");
        request.events.push(Event::Failed {
            request: request.id,
            code: ErrorCode::TooManyPendingAuth,
        });
        return;
    };
    let guard = Arc::new(guard);
    let id = request.id;
    let on_failure = request.events.clone();
    let spawned = thread::Builder::new()
        .name("polkit".into())
        .spawn(move || run(request, guard));
    if spawned.is_err() {
        on_failure.push(Event::Failed {
            request: id,
            code: ErrorCode::AuthStartFailed,
        });
    }
}

fn run(request: Request, guard: Arc<Guard>) {
    let Request {
        events,
        id,
        uid,
        app,
        action,
        unlock_all,
        subject,
        deadline,
    } = request;
    // A check that answers near or after its deadline must not wait on the
    // bus forever. The wait table refuses the caller at the deadline plus
    // two seconds anyway; this bounds the thread.
    let left = deadline.saturating_duration_since(Instant::now());
    let conn = match ConnectionBuilder::system()
        .and_then(|builder| builder.method_timeout(left + CALL_GRACE).build())
    {
        Ok(conn) => conn,
        Err(e) => {
            warn!(id, "polkit: no system bus: {e}");
            events.push(Event::Failed {
                request: id,
                code: ErrorCode::PolkitUnavailable,
            });
            return;
        }
    };
    // A cancellation id belongs to the connection that started the check, so
    // the timer cancels over a clone of that same connection.
    let cancellation = format!("shisa-{id}");
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    {
        let conn = conn.clone();
        let cancellation = cancellation.clone();
        // The check keeps its slot until both this thread and the timer
        // have ended, including a cancellation call that is still waiting.
        let guard = Arc::clone(&guard);
        thread::spawn(move || {
            let _guard = guard;
            let left = deadline.saturating_duration_since(Instant::now());
            match stop_rx.recv_timeout(left) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    debug!(id, "cancelling polkit check");
                    if let Ok(proxy) = Proxy::new(&conn, AUTHORITY, PATH, IFACE) {
                        let result: zbus::Result<()> = proxy
                            .call_method("CancelCheckAuthorization", &(cancellation,))
                            .map(|_| ());
                        if let Err(e) = result {
                            debug!(id, "polkit cancel: {e}");
                        }
                    }
                }
            }
        });
    }

    let desktop = || shisa_core::desktop::Env::for_user(uid);
    let name = if matches!(
        action,
        shisa_core::dbus::POLKIT_FOLDER_PROTECT
            | shisa_core::dbus::POLKIT_FOLDER_REMOVE
            | shisa_core::dbus::POLKIT_FOLDER_UNLOCK
    ) {
        app.clone()
    } else if app.is_empty() {
        // Global settings have no app id. The polkit message names Shisa, so
        // it follows the caller's interface language while the action text
        // itself comes from the bilingual .policy file.
        match desktop().map(|env| env.language()) {
            Some(shisa_core::i18n::Language::ZhCn) => "Shisa 设置".to_string(),
            _ => "Shisa Settings".to_string(),
        }
    } else {
        let env = desktop();
        let display = env
            .as_ref()
            .map(|env| shisa_core::desktop::display_name(&app, env))
            .unwrap_or_else(|| app.clone());
        if unlock_all && action == shisa_core::dbus::POLKIT_LAUNCH {
            match env.map(|env| env.language()) {
                Some(shisa_core::i18n::Language::ZhCn) => {
                    format!("{display}（同时解锁其他受保护应用）")
                }
                _ => format!("{display} (and unlock other protected apps)"),
            }
        } else {
            display
        }
    };
    let details: HashMap<&str, &str> =
        HashMap::from([("app", name.as_str()), ("app_id", app.as_str())]);
    let subject: (&str, HashMap<&str, Value<'static>>) = match subject {
        Subject::Process { pid, start } => (
            "unix-process",
            HashMap::from([
                ("pid", Value::from(pid)),
                ("start-time", Value::from(start)),
            ]),
        ),
        Subject::BusName(name) => (
            "system-bus-name",
            HashMap::from([("name", Value::from(name))]),
        ),
    };
    let flags: u32 = 1; // AllowUserInteraction
    let result = (|| -> zbus::Result<zbus::Message> {
        let proxy = Proxy::new(&conn, AUTHORITY, PATH, IFACE)?;
        proxy.call_method(
            "CheckAuthorization",
            &(subject, action, details, flags, cancellation.as_str()),
        )
    })();
    // Stop the timer so it does not keep a thread and the connection alive.
    let _ = stop_tx.send(());

    let verdict = match result {
        Ok(reply) => reply
            .body()
            .deserialize::<(bool, bool, HashMap<String, String>)>()
            .map(|(allowed, _, _)| allowed)
            .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    // The wait limit is a hard cutoff. An answer that arrives after it must
    // not release a caller the backup sweep may have denied already.
    if Instant::now() >= deadline {
        events.push(Event::Cancelled { request: id });
        return;
    }
    match verdict {
        Ok(true) => events.push(Event::Granted {
            uid,
            app,
            request: id,
        }),
        // A clean no is the user cancelling or failing to authenticate. It is
        // not an error, so it is recorded as a refusal rather than a failure.
        Ok(false) => events.push(Event::Denied { request: id }),
        Err(e) => {
            warn!(id, "polkit check: {e}");
            events.push(Event::Failed {
                request: id,
                code: ErrorCode::PolkitFailed,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_checks_hold_their_budget_until_dropped() {
        let checks = Checks::new();
        let mut held: Vec<Guard> = (0..MAX_WAITING_AUTH_PER_USER)
            .map(|_| checks.acquire(Budget::Settings, 1).unwrap())
            .collect();
        assert!(checks.acquire(Budget::Settings, 1).is_none());
        // The per-user cap does not reserve slots for other users.
        let other = checks.acquire(Budget::Settings, 2).unwrap();
        drop(held.pop());
        assert!(checks.acquire(Budget::Settings, 1).is_some());
        drop(other);
    }

    #[test]
    fn launch_checks_have_their_own_budget() {
        let checks = Checks::new();
        let held: Vec<Guard> = (0..MAX_WAITING_AUTH_PER_USER)
            .map(|_| checks.acquire(Budget::Settings, 1).unwrap())
            .collect();
        // An exhausted settings budget must not refuse a launch check.
        assert!(checks.acquire(Budget::Launch, 1).is_some());
        drop(held);
    }

    #[test]
    fn the_total_check_budget_is_capped() {
        let checks = Checks::new();
        let held: Vec<Guard> = (0..MAX_WAITING_AUTH)
            .map(|uid| checks.acquire(Budget::Settings, uid as u32).unwrap())
            .collect();
        assert!(checks.acquire(Budget::Settings, u32::MAX).is_none());
        drop(held);
    }
}
