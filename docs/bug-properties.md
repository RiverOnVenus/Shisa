# Historical defects and their checks

The [verification log](testing.md#verification-log) records the defect each
run fixed. This page turns the ones with a describable rule into checks and
names the ones that stay manual. A property generalizes the old failure over
the input or state space, a table test pins the exact regression, and a gap
means the defect lives in a layer no test harness reaches.

The register leaves out visual-only changes such as spacing, color, and copy.
The frontend suites cover those, and they have no input-independent rule. It
also leaves out the 0.1.10 notification-record migration, which was removed
under the single-user rule.

Test names in the Check column resolve through `tests/docs.sh`, the same way
the [policy catalog](invariants.md) does.

## Notification backup

| ID    | Defect                                                                                                                                                                                     | Check                                                                                                                         |
| ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------- |
| BP-01 | 2026-11-30: an original KConfig boolean written as `1`, `Yes`, or another spelling made the whole backup record unreadable, so every notification switch was restored to Plasma's default. | property `a_recordable_value_survives_the_record`, table `every_kconfig_boolean_spelling_is_recordable`                       |
| BP-02 | 2026-11-30: a refresh while an app stayed hidden turned a switch the user had edited back off without updating the record, so the restore brought back the older value.                    | property `a_restore_never_overwrites_a_value_the_user_changed`                                                                |
| BP-03 | 2026-11-30: an app id with `[`, `]`, or `\` was concealed under a KConfig group the agent could not read back.                                                                             | property `an_escaped_group_name_cannot_enter_the_record`                                                                      |
| BP-04 | 2026-11-29: a journal write followed by a crash or failed replace left the app recorded as concealed while its switches were still on.                                                     | table `an_interrupted_concealment_is_finished_on_the_next_pass`, `a_user_edit_after_an_interrupted_concealment_is_left_alone` |
| BP-05 | 2026-11-29: an interrupted reset could restore the wrong image or discard a user edit made after the interruption.                                                                         | retired: the legacy full-restore journal path was removed under the single-user rule.                                         |
| BP-06 | 2026-11-30: field undo restored the snapshot's older file mode instead of preserving the mode the file had when the user confirmed.                                                        | table `undo_preserves_a_new_application_and_later_field_edits`                                                                |
| BP-07 | 2026-11-29: a missing or corrupt snapshot blocked a field undo even when the private journal still named every original field.                                                             | table `undo_can_use_an_intact_journal_without_the_snapshot`                                                                   |
| BP-08 | 2026-11-29: a corrupt private record was skipped instead of stopping file changes before the live file was touched.                                                                        | table `corrupt_private_records_stop_file_changes`                                                                             |
| BP-09 | 2026-11-29: a symlinked or non-regular `plasmanotifyrc` was read and replaced.                                                                                                             | table `non_regular_or_linked_plasma_config_is_rejected`                                                                       |
| BP-10 | 2026-11-29: an abandoned Shisa KConfig lock blocked recovery after a crash.                                                                                                                | table `abandoned_shisa_kconfig_lock_can_be_recovered`                                                                         |
| BP-11 | 2026-11-30: a file created while hiding was not originally present, and a full-file restore would have deleted it.                                                                         | table `undo_keeps_a_file_created_during_hiding_when_it_was_originally_absent`                                                 |

## Tray state

| ID    | Defect                                                                                                                                       | Check                                                                                                                                                      |
| ----- | -------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| BP-12 | 2026-11-28: restoring one of two hidden apps with a valid ticket left the ring blue instead of amber while the other app still had a ticket. | property `the_tray_never_shows_safe_with_a_window_or_ticket`, table `a_hidden_report_publishes_its_ticket_counts_in_the_same_update`                       |
| BP-13 | 2026-11-25: the tooltip claimed the app-lock password was required when the daemon read had not answered.                                    | property `an_unconfirmed_tray_never_claims_the_password_is_required`, table `the_tray_tooltip_does_not_claim_a_password_while_the_ticket_state_is_unknown` |
| BP-14 | 2026-11-25: a ticket grant that brings a concealed window back flashed amber before the window report arrived.                               | property `a_grant_hold_delays_only_a_non_drop`, table `a_ticket_grant_holds_the_previous_color_until_its_window_returns`                                   |
| BP-15 | 2026-11-25: a hidden-window update cleared the old ticket count until the next poll, showing the unconfirmed color in between.               | table `a_hidden_report_publishes_its_ticket_counts_in_the_same_update`                                                                                     |
| BP-16 | 2026-11-25: a ticket read taken before a lock could land after a fresher read and restore an older color.                                    | table `a_ticket_read_from_before_a_lock_cannot_override_the_ring` pauses a poll and a hidden report inside their read and runs the refresh that follows a lock. |
| BP-17 | 2026-11-25: the tray counted tickets only for concealed apps, so a launch ticket with no hidden window left the ring green.                  | table `the_tray_tooltip_explains_a_password_free_ticket_without_hidden_windows`                                                                            |

## Desktop and Portable resolution

| ID    | Defect                                                                                                                                                                                                     | Check                                                                                              |
| ----- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------- |
| BP-18 | 2026-11-28: a truncated applications scan could publish an ambiguous window alias, attributing one app's window to another.                                                                                | property `every_alias_names_one_unambiguous_claimant`, table `a_partial_scan_publishes_no_aliases` |
| BP-19 | 2026-11-28: a missing applications directory was treated as a truncated scan, which disabled every alias on a system without optional Flatpak exports.                                                     | table `a_missing_applications_directory_is_complete`                                               |
| BP-20 | 2026-11-28: a subtree below the three-level scan limit was skipped while the scan still reported complete.                                                                                                 | table `a_subtree_beyond_the_scan_depth_marks_the_scan_incomplete`                                  |
| BP-21 | 2026-11-28: an absolute Portable target under `/usr/bin` skipped the app-private overlay and marked the host file instead.                                                                                 | table `an_absolute_target_under_usr_bin_uses_the_portable_overlay`                                 |
| BP-22 | 2026-11-28: a renamed desktop entry could stop the wrong Portable controller because the sandbox id was taken from the desktop id.                                                                         | table `a_renamed_portable_entry_reports_the_config_sandbox_id`                                     |
| BP-23 | 2026-11-28: a `StartupWMClass` equal to another installed app's id was used as an alias, so one app's windows could be concealed under another's lock.                                                     | table `a_class_equal_to_another_apps_id_is_not_an_alias`                                           |
| BP-24 | 2026-11-27: a non-executable `PATH` entry shadowed a real program later in the path.                                                                                                                       | table `path_lookup_skips_a_non_executable_file`                                                    |
| BP-25 | 2026-11-26: a hard link to a shell or interpreter under an unrelated name passed the protected-path check.                                                                                                 | table `a_renamed_hard_link_to_a_shell_is_unsuitable`                                               |
| BP-26 | 2026-11-28: the window-alias cache could outlive a newly installed desktop entry and keep mapping its class to the old app.                                                                                | table `a_cached_alias_map_expires_and_a_forced_check_ignores_it`                                   |
| BP-56 | 2026-12-02: a Flatpak launcher that selected another branch, architecture, command, installation, or app path was marked at the default entry, so the mark could cover a binary the launcher does not run. | table `flatpak_nondefault_selection_is_flagged`, `flatpak_system_selection_skips_the_user_root`    |
| BP-58 | 2026-12-03: Flatpak placed user deployments in a custom `XDG_DATA_HOME`, but Shisa searched only the default home directory for their exports and metadata.                                                | table `flatpak_user_deployments_follow_the_xdg_data_home`                                          |

## Files and configuration

| ID    | Defect                                                                                                                                                             | Check                                                                                                          |
| ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------- |
| BP-27 | 2026-11-26: a file that reported size zero bypassed the byte limit, and the same reader serves policy, preferences, desktop metadata, the journal, and icons.      | table `the_byte_limit_also_applies_to_files_reporting_zero_size`, property `a_read_returns_exactly_what_fits`  |
| BP-28 | 2026-11-26: a policy write above 1 MiB replaced the readable file before rejecting the new content.                                                                | table `an_oversized_write_preserves_the_readable_policy`                                                       |
| BP-29 | 2026-11-26: a hand-written app list over 64 protected paths silently exceeded the documented limit instead of failing the load.                                    | table `rejects_bad_input`                                                                                      |
| BP-30 | 2026-11-30: a failed configuration read or parse after an executable replacement left the new inode unmarked and runnable while the previous policy was published. | table `a_broken_config_re_marks_a_replaced_path`, `a_failed_remark_keeps_the_existing_mark_for_the_same_inode` |
| BP-31 | 2026-11-28: a stale mark survived after a path started sharing another marked inode.                                                                               | table `a_path_that_starts_sharing_another_marked_inode_leaves_the_old_mark_stale`                              |

## Queues, authentication, and activity

| ID    | Defect                                                                                                                                                                 | Check                                                                                                                       |
| ----- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| BP-32 | 2026-11-26: authentication queue limits applied after an event had already entered the root daemon's queue, so a burst could exceed them.                              | table `authentication_waits_are_capped_before_they_are_queued`, `worker_slots_are_capped`                                   |
| BP-33 | 2026-11-26: a screen lock's settings authorization shared the launch ticket generation, so clearing tickets and invalidating settings could not be decided separately. | table `screen_lock_respects_the_user_setting`                                                                               |
| BP-34 | 2026-11-26: an activity answer that arrived after its waiting row was evicted was not counted, so the totals lost the request.                                         | table `an_answer_after_row_eviction_still_counts_once`                                                                      |
| BP-35 | 2026-11-22: a settings change whose authorization answer crossed a lock could still commit.                                                                            | table in the private-bus and policy suites; no property.                                                                    |
| BP-36 | 2026-11-22: a pending launch's answer could commit after a lock because the generations were not recorded.                                                             | table `a_pending_exec_records_the_lock_generation`, property `a_lock_invalidates_the_generation_a_waiting_request_recorded` |

## Session and authentication liveness

| ID    | Defect                                                                                                                                                          | Check                                                                                                                          |
| ----- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| BP-54 | 2026-12-02: a timed-out polkit check freed its concurrency slot with its wait-table entry, so a stuck bus could grow the daemon's threads without bound.        | table `live_checks_hold_their_budget_until_dropped`, `launch_checks_have_their_own_budget`, `the_total_check_budget_is_capped` |
| BP-55 | 2026-12-02: a failed logind session read was treated as a vanished session, so the remaining locked sessions could look like a complete lock and clear tickets. | table `an_unreadable_session_cannot_report_a_lock_change`, `a_failed_session_read_is_kept_unknown`                             |

## CLI and terminal authentication

| ID    | Defect                                                                                                                             | Check                                                                                                                                                           |
| ----- | ---------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| BP-37 | 2026-11-27: an empty or non-UTF-8 app id was read through a lossy string and could select an app or the global lock.               | table `invalid_ids_do_not_select_an_app_or_global_lock`, property `no_invalid_byte_sequence_is_read_as_an_app_id`, property `an_accepted_app_id_is_never_empty` |
| BP-38 | 2026-11-27: terminal authentication slept for 200 milliseconds instead of waiting for `pkttyagent` to close its notify descriptor. | gap: the live pkttyagent check is the only one.                                                                                                                 |

## KWin and the window layer

| ID    | Defect                                                                                                                                                  | Check                                                                                                             |
| ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| BP-39 | 2026-11-27: the KWin script's close report was fire-and-forget, so a full action queue could drop it and leave a closed app with window permission.     | table in `gate_script.test.mjs`; no Rust property.                                                                |
| BP-40 | 2026-11-27: an untrusted `RestoreWindow` flood could fill the shared action queue and make a lock fail.                                                 | table `the_action_queue_refuses_work_when_it_is_full`, `the_tray_keeps_a_reserve_when_bus_callers_fill_the_queue` |
| BP-41 | 2026-11-26: a failed journal write left an older valid journal, and a restart had no entry for the concealed windows, so an unlock left them invisible. | gap: the virtual KWin session is the only check.                                                                  |
| BP-42 | 2026-11-26: KWin's QJSEngine rejected the optional catch binding, so the generated script failed to parse and none of its D-Bus calls ran.              | Qt's qmlcachegen checks the template in `test.yml`. The opt-in virtual KWin test loads the generated script.      |
| BP-43 | 2026-11-26: the agent waited 1200 milliseconds for the script start report while the save fallback took about a second, then unloaded the script.       | table in the virtual KWin suite; the live session is the only real check.                                         |
| BP-44 | 2026-11-22: the agent accepted a window report from a stale generation.                                                                                 | table `a_report_above_the_expected_generation_is_ignored`                                                         |
| BP-45 | 2026-11-30: a tray restore could publish its older window state after a lock and show the locked app's notifications.                                   | property `only_the_latest_window_read_can_change_notifications` at the notification sync boundary.                |
| BP-46 | 2026-11-30: a tray restore that won the race dropped a refresh's newer protected-app list.                                                              | table `a_restore_that_wins_the_race_keeps_the_refresh_protected_apps` orders a refresh and a restore against a fake daemon. |
| BP-47 | 2026-11-29: a lock result dropped the Do Not Disturb reminder when a setting was missing or a write failed.                                             | table `the_dnd_hint_follows_a_lock_that_hid_something`                                                            |
| BP-57 | 2026-12-03: a lock result suggested Do Not Disturb when only some protected apps hid notifications, making their new notifications appear in history.   | table `mixed_notification_settings_report_partial_coverage`, `the_dnd_hint_follows_a_lock_that_hid_something`     |

## Settings and packaging

| ID    | Defect                                                                                                               | Check                                                |
| ----- | -------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- |
| BP-48 | 2026-11-22: a second restore-window request crashed the running settings process on the GTK main thread.             | gap: the live single-instance check is the only one. |
| BP-49 | 2026-11-27: an A to B to A app selection let the first app's older read replace the newer one.                       | gap: the vitest component test is the only check.    |
| BP-50 | 2026-11-27: a colour-scheme signal that arrived before the initial portal read was overwritten by that older answer. | gap: the vitest component test is the only check.    |
| BP-51 | 2026-11-29: the restore panel kept a window listed and showed no error when its restore failed.                      | gap: the vitest component test is the only check.    |
| BP-52 | 2026-11-23: the package postinstall discarded a failed D-Bus reload instead of warning.                              | gap: the fake-systemctl shell check is the only one. |

## Model findings

| ID    | Defect                                                                                                                | Check                                                                      |
| ----- | --------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------- |
| BP-53 | 2026-12-01: an authentication answer that arrived after the app left the policy registered the caller as an instance. | table `register_instance_refuses_an_app_outside_the_policy`, bounded model |

## New properties

The properties added for this register check the whole input space rather than
one reproduction:

- `a_recordable_value_survives_the_record` and
  `every_kconfig_boolean_spelling_is_recordable` cover every value the journal
  may hold, including the KConfig boolean spellings that used to break it.
- `an_escaped_group_name_cannot_enter_the_record` rejects every app id that
  contains KConfig group syntax.
- `a_restore_never_overwrites_a_value_the_user_changed` compares the restore
  plan with every combination of original value and current value.
- `the_tray_never_shows_safe_with_a_window_or_ticket` and
  `an_unconfirmed_tray_never_claims_the_password_is_required` cover every
  ticket and hidden-window count, and the unconfirmed read in both languages.
- `a_grant_hold_delays_only_a_non_drop` and
  `an_unconfirmed_read_does_not_break_a_grant_hold` cover the hold rules that
  prevent a color flash.
- `every_alias_names_one_unambiguous_claimant` generates arbitrary desktop
  entries and checks that every alias names exactly one claimant, that the
  class is not another app's id, and that a partial scan publishes nothing.
- `a_read_returns_exactly_what_fits` covers every content length around the
  byte limit.
- `no_invalid_byte_sequence_is_read_as_an_app_id` and
  `an_accepted_app_id_is_never_empty` cover the CLI grammar.

The remaining defects are live or integration checks. A property cannot see
the kernel, D-Bus, KWin, GTK, or the packaging scripts, so those rows above
stay gaps by design.
