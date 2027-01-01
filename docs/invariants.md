# Policy invariants

This catalog states the behavioral guarantees of the policy core. Stable IDs
let tests, reviews, and model counterexamples refer to the same rule. The
[coverage registry](../tests/coverage.tsv) maps each ID to its executable
check. These descriptions explain the guarantee; types and tests remain the
implementation and evidence.

The policy core is scoped to
[`crates/shisad/src/policy.rs`](../crates/shisad/src/policy.rs). Kernel,
D-Bus, KWin, polkit, and PAM behavior is outside the bounded policy model.

## Launch decision

- **LG-1** An inode no user protects is allowed as `Unprotected` and changes no state.
- **LG-2** A protected inode executed by an account with no matching app is allowed as `OtherUser`. Protection is per account.
- **LG-3** A caller that vanished before it could be identified is denied as `CallerGone` and does not start authentication.
- **LG-4** A process running one of the app's protected files may execute another as `SelfExec` without a ticket.
- **LG-5** A descendant of a live admitted instance is allowed as `Instance`.
- **LG-6** Ancestor recognition stops at 64 entries including the caller. A deeper descendant asks for authentication.
- **LG-7** When several apps of one user share an inode, a ticket or instance of any of them allows the launch.
- **LG-8** A refused launch names one user and app and records the user and app lock generations.
- **LG-9** The early allows `Unprotected`, `CallerGone`, and `OtherUser` are checked first (LG-1 to LG-3). For a covered launch by the app's own user, the allow reasons keep the order `SelfExec`, `Instance`, `Ticket`, `Autostart`, then `NeedAuth`.
- **LG-10** A permission event whose file descriptor cannot be inspected is denied. The event exists only for a marked inode, so an unknown file is not assumed unprotected.
- **LG-11** The protected inode set is the union of every app's files across all users.

## Tickets

- **TK-1** A ticket is keyed by user and app. `grant` and `grant_for_held_exec` return `None` unless the app is protected for that user.
- **TK-2** A ticket with a positive timed grace period is reusable while `now < granted_at + grace`. A ticket issued under `grace_until_lock` has no expiry timer and stays valid until revoked by a lock, a policy reload that changes the app's grace, or a daemon restart. Every covered launch is allowed as `Ticket`.
- **TK-3** Expiry is strict for timed tickets. At `now == granted_at + grace` the ticket is gone, the launch asks for authentication, and the app is reported in `lost_tickets`.
- **TK-4** A zero-grace ticket from `grant` (`shisa unlock`) lives for the user's prompt timeout and covers exactly one launch. That launch reports the app in `lost_tickets`.
- **TK-5** A zero-grace grant for a held exec stores no ticket. The event loop allows the waiting exec itself and a second launch asks again.
- **TK-6** A successful ticket launch registers an instance and allows the app's window.
- **TK-7** Consuming a one-shot ticket does not withdraw the window allowance of the window that just started.
- **TK-8** A focus-loss hide removes the window allowance but keeps the ticket and its expiry.
- **TK-9** `prune` drops expired timed tickets, keeps `grace_until_lock` tickets, and reports each `(user, app)` once.
- **TK-10** A policy reload drops the ticket of an app that is no longer protected.
- **TK-11** The maximum timed grace period of 365 days does not overflow the ticket clock.
- **TK-12** The authentication wait is the user's configured prompt timeout. A user without a policy has none.
- **TK-13** With `unlock_all_on_auth` enabled, `grant` and `grant_for_held_exec` also grant tickets to every other protected app of that user whose effective grace is non-zero, skipping zero-grace apps and granting window allowance only to the authenticated app itself.

## Instances

- **IN-1** An instance is identified by PID and start time. A reused PID does not revive it.
- **IN-2** A launch admitted by `Ticket` or `Autostart` registers the caller as an instance.
- **IN-3** An instance survives ticket expiry and screen locking. Only its process ending or a policy reload removes it.
- **IN-4** A dead instance is ignored by the next decision and by `instance_alive` without waiting for `prune`.
- **IN-5** `prune` removes instances whose process is gone and keeps live ones.
- **IN-6** A policy reload drops instances of removed apps, and a late authentication answer cannot add one back.
- **IN-7** `instance_alive` tells a refused second launch whether a sandbox is still serving the app.

## Autostart

- **AS-1** Only an app with `autostart = true` may be admitted through its systemd unit.
- **AS-2** The exemption lasts only while the session is younger than 30 seconds. At 30 seconds it is refused.
- **AS-3** No recorded session start means no autostart exemption.
- **AS-4** The caller's cgroup must end with `/app-<systemd-escaped app id>@autostart.service`.
- **AS-5** The instance belongs to the app whose unit matched, not to the first app sharing the inode.
- **AS-6** An autostart launch allows the app's window and registers an instance, so later launches from the same process are `Instance`.
- **AS-7** Unit-name escaping follows systemd: alphanumerics, `:`, `_`, and a non-leading `.` pass, `/` becomes `-`, everything else becomes `\xXX`.
- **AS-8** The recorded session start is the latest value set for the user, and absent for a user with none.

## Locks and revocation generations

- **LK-1** `clear_tickets` advances the user's launch generation even when no ticket or window was committed.
- **LK-2** `clear_tickets` removes every ticket and window allowance of that user, reports each affected app once, and leaves other users untouched.
- **LK-3** `lock_app` advances that app's generation only when the app is protected, removes its ticket and window allowance, and reports the app when either existed.
- **LK-4** A screen lock always advances the settings generation. It advances the launch generation and clears launch state only when the user's `clear_on_lock` is true.
- **LK-5** A waiting `NeedAuth` decision records the user and app generations. Any lock that clears that app makes the current generations differ, so the answer cannot commit. A lock of another app leaves them equal.
- **LK-6** An app generation survives removing and re-adding the app, so an old answer cannot match again just because the app returned.
- **LK-7** `hide_app` changes only the window allowance. It changes no ticket and no generation.
- **LK-8** `drop_ticket` removes the ticket and keeps the window allowance. A policy reload that changes an app's effective grace period removes its ticket. A changed grace period applies to the next launch.
- **LK-9** Revocation counters never decrease across locks, hides, grants, and policy reloads.

## Window allowance

- **WA-1** The window allowance is per user and app. It is set by an authenticated launch, an autostart launch, a ticket launch, or `unhide_app`. An `Instance` launch does not set it.
- **WA-2** The window allowance outlives ticket expiry and the periodic prune.
- **WA-3** `unhide_app` requires a valid ticket. Without one it returns false and the window stays hidden.
- **WA-4** A policy reload drops the window allowance of an app that is no longer protected.

## Policy reload

- **PL-1** `set_policy` leaves tickets, instances, and window allowances only for apps still in the policy.
- **PL-2** `set_policy` never lowers a revocation generation.
- **PL-3** A removed user leaves no ticket, instance, or window allowance.

## Outside the policy core

- An exec event with an uninspectable descriptor is denied because the kernel
  generated it for a marked inode. This remains a known gap in automated test
  coverage. See [Known gaps](testing.md#known-gaps).
- The [threat model](architecture.md#threat-model) covers event loss, daemon
  failure, privilege boundaries, and same-account interference.
- Launch gating, authentication, and window management each require checks
  beyond the policy model. See the corresponding [subsystem references](subsystems/README.md).
