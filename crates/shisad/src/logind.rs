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

pub fn spawn(
    state: Shared,
    notify: Sender<Msg>,
    commit: Arc<Mutex<()>>,
    settings: Arc<Mutex<SettingsClients>>,
) -> io::Result<()> {
    thread::Builder::new()
        .name("logind".into())
        .spawn(move || poll(state, notify, commit, settings))?;
    Ok(())
}

fn poll(
    state: Shared,
    notify: Sender<Msg>,
    commit: Arc<Mutex<()>>,
    settings: Arc<Mutex<SettingsClients>>,
) {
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
        if let Err(e) = sweep(&conn, &state, &notify, &mut seen, &commit, &settings) {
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

fn sweep(
    conn: &Connection,
    state: &Shared,
    notify: &Sender<Msg>,
    seen: &mut Sessions,
    commit: &Mutex<()>,
    settings: &Mutex<SettingsClients>,
) -> zbus::Result<()> {
    let manager = Proxy::new(
        conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )?;
    let sessions: Vec<(String, u32, String, String, OwnedObjectPath)> =
        manager.call("ListSessions", &())?;
    let mut current = Sessions::new();
    let mut unknown = HashSet::new();
    for (_id, uid, _user, _seat, path) in sessions {
        if state.lock().unwrap().prompt_timeout(uid).is_none() {
            continue;
        }
        // A session that vanishes between the list and the property reads
        // is normal on logout, and logout emits the very signal that starts
        // this sweep. A failed read must not skip the locked session after
        // it, and record_session keeps it unknown for this sweep.
        record_session(
            seen,
            &mut current,
            &mut unknown,
            uid,
            path.as_str(),
            sweep_session(conn, state, uid, &path),
        );
    }
    apply_lock_changes(state, notify, seen, &current, &unknown, commit, settings);
    *seen = current;
    Ok(())
}

/// Record one session from a sweep. A failed read is not proof that the
/// session ended: keep its last known state for the next comparison and mark
/// the user's sweep unknown, so a partial view cannot report a lock
/// transition (docs/subsystems/launch-gate.md).
fn record_session<E: std::fmt::Display>(
    seen: &Sessions,
    current: &mut Sessions,
    unknown: &mut HashSet<u32>,
    uid: u32,
    path: &str,
    state: Result<Option<bool>, E>,
) {
    match state {
        Ok(Some(locked)) => {
            current.insert(path.to_string(), SessionLock { uid, locked });
        }
        Ok(None) => {}
        Err(e) => {
            debug!(uid, "logind: session {path}: {e}");
            unknown.insert(uid);
            if let Some(previous) = seen.get(path) {
                current.insert(path.to_string(), *previous);
            }
        }
    }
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
    if let Ok(timestamp) = session.get_property::<u64>("Timestamp")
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
    state: &Shared,
    notify: &Sender<Msg>,
    previous: &Sessions,
    current: &Sessions,
    unknown: &HashSet<u32>,
    commit: &Mutex<()>,
    settings: &Mutex<SettingsClients>,
) {
    let mut uids: HashSet<u32> = previous.values().map(|session| session.uid).collect();
    uids.extend(current.values().map(|session| session.uid));
    uids.extend(unknown.iter().copied());
    for uid in uids {
        match lock_change(previous, current, uid, unknown.contains(&uid)) {
            LockChange::Locked => bus::screen_locked(state, settings, commit, notify, uid),
            LockChange::Unlocked => {
                // KWin drops the window changes the script made while the
                // screen was locked, so the gate has to run again now that a
                // session is unlocked.
                debug!(
                    uid,
                    "a graphical session unlocked, the window layer has to reapply"
                );
                let _ = notify.send(Msg::SessionUnlocked { uid });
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
    fn a_failed_session_read_is_kept_unknown() {
        let seen = sessions(&[(1, false)]);
        let mut current = Sessions::new();
        let mut unknown = HashSet::new();
        record_session(
            &seen,
            &mut current,
            &mut unknown,
            1,
            "session-0",
            Err::<Option<bool>, _>("bus error"),
        );
        assert!(unknown.contains(&1));
        // The last known state survives for the next comparison.
        assert_eq!(
            current.get("session-0").map(|session| session.locked),
            Some(false)
        );
        // A session that was never read contributes no state, but the sweep
        // is still unknown for the user.
        let mut current = Sessions::new();
        record_session(
            &Sessions::new(),
            &mut current,
            &mut unknown,
            1,
            "session-9",
            Err::<Option<bool>, _>("bus error"),
        );
        assert!(current.is_empty());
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
}
