//! Generated checks for the rules in `docs/invariants.md`.
//!
//! The table tests in `policy.rs` pin single cases. These tests vary a
//! documented boundary or run a sequence of state changes and check that a
//! structural invariant still holds. Everything here reaches the policy core
//! through `State` and the `Procs` seam, so a failure is a policy defect
//! rather than a `/proc` or D-Bus artifact.

use super::*;
use proptest::prelude::*;
use shisa_core::config::MAX_GRACE;
use std::collections::{HashMap, HashSet};

const UID: u32 = 1000;
const OTHER_UID: u32 = 1001;
const APP: &str = "app";
const APP_FILE: FileId = FileId { dev: 7, ino: 70 };
const APP_EXE: FileId = FileId { dev: 7, ino: 71 };

#[derive(Debug, Clone)]
struct FakeProc {
    uid: u32,
    exe: FileId,
    ppid: i32,
    start: u64,
    cgroup: String,
}

#[derive(Default)]
struct FakeProcs(HashMap<i32, FakeProc>);

impl FakeProcs {
    fn add(&mut self, pid: i32, ppid: i32, uid: u32) {
        self.0.insert(
            pid,
            FakeProc {
                uid,
                exe: FileId { dev: 1, ino: 1 },
                ppid,
                start: pid as u64 * 7,
                cgroup: String::new(),
            },
        );
    }

    fn set_start(&mut self, pid: i32, start: u64) {
        self.0.get_mut(&pid).expect("known pid").start = start;
    }

    fn set_exe(&mut self, pid: i32, exe: FileId) {
        self.0.get_mut(&pid).expect("known pid").exe = exe;
    }

    fn set_cgroup(&mut self, pid: i32, cgroup: impl Into<String>) {
        self.0.get_mut(&pid).expect("known pid").cgroup = cgroup.into();
    }
}

impl Procs for FakeProcs {
    fn uid(&self, pid: i32) -> Option<u32> {
        self.0.get(&pid).map(|p| p.uid)
    }

    fn exe(&self, pid: i32) -> Option<FileId> {
        self.0.get(&pid).map(|p| p.exe)
    }

    fn stat(&self, pid: i32) -> Option<(i32, u64)> {
        self.0.get(&pid).map(|p| (p.ppid, p.start))
    }

    fn cgroup(&self, pid: i32) -> Option<String> {
        self.0.get(&pid).map(|p| p.cgroup.clone())
    }
}

fn app_policy(id: &str, grace: Duration, files: &[FileId], autostart: bool) -> AppPolicy {
    AppPolicy {
        id: id.into(),
        grace: Grace::Timed(grace),
        autostart,
        relock: Duration::ZERO,
        hide_notifications: false,
        mute_notifications: false,
        paths: Vec::new(),
        effective: Vec::new(),
        files: files.to_vec(),
    }
}

fn user_policy(clear_on_lock: bool, apps: Vec<AppPolicy>) -> UserPolicy {
    UserPolicy {
        name: "u".into(),
        prompt_timeout: Duration::from_secs(60),
        global_grace: Grace::Timed(Duration::from_secs(120)),
        unlock_all_on_auth: false,
        clear_on_lock,
        clear_clipboard_on_lock: false,
        disable_recent_files: false,
        apps,
    }
}

fn one_app_state(grace_seconds: u64, prompt_timeout: u64) -> State {
    let mut user = user_policy(
        true,
        vec![app_policy(
            APP,
            Duration::from_secs(grace_seconds),
            &[APP_FILE],
            false,
        )],
    );
    user.prompt_timeout = Duration::from_secs(prompt_timeout);
    let mut state = State::default();
    state.set_policy(Policy {
        users: HashMap::from([(UID, user)]),
    });
    state
}

fn precedence_state(autostart: bool) -> State {
    let app = app_policy(
        APP,
        Duration::from_secs(30),
        &[APP_FILE, APP_EXE],
        autostart,
    );
    let mut state = State::default();
    state.set_policy(Policy {
        users: HashMap::from([(UID, user_policy(true, vec![app]))]),
    });
    state
}

fn instance_decision_at(depth: usize) -> Why {
    let mut state = one_app_state(1, 60);
    let mut procs = FakeProcs::default();
    let root = 1000i32;
    for index in 0..depth {
        let pid = root + index as i32;
        let ppid = if index == 0 { 1 } else { pid - 1 };
        procs.add(pid, ppid, UID);
    }
    let leaf = root + depth as i32 - 1;
    state.register_instance(UID, APP, root, &procs);
    state.decide(&procs, APP_FILE, leaf, Instant::now()).why
}

