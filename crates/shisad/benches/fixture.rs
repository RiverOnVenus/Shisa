//! Shared fixtures for the policy benchmarks and the latency report.

use shisad::policy::{AppPolicy, Grace, Policy, State, UserPolicy, Why};
use shisad::procfs::{FileId, Procs};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const UID: u32 = 1000;
pub const APPS: usize = 64;
pub const PATHS: u64 = 64;
pub const SHELL: FileId = FileId { dev: 99, ino: 99 };

pub struct FakeProcs {
    pub chain: bool,
}

pub struct DeadProcs;

impl Procs for DeadProcs {
    fn uid(&self, _pid: i32) -> Option<u32> {
        None
    }

    fn exe(&self, _pid: i32) -> Option<FileId> {
        None
    }

    fn stat(&self, _pid: i32) -> Option<(i32, u64)> {
        None
    }

    fn cgroup(&self, _pid: i32) -> Option<String> {
        None
    }
}

impl Procs for FakeProcs {
    fn uid(&self, pid: i32) -> Option<u32> {
        (pid == 100 || (self.chain && pid == 200)).then_some(UID)
    }

    fn exe(&self, _pid: i32) -> Option<FileId> {
        Some(SHELL)
    }

    fn stat(&self, pid: i32) -> Option<(i32, u64)> {
        match pid {
            100 => Some((1, 100)),
            200 if self.chain => Some((100, 200)),
            _ => None,
        }
    }

    fn cgroup(&self, _pid: i32) -> Option<String> {
        None
    }
}

pub fn file(app: usize, path: u64) -> FileId {
    FileId {
        dev: 1,
        ino: app as u64 * PATHS + path + 1,
    }
}

pub fn last_app() -> String {
    format!("app{}", APPS - 1)
}

pub fn last_file() -> FileId {
    file(APPS - 1, PATHS - 1)
}

pub fn policy() -> Policy {
    let apps = (0..APPS)
        .map(|app| AppPolicy {
            id: format!("app{app}"),
            grace: Grace::Timed(Duration::from_secs(300)),
            autostart: false,
            relock: Duration::ZERO,
            hide_notifications: false,
            mute_notifications: false,
            paths: Vec::new(),
            effective: Vec::new(),
            files: (0..PATHS).map(|path| file(app, path)).collect(),
        })
        .collect();
    let user = UserPolicy {
        name: "bench".into(),
        prompt_timeout: Duration::from_secs(60),
        global_grace: Grace::Timed(Duration::from_secs(300)),
        unlock_all_on_auth: false,
        clear_on_lock: true,
        clear_clipboard_on_lock: false,
        disable_recent_files: false,
        apps,
    };
    Policy {
        users: HashMap::from([(UID, user)]),
    }
}

pub fn base_state(policy: &Policy) -> State {
    let mut state = State::default();
    state.set_policy(policy.clone());
    state
}

/// The same policy with 64 configured and effective paths per app. Only the
/// app-list benchmark reads them, so the decision benchmarks do not pay for
/// cloning the path strings.
pub fn list_apps_policy() -> Policy {
    let mut policy = policy();
    for user in policy.users.values_mut() {
        for app in &mut user.apps {
            let paths: Vec<PathBuf> = (0..PATHS)
                .map(|path| PathBuf::from(format!("/usr/bin/{}/path{path}", app.id)))
                .collect();
            app.paths = paths.clone();
            app.effective = paths;
        }
    }
    policy
}

pub fn ticket_state(base: &State, now: Instant) -> State {
    let mut state = base.clone();
    let _ = state.grant(UID, &last_app(), now);
    state
}

pub fn instance_state(ticket: &State, procs: &FakeProcs, now: Instant) -> State {
    let mut state = ticket.clone();
    assert_eq!(state.decide(procs, last_file(), 100, now).why, Why::Ticket);
    state
}

/// A live and an expired prune fixture, each with 64 tickets and 64
/// instances. The caller advances `now` and passes `DeadProcs` for the
/// expired one, so both the tickets and the instances are removed.
pub fn prune_states(base: &State, now: Instant) -> (State, State) {
    let procs = FakeProcs { chain: false };
    let mut live = base.clone();
    let mut expired = base.clone();
    for app in 0..APPS {
        let id = format!("app{app}");
        let _ = live.grant(UID, &id, now);
        let _ = expired.grant(UID, &id, now);
        live.register_instance(UID, &id, 100, &procs);
        expired.register_instance(UID, &id, 100, &procs);
    }
    (live, expired)
}
