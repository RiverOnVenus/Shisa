# Policy model checking

`model/` is a bounded stateright model of the policy core's ticket, lock,
window, and pending-authentication rules. It explores every interleaving of a
small action set and looks for a state that breaks a rule named in
[Policy invariants](invariants.md).

This is a specification model, not a proof of
`crates/shisad/src/policy.rs`. It mirrors the rules the implementation is meant
to follow. A refinement test that applies the same traces to the Rust `State`
is a later step.

## Scope

The model fixes the policy and bounds the state space:

- Two users and two apps per user.
- App 0 has a positive grace period of 2. App 1 has zero grace and a prompt
  timeout of 1.
- User 0 clears tickets and windows on a screen lock. User 1 keeps them.
- Time is 0 to 4. Every action advances the step count. The model stops after
  six actions, so the depth is at most seven including the initial state.
- One pending authentication request at a time.

The actions are `Launch`, `Unlock`, `Resolve`, `LockAll`, `LockApp`,
`ScreenLock`, `Hide`, `Unhide`, `Prune`, and `Advance`.

The model checks these catalog rows:

| Invariants | Check                                                                                                                                                                       |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| LK-1, LK-2 | `LockAll` advances the user generation, clears that user's tickets and windows, leaves app generations alone, and leaves the other user untouched.                          |
| LK-3       | `LockApp` advances one app generation, clears that app's ticket and window, and leaves the user generation and other apps alone.                                            |
| LK-4       | `ScreenLock` clears and advances the user generation only when `clear_on_lock` is true. Otherwise it changes no launch state.                                               |
| LK-5       | `Resolve` grants only when the recorded generations still match. A stale or denied request grants nothing and changes no window. The pending request is cleared either way. |
| LK-7       | `Hide` changes only the window allowance.                                                                                                                                   |
| LK-9       | Generations never decrease.                                                                                                                                                 |
| TK-1, TK-4 | `Unlock` creates the documented positive or zero-grace ticket. A zero-grace ticket is one shot.                                                                             |
| TK-2       | A positive-grace ticket is unchanged when used. A held exec for a positive-grace app leaves a ticket with the expected expiry.                                              |
| TK-3       | A launch removes an expired ticket before asking for authentication.                                                                                                        |
| TK-4       | A one-shot ticket is consumed by its launch. A held exec for a zero-grace app leaves no ticket.                                                                             |
| TK-5       | The zero-grace held-exec path allows the waiting launch without storing a ticket.                                                                                           |
| TK-8       | `Hide` keeps the ticket and the generations.                                                                                                                                |
| TK-9       | `Prune` removes expired tickets, keeps live ones, and changes nothing else.                                                                                                 |
| WA-1       | `Unlock`, a ticket launch, and a committed held exec allow the window.                                                                                                      |
| WA-3       | `Unhide` allows the window only with a valid ticket.                                                                                                                        |
| LG-8       | A launch without a valid ticket records the user and app generations.                                                                                                       |

The model also checks that an action for one user does not change the other
user's tickets, windows, or generations, and that non-authentication actions
do not change the pending request.

Out of scope: process instances, autostart, policy reload, settings
generations, the process tree, the kernel fanotify path, D-Bus, KWin, polkit,
and PAM. The [invariant catalog](invariants.md) lists those layers separately.

## Running it

```sh
cargo run --manifest-path model/Cargo.toml --release
```

Expected output on 2026-12-01:

```text
explored 102462 unique states, max depth 7
all modeled invariants hold
```

The check took 27 ms with the release binary. The first build compiles
stateright and takes longer.

`model/` is a separate workspace, like `fuzz/`, so the root
`cargo test --workspace` does not build the model or its dependency tree. The
formatting check in `test.yml` covers `model/Cargo.toml`.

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

The checker found the broken rule in two steps. A model that cannot report a
known violation would not be useful.

## Limits and next steps

- The model is a specification. A differential test that applies the same
  action sequences to this model and the Rust `State` would tie the two
  together. That is the next step.
- Extend the model to instances, autostart, and policy reload when those rules
  change.
- Keep the check manual. It is fast, but the separate workspace and the
  stateright dependency keep it out of the main test workflow.
