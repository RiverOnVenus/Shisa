# Notes for coding agents

## Start with the documentation

Read [docs/README.md](docs/README.md), then the architecture overview, the
reference for the affected subsystem, the [code standards](docs/code-standards.md),
and the [testing requirements](docs/testing.md). Flag a concrete difference
between the design and the implementation before changing either.

## Subsystem design and review

Read [docs/subsystems/README.md](docs/subsystems/README.md) before changing a
subsystem. Update the affected reference in the same change when behavior,
interfaces, or failure handling changes. The page also says what a new
reference must contain and how to review the change.

## Reviewing contributions

Before running a contributed change, read
[docs/reviewing-contributions.md](docs/reviewing-contributions.md). A change
that touches a privileged path stops for the maintainer. The [policy invariant catalog](docs/invariants.md) names the
launch, ticket, instance, autostart, lock, window, and reload rules and maps
each one to a table test, a property, or a named gap. Keep the row and its
check in sync.

## Code standards

Write and review changes against the [code standards](docs/code-standards.md).
Prefer names, types, and code structure to express behavior. When a required
order of operations or a compatibility constraint is hard to infer from the
code, explain near the code why it exists and what breaks without it.

## Quality checks

Use the [quality plan](docs/quality-plan.md) to choose the checks for a change.
The main rules:

- A policy state-machine change updates `model/src/lib.rs` and runs the model
  check and refinement in the same change.
- A new invariant, property, or table test is checked with mutation on the
  affected file and with `tests/docs.sh`.
- A change to `decide`, `prune`, `list_apps`, config parsing, or a related
  data structure runs the benchmarks and compares the result with the
  [performance budgets](docs/performance.md).
- The main test workflow runs formatting, Clippy, workspace tests, the
  documentation check, and the frontend and KWin script tests on every push
  and pull request. Run them locally only for faster feedback.

## Verification

Record durable results in the affected reference. Keep dated, run-by-run
results in the verification log in [docs/testing.md](docs/testing.md). Keep
temporary output out of the repository. Do not commit secrets, credentials, or
personal data.

## Lessons from fixed defects

Before generalizing a fix, read the [review lessons](docs/lessons.md), the
[defect register](docs/bug-properties.md), and the scope in the
[model-checking guide](docs/model-checking.md). A defect that belongs to the
kernel, D-Bus, KWin, polkit, or PAM has a named gap there, not a property test.
A property that never failed against the old behavior is not yet a useful
property.
