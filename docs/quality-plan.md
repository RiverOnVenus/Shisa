# Quality plan and check triggers

This page says what the quality checks are, which ones run automatically, and
which manual check a change needs. It is the entry point for a contributor or
an agent deciding what to run.

## Tracks

| Track              | Artifact                                                                                                     | What it checks                                                                                                                                                  |
| ------------------ | ------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Policy invariants  | [invariants.md](invariants.md)                                                                               | 54 named rules for the launch decision, tickets, instances, autostart, locks, windows, and policy reload                                                        |
| Properties         | [policy/properties.rs](../crates/shisad/src/policy/properties.rs) and [bug-properties.md](bug-properties.md) | Generated checks and table tests for the invariant rows and for historical defects                                                                              |
| Mutation testing   | [testing.md](testing.md)                                                                                     | Whether the policy tests notice a changed condition. `cargo-mutants` on `crates/shisad/src/policy.rs`                                                           |
| Bounded model      | [model-checking.md](model-checking.md)                                                                       | Every interleaving of the modeled actions up to the step bound, with no invariant violation                                                                     |
| Refinement         | [model-checking.md](model-checking.md#refinement-test)                                                       | Replays the model's traces against `shisad::policy::State` and compares tickets, windows, generations, instances, presence, pending requests, and session start |
| Historical defects | [bug-properties.md](bug-properties.md)                                                                       | 58 defects from the verification log, each mapped to a property, a table test, or a named gap                                                                   |
| Review lessons     | [lessons.md](lessons.md)                                                                                     | Rules from merged work and the change that prevents a repeat. A rule on three or more days moves to [code-standards.md](code-standards.md)                      |
| Deletion           | [deletion-audit.md](deletion-audit.md)                                                                       | Measured removal of compatibility code and the reason the remaining large modules stay                                                                          |
| Performance        | [performance.md](performance.md)                                                                             | Criterion means and individual-call p50/p99 budgets for the pure hot paths                                                                                      |

## Automatic checks

| Workflow       | When                                 | What                                                                                                                        |
| -------------- | ------------------------------------ | --------------------------------------------------------------------------------------------------------------------------- |
| `test.yml`     | Every push and pull request          | Formatting, Clippy, workspace tests, `tests/docs.sh`, `tests/meta.sh`, frontend and KWin script tests, and Qt script syntax |
| `quality.yml`  | Monday 04:00 UTC and manual dispatch | Model check and refinement                                                                                                  |
| `fuzz.yml`     | Monday 03:00 UTC and manual dispatch | 120 seconds per fuzz target                                                                                                 |
| `packages.yml` | Release and manual dispatch          | Arch, Fedora, and Debian package builds and package checks                                                                  |

`test.yml` covers the code that every change can affect. `quality.yml` keeps
the model and refinement current without adding the stateright build to every
push. Mutation and benchmarks are not scheduled because they are slow or
sensitive to the runner.

## When to run what

| Change                                                                                                            | Run                                                                                                                          |
| ----------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| `crates/shisad/src/policy.rs` state machine, actions, or state fields                                             | Update `model/src/lib.rs` in the same change, then run the model check and refinement                                        |
| A new invariant, property, or table test                                                                          | Run mutation on the affected file and `tests/docs.sh`                                                                        |
| `decide`, `prune`, `list_apps`, config parse or write, related data structures, or a dependency that affects them | Run `cargo bench` and the latency example, then compare with the budgets in [performance.md](performance.md)                 |
| `docs/invariants.md` or `docs/bug-properties.md`                                                                  | Run `tests/docs.sh`                                                                                                          |
| Scripts, workflows, packaging metadata, service units, desktop entries, or documentation links                    | Run `tests/meta.sh`                                                                                                          |
| `shisa report` collection, output, or redaction                                                                    | Run `shisa report` in a live Plasma session and check mode 0600, all sections, system journal access, recent launch decisions, and redaction |
| fanotify, D-Bus, polkit, PAM, session handling, or configuration reload                                           | Run `tests/gate.sh`, `tests/auth.sh`, and `tests/settings.sh`. Run `tests/portable-gate.sh` when Portable 20.2 is installed. |
| Window layer or notification hiding                                                                               | Run the virtual KWin test below and follow the live procedure in [testing.md](testing.md#live-desktop-procedure)             |
| Release                                                                                                           | Run every manual check above                                                                                                 |

Every pull request already gets the automatic suite. Run the manual checks for
the rows that match the change, not for every commit.

## Commands

```sh
cargo test --workspace --locked --offline
cargo test -p shisa-agent --test kwin_virtual --locked --offline -- --ignored --show-output
cargo run --manifest-path model/Cargo.toml --release --locked
cargo test --manifest-path model/Cargo.toml --test refinement --locked
cargo bench -p shisad -p shisa-core --locked
cargo run --release -p shisad --example perf_latency
tests/docs.sh
tests/meta.sh
cargo mutants -p shisad --file crates/shisad/src/policy.rs
```

The mutation command needs `cargo-mutants` 27.1.0. It is not installed
system-wide and is not in CI. The root test suite, Clippy, and formatting are
also run by `test.yml`, so running them locally is only for faster feedback.

## Notes for agents

- Read `AGENTS.md` and [docs/README.md](README.md) first. Use this page to
  choose the checks after reading the affected subsystem reference.
- Read [lessons.md](lessons.md) before changing code. A rule that recurs
  moves into [code-standards.md](code-standards.md).
- A policy change and its model change belong in the same commit. The
  refinement test only compares the model's current scope, so a stale model
  can still pass.
- A new property that never fails against the old behavior is not yet a
  useful property. Mutation is how that is checked.
- A benchmark result outside a budget is a reason to investigate, not to
  update the budget. Change the budget only when the workload changed.
- Do not add a cheap deterministic check to the manual list just to remember
  it. Put it in `test.yml` if every push should run it, or in `quality.yml`
  if a schedule is enough. Keep the rest in this table with its trigger.
