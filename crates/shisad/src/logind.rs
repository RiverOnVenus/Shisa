//! Screen locking through logind (docs/subsystems/launch-gate.md).
//!
//! Reads `LockedHint` and the start time of the users' graphical sessions,
//! the latter for the autostart window (docs/subsystems/launch-gate.md#autostart).
//! The Plasma lock screen sets `LockedHint` directly.
//!
//! logind announces every change with a signal, and each signal triggers one
//! look at the sessions. A short timer re-reads the current state in case a
//! signal is ever missed. It narrows the window in which a complete lock and
//! unlock can pass between two sweeps, but it cannot observe such a cycle.

use crate::bus::{self, Msg, SettingsClients, Shared};
use crate::folders;
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, warn};
use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::message::Type;
use zbus::zvariant::OwnedObjectPath;

/// Signal-triggered sweeps handle the normal path. This short safety net
/// re-reads LockedHint directly after a missed signal and narrows the time a
/// lock can go unobserved. A lock and unlock that both happen between two
/// sweeps still leave no visible trace.
const POLL: Duration = Duration::from_secs(2);
/// logind sends several signals for one change. Wait this long so they are
/// handled by one sweep.
const SETTLE: Duration = Duration::from_millis(150);

/// One active graphical session seen at the last look.
#[derive(Clone, Copy)]
struct SessionLock {
    uid: u32,
    locked: bool,
}

/// Active graphical sessions by logind object path. A user counts as locked
/// only when every session in here is locked.
type Sessions = HashMap<String, SessionLock>;

struct Context {
    state: Shared,
    notify: Sender<Msg>,
    commit: Arc<Mutex<()>>,
    settings: Arc<Mutex<SettingsClients>>,
    folders: folders::Client,
}

pub fn spawn(
    state: Shared,
    notify: Sender<Msg>,
    commit: Arc<Mutex<()>>,
    settings: Arc<Mutex<SettingsClients>>,
    folders: folders::Client,
) -> io::Result<()> {
    let ctx = Context {
        state,
        notify,
        commit,
        settings,
        folders,
    };
    thread::Builder::new()
        .name("logind".into())
        .spawn(move || poll(ctx))?;
    Ok(())
}

fn poll(ctx: Context) {
    let conn = match Connection::system() {
        Ok(conn) => conn,
        Err(e) => {
            warn!("logind: no system bus: {e}");
            return;
        }
    };
    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    match signals(&conn) {
        Ok(stream) => {
            if thread::Builder::new()
                .name("logind-signals".into())
                .spawn(move || {
                    for message in stream {
                        if message.is_err() || wake_tx.send(()).is_err() {
                            break;
                        }
                    }
                })
                .is_err()
            {
                warn!("logind: cannot start the signal thread, polling instead");
            }
        }
        Err(e) => {
            warn!("logind: cannot subscribe to signals, polling instead: {e}");
        }
    }
    let mut seen = Sessions::new();
    loop {
        if let Err(e) = sweep(&conn, &ctx, &mut seen) {
            debug!("logind: {e}");
        }
        match wake_rx.recv_timeout(POLL) {
            Ok(()) => {
                thread::sleep(SETTLE);
                while wake_rx.try_recv().is_ok() {}
            }
            Err(RecvTimeoutError::Timeout) => {}
            // The signal thread ended. This arm keeps the polling loop moving
            // and lets the sender's disconnect wake every subsequent receive.
            Err(RecvTimeoutError::Disconnected) => {
                thread::sleep(POLL);
            }
        }
    }
}

/// Every signal logind sends: sessions coming and going, and their property
/// changes, `LockedHint` among them.
fn signals(conn: &Connection) -> zbus::Result<MessageIterator> {
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender("org.freedesktop.login1")?
        .build();
    MessageIterator::for_match_rule(rule, conn, None)
}

fn sweep(conn: &Connection, ctx: &Context, seen: &mut Sessions) -> zbus::Result<()> {
    let manager = Proxy::new(
        conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )?;
    let sessions: Vec<(String, u32, String, String, OwnedObjectPath)> =
        manager.call("ListSessions", &())?;
    let (current, unknown) = collect_sessions(
        seen,
        sessions.into_iter().map(|(_, uid, _, _, path)| {
            let result = sweep_session(conn, &ctx.state, uid, &path);
            (uid, path.to_string(), result)
        }),
    );
    apply_lock_changes(ctx, seen, &current, &unknown);
    *seen = current;
    Ok(())
}

