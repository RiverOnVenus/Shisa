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
| `decide/unprotected_4096_files`          | 0.864 µs   | 1.163 µs   |
| `decide/ticket_last_of_4096_files`       | 2.201 µs   | 2.581 µs   |
| `decide/instance_descendant`             | 2.003 µs   | 2.426 µs   |
| `prune/64_live_tickets_and_instances`    | 0.209 µs   | 0.275 µs   |
| `prune/64_expired_tickets_and_instances` | 2.997 µs   | 3.358 µs   |
| `list_apps_64_apps_4096_paths`           | 281.576 µs | 300.586 µs |
| `parse_64_apps_4096_paths`               | 356.503 µs | 387.834 µs |
| `to_toml_64_apps_4096_paths`             | 231.354 µs | 279.280 µs |

The maximum is not a budget. One preempted sample can be far above p99. The
p99 uses 500 samples.

## Budgets

| Path                | p50    | p99    |
| ------------------- | ------ | ------ |
| `decide`, all cases | 8 µs   | 15 µs  |
| `prune`, both cases | 10 µs  | 20 µs  |
| `list_apps`         | 0.6 ms | 1.5 ms |
| config parse        | 1 ms   | 2 ms   |
| config write        | 0.6 ms | 1.5 ms |

The budgets leave 2.1 to 3.6 times the baseline at p50 and 5.0 to 6.0 times at
p99. They catch an order-of-magnitude regression without failing on a busy
machine. A p50 that moves by more than a factor of two is worth investigating
even while it stays under the budget.

No path needed an optimization. The worst pure-policy p99 is 3.4 µs for the
expired prune, and config parsing is the slowest measured path at 0.39 ms. The
launch decision scans 4096 files in under 2.6 µs, so the linear policy scan is
not a measured bottleneck at the documented limits.

## What is not covered

The fanotify event loop, D-Bus calls, desktop and Portable resolution, KWin
script calls, and the settings UI need a live session or a larger protocol
seam. A budget for them would mostly measure the machine. Use the existing
integration and live checks for those paths.

The benchmarks are not run in CI. Shared runners are too noisy for a p99
budget, and Criterion adds a large dependency tree to the test build.
Criterion is a dev-dependency, so release builds do not include it. `cargo
clippy --all-targets` still compiles the benchmarks on every push.