const LOCK_FILES: [FileId; 6] = [
    FileId { dev: 1, ino: 101 },
    FileId { dev: 1, ino: 102 },
    FileId { dev: 1, ino: 103 },
    FileId { dev: 1, ino: 104 },
    FileId { dev: 1, ino: 105 },
    FileId { dev: 1, ino: 106 },
];

fn lock_apps(prefix: &str, base: usize) -> Vec<AppPolicy> {
    (0..3)
        .map(|index| {
            app_policy(
                &format!("{prefix}{index}"),
                Duration::from_secs(30),
                &[LOCK_FILES[base + index]],
                false,
            )
        })
        .collect()
}

fn lock_state(clear_on_lock: bool) -> State {
    let mut state = State::default();
    state.set_policy(Policy {
        users: HashMap::from([
            (UID, user_policy(clear_on_lock, lock_apps("a", 0))),
            (OTHER_UID, user_policy(clear_on_lock, lock_apps("b", 3))),
        ]),
    });
    state
}

fn lock_app_id(user_index: usize, app_index: usize) -> String {
    format!("{}{}", if user_index == 0 { "a" } else { "b" }, app_index)
}

fn lock_file(user_index: usize, app_index: usize) -> FileId {
    LOCK_FILES[user_index * 3 + app_index]
}

#[derive(Debug, Clone, Copy)]
enum Lock {
    All,
    Screen,
    App(usize),
}

fn lock_strategy() -> impl Strategy<Value = Lock> {
    prop_oneof![
        Just(Lock::All),
        Just(Lock::Screen),
        (0usize..3).prop_map(Lock::App),
    ]
}

type UserState = (HashSet<(u32, String)>, HashSet<(u32, String)>);

