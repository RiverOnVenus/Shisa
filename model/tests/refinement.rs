//! Differential check between the stateright model and the Rust policy core.
//!
//! The model in `src/lib.rs` is a specification. This test applies the same
//! short action traces to the model and to `shisad::policy::State`, then
//! compares every observable the model tracks: tickets, window allowances,
//! revocation generations, and the pending authentication request.
//!
//! Run with:
//!
//! ```sh
//! cargo test --manifest-path model/Cargo.toml --test refinement
//! ```

use shisa_policy_model::{
    APPS, Action, CLEAR_ON_LOCK, GRACE, PROMPT_TIMEOUT, PolicyModel, State as ModelState, USERS,
};
use shisad::policy::{AppPolicy, Policy, State as RealState, UserPolicy, Why};
use shisad::procfs::{FileId, Procs};
use stateright::Model;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

/// How many actions each trace may contain. Six is the model's own step bound,
/// so the differential run covers every reachable model state.
const DEPTH: u8 = 6;

const UIDS: [u32; USERS] = [1000, 1001];
const APP_IDS: [&str; APPS] = ["app0", "app1"];
const SHELL: FileId = FileId { dev: 99, ino: 99 };
const FILES: [[FileId; APPS]; USERS] = [
    [FileId { dev: 1, ino: 100 }, FileId { dev: 1, ino: 101 }],
    [FileId { dev: 1, ino: 102 }, FileId { dev: 1, ino: 103 }],
];

struct ProcInfo {
    uid: u32,
    ppid: i32,
    start: u64,
}

/// A process table that hands out a fresh caller for every launch. Fresh PIDs
/// keep the real instance table from turning a later launch into `Instance`,
/// which the model does not track.
struct FakeProcs {
    procs: Mutex<HashMap<i32, ProcInfo>>,
    next: AtomicI32,
}

impl FakeProcs {
    fn new() -> Self {
        Self {
            procs: Mutex::new(HashMap::new()),
            next: AtomicI32::new(10_000),
        }
    }

    fn caller(&self, uid: u32) -> i32 {
        let pid = self.next.fetch_add(1, Ordering::Relaxed);
        self.procs.lock().unwrap().insert(
            pid,
            ProcInfo {
                uid,
                ppid: 1,
                start: pid as u64 * 7,
            },
        );
        pid
    }
}

impl Procs for FakeProcs {
    fn uid(&self, pid: i32) -> Option<u32> {
        self.procs.lock().unwrap().get(&pid).map(|proc| proc.uid)
    }

    fn exe(&self, _pid: i32) -> Option<FileId> {
        Some(SHELL)
    }

    fn stat(&self, pid: i32) -> Option<(i32, u64)> {
        self.procs
            .lock()
            .unwrap()
            .get(&pid)
            .map(|proc| (proc.ppid, proc.start))
    }

