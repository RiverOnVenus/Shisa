//! Configuration parse and write benchmarks.
//!
//! The input is one user with 64 apps and 64 protected paths each, the
//! documented per-app limit.

use criterion::{Criterion, criterion_group, criterion_main};
use shisa_core::config::UserConfig;
use std::hint::black_box;
use std::time::Duration;

const APPS: usize = 64;
const PATHS: usize = 64;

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

fn config(c: &mut Criterion) {
    let text = config_text();
    c.bench_function("parse_64_apps_4096_paths", |b| {
        b.iter(|| black_box(UserConfig::parse(black_box(&text)).unwrap()));
    });
    let parsed = UserConfig::parse(&text).unwrap();
    c.bench_function("to_toml_64_apps_4096_paths", |b| {
        b.iter(|| black_box(parsed.to_toml().unwrap()));
    });
}

fn benches() -> Criterion {
    Criterion::default()
        .sample_size(500)
        .measurement_time(Duration::from_secs(3))
}

criterion_group! {
    name = config_benches;
    config = benches();
    targets = config
}
criterion_main!(config_benches);