fn user_state(state: &State, uid: u32) -> UserState {
    let tickets = state
        .tickets
        .get(&uid)
        .into_iter()
        .flat_map(|apps| apps.keys().map(|app| (uid, app.clone())))
        .collect();
    let windows = state
        .window_allowed
        .get(&uid)
        .into_iter()
        .flatten()
        .map(|app| (uid, app.clone()))
        .collect();
    (tickets, windows)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    // TK-2, TK-3: a positive-grace ticket is reusable until its strict expiry.
    #[test]
    fn a_positive_ticket_allows_again_until_it_expires(
        grace in 1u64..=MAX_GRACE,
        wait in 5u64..=120,
        offset in 0u64..=MAX_GRACE,
    ) {
        let t0 = Instant::now();
        let mut state = one_app_state(grace, wait);
        prop_assert_eq!(
            state.grant(UID, APP, t0).map(|g| g.grace),
            Some(Grace::Timed(Duration::from_secs(grace)))
        );

        let mut procs = FakeProcs::default();
        procs.add(200, 1, UID);
        let now = t0 + Duration::from_secs(offset);
        let first = state.decide(&procs, APP_FILE, 200, now);
        if offset < grace {
            prop_assert_eq!(first.why, Why::Ticket);
            prop_assert!(state.has_ticket(UID, APP, now));
            prop_assert!(state.is_window_allowed(UID, APP));

            procs.add(201, 1, UID);
            let second = state.decide(&procs, APP_FILE, 201, now);
            prop_assert_eq!(second.why, Why::Ticket);
            prop_assert!(second.lost_tickets.is_empty());
        } else {
            prop_assert_eq!(first.why, Why::NeedAuth);
            prop_assert_eq!(first.lost_tickets, vec![APP.to_string()]);
            prop_assert!(!state.has_ticket(UID, APP, now));
        }
    }

    // TK-4: a zero-grace unlock ticket covers one launch within the wait limit.
    #[test]
    fn a_zero_grace_unlock_ticket_covers_one_launch(
        wait in 5u64..=120,
        offset in 0u64..=121,
    ) {
        let t0 = Instant::now();
        let mut state = one_app_state(0, wait);
        prop_assert_eq!(
            state.grant(UID, APP, t0).map(|g| g.grace),
            Some(Grace::Timed(Duration::ZERO))
        );
        prop_assert!(state.has_ticket(UID, APP, t0));

        let mut procs = FakeProcs::default();
        procs.add(200, 1, UID);
        let now = t0 + Duration::from_secs(offset);
        let first = state.decide(&procs, APP_FILE, 200, now);
        if offset < wait {
            prop_assert_eq!(first.why, Why::Ticket);
            prop_assert_eq!(first.lost_tickets, vec![APP.to_string()]);
            prop_assert!(!state.has_ticket(UID, APP, now));
            prop_assert!(state.is_window_allowed(UID, APP));

            procs.add(201, 1, UID);
            let second = state.decide(&procs, APP_FILE, 201, now);
            prop_assert_eq!(second.why, Why::NeedAuth);
            prop_assert!(second.lost_tickets.is_empty());
        } else {
            prop_assert_eq!(first.why, Why::NeedAuth);
            prop_assert_eq!(first.lost_tickets, vec![APP.to_string()]);
            prop_assert!(!state.has_ticket(UID, APP, now));
        }
    }

    // TK-5: a held exec stores no ticket, even for a zero-grace app.
    #[test]
    fn a_held_exec_grant_leaves_no_ticket(
        wait in 5u64..=120,
        offset in 0u64..=121,
    ) {
        let t0 = Instant::now();
        let mut state = one_app_state(0, wait);
        prop_assert_eq!(
            state.grant_for_held_exec(UID, APP, t0).map(|g| g.grace),
            Some(Grace::Timed(Duration::ZERO))
        );
        prop_assert!(!state.has_ticket(UID, APP, t0));
        prop_assert!(state.is_window_allowed(UID, APP));

        let mut procs = FakeProcs::default();
        procs.add(200, 1, UID);
        let decision = state.decide(
            &procs,
            APP_FILE,
            200,
            t0 + Duration::from_secs(offset),
        );
        prop_assert_eq!(decision.why, Why::NeedAuth);
        prop_assert!(decision.lost_tickets.is_empty());
    }

    // LK-2, LK-3, LK-4: a lock clears exactly its scope and leaves other
    // users and apps alone.
    #[test]
    fn a_lock_clears_only_the_targeted_user_and_app(
        grants in prop::collection::vec((0usize..2, 0usize..3), 0..10),
        hides in prop::collection::vec((0usize..2, 0usize..3), 0..6),
        kind in lock_strategy(),
        clear_on_lock in any::<bool>(),
    ) {
        let t0 = Instant::now();
        let mut state = lock_state(clear_on_lock);
        for (user, app) in grants {
            let uid = if user == 0 { UID } else { OTHER_UID };
            let _ = state.grant(uid, &lock_app_id(user, app), t0);
        }
        for (user, app) in hides {
            let uid = if user == 0 { UID } else { OTHER_UID };
            let _ = state.hide_app(uid, &lock_app_id(user, app));
        }

        let targeted = |app: &str| match kind {
            Lock::All => true,
            Lock::Screen => clear_on_lock,
            Lock::App(index) => app == lock_app_id(0, index).as_str(),
        };
        let expected: HashSet<String> = state
            .tickets
            .get(&UID)
            .into_iter()
            .flat_map(|apps| apps.keys())
            .filter(|app| targeted(app))
            .cloned()
            .chain(
                state
                    .window_allowed
                    .get(&UID)
                    .into_iter()
                    .flatten()
                    .filter(|app| targeted(app))
                    .cloned(),
            )
            .collect();

        let before = user_state(&state, UID);
        let other_before = user_state(&state, OTHER_UID);
        let user_generation_before = state.revocation(UID, "a0").0;
        let app_generations_before: Vec<u64> = (0..3)
            .map(|index| state.revocation(UID, &lock_app_id(0, index)).1)
            .collect();
        let settings_before = state.settings_revocation(UID);

        let cleared: HashSet<String> = match kind {
            Lock::All => state.clear_tickets(UID).into_iter().collect(),
            Lock::Screen => state.screen_locked(UID).into_iter().collect(),
            Lock::App(index) => state
                .lock_app(UID, &lock_app_id(0, index))
                .into_iter()
                .collect(),
        };
        prop_assert_eq!(cleared, expected);

        let (tickets_after, windows_after) = user_state(&state, UID);
        let (other_tickets_after, other_windows_after) = user_state(&state, OTHER_UID);
        prop_assert_eq!(other_tickets_after, other_before.0);
        prop_assert_eq!(other_windows_after, other_before.1);

        match kind {
            Lock::All => {
                prop_assert!(tickets_after.is_empty());
                prop_assert!(windows_after.is_empty());
                prop_assert!(state.revocation(UID, "a0").0 > user_generation_before);
            }
            Lock::App(locked_index) => {
                let id = lock_app_id(0, locked_index);
                prop_assert!(!tickets_after.iter().any(|(_, app)| app == &id));
                prop_assert!(!windows_after.iter().any(|(_, app)| app == &id));
                for (uid, app) in before.0.iter().filter(|(_, app)| app != &id) {
                    prop_assert!(tickets_after.contains(&(*uid, app.clone())));
                }
                for (uid, app) in before.1.iter().filter(|(_, app)| app != &id) {
                    prop_assert!(windows_after.contains(&(*uid, app.clone())));
                }
                for (index, generation) in app_generations_before.iter().enumerate() {
                    let after = state.revocation(UID, &lock_app_id(0, index)).1;
                    if index == locked_index {
                        prop_assert!(after > *generation);
                    } else {
                        prop_assert_eq!(after, *generation);
                    }
                }
            }
            Lock::Screen if !clear_on_lock => {
                prop_assert_eq!(tickets_after, before.0);
                prop_assert_eq!(windows_after, before.1);
                prop_assert_eq!(state.revocation(UID, "a0").0, user_generation_before);
            }
            Lock::Screen => {
                prop_assert!(tickets_after.is_empty());
                prop_assert!(windows_after.is_empty());
                prop_assert!(state.revocation(UID, "a0").0 > user_generation_before);
            }
        }
        if matches!(kind, Lock::Screen) {
            prop_assert!(state.settings_revocation(UID) > settings_before);
        }
    }

    // LK-5: a lock that clears the app invalidates a waiting decision, and a
    // lock of another app leaves its generations alone.
    #[test]
    fn a_lock_invalidates_the_generation_a_waiting_request_recorded(
        app_index in 0usize..3,
        kind in lock_strategy(),
    ) {
        let mut state = lock_state(true);
        let id = lock_app_id(0, app_index);
        let mut procs = FakeProcs::default();
        procs.add(200, 1, UID);
        let decision = state.decide(
            &procs,
            lock_file(0, app_index),
            200,
            Instant::now(),
        );
        prop_assert_eq!(decision.why, Why::NeedAuth);
        prop_assert_eq!(decision.uid, Some(UID));
        prop_assert_eq!(decision.app.as_deref(), Some(id.as_str()));
        let recorded = decision.revocation.expect("NeedAuth records generations");

        match kind {
            Lock::All => {
                state.clear_tickets(UID);
            }
            Lock::Screen => {
                state.screen_locked(UID);
            }
            Lock::App(index) => {
                let _ = state.lock_app(UID, &lock_app_id(0, index));
            }
        }

        match kind {
            Lock::App(index) if index != app_index => {
                prop_assert_eq!(state.revocation(UID, &id), recorded);
            }
            _ => prop_assert_ne!(state.revocation(UID, &id), recorded),
        }
    }

    // LG-6: the ancestor walk is bounded at 64 entries including the caller.
    #[test]
    fn instance_recognition_stops_at_the_documented_depth(depth in 1usize..=70) {
        let expected = if depth <= MAX_ANCESTORS {
            Why::Instance
        } else {
            Why::NeedAuth
        };
        prop_assert_eq!(instance_decision_at(depth), expected);
    }

    // IN-1: a reused PID does not inherit the old process's instance.
    #[test]
    fn a_reused_pid_does_not_revive_an_instance(new_start in 1u64..=u64::MAX) {
        let mut state = one_app_state(1, 60);
        let mut procs = FakeProcs::default();
        procs.add(200, 1, UID);
        state.register_instance(UID, APP, 200, &procs);
        procs.add(201, 200, UID);

        prop_assume!(new_start != 1_400);
        procs.set_start(200, new_start);
        prop_assert!(!state.instance_alive(UID, APP, &procs));
        prop_assert_eq!(
            state.decide(&procs, APP_FILE, 201, Instant::now()).why,
            Why::NeedAuth
        );
    }

    // IN-3: a lock drops tickets and windows but leaves admitted instances.
    #[test]
    fn a_lock_does_not_end_an_instance(
        clear_on_lock in any::<bool>(),
        screen in any::<bool>(),
    ) {
        let mut state = one_app_state(1, 60);
        state
            .policy
            .users
            .get_mut(&UID)
            .expect("test user")
            .clear_on_lock = clear_on_lock;
        let mut procs = FakeProcs::default();
        procs.add(200, 1, UID);
        state.register_instance(UID, APP, 200, &procs);

        if screen {
            state.screen_locked(UID);
        } else {
            state.clear_tickets(UID);
        }
        prop_assert!(state.instance_alive(UID, APP, &procs));
    }

    // LK-7: a focus-loss hide changes only the window allowance.
    #[test]
    fn hiding_changes_only_the_window_allowance(
        app_index in 0usize..3,
        granted in any::<bool>(),
    ) {
        let t0 = Instant::now();
        let mut state = lock_state(true);
        let id = lock_app_id(0, app_index);
        if granted {
            let _ = state.grant(UID, &id, t0);
        }
        state.allow_window(UID, &id);
        let generation_before = state.revocation(UID, &id);
        let ticket_before = state.has_ticket(UID, &id, t0);

        let hidden = state.hide_app(UID, &id);
        prop_assert_eq!(hidden, Some(id.clone()));
        prop_assert!(!state.is_window_allowed(UID, &id));
        prop_assert_eq!(state.revocation(UID, &id), generation_before);
        prop_assert_eq!(state.has_ticket(UID, &id, t0), ticket_before);
    }

    // AS-1..AS-6: the flag, the session window, and the matching unit are all
    // required, and an autostart launch registers the instance.
    #[test]
    fn autostart_requires_the_flag_the_window_and_the_matching_unit(
        age in 0u64..=60,
        autostart in any::<bool>(),
        session in any::<bool>(),
        unit_matches in any::<bool>(),
    ) {
        let t0 = Instant::now();
        let id = "a-b";
        let mut state = State::default();
        state.set_policy(Policy {
            users: HashMap::from([(
                UID,
                user_policy(
                    true,
                    vec![app_policy(
                        id,
                        Duration::from_secs(30),
                        &[APP_FILE],
                        autostart,
                    )],
                ),
            )]),
        });
        if session {
            state.set_session_start(UID, t0);
        }

        let mut procs = FakeProcs::default();
        procs.add(600, 1, UID);
        let cgroup = if unit_matches {
            format!("/x/app-{}@autostart.service", unit_name_escape(id))
        } else {
            "/x/app-other@autostart.service".to_string()
        };
        procs.set_cgroup(600, cgroup);

        let now = t0 + Duration::from_secs(age);
        let decision = state.decide(&procs, APP_FILE, 600, now);
        let expected =
            autostart && session && age < AUTOSTART_WINDOW.as_secs() && unit_matches;
        if expected {
            prop_assert_eq!(decision.why, Why::Autostart);
            prop_assert!(state.is_window_allowed(UID, id));
            let later = state.decide(&procs, APP_FILE, 600, now + AUTOSTART_WINDOW);
            prop_assert_eq!(later.why, Why::Instance);
        } else {
            prop_assert_eq!(decision.why, Why::NeedAuth);
            prop_assert!(!state.is_window_allowed(UID, id));
        }
    }

    // LG-9: among overlapping allow reasons, the decision keeps the order
    // SelfExec, Instance, Ticket, Autostart, then NeedAuth.
    #[test]
    fn decision_precedence_is_stable(combination in 0u8..16) {
        let t0 = Instant::now();
        let self_exec = combination & 1 != 0;
        let instance = combination & 2 != 0;
        let ticket = combination & 4 != 0;
        let autostart = combination & 8 != 0;

        let mut state = precedence_state(autostart);
        let mut procs = FakeProcs::default();
        procs.add(100, 1, UID);
        procs.add(200, 100, UID);
        if self_exec {
            procs.set_exe(200, APP_EXE);
        }
        if instance {
            state.register_instance(UID, APP, 100, &procs);
        }
        if ticket {
            prop_assert_eq!(
                state.grant(UID, APP, t0).map(|g| g.grace),
                Some(Grace::Timed(Duration::from_secs(30)))
            );
        }
        if autostart {
            state.set_session_start(UID, t0);
            procs.set_cgroup(
                200,
                format!("/x/app-{}@autostart.service", unit_name_escape(APP)),
            );
        }

        let decision = state.decide(&procs, APP_FILE, 200, t0);
        let expected = if self_exec {
            Why::SelfExec
        } else if instance {
            Why::Instance
        } else if ticket {
            Why::Ticket
        } else if autostart {
            Why::Autostart
        } else {
            Why::NeedAuth
        };
        prop_assert_eq!(decision.why, expected);
        prop_assert_eq!(decision.why.allows(), expected != Why::NeedAuth);
        if expected == Why::NeedAuth {
            prop_assert!(decision.auth.is_some());
        } else {
            prop_assert!(decision.auth.is_none());
        }
    }

    // LK-9, PL-1, PL-2, PL-3, IN-6, WA-4: every reachable state only holds
    // state for apps that are still protected, and generations only grow.
    #[test]
    fn every_reachable_state_only_holds_state_for_protected_apps(
        steps in prop::collection::vec(step_strategy(), 0..30),
        initial_clear_on_lock in any::<bool>(),
    ) {
        let t0 = Instant::now();
        let mut now = t0;
        let mut state = machine_state();
        state
            .policy
            .users
            .get_mut(&UID)
            .expect("test user")
            .clear_on_lock = initial_clear_on_lock;
        state.set_session_start(UID, t0);

        let mut procs = FakeProcs::default();
        procs.add(201, 1, UID);
        let mut revs = revocations(&state);

        for step in &steps {
            apply_step(&mut state, &procs, step, &mut now)?;
            check_state_invariants(&state)?;
            check_revocations(&revocations(&state), &revs)?;
            revs = revocations(&state);
        }
    }

    // TK-2, TK-9, LK-8: an until-lock ticket survives time advance and prune,
    // obeys clear_on_lock on screen lock, drops on grace reload while keeping
    // the window allowance, and clears on a manual lock.
    #[test]
    fn until_lock_ticket_survives_advance_and_prune_until_locked_or_reloaded(
        offset_secs in 0u64..=MAX_GRACE,
        clear_on_lock in any::<bool>(),
        replacement_grace in prop_oneof![Just(0u64), 1u64..=3600],
    ) {
        let t0 = Instant::now();
        let mut app = app_policy(APP, Duration::ZERO, &[APP_FILE], false);
        app.grace = Grace::UntilLock;
        let mut state = State::default();
        state.set_policy(Policy {
            users: HashMap::from([(UID, user_policy(clear_on_lock, vec![app]))]),
        });

        prop_assert_eq!(state.grant(UID, APP, t0).map(|g| g.grace), Some(Grace::UntilLock));
        let later = t0 + Duration::from_secs(offset_secs);
        let mut procs = FakeProcs::default();
        procs.add(200, 1, UID);
        prop_assert!(state.prune(&procs, later).is_empty());
        prop_assert!(state.has_ticket(UID, APP, later));
        prop_assert_eq!(state.decide(&procs, APP_FILE, 200, later).why, Why::Ticket);

        let cleared = state.screen_locked(UID);
        if clear_on_lock {
            prop_assert_eq!(cleared, vec![APP.to_string()]);
            prop_assert!(!state.has_ticket(UID, APP, later));
            prop_assert!(!state.is_window_allowed(UID, APP));
            prop_assert!(state.grant(UID, APP, later).is_some());
        } else {
            prop_assert!(cleared.is_empty());
            prop_assert!(state.has_ticket(UID, APP, later));
            prop_assert!(state.is_window_allowed(UID, APP));
        }

        // Changing effective grace drops the ticket but keeps window allowance (LK-8).
        let mut next_policy = state.policy().clone();
        next_policy.users.get_mut(&UID).expect("test user").apps[0].grace =
            Grace::Timed(Duration::from_secs(replacement_grace));
        prop_assert_eq!(state.install_policy(next_policy), vec![(UID, APP.to_string())]);
        prop_assert!(!state.has_ticket(UID, APP, later));
        prop_assert!(state.is_window_allowed(UID, APP));

        // Restoring UntilLock and manually locking clears ticket and window.
        let mut until_policy = state.policy().clone();
        until_policy.users.get_mut(&UID).expect("test user").apps[0].grace = Grace::UntilLock;
        state.set_policy(until_policy);
        prop_assert!(state.grant(UID, APP, later).is_some());
        prop_assert_eq!(state.clear_tickets(UID), vec![APP.to_string()]);
        prop_assert!(!state.has_ticket(UID, APP, later));
        prop_assert!(!state.is_window_allowed(UID, APP));
    }

    // TK-13, WA-1: unlock_all_on_auth grants tickets to same-user non-zero
    // siblings only, skips zero-grace siblings, leaves sibling windows closed,
    // and never crosses users.
    #[test]
    fn unlock_all_on_auth_grants_only_non_zero_siblings_without_opening_windows(
        unlock_all in any::<bool>(),
        held_exec in any::<bool>(),
        target in 0usize..4,
        kinds in prop::array::uniform4(0u8..3),
    ) {
        let to_grace = |kind: u8| match kind {
            0 => Grace::Timed(Duration::ZERO),
            1 => Grace::Timed(Duration::from_secs(30)),
            _ => Grace::UntilLock,
        };
        let apps: Vec<AppPolicy> = (0..4)
            .map(|index| {
                let mut entry = app_policy(
                    &format!("app{index}"),
                    Duration::ZERO,
                    &[FileId {
                        dev: 9,
                        ino: 100 + index as u64,
                    }],
                    false,
                );
                entry.grace = to_grace(kinds[index]);
                entry
            })
            .collect();
        let mut user = user_policy(true, apps);
        user.unlock_all_on_auth = unlock_all;

        let mut other_app = app_policy(
            "other0",
            Duration::ZERO,
            &[FileId { dev: 9, ino: 200 }],
            false,
        );
        other_app.grace = Grace::UntilLock;
        let other_user = user_policy(true, vec![other_app]);

        let mut state = State::default();
        state.set_policy(Policy {
            users: HashMap::from([(UID, user), (OTHER_UID, other_user)]),
        });

        let t0 = Instant::now();
        let target_id = format!("app{target}");
        let grant = if held_exec {
            state.grant_for_held_exec(UID, &target_id, t0)
        } else {
            state.grant(UID, &target_id, t0)
        }
        .expect("target app is protected");

        let target_grace = to_grace(kinds[target]);
        prop_assert_eq!(grant.grace, target_grace);
        prop_assert!(state.is_window_allowed(UID, &target_id));
        match target_grace {
            Grace::Timed(d) if d.is_zero() => {
                prop_assert_eq!(state.has_ticket(UID, &target_id, t0), !held_exec);
            }
            Grace::Timed(_) => {
                prop_assert!(state.has_ticket(UID, &target_id, t0 + Duration::from_secs(29)));
                prop_assert!(!state.has_ticket(UID, &target_id, t0 + Duration::from_secs(30)));
            }
            Grace::UntilLock => {
                prop_assert!(state.has_ticket(UID, &target_id, t0 + Duration::from_secs(3600)));
            }
        }

        let mut expected_also = Vec::new();
        for (index, &kind) in kinds.iter().enumerate() {
            if index == target {
                continue;
            }
            let id = format!("app{index}");
            let grace = to_grace(kind);
            prop_assert!(!state.is_window_allowed(UID, &id));
            if unlock_all && !grace.is_zero() {
                expected_also.push(id.clone());
                match grace {
                    Grace::UntilLock => {
                        prop_assert!(state.has_ticket(UID, &id, t0 + Duration::from_secs(3600)));
                    }
                    Grace::Timed(_) => {
                        prop_assert!(state.has_ticket(UID, &id, t0 + Duration::from_secs(29)));
                        prop_assert!(!state.has_ticket(UID, &id, t0 + Duration::from_secs(30)));
                    }
                }
            } else {
                prop_assert!(!state.has_ticket(UID, &id, t0));
            }
        }
        prop_assert_eq!(grant.also_unlocked, expected_also);
        prop_assert!(!state.has_ticket(OTHER_UID, "other0", t0));
        prop_assert!(!state.is_window_allowed(OTHER_UID, "other0"));
    }
}