fn collect_sessions<E: std::fmt::Display>(
    seen: &Sessions,
    readings: impl Iterator<Item = (u32, String, Result<Option<bool>, E>)>,
) -> (Sessions, HashSet<u32>) {
    let mut current = Sessions::new();
    let mut unknown = HashSet::new();
    for (uid, path, result) in readings {
        match result {
            Ok(Some(locked)) => {
                current.insert(path, SessionLock { uid, locked });
            }
            Ok(None) => {}
            Err(error) => {
                debug!(uid, "logind: session {path}: {error}");
                unknown.insert(uid);
            }
        }
    }
    if !unknown.is_empty() {
        current.retain(|_, session| !unknown.contains(&session.uid));
        for (path, session) in seen {
            if unknown.contains(&session.uid) {
                current.insert(path.clone(), *session);
            }
        }
    }
    (current, unknown)
}

fn sweep_session(
    conn: &Connection,
    state: &Shared,
    uid: u32,
    path: &OwnedObjectPath,
) -> zbus::Result<Option<bool>> {
    let session = Proxy::new(
        conn,
        "org.freedesktop.login1",
        path.as_str(),
        "org.freedesktop.login1.Session",
    )?;
    let class: String = session.get_property("Class")?;
    let kind: String = session.get_property("Type")?;
    let active: bool = session.get_property("Active")?;
    if class != "user" || !active || (kind != "wayland" && kind != "x11") {
        return Ok(None);
    }
    let track_start = state.lock().unwrap().prompt_timeout(uid).is_some();
    if track_start
        && let Ok(timestamp) = session.get_property::<u64>("Timestamp")
        && let Some(start) = start_instant(timestamp)
    {
        // With more than one graphical session the newest start is the one
        // the autostart window (docs/subsystems/launch-gate.md) should be measured from, and
        // ListSessions has no defined order.
        let mut st = state.lock().unwrap();
        let newest = st.session_start(uid).is_none_or(|prev| start > prev);
        if newest {
            st.set_session_start(uid, start);
        }
    }
    let is_locked: bool = session.get_property("LockedHint")?;
    Ok(Some(is_locked))
}

#[derive(Debug, PartialEq, Eq)]
enum LockChange {
    /// Every active graphical session of the user just became locked.
    Locked,
    /// An active graphical session just became unlocked.
    Unlocked,
    /// No change since the last look.
    None,
}

/// Whether every active graphical session of `uid` is locked. None when the
/// user has no active graphical session.
fn all_locked(sessions: &Sessions, uid: u32) -> Option<bool> {
    let mut any = false;
    let mut locked = true;
    for session in sessions.values().filter(|session| session.uid == uid) {
        any = true;
        locked &= session.locked;
    }
    any.then_some(locked)
}

/// Compare one user across two sweeps. A user counts as locked only when all
/// of their active graphical sessions are locked, so a locked session next to
/// an unlocked one does not clear tickets. A sweep that could not read one of
/// the user's sessions has no complete view and reports no change.
fn lock_change(previous: &Sessions, current: &Sessions, uid: u32, unknown: bool) -> LockChange {
    if unknown {
        return LockChange::None;
    }
    match (all_locked(previous, uid), all_locked(current, uid)) {
        (_, None) => LockChange::None,
        (None, Some(true)) | (Some(false), Some(true)) => LockChange::Locked,
        (Some(true), Some(false)) => LockChange::Unlocked,
        _ => LockChange::None,
    }
}

fn apply_lock_changes(
    ctx: &Context,
    previous: &Sessions,
    current: &Sessions,
    unknown: &HashSet<u32>,
) {
    let mut uids: HashSet<u32> = previous.values().map(|session| session.uid).collect();
    uids.extend(current.values().map(|session| session.uid));
    uids.extend(unknown.iter().copied());
    for uid in uids {
        match lock_change(previous, current, uid, unknown.contains(&uid)) {
            LockChange::Locked => bus::screen_locked(
                &ctx.state,
                &ctx.settings,
                &ctx.commit,
                &ctx.notify,
                &ctx.folders,
                uid,
            ),
            LockChange::Unlocked => {
                // KWin drops the window changes the script made while the
                // screen was locked, so the gate has to run again now that a
                // session is unlocked.
                debug!(
                    uid,
                    "a graphical session unlocked, the window layer has to reapply"
                );
                let _ = ctx.notify.send(Msg::SessionUnlocked { uid });
            }
            LockChange::None => {}
        }
    }
}

