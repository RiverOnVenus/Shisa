# Policy model checking

`model/` is a bounded stateright model of the policy core's launch, ticket,
instance, autostart, lock, window, grace-mode, sibling-unlock, and
policy-reload rules. It explores every interleaving of small bounded action
sets and looks for a state that breaks a rule named in
[Policy invariants](invariants.md).

This is a specification model, not a proof of
`crates/shisad/src/policy.rs`. It mirrors the rules the implementation is meant
to follow. A refinement test applies the same traces to the Rust `State` and
compares every observable the model tracks.

## Scope

The model crate splits its bounded checks into two focused models so the
state space and refinement runtime stay within the CI budget:

- [`PolicyModel`](../model/src/lib.rs) models two users, two apps per user
  (timed positive grace and zero grace), a six-identity process tree with
  parent chains and PID reuse, autostart units and session-start window,
  locks, hides, unhides, per-app and per-user policy removal, pruning, and
  time advance (2,011,934 unique states up to depth 7).
- [`GraceUnlockModel`](../model/src/grace_unlock.rs) models two users and
  three apps per user (starting as `Grace::UntilLock`, positive timed grace,
  and zero grace). User 0 enables `unlock_all_on_auth` and `clear_on_lock`,
  while user 1 keeps both off for cross-user isolation and non-clearing screen
  locks. It checks `Grace::UntilLock` ticket persistence across `Advance` and
  `Prune` and clearing on `LockAll`, `LockApp`, clearing `ScreenLock`,
  `SetApp`, and `SetGrace` (TK-2, TK-9, LK-8), as well as `unlock_all_on_auth`
  sibling ticket grants, zero-grace skipping, and target-only window
  allowance across both `Unlock` and held-exec `Resolve` (TK-13, WA-1)
  (369,501 unique states up to depth 6).

Out of scope: `SelfExec`, `CallerGone`, several apps sharing one inode,
the exact 64-entry ancestor boundary, AS-5 (the app whose unit matched),
AS-7 (unit escaping), AS-8 (the latest session start), settings generations,
the kernel fanotify path, D-Bus, KWin, polkit, and PAM. The
[invariant catalog](invariants.md) lists those layers separately, and the
table and property tests cover the ones in the policy core.

## Running it

```sh
cargo run --manifest-path model/Cargo.toml --release --locked
cargo test --manifest-path model/Cargo.toml --test refinement --locked
```

The [Quality workflow](../.github/workflows/quality.yml) runs these checks
from the separate model workspace.

## Refinement test

`model/tests/refinement.rs` walks reachable states of both models and replays
the first action trace that reached each state against `shisad::policy::State`:

- `PolicyModel` is compared to depth 5 (361,960 states). The fake process
  table is rebuilt from the model's `alive` mask before every decision and
  prune, with the modeled PID, start time, parent, user, and autostart
  cgroup. It compares raw ticket expiry and one-shot flags, window
  allowances, user and app generations, instance identities, app and user
  policy presence, the pending authentication request (caller PID and
  generations), and the session start used by autostart.
- `GraceUnlockModel` is compared across its full five-step bound (369,501
  states). Alongside raw ticket state (distinguishing `Grace::UntilLock`
  `None` expiry from timed `Some(Instant)` expiry), window allowances,
  revocation generations, policy presence, `grace_until_lock`,
  `unlock_all_on_auth`, `would_unlock_others`, `next_ticket_expiry_ms`, and
  pending requests, it also checks each transition's return values:
  `Decision::{why, lost_tickets}`, `Grant::{grace, also_unlocked}`,
  `install_policy` grace-change revocations, `unhide_app` results, and
  `prune` expired-ticket reports.

The test uses `shisad` as a dev-dependency with the `model` feature. The
feature exposes `State::model_ticket` (returning
`Option<(Option<Instant>, bool)>` so `Grace::UntilLock` tickets are not
erased) and `State::model_instances`. The daemon build does not enable the
feature.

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

Fault-injected copies produced shortest counterexamples across both models:

1. Removing window clearing from `PolicyModel`'s `LockAll`:

```text
Path[2]:
- Unlock { user: 0, app: 0 }
- LockAll { user: 0 }
...
violation: Some("LK-2 a global lock left a window")
```

2. Letting `GraceUnlockModel`'s `Prune` drop `UntilLock` tickets (`expires: None`):

```text
Path[2]:
- Unlock { user: 0, app: 0 }
- Prune
...
violation: Some("TK-9 prune dropped or changed an until-lock or live ticket")
```

3. Letting `GraceUnlockModel`'s `unlock_all_on_auth` grant also set sibling
   window allowances:

```text
Path[1]:
- Unlock { user: 0, app: 0 }
...
violation: Some("TK-13 a grant changed a sibling window allowance")
```

The third fault injection also caught a real checker bug: helper predicates
returning `Option<&'static str>` with `?` inverted early return (exiting on
`None` and discarding `Some(violation)`), affecting `liveness_and_presence_unchanged`
in `PolicyModel` as well. Both models now return `Result<(), &'static str>`
from helper checks so `?` propagates every violation immediately.

Four negative unit tests in `model/tests/refinement.rs` deliberately inject a
window mismatch, an instance mismatch, an until-lock vs timed ticket
mismatch, and a sibling window mismatch to confirm the differential
comparators fail on real divergences.

## Limits and next steps

- `PolicyModel` refinement is bounded to five actions per trace, and
  `GraceUnlockModel` is bounded to five actions per trace. Raise `MAX_STEPS`
  and refinement depth together when an action set grows.
- The process tree in `PolicyModel` is a fixed chain. It does not model the
  64-entry ancestor limit, reparenting, or a PID reused while an
  authentication is pending.
- `SelfExec`, `CallerGone`, shared files between apps, AS-5, AS-7, AS-8, and
  settings generations stay with the table and property tests.
