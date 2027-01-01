//! The recent launch decisions the settings window shows.
//!
//! The event loop only records here: one short lock over a small deque, no
//! I/O, so a launch never waits on the window. Every entry belongs to one
//! user and `recent` returns only the caller's own.

use crate::clock::now_ms;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

/// Decisions kept per user for the window. Older ones fall off the front.
const KEEP: usize = 64;

/// The kinds a launch can end with. `ASKED` is the only one that changes
/// later: the event loop resolves it to `GRANTED` or one of the failures.
pub const ASKED: &str = "asked";
pub const GRANTED: &str = "granted";
/// polkit answered that the user is not authorized.
pub const DENIED: &str = "denied";
/// The wait limit passed before the check answered. `TIMEOUT` is the event
/// loop's own sweep, `CANCELLED` a check that returned after the limit.
pub const TIMEOUT: &str = "timeout";
pub const CANCELLED: &str = "cancelled";
/// The check itself could not run or broke off.
pub const FAILED: &str = "failed";
/// A lock revoked the waiting request before its answer could commit.
pub const REVOKED: &str = "revoked";
pub const TICKET: &str = "ticket";
pub const INSTANCE: &str = "instance";
pub const AUTOSTART: &str = "autostart";
pub const SELF_EXEC: &str = "selfexec";

/// A launch decision as the bus hands it out.
pub type Row = shisa_core::dbus::LaunchDecision;

struct Launch {
    id: u64,
    at: i64,
    app: String,
    pid: i32,
    kind: &'static str,
    until: i64,
    resolved_at: i64,
}

#[derive(Default, Clone, Copy)]
struct Counts {
    requests: u64,
    allowed: u64,
    denied: u64,
}

struct PendingLaunch {
    uid: u32,
    app: String,
    /// Global-lock generation when this request began waiting. A lock that
    /// starts after this point bumps the user's generation, so a pre-lock
    /// prompt revoked or cancelled by the lock is not reported as an attempt
    /// after that lock.
    lock_generation: u64,
}

#[derive(Default)]
struct SinceLock {
    generation: u64,
    count: u64,
    apps: Vec<String>,
}

impl SinceLock {
    fn note_refusal(&mut self, app: &str) {
        self.count += 1;
        if self.apps.len() < KEEP && !self.apps.iter().any(|existing| existing == app) {
            self.apps.push(app.to_string());
        }
    }
}

fn is_refusal(kind: &str) -> bool {
    !matches!(
        kind,
        ASKED | GRANTED | TICKET | INSTANCE | AUTOSTART | SELF_EXEC
    )
}

#[derive(Default)]
struct Inner {
    entries: HashMap<u32, VecDeque<Launch>>,
    counts: HashMap<u32, Counts>,
    // A pending group can outlive its display row. Keep its owner, app and
    // lock generation until the first answer so lifetime totals and post-lock
    // refusal summaries survive eviction and duplicate replies.
    pending: HashMap<u64, PendingLaunch>,
    since_lock: HashMap<u32, SinceLock>,
}

#[derive(Default)]
pub struct Log {
    inner: Mutex<Inner>,
}

/// A deadline `d` from now, in the unix milliseconds the row carries.
pub fn after(d: Duration) -> i64 {
    now_ms() + d.as_millis() as i64
}

