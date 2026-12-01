# Performance budgets

These budgets cover the pure hot paths that can be measured without a live
desktop: the launch decision, the periodic prune, the app list, and the
configuration parser. They are regression checks, not claims about fanotify,
D-Bus, KWin, or the settings UI.

## How to measure

```sh
cargo bench -p shisad -p shisa-core
tests/perf-report.sh
```

`cargo bench` uses Criterion and keeps 500 samples per benchmark in
`target/criterion`. Criterion's own output reports the mean and a confidence
interval. `tests/perf-report.sh` reads the raw samples, divides each sample's
total time by its iteration count, and prints p50, p99, and the maximum.

The policy is one user with 64 apps and 64 protected paths each, 4096 files in
total. The decision and prune benchmarks leave the path lists empty because
they read only the file set. The app-list benchmark fills 64 configured and 64
effective paths per app. The ticket and instance cases use the last app's last
file, so the policy scans all 4096 entries. The config benchmark parses and
writes 64 apps with 64 paths each.

## Baseline

Measured on 2026-12-01 in the release bench profile on the local worktree:

| Benchmark                                | p50        | p99        |
| ---------------------------------------- | ---------- | ---------- |
| `decide/unprotected_4096_files`          | 1.723 µs   | 2.108 µs   |
| `decide/ticket_last_of_4096_files`       | 3.755 µs   | 4.413 µs   |
| `decide/instance_descendant`             | 3.649 µs   | 5.040 µs   |
| `prune/64_live_tickets_and_instances`    | 4.669 µs   | 4.943 µs   |
| `prune/64_expired_tickets_and_instances` | 5.405 µs   | 5.912 µs   |
| `list_apps_64_apps_4096_paths`           | 280.986 µs | 299.243 µs |
| `parse_64_apps_4096_paths`               | 356.503 µs | 387.834 µs |
| `to_toml_64_apps_4096_paths`             | 231.354 µs | 279.280 µs |

The maximum is not a budget. One preempted sample reached 17.5 ms during the
expired-prune run, while the p99 stayed at 5.9 µs. The p99 uses 500 samples.

## Budgets

| Path                | p50    | p99    |
| ------------------- | ------ | ------ |
| `decide`, all cases | 8 µs   | 15 µs  |
| `prune`, both cases | 10 µs  | 20 µs  |
| `list_apps`         | 0.6 ms | 1.5 ms |
| config parse        | 1 ms   | 2 ms   |
| config write        | 0.6 ms | 1.5 ms |

The budgets leave 1.8 to 2.8 times the baseline at p50 and 3.0 to 5.4 times at
p99. They catch an order-of-magnitude regression without failing on a busy
machine. A p50 that moves by more than a factor of two is worth investigating
even while it stays under the budget.

No path needed an optimization. The worst pure-policy p99 is 5.9 µs for prune,
and config parsing is the slowest measured path at 0.39 ms. The launch
decision scans 4096 files in under 5.1 µs, so the linear policy scan is not a
measured bottleneck at the documented limits.

## What is not covered

The fanotify event loop, D-Bus calls, desktop and Portable resolution, KWin
script calls, and the settings UI need a live session or a larger protocol
seam. A budget for them would mostly measure the machine. Use the existing
integration and live checks for those paths.

The benchmarks are not run in CI. Shared runners are too noisy for a p99
budget, and Criterion adds a large dependency tree to the test build.
Criterion is a dev-dependency, so release builds do not include it. `cargo
clippy --all-targets` still compiles the benchmarks on every push.
