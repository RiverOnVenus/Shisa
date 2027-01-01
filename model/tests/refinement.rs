//! Differential check between the stateright model and the Rust policy core.
//!
//! The model in `src/lib.rs` is a specification. This test applies the same
//! short action traces to the model and to `shisad::policy::State`, then
//! compares every observable the model tracks: tickets, window allowances,
//! revocation generations, instances, policy presence, the pending
//! authentication request, and the session start used by autostart.
//!
//! Process liveness is not part of `State`, so the fake process table is
//! rebuilt from the model's `alive` mask before every decision and prune.
//!
//! Run with:
//!
//! ```sh
//! cargo test --manifest-path model/Cargo.toml --test refinement
//! ```

use shisa_policy_model::{
    APPS, AUTOSTART, Action, CLEAR_ON_LOCK, GRACE, PARENT, PROC_PIDS, PROC_UID, PROCS,
    PROMPT_TIMEOUT, PolicyModel, SESSION_START, TICK_SECS, USERS, proc_identity,
};
use shisad::policy::{AppPolicy, Grace, Policy, State as RealState, UserPolicy, Why};
use shisad::procfs::{FileId, Procs};
use stateright::Model;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How many actions each trace may contain. Five steps reach a ticket
/// launch, its expiry, a reload, an authentication answer, an instance
/// recognition, and a PID reuse.
const DEPTH: u8 = 5;

const TICK: Duration = Duration::from_secs(TICK_SECS);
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
    exe: FileId,
    cgroup: String,
}

/// A process table whose live set is rebuilt from the model state. The parent
/// of a dead process is absent, so `ancestors` stops where the model's chain
/// stops.
#[derive(Default)]
struct FakeProcs {
    live: Mutex<HashMap<i32, ProcInfo>>,
}

impl FakeProcs {
    fn new() -> Self {
        Self::default()
    }

    fn configure(&self, model: &ModelState, caller: Option<usize>, unit: Option<usize>) {
        let mut live = HashMap::new();
        for proc in 0..PROCS {
            if !model_alive(model, proc) {
                continue;
            }
            let (pid, start) = proc_identity(proc);
            let uid = UIDS[PROC_UID[proc]];
            let ppid = PARENT[proc].map_or(1, |parent| PROC_PIDS[parent]);
            let cgroup = if Some(proc) == caller {
                match unit {
                    Some(app) => {
                        format!("0::/user.slice/app-{}@autostart.service", APP_IDS[app])
                    }
                    None => format!("0::/user.slice/user-{uid}.slice/session.scope"),
                }
            } else {
                format!("0::/user.slice/user-{uid}.slice/session.scope")
            };
            live.insert(
                pid,
                ProcInfo {
                    uid,
                    ppid,
                    start,
                    exe: SHELL,
                    cgroup,
                },
            );
        }
        *self.live.lock().unwrap() = live;
    }

    fn pid(&self, proc: usize) -> Option<i32> {
        let (pid, start) = proc_identity(proc);
        self.live
            .lock()
            .unwrap()
            .get(&pid)
            .filter(|info| info.start == start)
            .map(|_| pid)
    }
}

/// The model state type, kept under one alias so the fake table does not need
/// to import the model's `State` name next to the real one.
type ModelState = shisa_policy_model::State;

fn model_alive(model: &ModelState, proc: usize) -> bool {
    model.alive & (1 << proc) != 0
}

impl Procs for FakeProcs {
    fn uid(&self, pid: i32) -> Option<u32> {
        self.live.lock().unwrap().get(&pid).map(|proc| proc.uid)
    }

    fn exe(&self, pid: i32) -> Option<FileId> {
        self.live.lock().unwrap().get(&pid).map(|proc| proc.exe)
    }

    fn stat(&self, pid: i32) -> Option<(i32, u64)> {
        self.live
            .lock()
            .unwrap()
            .get(&pid)
            .map(|proc| (proc.ppid, proc.start))
    }

