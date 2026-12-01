//! Policy-core benchmarks.
//!
//! The fixture is one user with 64 apps and 64 protected paths each, 4096
//! files in total. The ticket and instance cases use the last app's last
//! file, so `Policy::covers` and the per-app scan do their full work.

mod fixture;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use fixture::*;
use shisad::procfs::FileId;
use std::hint::black_box;
use std::time::{Duration, Instant};

fn decide(c: &mut Criterion) {
    let policy = policy();
    let base = base_state(&policy);
    let now = Instant::now();
    let procs = FakeProcs { chain: false };
    let chain = FakeProcs { chain: true };
    let unprotected = FileId { dev: 99, ino: 99 };
    let ticket = ticket_state(&base, now);
    let instance = instance_state(&ticket, &procs, now);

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

    group.bench_function("ticket_last_of_4096_files", |b| {
        b.iter_batched(
            || ticket.clone(),
            |mut state| {
                black_box(state.decide(&procs, black_box(last_file()), 100, now).why);
                state
            },
            BatchSize::SmallInput,
        );
    });

    group.bench_function("instance_descendant", |b| {
        b.iter_batched(
            || instance.clone(),
            |mut state| {
                black_box(state.decide(&chain, black_box(last_file()), 200, now).why);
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
    let (live, expired) = prune_states(&base, now);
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