#[test]
fn the_instance_boundary_is_exact() {
    for depth in [1, MAX_ANCESTORS - 1, MAX_ANCESTORS, MAX_ANCESTORS + 1] {
        let expected = if depth <= MAX_ANCESTORS {
            Why::Instance
        } else {
            Why::NeedAuth
        };
        assert_eq!(instance_decision_at(depth), expected, "depth {depth}");
    }
}

#[derive(Debug, Clone)]
enum Step {
    Grant(usize),
    Held(usize),
    Decide(usize),
    AllowWindow(usize),
    Hide(usize),
    DropTicket(usize),
    LockApp(usize),
    LockAll,
    ScreenLock,
    Prune,
    Reload {
        remove: Option<usize>,
        clear_on_lock: bool,
    },
    Advance(u64),
}

fn step_strategy() -> impl Strategy<Value = Step> {
    prop_oneof![
        (0usize..3).prop_map(Step::Grant),
        (0usize..3).prop_map(Step::Held),
        (0usize..3).prop_map(Step::Decide),
        (0usize..3).prop_map(Step::AllowWindow),
        (0usize..3).prop_map(Step::Hide),
        (0usize..3).prop_map(Step::DropTicket),
        (0usize..3).prop_map(Step::LockApp),
        Just(Step::LockAll),
        Just(Step::ScreenLock),
        Just(Step::Prune),
        (prop::option::of(0usize..3), any::<bool>()).prop_map(|(remove, clear_on_lock)| {
            Step::Reload {
                remove,
                clear_on_lock,
            }
        }),
        (0u64..=120_000).prop_map(Step::Advance),
    ]
}