impl Log {
    /// A launch that is already decided, or one that starts waiting for the
    /// user. `until` is `after(timeout)` for `ASKED`, zero otherwise.
    /// `lock_generation` is the post-lock window the launch was decided under.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        uid: u32,
        id: u64,
        app: &str,
        pid: i32,
        kind: &'static str,
        until: i64,
        lock_generation: u64,
    ) {
        let mut inner = self.inner.lock().unwrap();
        {
            let counts = inner.counts.entry(uid).or_default();
            counts.requests += 1;
            match kind {
                ASKED => {}
                GRANTED | TICKET | INSTANCE | AUTOSTART | SELF_EXEC => counts.allowed += 1,
                _ => counts.denied += 1,
            }
        }
        match kind {
            ASKED => {
                inner.pending.insert(
                    id,
                    PendingLaunch {
                        uid,
                        app: app.to_string(),
                        lock_generation,
                    },
                );
            }
            GRANTED | TICKET | INSTANCE | AUTOSTART | SELF_EXEC => {}
            _ => {
                if lock_generation > 0
                    && let Some(since) = inner.since_lock.get_mut(&uid)
                    && since.generation == lock_generation
                {
                    since.note_refusal(app);
                }
            }
        }
        let entries = inner.entries.entry(uid).or_default();
        if entries.len() == KEEP {
            entries.pop_front();
        }
        entries.push_back(Launch {
            id,
            at: now_ms(),
            app: app.to_string(),
            pid,
            kind,
            until,
            resolved_at: if kind == ASKED { 0 } else { now_ms() },
        });
    }

    /// The box answered or gave up: set the final kind on the record that
    /// waited under this id. Unknown ids are ignored, as a late answer to a
    /// request the loop already dropped must be.
    pub fn resolve(&self, id: u64, kind: &'static str) {
        let mut inner = self.inner.lock().unwrap();
        let Some(pending) = inner.pending.remove(&id) else {
            return;
        };
        if let Some(entry) = inner
            .entries
            .get_mut(&pending.uid)
            .and_then(|entries| entries.iter_mut().find(|e| e.id == id))
        {
            entry.kind = kind;
            entry.until = 0;
            entry.resolved_at = now_ms();
        }
        if let Some(counts) = inner.counts.get_mut(&pending.uid) {
            match kind {
                GRANTED => counts.allowed += 1,
                _ => counts.denied += 1,
            }
        }
        if is_refusal(kind)
            && pending.lock_generation > 0
            && let Some(since) = inner.since_lock.get_mut(&pending.uid)
            && since.generation == pending.lock_generation
        {
            since.note_refusal(&pending.app);
        }
    }

    /// The current post-lock window for `uid`. Capture this under the policy
    /// state lock, which also guards the global lock's window reset.
    pub fn refusal_generation(&self, uid: u32) -> u64 {
        let inner = self.inner.lock().unwrap();
        inner
            .since_lock
            .get(&uid)
            .map(|since| since.generation)
            .unwrap_or(0)
    }

    /// Start a fresh post-lock refusal window for `uid`. Only refusals of
    /// launches started after this global lock are counted until the next one.
    pub fn note_global_lock(&self, uid: u32) {
        let mut inner = self.inner.lock().unwrap();
        let entry = inner.since_lock.entry(uid).or_default();
        entry.generation += 1;
        entry.count = 0;
        entry.apps.clear();
    }

    /// Refused launches of `uid`'s apps since their last global lock.
    pub fn refusals_since_lock(&self, uid: u32) -> shisa_core::dbus::LockRefusalReport {
        let inner = self.inner.lock().unwrap();
        match inner.since_lock.get(&uid) {
            Some(since) => shisa_core::dbus::LockRefusalReport {
                generation: since.generation,
                count: since.count,
                app_ids: since.apps.clone(),
            },
            None => shisa_core::dbus::LockRefusalReport::default(),
        }
    }

    /// This user's launches, oldest first, and the totals since the daemon
    /// started: requests, allowed, denied.
    pub fn recent(&self, uid: u32) -> shisa_core::dbus::LaunchHistory {
        let inner = self.inner.lock().unwrap();
        let rows = inner
            .entries
            .get(&uid)
            .into_iter()
            .flatten()
            .map(|e| Row {
                id: e.id,
                at_ms: e.at,
                app_id: e.app.clone(),
                pid: e.pid,
                kind: e.kind.to_string(),
                deadline_ms: e.until,
                resolved_ms: e.resolved_at,
            })
            .collect();
        let counts = inner.counts.get(&uid).copied().unwrap_or_default();
        shisa_core::dbus::LaunchHistory {
            rows,
            requests: counts.requests,
            allowed: counts.allowed,
            denied: counts.denied,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shisa_core::dbus::LockRefusalReport;

    #[test]
    fn keeps_only_the_last_entries() {
        let log = Log::default();
        for i in 0..(KEEP as u64 + 10) {
            log.record(1000, i, "app", i as i32, TICKET, 0, 0);
        }
        let history = log.recent(1000);
        assert_eq!(history.rows.len(), KEEP);
        assert_eq!(history.rows.first().unwrap().id, 10);
        assert_eq!(history.requests, KEEP as u64 + 10);
        assert_eq!(history.allowed, KEEP as u64 + 10);
        assert_eq!(history.denied, 0);
    }

    #[test]
    fn each_user_keeps_its_own_rows() {
        let log = Log::default();
        for i in 0..(KEEP as u64 + 5) {
            log.record(1000, i, "mine", i as i32, TICKET, 0, 0);
        }
        for i in 0..3 {
            log.record(2000, i, "theirs", i as i32, TICKET, 0, 0);
        }
        assert_eq!(log.recent(1000).rows.len(), KEEP);
        assert_eq!(log.recent(2000).rows.len(), 3);
        // The other account's rows did not evict this one's.
        assert_eq!(log.recent(1000).rows.first().unwrap().id, 5);
    }

    #[test]
    fn resolve_moves_a_waiting_row_and_counts_it_once() {
        let log = Log::default();
        log.record(1000, 1, "app", 42, ASKED, after(Duration::from_secs(60)), 0);
        let history = log.recent(1000);
        assert_eq!(history.rows[0].kind, ASKED);
        assert_eq!(
            (history.requests, history.allowed, history.denied),
            (1, 0, 0)
        );

        log.resolve(1, GRANTED);
        let history = log.recent(1000);
        assert_eq!(history.rows[0].kind, GRANTED);
        assert_eq!(history.rows[0].deadline_ms, 0);
        assert!(history.rows[0].resolved_ms > 0);
        assert_eq!(
            (history.requests, history.allowed, history.denied),
            (1, 1, 0)
        );

        // A second answer for the same request is not counted again.
        log.resolve(1, DENIED);
        assert_eq!(log.recent(1000).allowed, 1);

        log.record(1000, 2, "app", 43, ASKED, 0, 0);
        log.resolve(2, TIMEOUT);
        assert_eq!(log.recent(1000).denied, 1);
        log.record(1000, 3, "app", 44, ASKED, 0, 0);
        log.resolve(3, CANCELLED);
        log.record(1000, 4, "app", 45, ASKED, 0, 0);
        log.resolve(4, FAILED);
        assert_eq!(log.recent(1000).denied, 3);
    }

    #[test]
    fn only_the_callers_rows_and_totals() {
        let log = Log::default();
        log.record(1000, 1, "mine", 1, TICKET, 0, 0);
        log.record(2000, 2, "theirs", 2, DENIED, 0, 0);
        let history = log.recent(1000);
        assert_eq!(history.rows.len(), 1);
        assert_eq!(history.rows[0].app_id, "mine");
        assert_eq!(
            (history.requests, history.allowed, history.denied),
            (1, 1, 0)
        );
        assert_eq!(log.recent(2000).requests, 1);
        assert_eq!(log.recent(3000).rows.len(), 0);
    }

    #[test]
    fn an_answer_after_row_eviction_still_counts_once() {
        let log = Log::default();
        log.record(1000, 1, "waiting", 42, ASKED, 0, 0);
        for id in 2..=KEEP as u64 + 1 {
            log.record(1000, id, "busy", 43, TICKET, 0, 0);
            log.record(2000, id + KEEP as u64, "other", 44, TICKET, 0, 0);
        }
        log.resolve(1, DENIED);
        log.resolve(1, GRANTED);
        let history = log.recent(1000);
        assert_eq!(history.rows.len(), KEEP);
        assert_eq!(history.rows[0].id, 2);
        assert_eq!(log.recent(2000).rows.len(), KEEP);
        assert_eq!(log.recent(2000).denied, 0);
        assert_eq!(
            (history.requests, history.allowed, history.denied),
            (KEEP as u64 + 1, KEEP as u64, 1)
        );
    }

    #[test]
    fn unknown_resolve_is_ignored() {
        let log = Log::default();
        log.resolve(9, GRANTED);
        assert_eq!(log.recent(1000).requests, 0);
    }

    #[test]
    fn refusals_since_lock_only_count_attempts_after_the_last_global_lock() {
        let log = Log::default();
        // Refusals before any global lock are not part of a lending window.
        log.record(1000, 1, "wechat", 10, DENIED, 0, 0);
        log.record(1000, 2, "signal", 11, ASKED, 0, 0);
        assert_eq!(
            log.refusals_since_lock(1000),
            LockRefusalReport {
                generation: 0,
                count: 0,
                app_ids: vec![],
            }
        );

        // A global lock starts generation 1. A prompt that began before it and
        // is revoked or cancelled by the lock does not count as post-lock.
        log.note_global_lock(1000);
        log.resolve(2, REVOKED);
        assert_eq!(
            log.refusals_since_lock(1000),
            LockRefusalReport {
                generation: 1,
                count: 0,
                app_ids: vec![],
            }
        );

        // Allowed launches after the lock are ignored.
        log.record(1000, 3, "notes", 12, TICKET, 0, 1);
        log.record(1000, 4, "notes", 13, ASKED, 0, 1);
        log.resolve(4, GRANTED);
        assert_eq!(
            log.refusals_since_lock(1000),
            LockRefusalReport {
                generation: 1,
                count: 0,
                app_ids: vec![],
            }
        );

        // Post-lock refusals across all refusal kinds are counted once each,
        // keeping distinct app ids in order of first refusal.
        log.record(1000, 5, "wechat", 14, ASKED, 0, 1);
        log.resolve(5, DENIED);
        log.record(1000, 6, "telegram", 15, ASKED, 0, 1);
        log.resolve(6, CANCELLED);
        log.record(1000, 7, "wechat", 16, ASKED, 0, 1);
        log.resolve(7, TIMEOUT);
        log.record(1000, 8, "mail", 17, ASKED, 0, 1);
        log.resolve(8, REVOKED);
        log.record(1000, 9, "mail", 18, DENIED, 0, 1);
        // Duplicate resolves for an already-resolved id are ignored.
        log.resolve(5, DENIED);
        assert_eq!(
            log.refusals_since_lock(1000),
            LockRefusalReport {
                generation: 1,
                count: 5,
                app_ids: vec!["wechat".into(), "telegram".into(), "mail".into()],
            }
        );

        // Another user's refusals and locks stay isolated.
        log.note_global_lock(2000);
        log.record(2000, 10, "other", 19, DENIED, 0, 1);
        assert_eq!(
            log.refusals_since_lock(2000),
            LockRefusalReport {
                generation: 1,
                count: 1,
                app_ids: vec!["other".into()],
            }
        );
        assert_eq!(log.refusals_since_lock(1000).count, 5);

        // A subsequent global lock clears the window and bumps the generation.
        log.note_global_lock(1000);
        assert_eq!(
            log.refusals_since_lock(1000),
            LockRefusalReport {
                generation: 2,
                count: 0,
                app_ids: vec![],
            }
        );
    }

    #[test]
    fn stale_generations_do_not_enter_a_new_lock_window() {
        let log = Log::default();
        log.note_global_lock(1000);
        let old_generation = log.refusal_generation(1000);
        log.note_global_lock(1000);

        log.record(1000, 1, "waiting", 10, ASKED, 0, old_generation);
        log.resolve(1, REVOKED);
        log.record(1000, 2, "wechat", 11, DENIED, 0, old_generation);
        assert_eq!(
            log.refusals_since_lock(1000),
            LockRefusalReport {
                generation: 2,
                count: 0,
                app_ids: vec![],
            }
        );

        let current_generation = log.refusal_generation(1000);
        log.record(1000, 3, "wechat", 12, DENIED, 0, current_generation);
        assert_eq!(
            log.refusals_since_lock(1000),
            LockRefusalReport {
                generation: 2,
                count: 1,
                app_ids: vec!["wechat".into()],
            }
        );
    }

    #[test]
    fn refusals_since_lock_survive_row_eviction_and_cap_unique_apps() {
        let log = Log::default();
        log.note_global_lock(1000);
        log.record(1000, 1, "waiting", 42, ASKED, 0, 1);
        for id in 2..=(KEEP as u64 + 5) {
            log.record(1000, id, &format!("app-{id}"), 43, DENIED, 0, 1);
        }
        // Row 1 was evicted from `entries`, yet resolving it still increments
        // the post-lock counter without growing `apps` past `KEEP`.
        log.resolve(1, TIMEOUT);
        let report = log.refusals_since_lock(1000);
        assert_eq!(report.generation, 1);
        assert_eq!(report.count, KEEP as u64 + 5);
        assert_eq!(report.app_ids.len(), KEEP);
        assert_eq!(report.app_ids[0], "app-2");
    }
}
