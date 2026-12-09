# Performance budgets

These budgets cover the pure hot paths that can be measured without a live
desktop: the launch decision, the periodic prune, the app list, and the
configuration parser. They are regression checks, not claims about fanotify,
D-Bus, KWin, or the settings UI.

## How to measure

```sh
cargo bench -p shisad -p shisa-core
cargo run --release -p shisad --example perf_latency
```

`cargo bench` uses Criterion and keeps 500 samples per benchmark. Criterion's
output reports the mean and a confidence interval, which is useful for
comparing a change with its baseline. `cargo run --release -p shisad
--example perf_latency` times one call at a time, 10,000 calls for the policy
paths and 1,000 for the config paths, and prints p50, p99, and the maximum.
The budgets use those individual-call percentiles, not percentiles of batch
means.

The policy is one user with 64 apps and 64 protected paths each, 4096 files in
total. The decision and prune benchmarks leave the path lists empty because
they read only the file set. The app-list benchmark fills 64 configured and 64
effective paths per app. The ticket and instance cases use the last app's last
file, which was the worst case when the decision scanned the policy. The
config benchmark parses and writes 64 apps with 64 paths each.

## Baseline

Measured on 2026-12-09 in the release profile on the local worktree, as the
median of five runs after the policy indexes were added:

| Benchmark                             | p50        | p99        |
| ------------------------------------- | ---------- | ---------- |
| `decide_unprotected_4096_files`       | 0.030 µs   | 0.030 µs   |
| `decide_ticket_last_of_4096_files`    | 0.320 µs   | 1.500 µs   |
| `decide_instance_descendant`          | 0.150 µs   | 0.320 µs   |
| `prune_live_tickets_and_instances`    | 0.160 µs   | 0.420 µs   |
| `prune_expired_tickets_and_instances` | 1.960 µs   | 3.350 µs   |
| `list_apps_64_apps_4096_paths`        | 153.900 µs | 212.370 µs |
| `parse_64_apps_4096_paths`            | 327.050 µs | 391.030 µs |
| `to_toml_64_apps_4096_paths`          | 224.940 µs | 275.140 µs |

### Policy indexes

Before this change `decide` scanned every app's file list to answer whether a
path was protected, then scanned the policy again for the caller's user and
built string keys for the ticket and instance tables. `State` now keeps a
`FileId` to app index and a per-user app-id index, both rebuilt by
`set_policy`, and keys tickets and instances by user and then app id. The
ancestor walk uses a fixed 64-entry array, and the self-exec check uses the
file index instead of scanning every matching app's list.

| Benchmark                          | before p50 | before p99 | after p50  | after p99  |
| ---------------------------------- | ---------- | ---------- | ---------- | ---------- |
| `decide_unprotected_4096_files`    | 0.820 µs   | 1.720 µs   | 0.030 µs   | 0.030 µs   |
| `decide_ticket_last_of_4096_files` | 2.770 µs   | 4.330 µs   | 0.320 µs   | 1.500 µs   |
| `decide_instance_descendant`       | 2.040 µs   | 3.680 µs   | 0.150 µs   | 0.320 µs   |
| `list_apps_64_apps_4096_paths`     | 187.530 µs | 234.020 µs | 153.900 µs | 212.370 µs |

Both columns are medians of five runs on the same host. The config parser
and writer were not changed and stay within run-to-run noise. `prune` p50 is
unchanged, and its p99 differs by less than two tenths of a microsecond. The
budgets are unchanged and still catch an order-of-magnitude regression. The
policy paths now sit far below them, so a change that brings back a full
policy scan would be visible long before it reaches a limit.

The maximum is not a budget. One preempted call reached 15.5 µs during the
ticket decision in the 2026-12-01 run, while the p99 stayed at 4.4 µs. The
report uses 10,000 calls for the policy paths and 1,000 for config. Run-to-run
variation of a few tenths of a microsecond is expected.

## Budgets

The [latency example](../crates/shisad/examples/perf_latency.rs) defines the
limits and exits with status 1 if a measured p50 or p99 exceeds its limit.

The budgets are unchanged. The decision paths now have about ten times their
measured p99 of headroom. The prune, app-list, parser, and writer paths have
five to seven times. They catch an order-of-magnitude regression without
failing on a busy machine. A p50 that moves by more than a factor of two is
worth investigating even while it stays under the budget.

## What is not covered

The fanotify event loop, D-Bus calls, desktop and Portable resolution, KWin
script calls, and the settings UI need a live session or a larger protocol
seam. A budget for them would mostly measure the machine. Use the existing
integration and live checks for those paths.

The benchmarks are not run in CI. Shared runners are too noisy for a p99
budget, and Criterion adds a large dependency tree to the test build.
Criterion is a dev-dependency, so release builds do not include it. `cargo
clippy --all-targets` still compiles the benchmarks on every push.