/// Turn logind's microsecond wall-clock timestamp into a monotonic instant.
fn start_instant(timestamp_us: u64) -> Option<Instant> {
    let now_us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_micros() as u64;
    let age = Duration::from_micros(now_us.saturating_sub(timestamp_us));
    Instant::now().checked_sub(age)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    struct PrivateBus(Child);

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct FakeLoginManager;

    #[zbus::interface(name = "org.freedesktop.login1.Manager")]
    impl FakeLoginManager {
        fn list_sessions(&self) -> Vec<(String, u32, String, String, OwnedObjectPath)> {
            vec![(
                "1".into(),
                2_000_000_001,
                "folder-only".into(),
                "seat0".into(),
                OwnedObjectPath::try_from("/org/freedesktop/login1/session/1").unwrap(),
            )]
        }
    }

    struct FakeLoginSession;

    #[zbus::interface(name = "org.freedesktop.login1.Session")]
    impl FakeLoginSession {
        #[zbus(property)]
        fn class(&self) -> &'static str {
            "user"
        }

        #[zbus(property, name = "Type")]
        fn session_type(&self) -> &'static str {
            "wayland"
        }

        #[zbus(property)]
        fn active(&self) -> bool {
            true
        }

        #[zbus(property)]
        fn locked_hint(&self) -> bool {
            true
        }
    }

    fn sessions(items: &[(u32, bool)]) -> Sessions {
        items
            .iter()
            .enumerate()
            .map(|(i, (uid, locked))| {
                (
                    format!("session-{i}"),
                    SessionLock {
                        uid: *uid,
                        locked: *locked,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn a_user_is_locked_only_when_every_active_session_is_locked() {
        assert_eq!(all_locked(&sessions(&[]), 1), None);
        assert_eq!(all_locked(&sessions(&[(1, true)]), 1), Some(true));
        assert_eq!(all_locked(&sessions(&[(1, false)]), 1), Some(false));
        assert_eq!(
            all_locked(&sessions(&[(1, true), (1, false)]), 1),
            Some(false)
        );
        assert_eq!(
            all_locked(&sessions(&[(1, true), (1, true)]), 1),
            Some(true)
        );
        assert_eq!(all_locked(&sessions(&[(2, true)]), 1), None);
    }

    #[test]
    fn lock_changes_follow_every_session_of_the_user() {
        let empty = sessions(&[]);
        let one_locked = sessions(&[(1, true)]);
        let one_unlocked = sessions(&[(1, false)]);
        let mixed = sessions(&[(1, true), (1, false)]);
        let all_locked = sessions(&[(1, true), (1, true)]);
        let other_user = sessions(&[(2, true)]);

        assert_eq!(
            lock_change(&empty, &one_locked, 1, false),
            LockChange::Locked
        );
        assert_eq!(
            lock_change(&one_locked, &one_locked, 1, false),
            LockChange::None
        );
        assert_eq!(
            lock_change(&one_locked, &one_unlocked, 1, false),
            LockChange::Unlocked
        );
        assert_eq!(
            lock_change(&one_unlocked, &one_locked, 1, false),
            LockChange::Locked
        );
        assert_eq!(
            lock_change(&one_locked, &mixed, 1, false),
            LockChange::Unlocked
        );
        assert_eq!(
            lock_change(&mixed, &all_locked, 1, false),
            LockChange::Locked
        );
        assert_eq!(
            lock_change(&all_locked, &mixed, 1, false),
            LockChange::Unlocked
        );
        assert_eq!(
            lock_change(&mixed, &one_locked, 1, false),
            LockChange::Locked
        );
        assert_eq!(lock_change(&one_locked, &empty, 1, false), LockChange::None);
        assert_eq!(
            lock_change(&empty, &one_unlocked, 1, false),
            LockChange::None
        );
        assert_eq!(
            lock_change(&one_locked, &other_user, 1, false),
            LockChange::None
        );
    }

    #[test]
    fn an_unreadable_session_cannot_report_a_lock_change() {
        let mixed = sessions(&[(1, true), (1, false)]);
        let locked_only = sessions(&[(1, true)]);
        let unlocked_only = sessions(&[(1, false)]);
        // The unlocked session could not be read, so the remaining locked
        // one must not turn into a Locked transition.
        assert_eq!(
            lock_change(&mixed, &locked_only, 1, false),
            LockChange::Locked
        );
        assert_eq!(lock_change(&mixed, &locked_only, 1, true), LockChange::None);
        // The same holds in the other direction: a partial view cannot start
        // showing windows either.
        assert_eq!(
            lock_change(&locked_only, &unlocked_only, 1, false),
            LockChange::Unlocked
        );
        assert_eq!(
            lock_change(&locked_only, &unlocked_only, 1, true),
            LockChange::None
        );
    }

    #[test]
    fn a_partial_sweep_preserves_the_last_complete_state_per_user() {
        let seen = sessions(&[(1, false), (1, true), (2, false)]);
        let (partial, unknown) = collect_sessions(
            &seen,
            [
                (1, "session-0".into(), Ok(Some(true))),
                (1, "session-1".into(), Err("bus error")),
                (2, "session-2".into(), Ok(Some(true))),
                (3, "session-3".into(), Err("bus error")),
            ]
            .into_iter(),
        );
        assert_eq!(unknown, HashSet::from([1, 3]));
        assert_eq!(all_locked(&partial, 3), None);
        assert_eq!(lock_change(&seen, &partial, 1, true), LockChange::None);
        assert_eq!(lock_change(&seen, &partial, 2, false), LockChange::Locked);
        let complete = sessions(&[(1, true), (1, true), (2, true)]);
        assert_eq!(
            lock_change(&partial, &complete, 1, false),
            LockChange::Locked
        );
        assert_eq!(
            lock_change(&complete, &complete, 1, false),
            LockChange::None
        );
    }

    #[test]
    fn locked_hint_is_polled_at_least_every_two_seconds() {
        assert!(POLL <= Duration::from_secs(2));
    }

    #[test]
    fn recent_timestamps_map_to_the_past() {
        let now_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_micros() as u64;
        let start = start_instant(now_us - 5_000_000).unwrap();
        let age = Instant::now().saturating_duration_since(start);
        assert!(
            age >= Duration::from_secs(4) && age < Duration::from_secs(7),
            "{age:?}"
        );
    }

    #[test]
    fn a_timestamp_in_the_future_does_not_panic() {
        let now_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_micros() as u64;
        assert!(start_instant(now_us + 5_000_000).is_some());
    }

    #[test]
    fn a_locked_session_without_an_app_policy_still_locks_the_screen() {
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .arg(format!(
                "--address=unix:tmpdir={}",
                std::env::temp_dir().display()
            ))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let _daemon = PrivateBus(daemon);
        let _service = zbus::blocking::connection::Builder::address(address.trim())
            .unwrap()
            .name("org.freedesktop.login1")
            .unwrap()
            .serve_at("/org/freedesktop/login1", FakeLoginManager)
            .unwrap()
            .serve_at("/org/freedesktop/login1/session/1", FakeLoginSession)
            .unwrap()
            .build()
            .unwrap();
        let connection = zbus::blocking::connection::Builder::address(address.trim())
            .unwrap()
            .build()
            .unwrap();
        let (notify, messages) = mpsc::channel();
        let ctx = Context {
            state: Shared::default(),
            notify,
            commit: Arc::new(Mutex::new(())),
            settings: Arc::new(Mutex::new(SettingsClients::default())),
            folders: folders::Client::new(
                std::env::temp_dir().join(format!("shisad-logind-{}", std::process::id())),
                std::env::temp_dir().join(format!("shisad-logind-{}.sock", std::process::id())),
            ),
        };
        let mut seen = Sessions::new();
        sweep(&connection, &ctx, &mut seen).unwrap();
        assert_eq!(all_locked(&seen, 2_000_000_001), Some(true));
        assert!(matches!(
            messages.try_recv(),
            Ok(Msg::SettingsLocked { .. })
        ));
    }
}