    fn cgroup(&self, pid: i32) -> Option<String> {
        self.live
            .lock()
            .unwrap()
            .get(&pid)
            .map(|proc| proc.cgroup.clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RealPending {
    uid: u32,
    app: String,
    pid: i32,
    generations: (u64, u64),
}

fn real_policy(present: &[[bool; APPS]; USERS], users_present: &[bool; USERS]) -> Policy {
    let mut users = HashMap::new();
    for user in 0..USERS {
        if !users_present[user] {
            continue;
        }
        let apps = (0..APPS)
            .filter(|app| present[user][*app])
            .map(|app| AppPolicy {
                id: APP_IDS[app].into(),
                grace: Grace::Timed(TICK * u32::from(GRACE[app])),
                autostart: AUTOSTART[app],
                relock: Duration::ZERO,
                hide_notifications: false,
                mute_notifications: false,
                paths: Vec::new(),
                effective: Vec::new(),
                files: vec![FILES[user][app]],
            })
            .collect();
        users.insert(
            UIDS[user],
            UserPolicy {
                name: format!("user{user}"),
                prompt_timeout: TICK * u32::from(PROMPT_TIMEOUT),
                global_grace: Grace::Timed(Duration::from_secs(120)),
                unlock_all_on_auth: false,
                clear_on_lock: CLEAR_ON_LOCK[user],
                clear_clipboard_on_lock: false,
                disable_recent_files: false,
                apps,
            },
        );
    }
    Policy { users }
}

fn real_state(model: &ModelState, t0: Instant) -> RealState {
    let mut state = RealState::default();
    state.set_policy(real_policy(&model.present, &model.users_present));
    if let Some(tick) = SESSION_START[0] {
        state.set_session_start(UIDS[0], t0 + TICK * u32::from(tick));
    }
    state
}

fn apply_real(
    before: &ModelState,
    after: &ModelState,
    state: &RealState,
    pending: &Option<RealPending>,
    action: Action,
    procs: &FakeProcs,
    t0: Instant,
) -> Result<(RealState, Option<RealPending>), String> {
    let mut next = state.clone();
    let mut next_pending = pending.clone();
    let at = t0 + TICK * u32::from(before.now);
    match action {
        Action::Launch {
            user,
            app,
            proc,
            unit,
        } => {
            procs.configure(before, Some(proc), unit);
            let pid = procs.pid(proc).ok_or("the caller is no longer alive")?;
            let decision = next.decide(procs, FILES[user][app], pid, at);
            if !before.is_present(user, app) {
                if decision.why != Why::Unprotected {
                    return Err(format!(
                        "an app that left the policy decided {:?}",
                        decision.why
                    ));
                }
            } else {
                match decision.why {
                    Why::Ticket | Why::Instance | Why::Autostart => {
                        if next_pending.is_some() {
                            return Err("an allowed launch left a pending request".into());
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
                            pid,
                            generations,
                        });
                    }
                    other => return Err(format!("unexpected decision {other:?}")),
                }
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
                // The event loop registers the caller after the grant. The
                // production `register_instance` refuses an app outside the
                // policy, and this call exercises that guard.
                procs.configure(before, None, None);
                next.register_instance(UIDS[user], APP_IDS[app], pending.pid, procs);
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
        Action::SetApp { .. } | Action::SetUser { .. } => {
            next.set_policy(real_policy(&after.present, &after.users_present));
        }
        Action::Exit { .. } | Action::Reuse { .. } | Action::Advance => {}
        Action::Prune => {
            procs.configure(before, None, None);
            next.prune(procs, at);
        }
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
                        .ok_or("a real ticket expired before the test epoch")?;
                    let ticks = offset.as_secs() / TICK_SECS;
                    if u64::from(model_ticket.expires) != ticks || model_ticket.one_shot != one_shot
                    {
                        return Err(format!(
                            "ticket mismatch for user {user} app {app}: model {model_ticket:?}, real +{ticks} ticks one_shot={one_shot}"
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
            if u64::from(model.user_gen[user]) != real_user_gen
                || u64::from(model.app_gen[user][app]) != real_app_gen
            {
                return Err(format!(
                    "generation mismatch for user {user} app {app}: model ({}, {}), real ({real_user_gen}, {real_app_gen})",
                    model.user_gen[user], model.app_gen[user][app]
                ));
            }
            let mut expected: Vec<(i32, u64)> = (0..PROCS)
                .filter(|proc| model.instances[user][app] & (1 << proc) != 0)
                .map(proc_identity)
                .collect();
            expected.sort_unstable();
            let mut actual = real.model_instances(uid, app_id);
            actual.sort_unstable();
            if expected != actual {
                return Err(format!(
                    "instance mismatch for user {user} app {app}: model {expected:?}, real {actual:?}"
                ));
            }
            if real.is_protected(uid, app_id) != model.is_present(user, app) {
                return Err(format!(
                    "presence mismatch for user {user} app {app}: model {}, real {}",
                    model.is_present(user, app),
                    real.is_protected(uid, app_id)
                ));
            }
        }
        let expected = SESSION_START[user].map(|tick| t0 + TICK * u32::from(tick));
        if real.session_start(uid) != expected {
            return Err(format!(
                "session start mismatch for user {user}: model {expected:?}, real {:?}",
                real.session_start(uid)
            ));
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
            let (pid, _) = proc_identity(model_pending.proc);
            if model_pending.user != user
                || model_pending.app != app
                || (
                    u64::from(model_pending.user_gen),
                    u64::from(model_pending.app_gen),
                ) != real_pending.generations
                || pid != real_pending.pid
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
    let initial_real = real_state(&initial_model, t0);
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
                apply_real(&model, &next_model, &real, &pending, action, &procs, t0)
                    .unwrap_or_else(|error| {
                        panic!("real apply failed after {path:?} + {action:?}: {error}")
                    });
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
    let t0 = Instant::now();
    let mut model = ModelState::initial();
    model.windows[0] |= 1;
    let error = compare(&model, &real_state(&ModelState::initial(), t0), &None, t0)
        .expect_err("a window mismatch must be caught");
    assert!(error.contains("window mismatch"), "{error}");
}

#[test]
fn a_deliberate_instance_mismatch_is_caught() {
    let t0 = Instant::now();
    let mut model = ModelState::initial();
    model.instances[0][0] = 1;
    let error = compare(&model, &real_state(&ModelState::initial(), t0), &None, t0)
        .expect_err("an instance mismatch must be caught");
    assert!(error.contains("instance mismatch"), "{error}");
}
