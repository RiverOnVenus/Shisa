# Policy invariants

This catalog names the rules the policy core has to keep. They come from
[Launch gating](subsystems/launch-gate.md),
[Authentication](subsystems/authentication.md), the
[window management reference](subsystems/window-management.md), and the
[threat model](architecture.md#threat-model). The identifiers are stable so
tests, reviews, and counterexamples can cite them.

The scope is [crates/shisad/src/policy.rs](../crates/shisad/src/policy.rs). That
module is deliberately pure: process facts arrive through `Procs`, time is
passed in, and nothing touches the system directly. Kernel, D-Bus, KWin,
polkit, and PAM rules are listed under
[Outside the policy core](#outside-the-policy-core) and are not proven by this
harness.

Status of a check:

- **table** is a fixed-case unit test in `policy.rs` or an integration test.
- **property** is a generated check in
  [policy/properties.rs](../crates/shisad/src/policy/properties.rs).
- **gap** means the rule is documented but no automated check reaches it yet.

The bounded [policy model](model-checking.md) also checks the launch, ticket,
instance, autostart, lock, window, and policy-reload rows LG-8, LK-1 to LK-5,
LK-7, LK-9, TK-1 to TK-5, TK-8, TK-9, WA-1, WA-3, IN-1 to IN-6, AS-1 to AS-4,
AS-6, and PL-1 to PL-3. Its refinement test compares the same observables
against the Rust `State`.

## Launch decision

| ID    | Invariant                                                                                                                                                                                                                                    | Check                                                                                                           |
| ----- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------- |
| LG-1  | An inode no user protects is allowed as `Unprotected` and changes no state.                                                                                                                                                                  | table `unprotected_file_is_allowed`                                                                             |
| LG-2  | A protected inode executed by an account with no matching app is allowed as `OtherUser`. Protection is per account.                                                                                                                          | table `other_users_are_not_affected`                                                                            |
| LG-3  | A caller that vanished before it could be identified is denied as `CallerGone` and does not start authentication.                                                                                                                            | table `vanished_caller_is_denied`                                                                               |
| LG-4  | A process running one of the app's protected files may execute another as `SelfExec` without a ticket.                                                                                                                                       | table `running_app_may_exec_itself_without_ticket`                                                              |
| LG-5  | A descendant of a live admitted instance is allowed as `Instance`.                                                                                                                                                                           | table `descendants_of_an_instance_are_allowed_after_ticket_expiry`, `register_instance_makes_descendants_count` |
| LG-6  | Ancestor recognition stops at 64 entries including the caller. A deeper descendant asks for authentication.                                                                                                                                  | property `instance_recognition_stops_at_the_documented_depth`, table `the_instance_boundary_is_exact`           |
| LG-7  | When several apps of one user share an inode, a ticket or instance of any of them allows the launch.                                                                                                                                         | table `apps_sharing_a_path_accept_either_ticket`                                                                |
| LG-8  | A refused launch names one user and app and records the user and app lock generations.                                                                                                                                                       | table `denied_without_ticket_and_the_app_is_named`, `a_pending_exec_records_the_lock_generation`                |
| LG-9  | The early allows `Unprotected`, `CallerGone`, and `OtherUser` are checked first (LG-1 to LG-3). For a covered launch by the app's own user, the allow reasons keep the order `SelfExec`, `Instance`, `Ticket`, `Autostart`, then `NeedAuth`. | property `decision_precedence_is_stable`                                                                        |
| LG-10 | A permission event whose file descriptor cannot be inspected is denied. The event exists only for a marked inode, so an unknown file is not assumed unprotected.                                                                             | gap, see [Tests and verification](testing.md#known-gaps)                                                        |
| LG-11 | The protected inode set is the union of every app's files across all users.                                                                                                                                                                  | table `policy_files_returns_every_protected_inode`                                                              |

## Tickets

| ID    | Invariant                                                                                                                                                           | Check                                                                                                                                                                                                |
| ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| TK-1  | A ticket is keyed by user and app. `grant` and `grant_for_held_exec` return `None` unless the app is protected for that user.                                       | table `ticket_is_per_app_and_per_user`                                                                                                                                                               |
| TK-2  | A ticket with a positive grace period is reusable while `now < granted_at + grace`. Every covered launch is allowed as `Ticket`.                                    | table `ticket_allows_until_grace_ends`, property `a_positive_ticket_allows_again_until_it_expires`                                                                                                   |
| TK-3  | Expiry is strict. At `now == granted_at + grace` the ticket is gone, the launch asks for authentication, and the app is reported in `lost_tickets`.                 | table `ticket_allows_until_grace_ends`, `has_ticket_expires_at_the_exact_boundary`, `list_apps_reports_a_ticket_until_its_strict_expiry`, property `a_positive_ticket_allows_again_until_it_expires` |
| TK-4  | A zero-grace ticket from `grant` (`shisa unlock`) lives for the user's prompt timeout and covers exactly one launch. That launch reports the app in `lost_tickets`. | table `zero_grace_ticket_covers_one_launch`, property `a_zero_grace_unlock_ticket_covers_one_launch`                                                                                                 |
| TK-5  | A zero-grace grant for a held exec stores no ticket. The event loop allows the waiting exec itself and a second launch asks again.                                  | table `a_held_exec_gets_no_one_shot_ticket`, property `a_held_exec_grant_leaves_no_ticket`                                                                                                           |
| TK-6  | A successful ticket launch registers an instance and allows the app's window.                                                                                       | table `descendants_of_an_instance_are_allowed_after_ticket_expiry`, `a_ticket_launch_restores_a_focus_loss_hidden_window`                                                                            |
| TK-7  | Consuming a one-shot ticket does not withdraw the window allowance of the window that just started.                                                                 | table `a_used_ticket_does_not_hide_an_open_window`                                                                                                                                                   |
| TK-8  | A focus-loss hide removes the window allowance but keeps the ticket and its expiry.                                                                                 | table `hiding_keeps_the_ticket_and_unhiding_restores_the_window`                                                                                                                                     |
| TK-9  | `prune` drops expired tickets and reports each `(user, app)` once.                                                                                                  | table `prune_reports_expired_tickets`, `prune_keeps_tickets_until_their_expiry`                                                                                                                      |
| TK-10 | A policy reload drops the ticket of an app that is no longer protected.                                                                                             | table `reload_drops_state_of_removed_apps`                                                                                                                                                           |
| TK-11 | The maximum grace period of 365 days does not overflow the ticket clock.                                                                                            | table `the_largest_grace_period_does_not_overflow`                                                                                                                                                   |
| TK-12 | The authentication wait is the user's configured prompt timeout. A user without a policy has none.                                                                  | table `prompt_timeout_reports_the_users_setting_or_none`                                                                                                                                             |

## Instances

| ID   | Invariant                                                                                                     | Check                                                                                                                                                                   |
| ---- | ------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| IN-1 | An instance is identified by PID and start time. A reused PID does not revive it.                             | table `instance_ends_with_its_process_and_pid_reuse_does_not_revive_it`, property `a_reused_pid_does_not_revive_an_instance`                                            |
| IN-2 | A launch admitted by `Ticket` or `Autostart` registers the caller as an instance.                             | table `descendants_of_an_instance_are_allowed_after_ticket_expiry`, `autostart_registers_the_app_whose_unit_matched`                                                    |
| IN-3 | An instance survives ticket expiry and screen locking. Only its process ending or a policy reload removes it. | table `descendants_of_an_instance_are_allowed_after_ticket_expiry`, `reload_drops_state_of_removed_apps`, property `a_lock_does_not_end_an_instance`                    |
| IN-4 | A dead instance is ignored by the next decision and by `instance_alive` without waiting for `prune`.          | table `instance_alive_follows_the_process`, property `a_reused_pid_does_not_revive_an_instance`                                                                         |
| IN-5 | `prune` removes instances whose process is gone and keeps live ones.                                          | table `instance_ends_with_its_process_and_pid_reuse_does_not_revive_it`                                                                                                 |
| IN-6 | A policy reload drops instances of removed apps, and a late authentication answer cannot add one back.        | table `reload_drops_state_of_removed_apps`, `register_instance_refuses_an_app_outside_the_policy`, property `every_reachable_state_only_holds_state_for_protected_apps` |
| IN-7 | `instance_alive` tells a refused second launch whether a sandbox is still serving the app.                    | table `instance_alive_follows_the_process`, `tests/bus.rs::a_refused_launch_reaches_the_agent`                                                                          |

## Autostart

| ID   | Invariant                                                                                                                                 | Check                                                                                                                                                                                 |
| ---- | ----------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| AS-1 | Only an app with `autostart = true` may be admitted through its systemd unit.                                                             | table `autostart_window_allows_only_the_matching_unit`, property `autostart_requires_the_flag_the_window_and_the_matching_unit`                                                       |
| AS-2 | The exemption lasts only while the session is younger than 30 seconds. At 30 seconds it is refused.                                       | table `autostart_window_allows_only_the_matching_unit`, property `autostart_requires_the_flag_the_window_and_the_matching_unit`                                                       |
| AS-3 | No recorded session start means no autostart exemption.                                                                                   | table `autostart_window_allows_only_the_matching_unit`                                                                                                                                |
| AS-4 | The caller's cgroup must end with `/app-<systemd-escaped app id>@autostart.service`.                                                      | table `autostart_window_allows_only_the_matching_unit`, `autostart_unit_names_are_escaped_like_systemd_does`, property `autostart_requires_the_flag_the_window_and_the_matching_unit` |
| AS-5 | The instance belongs to the app whose unit matched, not to the first app sharing the inode.                                               | table `autostart_registers_the_app_whose_unit_matched`                                                                                                                                |
| AS-6 | An autostart launch allows the app's window and registers an instance, so later launches from the same process are `Instance`.            | table `autostart_window_allows_only_the_matching_unit`, property `autostart_requires_the_flag_the_window_and_the_matching_unit`                                                       |
| AS-7 | Unit-name escaping follows systemd: alphanumerics, `:`, `_`, and a non-leading `.` pass, `/` becomes `-`, everything else becomes `\xXX`. | table `autostart_unit_names_are_escaped_like_systemd_does`                                                                                                                            |
| AS-8 | The recorded session start is the latest value set for the user, and absent for a user with none.                                         | table `session_start_round_trips_and_is_absent_for_unknown_users`                                                                                                                     |

## Locks and revocation generations

| ID   | Invariant                                                                                                                                                                                                     | Check                                                                                                                                                               |
| ---- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| LK-1 | `clear_tickets` advances the user's launch generation even when no ticket or window was committed.                                                                                                            | table `a_lock_starts_a_new_revocation_generation`                                                                                                                   |
| LK-2 | `clear_tickets` removes every ticket and window allowance of that user, reports each affected app once, and leaves other users untouched.                                                                     | table `locking_drops_that_users_tickets_only`, `clearing_tickets_reports_apps_whose_window_was_allowed`, property `a_lock_clears_only_the_targeted_user_and_app`    |
| LK-3 | `lock_app` advances that app's generation only when the app is protected, removes its ticket and window allowance, and reports the app when either existed.                                                   | table `a_lock_drops_a_window_permission_without_a_ticket`, `a_lock_starts_a_new_revocation_generation`, property `a_lock_clears_only_the_targeted_user_and_app`     |
| LK-4 | A screen lock always advances the settings generation. It advances the launch generation and clears launch state only when the user's `clear_on_lock` is true.                                                | table `a_screen_lock_only_starts_a_new_generation_when_it_clears`, `screen_lock_respects_the_user_setting`, property `a_lock_clears_only_the_targeted_user_and_app` |
| LK-5 | A waiting `NeedAuth` decision records the user and app generations. Any lock that clears that app makes the current generations differ, so the answer cannot commit. A lock of another app leaves them equal. | table `a_pending_exec_records_the_lock_generation`, property `a_lock_invalidates_the_generation_a_waiting_request_recorded`                                         |
| LK-6 | An app generation survives removing and re-adding the app, so an old answer cannot match again just because the app returned.                                                                                 | table `an_app_generation_survives_unprotecting_and_reprotecting`                                                                                                    |
| LK-7 | `hide_app` changes only the window allowance. It changes no ticket and no generation.                                                                                                                         | table `hiding_keeps_the_ticket_and_unhiding_restores_the_window`, property `hiding_changes_only_the_window_allowance`                                               |
| LK-8 | `drop_ticket` removes the ticket and keeps the window allowance. A changed grace period applies to the next launch.                                                                                           | table `a_grace_change_drops_the_ticket_but_keeps_the_window`                                                                                                        |
| LK-9 | Revocation counters never decrease across locks, hides, grants, and policy reloads.                                                                                                                           | property `every_reachable_state_only_holds_state_for_protected_apps`                                                                                                |

## Window allowance

| ID   | Invariant                                                                                                                                                                    | Check                                                                                                                                                                                          |
| ---- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| WA-1 | The window allowance is per user and app. It is set by an authenticated launch, an autostart launch, a ticket launch, or `unhide_app`. An `Instance` launch does not set it. | tables `a_ticket_launch_restores_a_focus_loss_hidden_window`, `autostart_window_allows_only_the_matching_unit`, property `autostart_requires_the_flag_the_window_and_the_matching_unit`, model |
| WA-2 | The window allowance outlives ticket expiry and the periodic prune.                                                                                                          | table `a_used_ticket_does_not_hide_an_open_window`                                                                                                                                             |
| WA-3 | `unhide_app` requires a valid ticket. Without one it returns false and the window stays hidden.                                                                              | table `unhiding_without_a_ticket_asks_for_authentication`                                                                                                                                      |
| WA-4 | A policy reload drops the window allowance of an app that is no longer protected.                                                                                            | table `unprotecting_an_app_drops_its_window_permission`, property `every_reachable_state_only_holds_state_for_protected_apps`                                                                  |

## Policy reload

| ID   | Invariant                                                                                        | Check                                                                                                                                                                |
| ---- | ------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| PL-1 | `set_policy` leaves tickets, instances, and window allowances only for apps still in the policy. | tables `reload_drops_state_of_removed_apps`, `unprotecting_an_app_drops_its_window_permission`, property `every_reachable_state_only_holds_state_for_protected_apps` |
| PL-2 | `set_policy` never lowers a revocation generation.                                               | table `an_app_generation_survives_unprotecting_and_reprotecting`, property `every_reachable_state_only_holds_state_for_protected_apps`                               |
| PL-3 | A removed user leaves no ticket, instance, or window allowance.                                  | property `every_reachable_state_only_holds_state_for_protected_apps`                                                                                                 |

## Outside the policy core

These rules are real and documented, but they belong to layers the pure policy
core cannot see. A formal model of `policy.rs` neither proves nor needs to
prove them.

- **Marking.** Only regular files are marked, and shells, interpreters,
  systemd, and Shisa's own executables are excluded by inode and name. See
  [Launch gating](subsystems/launch-gate.md#mechanism). Covered by `load.rs`
  and `gate.rs` tests, not by this catalog.
- **Uninspectable permission event.** The event layer denies an event whose
  file descriptor cannot be inspected. See LG-10 and the known gap in
  [Tests and verification](testing.md#known-gaps).
- **Revalidation.** Paths are rechecked every 30 seconds, and a failed
  configuration reload re-marks the last good policy. Verified by
  `tests/gate.sh`, not by the policy core.
- **Fanotify queue overflow.** The kernel may allow discarded permission
  events without a decision. This is a kernel property, recorded in the
  [threat model](architecture.md#threat-model).
- **Daemon lifetime.** A daemon exit drops marks and releases pending execs,
  and systemd restarts it. This is a packaging and service property.
- **Authentication rounds.** polkit `auth_admin` for launches, `auth_admin_keep`
  for settings changes, cancellation on the original bus connection, timeout
  handling, and the live-check budgets that keep a stuck bus from growing the
  daemon's thread table. See [Authentication](subsystems/authentication.md) and
  `tests/bus.rs`.
- **Window layer.** KWin concealment, notification hiding and muting, journal
  recovery, and the settings window exit on a lock. See
  [Window management](subsystems/window-management.md) and the agent tests.

## Using the catalog

When a change adds or alters a rule, update the row in the same change. A new
property test names the invariant it checks in its comment. `tests/docs.sh`
checks that every test name in this catalog and in the
[defect register](bug-properties.md) still has a matching definition, and runs
in CI. A counterexample is most useful when it can be replayed as a minimal
proptest case and traced to one of these identifiers. Defects outside the
policy core, and the properties that generalize them, are listed in the
[defect register](bug-properties.md).
