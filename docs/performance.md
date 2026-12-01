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
file, so the policy scans all 4096 entries. The config benchmark parses and
writes 64 apps with 64 paths each.

## Baseline

Measured on 2026-12-01 in the release profile on the local worktree:

| Benchmark                             | p50        | p99        |
| ------------------------------------- | ---------- | ---------- |
| `decide_unprotected_4096_files`       | 0.810 µs   | 1.570 µs   |
| `decide_ticket_last_of_4096_files`    | 2.160 µs   | 4.360 µs   |
| `decide_instance_descendant`          | 1.990 µs   | 3.450 µs   |
| `prune_live_tickets_and_instances`    | 0.140 µs   | 0.240 µs   |
| `prune_expired_tickets_and_instances` | 2.020 µs   | 3.190 µs   |
| `list_apps_64_apps_4096_paths`        | 186.311 µs | 261.020 µs |
| `parse_64_apps_4096_paths`            | 329.870 µs | 376.000 µs |
| `to_toml_64_apps_4096_paths`          | 242.120 µs | 296.170 µs |

The maximum is not a budget. One preempted call reached 15.5 µs during the
ticket decision, while the p99 stayed at 4.4 µs. The report uses 10,000 calls
for the policy paths and 1,000 for config. Run-to-run variation of a few
tenths of a microsecond is expected. The budgets are set above the observed
p99, not at it.

## Budgets

| Path                | p50    | p99    |
| ------------------- | ------ | ------ |
| `decide`, all cases | 8 µs   | 15 µs  |
| `prune`, both cases | 10 µs  | 20 µs  |
| `list_apps`         | 0.6 ms | 1.5 ms |
| config parse        | 1 ms   | 2 ms   |
| config write        | 0.6 ms | 1.5 ms |

The budgets leave 2.5 to 5.0 times the baseline at p50 and 3.4 to 6.3 times at
p99. They catch an order-of-magnitude regression without failing on a busy
machine. A p50 that moves by more than a factor of two is worth investigating
even while it stays under the budget.

No path needed an optimization. The worst pure-policy p99 is 4.4 µs for the
ticket decision, and config parsing is the slowest measured path at 0.38 ms.
The launch decision scans 4096 files in under 4.4 µs, so the linear policy
scan is not a measured bottleneck at the documented limits.

## What is not covered

The fanotify event loop, D-Bus calls, desktop and Portable resolution, KWin
script calls, and the settings UI need a live session or a larger protocol
seam. A budget for them would mostly measure the machine. Use the existing
integration and live checks for those paths.

The benchmarks are not run in CI. Shared runners are too noisy for a p99
budget, and Criterion adds a large dependency tree to the test build.
Criterion is a dev-dependency, so release builds do not include it. `cargo
clippy --all-targets` still compiles the benchmarks on every push.
