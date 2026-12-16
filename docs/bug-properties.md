# Historical defects and their checks

This register keeps a concise account of failures that shaped current
behavior. The [coverage registry](../tests/coverage.tsv) maps each stable
defect ID to its test, source check, or manual gap. The dated
[verification log](testing.md#verification-log) records the runs and
evidence.

Visual-only changes such as spacing, color, and copy are omitted because
they have no input-independent rule. BP-05 is retained as history but marked
retired because the legacy full-restore journal path was removed.

## Notification backup

- **BP-01** 2026-11-30: an original KConfig boolean written as `1`, `Yes`, or another spelling made the whole backup record unreadable, so every notification switch was restored to Plasma's default.
- **BP-02** 2026-11-30: a refresh while an app stayed hidden turned a switch the user had edited back off without updating the record, so the restore brought back the older value.
- **BP-03** 2026-11-30: an app id with `[`, `]`, or `\` was concealed under a KConfig group the agent could not read back.
- **BP-04** 2026-11-29: a journal write followed by a crash or failed replace left the app recorded as concealed while its switches were still on.
- **BP-05** 2026-11-29: an interrupted reset could restore the wrong image or discard a user edit. Retired with removal of the legacy full-restore journal path.
- **BP-06** 2026-11-30: field undo restored the snapshot's older file mode instead of preserving the mode the file had when the user confirmed.
- **BP-07** 2026-11-29: a missing or corrupt snapshot blocked a field undo even when the private journal still named every original field.
- **BP-08** 2026-11-29: a corrupt private record was skipped instead of stopping file changes before the live file was touched.
- **BP-09** 2026-11-29: a symlinked or non-regular `plasmanotifyrc` was read and replaced.
- **BP-10** 2026-11-29: an abandoned Shisa KConfig lock blocked recovery after a crash.
- **BP-11** 2026-11-30: a file created while hiding was not originally present, and a full-file restore would have deleted it.

## Tray state

- **BP-12** 2026-11-28: restoring one of two hidden apps with a valid ticket left the ring blue instead of amber while the other app still had a ticket.
- **BP-13** 2026-11-25: the tooltip claimed the app-lock password was required when the daemon read had not answered.
- **BP-14** 2026-11-25: a ticket grant that brings a concealed window back flashed amber before the window report arrived.
- **BP-15** 2026-11-25: a hidden-window update cleared the old ticket count until the next poll, showing the unconfirmed color in between.
- **BP-16** 2026-11-25: a ticket read taken before a lock could land after a fresher read and restore an older color.
- **BP-17** 2026-11-25: the tray counted tickets only for concealed apps, so a launch ticket with no hidden window left the ring green.

## Desktop and Portable resolution

- **BP-18** 2026-11-28: a truncated applications scan could publish an ambiguous window alias, attributing one app's window to another.
- **BP-19** 2026-11-28: a missing applications directory was treated as a truncated scan, which disabled every alias on a system without optional Flatpak exports.
- **BP-20** 2026-11-28: a subtree below the three-level scan limit was skipped while the scan still reported complete.
- **BP-21** 2026-11-28: an absolute Portable target under `/usr/bin` skipped the app-private overlay and marked the host file instead.
- **BP-22** 2026-11-28: a renamed desktop entry could stop the wrong Portable controller because the sandbox id was taken from the desktop id.
- **BP-23** 2026-11-28: a `StartupWMClass` equal to another installed app's id was used as an alias, so one app's windows could be concealed under another's lock.
- **BP-24** 2026-11-27: a non-executable `PATH` entry shadowed a real program later in the path.
- **BP-25** 2026-11-26: a hard link to a shell or interpreter under an unrelated name passed the protected-path check.
- **BP-26** 2026-11-28: the window-alias cache could outlive a newly installed desktop entry and keep mapping its class to the old app.
- **BP-56** 2026-12-02: a Flatpak launcher that selected another branch, architecture, command, installation, or app path was marked at the default entry, so the mark could cover a binary the launcher does not run.
- **BP-58** 2026-12-03: Flatpak placed user deployments in a custom `XDG_DATA_HOME`, but Shisa searched only the default home directory for their exports and metadata.

## Files and configuration

- **BP-27** 2026-11-26: a file that reported size zero bypassed the byte limit, and the same reader serves policy, preferences, desktop metadata, the journal, and icons.
- **BP-28** 2026-11-26: a policy write above 1 MiB replaced the readable file before rejecting the new content.
- **BP-29** 2026-11-26: a hand-written app list over 64 protected paths silently exceeded the documented limit instead of failing the load.
- **BP-30** 2026-11-30: a failed configuration read or parse after an executable replacement left the new inode unmarked and runnable while the previous policy was published.
- **BP-31** 2026-11-28: a stale mark survived after a path started sharing another marked inode.

## Queues, authentication, and activity

- **BP-32** 2026-11-26: authentication queue limits applied after an event had already entered the root daemon's queue, so a burst could exceed them.
- **BP-33** 2026-11-26: a screen lock's settings authorization shared the launch ticket generation, so clearing tickets and invalidating settings could not be decided separately.
- **BP-34** 2026-11-26: an activity answer that arrived after its waiting row was evicted was not counted, so the totals lost the request.
- **BP-35** 2026-11-22: a settings change whose authorization answer crossed a lock could still commit.
- **BP-36** 2026-11-22: a pending launch's answer could commit after a lock because the generations were not recorded.
- **BP-60** 2026-12-12: a tray restore that a lock invalidated while it waited in the agent's queue still registered its unlock after the lock, so the daemon granted a ticket under the generation that lock created.

## Session and authentication liveness

- **BP-54** 2026-12-02: a timed-out polkit check freed its concurrency slot with its wait-table entry, so a stuck bus could grow the daemon's threads without bound.
- **BP-55** 2026-12-02: a failed logind session read was treated as a vanished session, so the remaining locked sessions could look like a complete lock and clear tickets.

## CLI and terminal authentication

- **BP-37** 2026-11-27: an empty or non-UTF-8 app id was read through a lossy string and could select an app or the global lock.
- **BP-38** 2026-11-27: terminal authentication slept for 200 milliseconds instead of waiting for `pkttyagent` to close its notify descriptor.

## KWin and the window layer

- **BP-39** 2026-11-27: the KWin script's close report was fire-and-forget, so a full action queue could drop it and leave a closed app with window permission.
- **BP-40** 2026-11-27: an untrusted `RestoreWindow` flood could fill the shared action queue and make a lock fail.
- **BP-41** 2026-11-26: a failed journal write left an older valid journal, and a restart had no entry for the concealed windows, so an unlock left them invisible.
- **BP-42** 2026-11-26: KWin's QJSEngine rejected the optional catch binding, so the generated script failed to parse and none of its D-Bus calls ran.
- **BP-43** 2026-11-26: the agent waited 1200 milliseconds for the script start report while the save fallback took about a second, then unloaded the script.
- **BP-44** 2026-11-22: the agent accepted a window report from a stale generation.
- **BP-45** 2026-11-30: a tray restore could publish its older window state after a lock and show the locked app's notifications.
- **BP-46** 2026-11-30: a tray restore that won the race dropped a refresh's newer protected-app list.
- **BP-47** 2026-11-29: a lock result dropped the Do Not Disturb reminder when a setting was missing or a write failed.
- **BP-57** 2026-12-03: a lock result suggested Do Not Disturb when only some protected apps hid notifications, making their new notifications appear in history.

## Settings and packaging

- **BP-48** 2026-11-22: a second restore-window request crashed the running settings process on the GTK main thread.
- **BP-49** 2026-11-27: an A to B to A app selection let the first app's older read replace the newer one.
- **BP-50** 2026-11-27: a colour-scheme signal that arrived before the initial portal read was overwritten by that older answer.
- **BP-51** 2026-11-29: the restore panel kept a window listed and showed no error when its restore failed.
- **BP-52** 2026-11-23: the package postinstall discarded a failed D-Bus reload instead of warning.

## Model findings

- **BP-53** 2026-12-01: an authentication answer that arrived after the app left the policy registered the caller as an instance.

- **BP-59** A settings error during the restore inventory refresh must not
  clear the pending confirmation or close the panel. The regression test
  is listed in the coverage registry.

## Remaining manual gaps

- **BP-35** Private-bus tests cover invalidated settings clients and deferred
  signal delivery, but do not hold an authorization answer across a lock.
- **BP-38** Still needs a live `pkttyagent` prompt.
- **BP-48** Still needs a second restore-window request against the running
  settings process to exercise session-bus activation and the GPUI event loop.
- **BP-52** The failed D-Bus reload warning was tested with a fake
  `systemctl`. A package upgrade where a running D-Bus refuses reload remains
  unverified.
