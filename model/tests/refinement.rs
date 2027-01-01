//! Differential checks between the stateright models and the Rust policy core.
//!
//! The models in `src/lib.rs` (`PolicyModel`) and `src/grace_unlock.rs`
//! (`GraceUnlockModel`) are specifications. This test applies the same short
//! action traces to each model and to `shisad::policy::State`, then compares
//! every observable the model tracks: tickets (including `Grace::UntilLock`),
//! window allowances, revocation generations, instances, policy presence,
//! `unlock_all_on_auth` sibling grants, pending authentication requests, and
//! the session start used by autostart.
//!
//! Process liveness is not part of `State`, so the fake process table is
//! rebuilt before every decision and prune.
//!
//! Run with:
//!
//! ```sh
//! cargo test --manifest-path model/Cargo.toml --test refinement --locked
//! ```

use shisa_policy_model::grace_unlock::{
    self, Action as GraceAction, Grace as ModelGrace, GraceUnlockModel, State as GraceModelState,
};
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
                (Some(model_ticket), Some((Some(expires), one_shot))) => {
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

// Focused differential check for `Grace::UntilLock` and `unlock_all_on_auth`.
const GRACE_DEPTH: u8 = 5;
const GRACE_UIDS: [u32; grace_unlock::USERS] = [1000, 1001];
const GRACE_APP_IDS: [&str; grace_unlock::APPS] = ["until", "timed", "zero"];
const GRACE_FILES: [[FileId; grace_unlock::APPS]; grace_unlock::USERS] = [
    [
        FileId { dev: 2, ino: 200 },
        FileId { dev: 2, ino: 201 },
        FileId { dev: 2, ino: 202 },
    ],
    [
        FileId { dev: 2, ino: 210 },
        FileId { dev: 2, ino: 211 },
        FileId { dev: 2, ino: 212 },
    ],
];

fn to_real_grace(grace: ModelGrace) -> Grace {
    match grace {
        ModelGrace::UntilLock => Grace::UntilLock,
        ModelGrace::Timed(ticks) => Grace::Timed(TICK * u32::from(ticks)),
    }
}

fn real_grace_policy(model: &GraceModelState) -> Policy {
    let mut users = HashMap::new();
    for user in 0..grace_unlock::USERS {
        let apps = (0..grace_unlock::APPS)
            .filter(|app| model.present[user][*app])
            .map(|app| AppPolicy {
                id: GRACE_APP_IDS[app].into(),
                grace: to_real_grace(model.grace[user][app]),
                autostart: false,
                relock: Duration::ZERO,
                hide_notifications: false,
                mute_notifications: false,
                paths: Vec::new(),
                effective: Vec::new(),
                files: vec![GRACE_FILES[user][app]],
            })
            .collect();
        users.insert(
            GRACE_UIDS[user],
            UserPolicy {
                name: format!("user{user}"),
                prompt_timeout: TICK * u32::from(grace_unlock::PROMPT_TIMEOUT),
                global_grace: Grace::Timed(TICK * u32::from(grace_unlock::POSITIVE_GRACE)),
                unlock_all_on_auth: grace_unlock::UNLOCK_ALL_ON_AUTH[user],
                clear_on_lock: grace_unlock::CLEAR_ON_LOCK[user],
                clear_clipboard_on_lock: false,
                disable_recent_files: false,
                apps,
            },
        );
    }
    Policy { users }
}

fn real_grace_state(model: &GraceModelState) -> RealState {
    let mut state = RealState::default();
    state.set_policy(real_grace_policy(model));
    state
}

fn configure_single_caller(procs: &FakeProcs, user: usize, pid: i32) {
    let uid = GRACE_UIDS[user];
    let mut live = HashMap::new();
    live.insert(
        pid,
        ProcInfo {
            uid,
            ppid: 1,
            start: pid as u64 * 13,
            exe: SHELL,
            cgroup: format!("0::/user.slice/user-{uid}.slice/session.scope"),
        },
    );
    *procs.live.lock().unwrap() = live;
}

fn clear_procs(procs: &FakeProcs) {
    procs.live.lock().unwrap().clear();
}

fn expected_also_unlocked(before: &GraceModelState, user: usize, app: usize) -> Vec<String> {
    if !grace_unlock::UNLOCK_ALL_ON_AUTH[user] || !before.is_present(user, app) {
        return Vec::new();
    }
    (0..grace_unlock::APPS)
        .filter(|&sibling| {
            sibling != app
                && before.is_present(user, sibling)
                && !before.grace[user][sibling].is_zero()
                && !before.tickets[user][sibling].is_some_and(|ticket| ticket.valid_at(before.now))
        })
        .map(|sibling| GRACE_APP_IDS[sibling].to_string())
        .collect()
}

fn apply_real_grace(
    before: &GraceModelState,
    after: &GraceModelState,
    state: &RealState,
    pending: &Option<RealPending>,
    action: GraceAction,
    procs: &FakeProcs,
    t0: Instant,
) -> Result<(RealState, Option<RealPending>), String> {
    let mut next = state.clone();
    let mut next_pending = pending.clone();
    let at = t0 + TICK * u32::from(before.now);
    match action {
        GraceAction::Launch { user, app } => {
            // Use a fresh caller PID per step so repeated launches exercise
            // ticket evaluation (including UntilLock reuse after Advance/Prune)
            // instead of short-circuiting on a previous step's live instance.
            let pid = 5000 + i32::from(before.steps) * 10 + user as i32;
            configure_single_caller(procs, user, pid);
            let decision = next.decide(procs, GRACE_FILES[user][app], pid, at);
            if !before.is_present(user, app) {
                if decision.why != Why::Unprotected {
                    return Err(format!(
                        "removed app launch decided {:?} instead of Unprotected",
                        decision.why
                    ));
                }
            } else {
                let valid = before.tickets[user][app].filter(|ticket| ticket.valid_at(before.now));
                match valid {
                    Some(ticket) => {
                        if decision.why != Why::Ticket {
                            return Err(format!(
                                "valid ticket launch decided {:?} instead of Ticket",
                                decision.why
                            ));
                        }
                        let expected_lost = if ticket.one_shot {
                            vec![GRACE_APP_IDS[app].to_string()]
                        } else {
                            Vec::new()
                        };
                        if decision.lost_tickets != expected_lost {
                            return Err(format!(
                                "lost_tickets mismatch: expected {expected_lost:?}, real {:?}",
                                decision.lost_tickets
                            ));
                        }
                    }
                    None => {
                        if decision.why != Why::NeedAuth {
                            return Err(format!(
                                "launch without valid ticket decided {:?} instead of NeedAuth",
                                decision.why
                            ));
                        }
                        let expected_lost = if before.tickets[user][app].is_some() {
                            vec![GRACE_APP_IDS[app].to_string()]
                        } else {
                            Vec::new()
                        };
                        if decision.lost_tickets != expected_lost {
                            return Err(format!(
                                "expired ticket lost_tickets mismatch: expected {expected_lost:?}, real {:?}",
                                decision.lost_tickets
                            ));
                        }
                        let (uid, app_name) = decision
                            .auth
                            .clone()
                            .ok_or("NeedAuth decision carried no app")?;
                        let generations = decision
                            .revocation
                            .ok_or("NeedAuth decision carried no generations")?;
                        next_pending = Some(RealPending {
                            uid,
                            app: app_name,
                            pid,
                            generations,
                        });
                    }
                }
            }
        }
        GraceAction::Unlock { user, app } => {
            let grant = next.grant(GRACE_UIDS[user], GRACE_APP_IDS[app], at);
            if before.is_present(user, app) {
                let grant = grant.ok_or("grant returned None for a present app")?;
                let expected_grace = to_real_grace(before.grace[user][app]);
                if grant.grace != expected_grace {
                    return Err(format!(
                        "grant grace mismatch: expected {expected_grace:?}, real {:?}",
                        grant.grace
                    ));
                }
                let expected_also = expected_also_unlocked(before, user, app);
                if grant.also_unlocked != expected_also {
                    return Err(format!(
                        "grant also_unlocked mismatch: expected {expected_also:?}, real {:?}",
                        grant.also_unlocked
                    ));
                }
            } else if grant.is_some() {
                return Err("grant returned Some for a removed app".into());
            }
        }
        GraceAction::Resolve { user, app, allow } => {
            let pending = next_pending
                .take()
                .ok_or("resolve ran without a pending request")?;
            if pending.uid != GRACE_UIDS[user] || pending.app != GRACE_APP_IDS[app] {
                return Err("resolve ran for the wrong pending request".into());
            }
            if allow && pending.generations == next.revocation(GRACE_UIDS[user], GRACE_APP_IDS[app])
            {
                let grant = next.grant_for_held_exec(GRACE_UIDS[user], GRACE_APP_IDS[app], at);
                if before.is_present(user, app) {
                    let grant = grant.ok_or("grant_for_held_exec returned None for present app")?;
                    let expected_grace = to_real_grace(before.grace[user][app]);
                    if grant.grace != expected_grace {
                        return Err(format!(
                            "held-exec grant grace mismatch: expected {expected_grace:?}, real {:?}",
                            grant.grace
                        ));
                    }
                    let expected_also = expected_also_unlocked(before, user, app);
                    if grant.also_unlocked != expected_also {
                        return Err(format!(
                            "held-exec also_unlocked mismatch: expected {expected_also:?}, real {:?}",
                            grant.also_unlocked
                        ));
                    }
                } else if grant.is_some() {
                    return Err("grant_for_held_exec returned Some for removed app".into());
                }
                configure_single_caller(procs, user, pending.pid);
                next.register_instance(GRACE_UIDS[user], GRACE_APP_IDS[app], pending.pid, procs);
            }
        }
        GraceAction::LockAll { user } => {
            next.clear_tickets(GRACE_UIDS[user]);
        }
        GraceAction::LockApp { user, app } => {
            let _ = next.lock_app(GRACE_UIDS[user], GRACE_APP_IDS[app]);
        }
        GraceAction::ScreenLock { user } => {
            next.screen_locked(GRACE_UIDS[user]);
        }
        GraceAction::Hide { user, app } => {
            let _ = next.hide_app(GRACE_UIDS[user], GRACE_APP_IDS[app]);
        }
        GraceAction::Unhide { user, app } => {
            let expected = before.is_present(user, app)
                && before.tickets[user][app].is_some_and(|ticket| ticket.valid_at(before.now));
            let actual = next.unhide_app(GRACE_UIDS[user], GRACE_APP_IDS[app], at);
            if actual != expected {
                return Err(format!(
                    "unhide mismatch for user {user} app {app}: expected {expected}, real {actual}"
                ));
            }
        }
        GraceAction::SetApp { .. } => {
            let revoked = next.install_policy(real_grace_policy(after));
            if !revoked.is_empty() {
                return Err(format!(
                    "set_app unexpectedly reported grace-change revocations: {revoked:?}"
                ));
            }
        }
        GraceAction::SetGrace { user, app, .. } => {
            let revoked = next.install_policy(real_grace_policy(after));
            let expected = if before.is_present(user, app) && before.tickets[user][app].is_some() {
                vec![(GRACE_UIDS[user], GRACE_APP_IDS[app].to_string())]
            } else {
                Vec::new()
            };
            if revoked != expected {
                return Err(format!(
                    "set_grace revoked mismatch: expected {expected:?}, real {revoked:?}"
                ));
            }
        }
        GraceAction::Prune => {
            clear_procs(procs);
            let mut expired = next.prune(procs, at);
            expired.sort_unstable();
            let mut expected = Vec::new();
            for user in 0..grace_unlock::USERS {
                for app in 0..grace_unlock::APPS {
                    if before.tickets[user][app].is_some_and(|ticket| !ticket.valid_at(before.now))
                    {
                        expected.push((GRACE_UIDS[user], GRACE_APP_IDS[app].to_string()));
                    }
                }
            }
            expected.sort_unstable();
            if expired != expected {
                return Err(format!(
                    "prune expired mismatch: expected {expected:?}, real {expired:?}"
                ));
            }
        }
        GraceAction::Advance => {}
    }
    Ok((next, next_pending))
}

fn compare_grace(
    model: &GraceModelState,
    real: &RealState,
    pending: &Option<RealPending>,
    t0: Instant,
) -> Result<(), String> {
    if let Some(violation) = model.violation {
        return Err(format!("grace model violation: {violation}"));
    }
    let at = t0 + TICK * u32::from(model.now);
    for (user, uid) in GRACE_UIDS.iter().copied().enumerate() {
        if real.unlock_all_on_auth(uid) != grace_unlock::UNLOCK_ALL_ON_AUTH[user] {
            return Err(format!("unlock_all_on_auth mismatch for user {user}"));
        }
        let earliest_timed = (0..grace_unlock::APPS)
            .filter_map(|app| model.tickets[user][app])
            .filter(|ticket| ticket.valid_at(model.now))
            .filter_map(|ticket| ticket.expires)
            .min();
        let expected_expiry_ms = match earliest_timed {
            Some(expires) => i64::from(expires - model.now) * TICK_SECS as i64 * 1000,
            None => -1,
        };
        let actual_expiry_ms = real.next_ticket_expiry_ms(uid, at);
        if actual_expiry_ms != expected_expiry_ms {
            return Err(format!(
                "next_ticket_expiry_ms mismatch for user {user}: model {expected_expiry_ms}, real {actual_expiry_ms}"
            ));
        }
        for (app, app_id) in GRACE_APP_IDS.iter().copied().enumerate() {
            let expected_would_unlock = grace_unlock::UNLOCK_ALL_ON_AUTH[user]
                && (0..grace_unlock::APPS).any(|other| {
                    other != app
                        && model.is_present(user, other)
                        && !model.grace[user][other].is_zero()
                });
            if real.would_unlock_others(uid, app_id) != expected_would_unlock {
                return Err(format!(
                    "would_unlock_others mismatch for user {user} app {app}: model {expected_would_unlock}, real {}",
                    real.would_unlock_others(uid, app_id)
                ));
            }
            let model_ticket = model.tickets[user][app];
            let real_ticket = real.model_ticket(uid, app_id);
            match (model_ticket, real_ticket) {
                (None, None) => {}
                (Some(model_ticket), Some((real_expires, real_one_shot))) => {
                    if model_ticket.one_shot != real_one_shot {
                        return Err(format!(
                            "ticket one_shot mismatch for user {user} app {app}: model {model_ticket:?}, real one_shot={real_one_shot}"
                        ));
                    }
                    match (model_ticket.expires, real_expires) {
                        (None, None) => {}
                        (Some(model_ticks), Some(real_instant)) => {
                            let offset = real_instant
                                .checked_duration_since(t0)
                                .ok_or("a real ticket expired before the test epoch")?;
                            let ticks = offset.as_secs() / TICK_SECS;
                            if u64::from(model_ticks) != ticks {
                                return Err(format!(
                                    "ticket expiry mismatch for user {user} app {app}: model +{model_ticks} ticks, real +{ticks} ticks"
                                ));
                            }
                        }
                        _ => {
                            return Err(format!(
                                "until-lock ticket mismatch for user {user} app {app}: model {model_ticket:?}, real {real_ticket:?}"
                            ));
                        }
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
            if real.is_protected(uid, app_id) != model.is_present(user, app) {
                return Err(format!(
                    "presence mismatch for user {user} app {app}: model {}, real {}",
                    model.is_present(user, app),
                    real.is_protected(uid, app_id)
                ));
            }
            if model.is_present(user, app)
                && real.grace_until_lock(uid, app_id) != model.grace[user][app].is_until_lock()
            {
                return Err(format!(
                    "grace_until_lock mismatch for user {user} app {app}: model {:?}, real {}",
                    model.grace[user][app],
                    real.grace_until_lock(uid, app_id)
                ));
            }
        }
    }
    match (model.pending, pending) {
        (None, None) => {}
        (Some(model_pending), Some(real_pending)) => {
            let user = GRACE_UIDS
                .iter()
                .position(|uid| *uid == real_pending.uid)
                .ok_or("pending request named unknown user")?;
            let app = GRACE_APP_IDS
                .iter()
                .position(|id| *id == real_pending.app.as_str())
                .ok_or("pending request named unknown app")?;
            if model_pending.user != user
                || model_pending.app != app
                || (
                    u64::from(model_pending.user_gen),
                    u64::from(model_pending.app_gen),
                ) != real_pending.generations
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
fn the_grace_and_unlock_all_model_agrees_with_state() {
    let t0 = Instant::now();
    let procs = FakeProcs::new();
    let initial_model = GraceModelState::initial();
    let initial_real = real_grace_state(&initial_model);
    let mut seen = HashSet::new();
    seen.insert(initial_model.clone());
    let mut queue = VecDeque::new();
    queue.push_back((initial_model, initial_real, None, Vec::<GraceAction>::new()));
    let mut compared = 0usize;

    while let Some((model, real, pending, path)) = queue.pop_front() {
        compare_grace(&model, &real, &pending, t0)
            .unwrap_or_else(|error| panic!("mismatch after {path:?}: {error}"));
        compared += 1;
        if model.steps >= GRACE_DEPTH {
            continue;
        }
        let mut actions = Vec::new();
        GraceUnlockModel.actions(&model, &mut actions);
        for action in actions {
            let Some(next_model) = GraceUnlockModel.next_state(&model, action) else {
                continue;
            };
            let (next_real, next_pending) =
                apply_real_grace(&model, &next_model, &real, &pending, action, &procs, t0)
                    .unwrap_or_else(|error| {
                        panic!("real apply failed after {path:?} + {action:?}: {error}")
                    });
            if let Err(error) = compare_grace(&next_model, &next_real, &next_pending, t0) {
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

    assert!(
        compared > 0,
        "the grace/unlock-all differential run compared no states"
    );
    println!("compared {compared} grace/unlock-all model states at depth {GRACE_DEPTH}");
}

#[test]
fn a_deliberate_until_lock_ticket_mismatch_is_caught() {
    let t0 = Instant::now();
    let initial = GraceModelState::initial();
    let mut real = real_grace_state(&initial);
    real.grant(GRACE_UIDS[0], GRACE_APP_IDS[0], t0).unwrap();

    let mut model = initial;
    // Model expects a timed ticket while real state holds an UntilLock ticket.
    model.tickets[0][0] = Some(grace_unlock::Ticket {
        expires: Some(1),
        one_shot: false,
    });
    model.tickets[0][1] = Some(grace_unlock::Ticket {
        expires: Some(1),
        one_shot: false,
    });
    model.windows[0] |= 1;

    let error = compare_grace(&model, &real, &None, t0)
        .expect_err("an until-lock vs timed ticket mismatch must be caught");
    assert!(error.contains("until-lock ticket mismatch"), "{error}");
}

#[test]
fn a_deliberate_sibling_window_mismatch_is_caught() {
    let t0 = Instant::now();
    let initial = GraceModelState::initial();
    let mut real = real_grace_state(&initial);
    real.grant(GRACE_UIDS[0], GRACE_APP_IDS[0], t0).unwrap();

    let mut model = initial;
    model.tickets[0][0] = Some(grace_unlock::Ticket {
        expires: None,
        one_shot: false,
    });
    model.tickets[0][1] = Some(grace_unlock::Ticket {
        expires: Some(1),
        one_shot: false,
    });
    // Model wrongly marks sibling app 1's window allowed.
    model.windows[0] |= (1 << 0) | (1 << 1);

    let error = compare_grace(&model, &real, &None, t0)
        .expect_err("a sibling window mismatch must be caught");
    assert!(
        error.contains("window mismatch for user 0 app 1"),
        "{error}"
    );
}
