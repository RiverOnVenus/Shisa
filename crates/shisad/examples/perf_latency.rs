//! Individual-call latency report for the performance budgets.
//!
//! Criterion measures batches. This example times one call at a time so the
//! reported p99 is a call latency, not a percentile of batch means. Run it
//! with `cargo run --release -p shisad --example perf_latency`.

#[path = "../benches/fixture.rs"]
mod fixture;

use fixture::*;
use shisa_core::config::UserConfig;
use shisad::procfs::FileId;
use std::hint::black_box;
use std::time::{Duration, Instant};

const ITERATIONS: usize = 10_000;
const CONFIG_ITERATIONS: usize = 1_000;
const WARMUP: usize = 100;

fn report(name: &str, mut samples: Vec<Duration>) {
    samples.sort_unstable();
    let n = samples.len();
    let at = |percent: usize| {
        let index = (n * percent / 100).min(n - 1);
        samples[index].as_secs_f64() * 1e6
    };
    println!(
        "{name:<40} {n:>7} {:>10.3} {:>10.3} {:>10.3}",
        at(50),
        at(99),
        samples[n - 1].as_secs_f64() * 1e6
    );
}

fn config_text() -> String {
    let mut text = String::from("[global]\ngrace_seconds = 300\nprompt_timeout_seconds = 60\n");
    for app in 0..APPS {
        text.push_str(&format!("\n[[apps]]\nid = \"app{app}\"\npaths = ["));
        for path in 0..PATHS {
            if path > 0 {
                text.push_str(", ");
            }
            text.push_str(&format!("\"/usr/bin/app{app}/path{path}\""));
        }
        text.push_str("]\n");
    }
    text
}

fn main() {
    println!(
        "{:<40} {:>7} {:>10} {:>10} {:>10}",
        "benchmark", "calls", "p50_us", "p99_us", "max_us"
    );

    let policy = policy();
    let base = base_state(&policy);
    let now = Instant::now();
    let procs = FakeProcs { chain: false };
    let chain = FakeProcs { chain: true };
    let ticket = ticket_state(&base, now);
    let instance = instance_state(&ticket, &procs, now);
    let unprotected = FileId { dev: 99, ino: 99 };

    let mut state = base.clone();
    for _ in 0..WARMUP {
        black_box(state.decide(&procs, unprotected, 100, now).why);
    }
    let mut samples = Vec::with_capacity(ITERATIONS);
    for _ in 0..ITERATIONS {
        let start = Instant::now();
        black_box(state.decide(&procs, unprotected, 100, now).why);
        samples.push(start.elapsed());
    }
    report("decide_unprotected_4096_files", samples);

    let mut samples = Vec::with_capacity(ITERATIONS);
    for _ in 0..ITERATIONS {
        let mut state = ticket.clone();
        let start = Instant::now();
        black_box(state.decide(&procs, last_file(), 100, now).why);
        samples.push(start.elapsed());
        drop(state);
    }
    report("decide_ticket_last_of_4096_files", samples);

    let mut samples = Vec::with_capacity(ITERATIONS);
    for _ in 0..ITERATIONS {
        let mut state = instance.clone();
        let start = Instant::now();
        black_box(state.decide(&chain, last_file(), 200, now).why);
        samples.push(start.elapsed());
        drop(state);
    }
    report("decide_instance_descendant", samples);

    let (live, expired) = prune_states(&base, now);
    let later = now + Duration::from_secs(3600);
    let dead = DeadProcs;

    let mut samples = Vec::with_capacity(ITERATIONS);
    for _ in 0..ITERATIONS {
        let mut state = live.clone();
        let start = Instant::now();
        black_box(state.prune(&procs, now));
        samples.push(start.elapsed());
        drop(state);
    }
    report("prune_live_tickets_and_instances", samples);

    let mut samples = Vec::with_capacity(ITERATIONS);
    for _ in 0..ITERATIONS {
        let mut state = expired.clone();
        let start = Instant::now();
        black_box(state.prune(&dead, later));
        samples.push(start.elapsed());
        drop(state);
    }
    report("prune_expired_tickets_and_instances", samples);

    let policy = list_apps_policy();
    let state = base_state(&policy);
    for _ in 0..WARMUP {
        black_box(state.list_apps(UID, now).len());
    }
    let mut samples = Vec::with_capacity(ITERATIONS);
    for _ in 0..ITERATIONS {
        let start = Instant::now();
        let rows = state.list_apps(UID, now);
        let elapsed = start.elapsed();
        black_box(rows.len());
        drop(rows);
        samples.push(elapsed);
    }
    report("list_apps_64_apps_4096_paths", samples);

    let text = config_text();
    for _ in 0..10 {
        black_box(UserConfig::parse(&text).unwrap());
    }
    let mut samples = Vec::with_capacity(CONFIG_ITERATIONS);
    for _ in 0..CONFIG_ITERATIONS {
        let start = Instant::now();
        let parsed = UserConfig::parse(&text).unwrap();
        let elapsed = start.elapsed();
        black_box(&parsed);
        drop(parsed);
        samples.push(elapsed);
    }
    report("parse_64_apps_4096_paths", samples);

    let parsed = UserConfig::parse(&text).unwrap();
    let mut samples = Vec::with_capacity(CONFIG_ITERATIONS);
    for _ in 0..CONFIG_ITERATIONS {
        let start = Instant::now();
        let written = parsed.to_toml().unwrap();
        let elapsed = start.elapsed();
        black_box(&written);
        drop(written);
        samples.push(elapsed);
    }
    report("to_toml_64_apps_4096_paths", samples);
}
