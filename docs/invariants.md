# Policy invariants

[`tests/coverage.tsv`](../tests/coverage.tsv) maps stable policy IDs to
registered tests. The policy core receives process facts and time as inputs.
The [bounded model](model-checking.md) covers a subset of its state transitions,
and refinement compares that subset with the daemon's `State`.

## Outside the policy core

- LG-10 remains a [known gap](testing.md#known-gaps). An exec event with an
  uninspectable descriptor is denied because the kernel generated it for a
  marked inode.
- The [threat model](architecture.md#threat-model) describes event loss, daemon
  failure, privilege boundaries, and same-account interference.
- The [launch gate](subsystems/launch-gate.md),
  [authentication](subsystems/authentication.md), and
  [window layer](subsystems/window-management.md) require checks beyond the
  policy model.
