# Policy model checking

`model/` is a bounded stateright model of the policy core's launch, ticket,
instance, autostart, lock, window, and policy-reload rules. It explores every
interleaving of a small action set and looks for a state that breaks a rule
named in [Policy invariants](invariants.md).

This is a specification model, not a proof of
`crates/shisad/src/policy.rs`. It mirrors the rules the implementation is meant
to follow. A refinement test applies the same traces to the Rust `State` and
compares every observable the model tracks.

## Scope

The [state model](../model/src/lib.rs) defines the fixture, action set,
depth bound, and invariant IDs. The executable check covers only the bounded
traces reachable from that fixture. The refinement covers a shorter prefix
of the same action set.

Out of scope: `SelfExec`, `CallerGone`, several apps sharing one inode,
the exact 64-entry ancestor boundary, AS-5 (the app whose unit matched),
AS-7 (unit escaping), AS-8 (the latest session start), settings generations,
the kernel fanotify path, D-Bus, KWin, polkit, and PAM. The
[invariant catalog](invariants.md) lists those layers separately, and the
table and property tests cover the ones in the policy core.

## Running it

```sh
cargo run --manifest-path model/Cargo.toml --release
cargo test --manifest-path model/Cargo.toml --test refinement
```

The [Quality workflow](../.github/workflows/quality.yml) runs these checks
from the separate model workspace.

## Refinement test

`model/tests/refinement.rs` walks the model's reachable states to depth 5. For
each state it replays the first action trace that reached it against
`shisad::policy::State`. The fake process table is rebuilt from the model's
`alive` mask before every decision and prune, with the modeled PID, start
time, parent, user, and autostart cgroup. It compares:

- the raw ticket expiry and one-shot flag for every user and app,
- the window allowance for every user and app,
- the user and app generation for every user and app,
- the instance identities for every user and app,
- whether every app and user is still in the policy,
- the pending authentication request, its caller PID, and its generations,
- the session start used by autostart.

The test uses `shisad` as a dev-dependency with the `model` feature. The
feature exposes `State::model_ticket` and `State::model_instances`, which
return the raw ticket and instance tables. The daemon build does not enable
the feature.

The refinement found one model error during development: the model allowed a
window on an `Instance` launch, while `decide` does not. The model was
corrected to match WA-1. The model also found a real gap: an authentication
answer that arrived after the app left the policy called
`register_instance` and recorded the caller anyway. `register_instance` now
refuses an app outside the policy, and
`register_instance_refuses_an_app_outside_the_policy` covers it. The
refinement calls `register_instance` unconditionally, as the event loop does,
so the production guard is exercised rather than duplicated by the harness.

## Why the check is not vacuous

A fault-injected copy that removed the window clearing from `LockAll` produced
a shortest counterexample:

```text
Path[2]:
- Unlock { user: 0, app: 0 }
- LockAll { user: 0 }
...
violation: Some("LK-2 a global lock left a window")
```

The checker found the broken rule in two steps. The refinement also caught a
wrong model rule and a real gap in `register_instance`, as described above. A
model that cannot report a known violation would not be useful.

## Limits and next steps

- The refinement test is bounded to five actions per trace. Raise
  `MAX_STEPS` and `DEPTH` together when the action set grows.
- The process tree is a fixed chain. It does not model the 64-entry ancestor
  limit, reparenting, or a PID reused while an authentication is pending.
- `SelfExec`, `CallerGone`, shared files between apps, AS-5, AS-7, AS-8, and
  settings generations stay with the table and property tests.
