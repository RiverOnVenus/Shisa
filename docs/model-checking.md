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

The model fixes the policy and bounds the state space:

- Two users and two apps per user.
- Six process identities. User 0 has processes 0, 1, 2, and the reused 4.
  Process 1 is a child of 0, process 2 a child of 1. User 1 has 3 and the
  reused 5. A reused identity shares a PID with the old one but has a
  different start time.
- A PID is reused only after its whole old subtree is gone and no
  authentication is pending. The model does not track reparenting.
- One model tick is 15 real seconds in the refinement. App 0 has a grace
  period of 2 ticks (30 seconds). App 1 has zero grace and a prompt timeout of
  1 tick.
- User 0 clears tickets and windows on a screen lock. User 1 keeps them.
- Only app 0 has `autostart = true`. User 0 has a session start at tick 0,
  user 1 has none. The exemption ends at 2 ticks (30 seconds).
- Time is 0 to 4. Every action advances the step count. The model stops after
  six actions, so the depth is at most seven including the initial state.
- One pending authentication request at a time.
- Every app and user can be removed from and added back to the policy.

The actions are `Launch`, `Unlock`, `Resolve`, `LockAll`, `LockApp`,
`ScreenLock`, `Hide`, `Unhide`, `SetApp`, `SetUser`, `Exit`, `Reuse`, `Prune`,
and `Advance`. A launch names the caller and the autostart unit its cgroup
matches, if any. Every present app gets a matching and a mismatched unit, even
when its autostart flag is off, so the flag and the session window are
exercised in both the model and the refinement.

The model checks these catalog rows:

| Invariants | Check                                                                                                                                                                                    |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| LG-8       | A launch without a valid ticket records the user and app generations.                                                                                                                    |
| LK-1, LK-2 | `LockAll` advances the user generation, clears that user's tickets and windows, leaves app generations and instances alone, and leaves the other user untouched.                         |
| LK-3       | `LockApp` advances one app generation, clears that app's ticket and window, and leaves the user generation, other apps, and instances alone.                                             |
| LK-4       | `ScreenLock` clears and advances the user generation only when `clear_on_lock` is true or the user has no policy. Otherwise it changes no launch state.                                  |
| LK-5       | `Resolve` grants only when the recorded generations still match and the app is still protected. A stale or denied request grants nothing and changes no window.                          |
| LK-7       | `Hide` changes only the window allowance.                                                                                                                                                |
| LK-9       | Generations never decrease.                                                                                                                                                              |
| TK-1, TK-4 | `Unlock` creates the documented positive or zero-grace ticket. A zero-grace ticket is one shot, and an app outside the policy gets none.                                                 |
| TK-2       | A positive-grace ticket is unchanged when used. A held exec for a positive-grace app leaves a ticket with the expected expiry.                                                           |
| TK-3       | A launch removes an expired ticket before asking for authentication.                                                                                                                     |
| TK-4       | A one-shot ticket is consumed by its launch. A held exec for a zero-grace app leaves no ticket.                                                                                          |
| TK-5       | The zero-grace held-exec path allows the waiting launch without storing a ticket.                                                                                                        |
| TK-8       | `Hide` keeps the ticket and the generations.                                                                                                                                             |
| TK-9       | `Prune` removes expired tickets, keeps live ones, and changes nothing else.                                                                                                              |
| WA-1       | `Unlock`, a ticket launch, an autostart launch, and a committed held exec allow the window. An `Instance` launch does not, because WA-1 does not list it.                                |
| WA-3       | `Unhide` allows the window only for a protected app with a valid ticket.                                                                                                                 |
| IN-1       | `Exit` and `Reuse` leave the old identity dead. A launch by the reused PID's new identity cannot match the old instance.                                                                 |
| IN-2       | A ticket launch, an autostart launch, and a committed held exec register the caller as an instance.                                                                                      |
| IN-3       | `LockAll`, `LockApp`, `ScreenLock`, `Exit`, and `Reuse` leave the instance table alone. Only `Prune`, a policy reload, or a later decision that finds the process dead removes an entry. |
| IN-4       | A dead instance is ignored by the next launch even before `Prune`.                                                                                                                       |
| IN-5       | `Prune` removes dead instances and keeps live ones.                                                                                                                                      |
| IN-6       | `SetApp` and `SetUser` drop instances of removed apps and users, and adding them back restores no old entry.                                                                             |
| AS-1       | Only an app with `autostart = true` may use the exemption.                                                                                                                               |
| AS-2       | The exemption ends when the session reaches 2 ticks, 30 seconds.                                                                                                                         |
| AS-3       | A user without a recorded session start never gets the exemption.                                                                                                                        |
| AS-4       | The caller's autostart unit must name this app.                                                                                                                                          |
| AS-6       | An autostart launch allows the window and registers the caller.                                                                                                                          |
| PL-1       | `SetApp` drops the ticket, instances, and window of a removed app, keeps other apps, and restores no state when the app returns.                                                         |
| PL-2       | `SetApp` and `SetUser` never change a launch generation.                                                                                                                                 |
| PL-3       | `SetUser` drops every ticket, instance, and window of a removed user, and adding the user back restores no old state.                                                                    |

The model also checks that an action for one user does not change the other
user's tickets, windows, generations, instances, or policy presence, and that
non-authentication actions do not change the pending request.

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

Expected output on 2026-12-01:

```text
explored 2011934 unique states, max depth 7
all modeled invariants hold
```

The model check takes about 0.4 seconds with the release binary. The first
build compiles stateright and takes longer.

The refinement test compared 361960 model states at depth 5 in about 18
seconds with no mismatch. See [Refinement test](#refinement-test).

`model/` is a separate workspace, like `fuzz/`, so the root
`cargo test --workspace` does not build the model or its dependency tree. The
formatting check in `test.yml` covers `model/Cargo.toml`. A separate
`quality.yml` workflow runs the model check and refinement weekly and on
manual dispatch, so the main test workflow still does not build the model.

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

The run compared 361960 model states in about 18 seconds with no mismatch. Two
negative tests change one model window bit and one instance bit and expect the
comparator to report the mismatch, so the comparison is not vacuous.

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
- Keep the main test workflow free of the model. `quality.yml` runs both
  checks weekly and on manual dispatch, and the local commands above remain
  the fastest feedback while changing the model.