    fn cgroup(&self, _pid: i32) -> Option<String> {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RealPending {
    uid: u32,
    app: String,
    generations: (u64, u64),
}

fn real_policy() -> Policy {
    let mut users = HashMap::new();
    for user in 0..USERS {
        let apps = (0..APPS)
            .map(|app| AppPolicy {
                id: APP_IDS[app].into(),
                grace: Duration::from_secs(u64::from(GRACE[app])),
                autostart: false,
                relock: Duration::ZERO,
                hide_notifications: false,
                paths: Vec::new(),
                effective: Vec::new(),
                files: vec![FILES[user][app]],
            })
            .collect();
        users.insert(
            UIDS[user],
            UserPolicy {
                name: format!("user{user}"),
                prompt_timeout: Duration::from_secs(u64::from(PROMPT_TIMEOUT)),
                global_grace: Duration::from_secs(120),
                clear_on_lock: CLEAR_ON_LOCK[user],
                apps,
            },
        );
    }
    Policy { users }
}

fn real_state() -> RealState {
    let mut state = RealState::default();
    state.set_policy(real_policy());
    state
}

fn apply_real(
    state: &RealState,
    pending: &Option<RealPending>,
    action: Action,
    procs: &FakeProcs,
    t0: Instant,
    now: u8,
) -> Result<(RealState, Option<RealPending>), String> {
    let mut next = state.clone();
    let mut next_pending = pending.clone();
    let at = t0 + Duration::from_secs(u64::from(now));
    match action {
        Action::Launch { user, app } => {
            let pid = procs.caller(UIDS[user]);
            let decision = next.decide(procs, FILES[user][app], pid, at);
            match decision.why {
                Why::Ticket => {
                    if next_pending.is_some() {
                        return Err("a ticket decision left a pending request".into());
                    }
                }
                Why::NeedAuth => {
                    let (uid, app_name) = decision
                        .auth
                        .clone()
                        .ok_or("a NeedAuth decision carried no app")?;
                    let generations = decision
                        .revocation
                        .ok_or("a NeedAuth decision carried no generations")?;
                    next_pending = Some(RealPending {
                        uid,
                        app: app_name,
                        generations,
                    });
                }
                other => return Err(format!("unexpected decision {other:?}")),
            }
        }
        Action::Unlock { user, app } => {
            let _ = next.grant(UIDS[user], APP_IDS[app], at);
        }
        Action::Resolve { user, app, allow } => {
            let pending = next_pending
                .take()
                .ok_or("a resolve action ran without a pending request")?;
            if pending.uid != UIDS[user] || pending.app != APP_IDS[app] {
                return Err("a resolve action ran for the wrong pending request".into());
            }
            if allow && pending.generations == next.revocation(UIDS[user], APP_IDS[app]) {
                let _ = next.grant_for_held_exec(UIDS[user], APP_IDS[app], at);
            }
        }
        Action::LockAll { user } => {
            next.clear_tickets(UIDS[user]);
        }
        Action::LockApp { user, app } => {
            let _ = next.lock_app(UIDS[user], APP_IDS[app]);
        }
        Action::ScreenLock { user } => {
            next.screen_locked(UIDS[user]);
        }
        Action::Hide { user, app } => {
            let _ = next.hide_app(UIDS[user], APP_IDS[app]);
        }
        Action::Unhide { user, app } => {
            next.unhide_app(UIDS[user], APP_IDS[app], at);
        }
        Action::Prune => {
            next.prune(procs, at);
        }
        Action::Advance => {}
    }
    Ok((next, next_pending))
}

fn compare(
    model: &ModelState,
    real: &RealState,
    pending: &Option<RealPending>,
    t0: Instant,
) -> Result<(), String> {
    if let Some(violation) = model.violation {
        return Err(format!("model violation: {violation}"));
    }
    for (user, uid) in UIDS.iter().copied().enumerate() {
        for (app, app_id) in APP_IDS.iter().copied().enumerate() {
            let model_ticket = model.tickets[user][app];
            let real_ticket = real.model_ticket(uid, app_id);
            match (model_ticket, real_ticket) {
                (None, None) => {}
                (Some(model_ticket), Some((expires, one_shot))) => {
                    let offset = expires
                        .checked_duration_since(t0)
                        .ok_or("a real ticket expired before the test epoch")?
                        .as_secs() as u8;
                    if model_ticket.expires != offset || model_ticket.one_shot != one_shot {
                        return Err(format!(
                            "ticket mismatch for user {user} app {app}: model {model_ticket:?}, real expires +{offset}s one_shot={one_shot}"
                        ));
                    }
                }
                _ => {
                    return Err(format!(
                        "ticket presence mismatch for user {user} app {app}: model {model_ticket:?}, real {real_ticket:?}"
                    ));
                }
            }
            if model.window(user, app) != real.is_window_allowed(uid, app_id) {
                return Err(format!(
                    "window mismatch for user {user} app {app}: model {}, real {}",
                    model.window(user, app),
                    real.is_window_allowed(uid, app_id)
                ));
            }
            let (real_user_gen, real_app_gen) = real.revocation(uid, app_id);
            if model.user_gen[user] as u64 != real_user_gen
                || model.app_gen[user][app] as u64 != real_app_gen
            {
                return Err(format!(
                    "generation mismatch for user {user} app {app}: model ({}, {}), real ({real_user_gen}, {real_app_gen})",
                    model.user_gen[user], model.app_gen[user][app]
                ));
            }
        }
    }
    match (model.pending, pending) {
        (None, None) => {}
        (Some(model_pending), Some(real_pending)) => {
            let user = UIDS
                .iter()
                .position(|uid| *uid == real_pending.uid)
                .ok_or("a pending request named an unknown user")?;
            let app = APP_IDS
                .iter()
                .position(|id| *id == real_pending.app.as_str())
                .ok_or("a pending request named an unknown app")?;
            if model_pending.user != user
                || model_pending.app != app
                || (model_pending.user_gen as u64, model_pending.app_gen as u64)
                    != real_pending.generations
            {
                return Err(format!(
                    "pending mismatch: model {model_pending:?}, real {real_pending:?}"
                ));
            }
        }
        _ => {
            return Err(format!(
                "pending presence mismatch: model {:?}, real {pending:?}",
                model.pending
            ));
        }
    }
    Ok(())
}

#[test]
fn the_model_and_state_agree_on_every_short_trace() {
    let t0 = Instant::now();
    let procs = FakeProcs::new();
    let initial_model = ModelState::initial();
    let initial_real = real_state();
    let mut seen = HashSet::new();
    seen.insert(initial_model.clone());
    let mut queue = VecDeque::new();
    queue.push_back((initial_model, initial_real, None, Vec::<Action>::new()));
    let mut compared = 0usize;

    while let Some((model, real, pending, path)) = queue.pop_front() {
        compare(&model, &real, &pending, t0)
            .unwrap_or_else(|error| panic!("mismatch after {path:?}: {error}"));
        compared += 1;
        if model.steps >= DEPTH {
            continue;
        }
        let mut actions = Vec::new();
        PolicyModel.actions(&model, &mut actions);
        for action in actions {
            let Some(next_model) = PolicyModel.next_state(&model, action) else {
                continue;
            };
            let (next_real, next_pending) =
                apply_real(&real, &pending, action, &procs, t0, model.now).unwrap_or_else(
                    |error| panic!("real apply failed after {path:?} + {action:?}: {error}"),
                );
            if let Err(error) = compare(&next_model, &next_real, &next_pending, t0) {
                let mut trace = path.clone();
                trace.push(action);
                panic!("mismatch after {trace:?}: {error}");
            }
            if seen.insert(next_model.clone()) {
                let mut next_path = path.clone();
                next_path.push(action);
                queue.push_back((next_model, next_real, next_pending, next_path));
            }
        }
    }

    assert!(compared > 0, "the differential run compared no states");
    println!("compared {compared} model states at depth {DEPTH}");
}

#[test]
fn a_deliberate_window_mismatch_is_caught() {
    let mut model = ModelState::initial();
    model.windows[0] |= 1;
    let error = compare(&model, &real_state(), &None, Instant::now())
        .expect_err("a window mismatch must be caught");
    assert!(error.contains("window mismatch"), "{error}");
}
