//! Policy-core benchmarks.
//!
//! The policy is one user with 64 apps and 64 protected paths each, 4096
//! files in total. The ticket and instance cases use the last app's last
//! file, so `Policy::covers` and the per-app scan do their full work.

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use shisad::policy::{AppPolicy, Policy, State, UserPolicy, Why};
use shisad::procfs::{FileId, Procs};
use std::collections::HashMap;
use std::hint::black_box;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const UID: u32 = 1000;
const APPS: usize = 64;
const PATHS: u64 = 64;
const SHELL: FileId = FileId { dev: 99, ino: 99 };

struct FakeProcs {
    chain: bool,
}

struct DeadProcs;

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

fn file(app: usize, path: u64) -> FileId {
    FileId {
        dev: 1,
        ino: app as u64 * PATHS + path + 1,
    }
}

fn policy() -> Policy {
    let apps = (0..APPS)
        .map(|app| AppPolicy {
            id: format!("app{app}"),
            grace: Duration::from_secs(300),
            autostart: false,
            relock: Duration::ZERO,
            hide_notifications: false,
            paths: Vec::new(),
            effective: Vec::new(),
            files: (0..PATHS).map(|path| file(app, path)).collect(),
        })
        .collect();
    let user = UserPolicy {
        name: "bench".into(),
        prompt_timeout: Duration::from_secs(60),
        global_grace: Duration::from_secs(300),
        clear_on_lock: true,
        apps,
    };
    Policy {
        users: HashMap::from([(UID, user)]),
    }
}

fn base_state(policy: &Policy) -> State {
    let mut state = State::default();
    state.set_policy(policy.clone());
    state
}

/// The same policy with 64 configured and effective paths per app. Only the
/// app-list benchmark reads them, so the decision benchmarks do not pay for
/// cloning the path strings.
fn list_apps_policy() -> Policy {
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

fn decide(c: &mut Criterion) {
    let policy = policy();
    let base = base_state(&policy);
    let now = Instant::now();
    let procs = FakeProcs { chain: false };
    let chain = FakeProcs { chain: true };
    let unprotected = FileId { dev: 99, ino: 99 };
    let app = format!("app{}", APPS - 1);
    let last_file = file(APPS - 1, PATHS - 1);

    let mut group = c.benchmark_group("decide");
    group.bench_function("unprotected_4096_files", |b| {
        b.iter_batched(
            || base.clone(),
            |mut state| {
                black_box(state.decide(&procs, black_box(unprotected), 100, now).why);
                // Return the state so its 4096-file policy is dropped outside
                // the timed region.
                state
            },
            BatchSize::SmallInput,
        );
    });

    let mut ticket = base.clone();
    let _ = ticket.grant(UID, &app, now);
    group.bench_function("ticket_last_of_4096_files", |b| {
        b.iter_batched(
            || ticket.clone(),
            |mut state| {
                black_box(state.decide(&procs, black_box(last_file), 100, now).why);
                state
            },
            BatchSize::SmallInput,
        );
    });

    let mut instance = ticket.clone();
    assert_eq!(
        instance.decide(&procs, last_file, 100, now).why,
        Why::Ticket
    );
    group.bench_function("instance_descendant", |b| {
        b.iter_batched(
            || instance.clone(),
            |mut state| {
                black_box(state.decide(&chain, black_box(last_file), 200, now).why);
                state
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

fn prune(c: &mut Criterion) {
    let policy = policy();
    let base = base_state(&policy);
    let now = Instant::now();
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
    let later = now + Duration::from_secs(3600);
    let dead = DeadProcs;
    let mut group = c.benchmark_group("prune");
    group.bench_function("64_live_tickets_and_instances", |b| {
        b.iter_batched(
            || live.clone(),
            |mut state| {
                black_box(state.prune(&procs, now));
                state
            },
            BatchSize::SmallInput,
        );
    });
    group.bench_function("64_expired_tickets_and_instances", |b| {
        b.iter_batched(
            || expired.clone(),
            |mut state| {
                black_box(state.prune(&dead, later));
                state
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

fn list_apps(c: &mut Criterion) {
    let policy = list_apps_policy();
    let state = base_state(&policy);
    let now = Instant::now();
    c.bench_function("list_apps_64_apps_4096_paths", |b| {
        b.iter(|| black_box(state.list_apps(UID, now)));
    });
}

fn benches() -> Criterion {
    Criterion::default()
        .sample_size(500)
        .measurement_time(Duration::from_secs(3))
}

criterion_group! {
    name = policy_benches;
    config = benches();
    targets = decide, prune, list_apps
}
criterion_main!(policy_benches);