fn machine_id(index: usize) -> String {
    format!("a{index}")
}

fn machine_file(index: usize) -> FileId {
    FileId {
        dev: 3,
        ino: (index + 1) as u64,
    }
}

fn machine_state() -> State {
    let apps = (0..3)
        .map(|index| {
            app_policy(
                &machine_id(index),
                Duration::from_secs(if index == 1 { 0 } else { 30 }),
                &[machine_file(index)],
                index == 1,
            )
        })
        .collect();
    let mut state = State::default();
    state.set_policy(Policy {
        users: HashMap::from([(UID, user_policy(true, apps))]),
    });
    state
}

fn apply_step(
    state: &mut State,
    procs: &FakeProcs,
    step: &Step,
    now: &mut Instant,
) -> Result<(), TestCaseError> {
    match step {
        Step::Grant(index) => {
            let _ = state.grant(UID, &machine_id(*index), *now);
        }
        Step::Held(index) => {
            let _ = state.grant_for_held_exec(UID, &machine_id(*index), *now);
        }
        Step::Decide(index) => {
            state.decide(procs, machine_file(*index), 201, *now);
        }
        Step::AllowWindow(index) => state.allow_window(UID, &machine_id(*index)),
        Step::Hide(index) => {
            let _ = state.hide_app(UID, &machine_id(*index));
        }
        Step::DropTicket(index) => {
            state.drop_ticket(UID, &machine_id(*index));
        }
        Step::LockApp(index) => {
            let _ = state.lock_app(UID, &machine_id(*index));
        }
        Step::LockAll => {
            state.clear_tickets(UID);
        }
        Step::ScreenLock => {
            state.screen_locked(UID);
        }
        Step::Prune => {
            state.prune(procs, *now);
        }
        Step::Reload {
            remove,
            clear_on_lock,
        } => {
            let mut policy = state.policy().clone();
            let user = policy.users.get_mut(&UID).expect("test user");
            user.clear_on_lock = *clear_on_lock;
            if let Some(index) = remove {
                user.apps.retain(|app| app.id != machine_id(*index));
            }
            state.set_policy(policy);
            if let Some(index) = remove {
                let id = machine_id(*index);
                prop_assert!(!state.is_protected(UID, &id));
                prop_assert!(!state.has_ticket(UID, &id, *now));
                prop_assert!(!state.is_window_allowed(UID, &id));
                prop_assert!(!state.instance_alive(UID, &id, procs));
            }
        }
        Step::Advance(millis) => {
            *now += Duration::from_millis(*millis);
        }
    }
    Ok(())
}

fn check_state_invariants(state: &State) -> Result<(), TestCaseError> {
    for (uid, apps) in &state.tickets {
        for app in apps.keys() {
            prop_assert!(
                state.policy.app(*uid, app).is_some(),
                "ticket left for unprotected {app:?} of {uid}"
            );
        }
    }
    for (uid, apps) in &state.instances {
        for app in apps.keys() {
            prop_assert!(
                state.policy.app(*uid, app).is_some(),
                "instance left for unprotected {app:?} of {uid}"
            );
        }
    }
    for (uid, apps) in &state.window_allowed {
        prop_assert!(!apps.is_empty(), "empty window set for {uid}");
        for app in apps {
            prop_assert!(
                state.policy.app(*uid, app).is_some(),
                "window allowed for unprotected {app} of {uid}"
            );
        }
    }
    Ok(())
}

#[derive(Clone)]
struct Revocations {
    users: HashMap<u32, u64>,
    apps: HashMap<(u32, String), u64>,
    settings: HashMap<u32, u64>,
}

fn revocations(state: &State) -> Revocations {
    Revocations {
        users: state.revocations.clone(),
        apps: state
            .app_revocations
            .iter()
            .flat_map(|(uid, apps)| {
                apps.iter()
                    .map(move |(app, generation)| ((*uid, app.clone()), *generation))
            })
            .collect(),
        settings: state.settings_revocations.clone(),
    }
}

fn check_revocations(after: &Revocations, before: &Revocations) -> Result<(), TestCaseError> {
    for (key, old) in &before.users {
        prop_assert!(
            after.users.get(key).is_some_and(|new| new >= old),
            "user generation for {key} went backwards"
        );
    }
    for (key, old) in &before.apps {
        prop_assert!(
            after.apps.get(key).is_some_and(|new| new >= old),
            "app generation for {key:?} went backwards"
        );
    }
    for (key, old) in &before.settings {
        prop_assert!(
            after.settings.get(key).is_some_and(|new| new >= old),
            "settings generation for {key} went backwards"
        );
    }
    Ok(())
}
