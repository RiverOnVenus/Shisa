# Configuration and interfaces

## Configuration

Each user has a root-owned configuration file at `/etc/shisa/users/<username>.toml`. The account name must be a single path component. A name that is empty, `.`, `..`, or contains a slash is refused instead of being joined into the path.

```toml
[global]
grace_seconds = 300
clear_on_screen_lock = true
prompt_timeout_seconds = 60

[[apps]]
id = "firefox-nightly"
paths = ["/usr/lib/firefox-nightly/firefox"]
grace_seconds = 600
autostart = "prompt"
relock_after_unfocus_seconds = 0   # 0 disables hiding, 1 means immediate
hide_notifications = true          # With windows: hide while the windows are hidden
# mute_notifications = true        # Always: hide even while the windows are visible
```

The [launch gate resolver](launch-gate.md#protected-path-resolution) fills in `paths`. App IDs omit the `.desktop` suffix in the config, D-Bus API, and CLI.

`hide_notifications` and `mute_notifications` default to false and are written only when true. The settings page treats them as one three-mode choice: both false is Off, `hide_notifications` alone is With windows, and `mute_notifications` alone is Always. A hand-edited file with both true is read as Always. The policy parser refuses unknown fields, so a file that never turned either option on stays readable by an older shisad, while a file with either on is refused by one and keeps the previous policy, as any unreadable file does. A refusal at startup leaves the previous policy empty, so every app is unprotected until the file is edited or a shisad that knows the fields is installed. Install a downgrade over a file that uses either option only together with an edit of that file. The session agent applies the modes, see [Window management](window-management.md#hiding-notifications).

`grace_seconds` is capped at 31,536,000 (one year) to keep expiry arithmetic bounded. `prompt_timeout_seconds` must be between 5 and 85. An app may have at most 64 paths. `SetProtected` and `SetOption` require at least one usable path, while a manually written empty path list stays listed as an incomplete entry that covers nothing. `SetOption` rejects out-of-range values before prompting. When loading a file edited by root, shisad clamps the grace period and wait limit. A policy file is limited to 1 MiB for both reads and writes, so a settings change cannot replace a readable policy with a file that the daemon will refuse on its next reload. Use `SetProtected` to remove protection entirely.

A reload is fail-closed on configuration errors. If the config directory or an entry cannot be read, a user's file cannot be read or parsed, or an account name cannot be resolved, shisad keeps the last good policy and re-marks its usable paths. A successful refresh covers the current inode, including after an application is replaced. If adding a mark fails and the path still resolves to a previously marked inode, the existing mark stays in the policy. The diagnostics record the time of the last configuration failure. The next 30-second revalidation tries again. Repeated failures back off to half an hour, and repairing the file restores the configured policy without a signal. A missing file is the only case that means the user has no configuration yet. Account lookups retry an undersized NSS buffer from 16 KiB up to 1 MiB. The journal distinguishes a missing account from an NSS error. On cold start an unresolved account has no previous policy to enforce. Other accounts load and the daemon retries failed configurations with its existing backoff.

A settings write is fail-closed too. shisad refuses a config directory that is not root's or that group or others can write, removes a stale temp file, and creates the new one without following a symlink. The directory is kept at 0700, the result is written as 0600, and it is renamed into place. The package's install script tightens the directory and files of an earlier installation, because the files list the apps and paths each user protects.

The daemon's reload thread serializes policy changes. It uses [`shisa_core::files::write_atomic`](../../crates/shisa-core/src/files.rs) with `SyncFile` so a published policy has synced data and metadata. An empty policy would otherwise parse as no protection. A failed write preserves the destination and attempts to clean up its temporary file. The rename is atomic during normal operation. The parent directory is not synced, so the rename itself is not guaranteed to survive power loss.

### Interface language

The settings window, restore window, tray menu and notifications, and `shisa` commands share one per-user choice. It lives in a user-writable file, apart from the root-owned policy file, because changing it must not need polkit authorization:

```toml
# $XDG_CONFIG_HOME/shisa/ui.toml, usually ~/.config/shisa/ui.toml
language = "zh-CN"   # or "en"
```

Without a saved choice, the programs read `LC_ALL`, then `LC_MESSAGES`, then `LANG`. A `zh` locale selects Simplified Chinese and every other locale English. A missing, unreadable or malformed file falls back to the locale rather than failing. The daemon reads this user-writable file while it represents the account, so the read accepts only a small regular file, opens it without blocking on a FIFO, caps it at 64 KiB, and requires the opened file to belong to the account.

The settings window writes the file from the General page's language selector. The tray re-reads it every two seconds, so its menu, tooltip and notifications follow a change without a restart. The restore window reads it when it opens. Desktop files' `Name[locale]` still follow the session locale: the choice changes Shisa's own text, not application names.

Language saves use the same `SyncFile` replacement with a 0600 file. Each save has its own temporary name, so concurrent saves publish complete values and the last successful rename determines the saved language.

The daemon keeps D-Bus error strings in English so the bus contract and the debug log stay stable. The settings shell and the CLI translate the known ones for the Chinese interface (`shisa_core::i18n::error_text`). Resolution notes from `ResolveApp` are formatted in the caller's saved language because they are content rather than error codes. The `.policy` file carries both languages through `xml:lang`, and polkit selects the action text by the session locale. The detail that names the target of a global settings change uses the saved choice instead.

### Settings interface

The settings window keeps four text sizes as `--text-*` tokens at 11, 12, 13, and 14px, and control spacing on the 4px grid. The sidebar brand repeats the app tile's vermilion keyhole: the ring stays the text color and the keyhole takes `--brand`, so the mark keeps the tile's two-part reading without borrowing a tray state color. The dark theme lifts that vermilion from `#b4462e` to `#d9765a`, because the light value reaches only 3.19:1 on `--bg` and would grey out at 16px. The keyhole fills its 16px grid so the mark matches the visual weight of the app icons in the list beside it.

The app page keeps the protection switch, grace period, focus-loss delay and notification mode control in the main list. A small help symbol appears beside Focus loss only while focus-loss hiding is on, and beside Notification hiding only while its mode is not Off. The mode control appears when `NotificationHiding` answers and offers Off, With windows, and Always. One collapsed row contains the advanced controls, launch paths and coverage notes. Each configured path appears once with its edit control and marking state. Inactive or missing coverage remains visible in the app header.

General explains the screen-lock switch's effect on open windows inline. The authentication timeout uses the same help symbol for lockout behavior and the recovery command. Hover shows a temporary preview. Clicking or using the keyboard opens it until the user clicks away, presses Escape, or leaves the page. Only one help popup can be visible at a time. Settings search opens the timeout rules when their text matches and still opens matching diagnostic details. Both dictionaries use the same key set.

The [**File changes** card](../../gui/shisa-settings/src/FileChanges.svelte) lists each feature with its user file path beneath the name. The header keeps the shared help symbol beside the title and the **Undo changes** action at the trailing edge. Help summarizes what undo does even when the action is disabled. For notification hiding, the card displays the path resolved by `shisa-agent notifications status --format=toml` and shows the app count separately when saved fields are present. It falls back to `$XDG_CONFIG_HOME/plasmanotifyrc` if status does not supply a path. The confirmation describes the affected feature. Undo currently turns off notification hiding and muting and restores its remaining fields in the current file. This operation requires shisad for policy authorization and works with the session agent stopped.

The restore panel's empty state ranks opening settings above locking with a bordered chip and a plain button, keeps its heading on the 14px title token, and keeps the lock label the same length as the open label so the bordered button stays the wider element. Both windows' title bars draw every control as the same bare 26px button, and the close keeps only the 8px separation that marks it as the window control.

## System D-Bus

The service is `io.github.RiverOnVenus.Shisa`, at `/io/github/RiverOnVenus/Shisa/Manager`. It derives the caller's identity from bus connection credentials and scopes state and settings to that user.

```text
ListApps() -> a(sbasas)              # app ID, ticket present, configured paths, marked paths
ListInstalled() -> a(sss)            # app ID, display name, icon name
AppConfig(app_id: s) -> (tbbt)        # grace period, allow autostart, protected, focus-loss delay
GlobalConfig() -> (tbt)              # grace period, clear on screen lock, prompt timeout
SettingsGeneration() -> t            # invalidates retained settings authorization
ResolveApp(app_id: s) -> (asas)      # derived paths and coverage notes, read-only
SetProtected(app_id: s, on: b) -> ()
SetOption(app_id: s, key: s, value: v) -> ()
Lock(app_id: s) -> ()                # empty ID drops every ticket and window permission
Hide(app_id: s) -> ()                # hide one app's windows and keep its ticket
Unhide(app_id: s) -> b               # show them again while the ticket is valid
Unlock(app_id: s) -> ()              # authorize an unlock for a protected app
RegisterAgent() -> ()                # subscribe to state notifications as the session agent
RegisterSettings() -> ()             # register the settings window for the lock signal
WindowStates() -> as                # apps with window allowance
RelockSeconds() -> a(st)             # focus-loss delays, omitting disabled apps
NotificationHiding() -> a(sb)        # app ID and whether hiding ignores window visibility
DisableNotificationHiding() -> ()    # clear every notification mode for the caller
signal StateChanged(app_id: s, unlocked: b)
signal LaunchRefused(app_id: s)
signal SessionUnlocked()
signal SettingsLocked()
RecentLaunches() -> (a(txsisxx)ttt)
Diagnostics() -> (sxxxttsbx)
```

`ListApps` returns both configured and last successfully marked paths. An unavailable path appears only in the configured list. Settings and `shisa status` identify it as inactive. `GlobalConfig` falls back to a 300-second grace period, clearing on screen lock, and a 60-second prompt timeout.

`SetProtected`, `SetOption`, and `Unlock` authorize the caller's unique name through polkit. Each settings change is checked even if a launch ticket exists, but polkit's retained `auth_admin_keep` decision can answer a later change from the same window without a prompt. The settings window calls `RegisterSettings` and keeps one system-bus connection, so a global lock or a screen lock can send it `SettingsLocked` and end that decision by exiting (see [Authentication](authentication.md#policy-and-identity)). Registration is bounded and never evicts a live window. The settings window waits for a successful registration before allowing changes. An empty app ID in `SetOption` selects a global option. `autostart`, `paths`, `relock_after_unfocus_seconds`, and `notification_hiding` apply only to an app, and `clear_on_screen_lock` and `prompt_timeout_seconds` only to the global settings. `notification_hiding` takes `off`, `with_windows`, or `always` and writes both stored flags in one policy change. With windows sets `hide_notifications`, Always sets `mute_notifications`, and Off clears both. Changing an app's grace period drops its current ticket and preserves its window allowance. The first successful settings change creates the user's file as root with mode 0600 when needed, under the root-only directory. `Lock`, `Hide`, and `Unhide` require no authentication.

`Lock` drops both the ticket and the window permission. `Hide` drops only the window permission, so the focus-loss timer conceals a window without ending its grace period. `Unhide` restores the permission and returns true only while the app still holds a valid ticket. A false result means the caller has to authenticate through `Unlock` first. A manual lock always clears the ticket, and a screen lock clears it when `clear_on_screen_lock` is enabled, so both defeat `Unhide`. Among `Lock`, `Hide`, and `Unhide`, only `Lock` accepts an empty app ID.

`StateChanged` is sent to the user's registered agent after settings changes, ticket issue, `Lock`, `Hide`, a ticket- or autostart-covered launch that restores window allowance, screen-lock revocation, consumption of a one-use ticket, or ticket expiry. `LaunchRefused` is sent to the same agent after a held launch is denied, cancelled, times out, fails, or is revoked by a lock, but not while the app still has a live instance. The agent uses it to stop a Portable sandbox left behind by the refused exec (see [Launch gating](launch-gate.md#coverage-limits)). The agent resolves the sandbox id from the desktop entry and its selected Portable config, because a renamed entry can select another `metadata.appID`. A missing agent leaves that cleanup to the user. `Unhide` does not send it: the caller applies the restored window state itself or asks the session agent to do so. `SessionUnlocked` signals the agent to refresh window handling on session unlock. `SettingsLocked` is sent to registered settings windows after a global `Lock` or when every graphical session of the user locks. It asks them to exit so polkit's process-keyed settings authorization cannot outlive the lock. `WindowStates` reports window allowance independently from launch tickets. `RelockSeconds` reports the configured focus-loss delays. `NotificationHiding` lists the apps whose notifications are hidden, each with `true` when the hiding ignores window visibility. It is a separate method because it returns a list. `DisableNotificationHiding` clears both modes for the caller.

The CLI uses [`shisa_core::dbus::service_absent`](../../crates/shisa-core/src/dbus.rs) to recognize `ServiceUnknown` and `NameHasNoOwner`. A missing service is the only fallback: the local `ResolveApp` scan runs when shisad is not on the bus. A method the service does not implement, a timeout, or a permission error keeps its normal error path. In particular a lock timeout must avoid a second window check and notification.

### Diagnostics

`RecentLaunches` returns the caller's most recent 64 events in chronological order and counts accumulated since daemon startup. Each event contains an ID, Unix timestamp in milliseconds, app ID, PID, outcome, wait deadline, and answer time. A zero deadline means there is no wait. A zero answer time means the request is waiting. The direct-allow outcomes are `ticket`, `instance`, `autostart`, and `selfexec`. A pending `asked` entry changes to `granted`, `timeout`, `cancelled`, `failed`, `revoked`, or `denied` when the check ends. `revoked` means a lock started after the request and the held launch was denied. See [Authentication](authentication.md#completion-and-cancellation) for outcome semantics. Restart clears the records and counts.

`Diagnostics` returns the version, start time, last reload, last incomplete mark operation, app count, mark count, config path, password readiness, and the last configuration read or parse failure. Times are Unix milliseconds and zero means the event has not occurred. A complete reload resets the mark-failure timestamp, and a load that reads every configuration file resets the configuration-failure timestamp. Counts and the config path are for the caller, even if the config has yet to be created.

Launch activity and diagnostics read wall-clock Unix milliseconds from the daemon's [`clock::now_ms`](../../crates/shisad/src/clock.rs). It truncates fractions of a millisecond and returns zero if the clock is before the epoch. Authorization timeouts still use a monotonic deadline. The private-bus `interface_and_settings_changes` test checks the timestamp units and zero sentinels exposed by both methods.

The password readiness flag reads `/etc/shadow` and returns only whether the `shisa-lock` entry is set. The file's contents never reach the caller. It reports ready if the file cannot be read. Settings uses the flag to show a setup hint, and the hint's Check again button re-reads diagnostics so setting the password does not require reopening the window. Both diagnostic methods are read-only and require no polkit prompt.

Settings compares the daemon's reported version with its own and shows a notice when they differ, because an upgraded package keeps the old shisad running until its service restarts. The sidebar also checks the session bus for `io.github.RiverOnVenus.Shisa.Window`, the name `shisa-agent` serves. It shows one health line that covers the services and the setup problems that make authentication fail: healthy when both answer and authentication can work, a warning for a failing service, a missing app-lock password, or a version mismatch, and a failure when both services are down. The tooltip carries the two-service breakdown, the remedy, and the password or version hint. A missing agent is not a daemon error: the daemon can be healthy while the tray and window layer are unavailable. On General, one collapsed Diagnostics row contains the recent-launch entry, daemon version, uptime, marking counts and config path. Marking and configuration failures appear in the summary even while it is closed, because the sidebar health line does not carry those results. The password and version notices appear on the General page only. On every other page the health line carries the warning.

## Session D-Bus

The agent serves `io.github.RiverOnVenus.Shisa.Window` at `/io/github/RiverOnVenus/Shisa/Window`. `WindowEvent(app_id: s, pid: s, event: s) -> b` takes a decimal PID string and accepts `focused` and `unfocused` events for relock timers, and `closed` when a protected app loses its last window. A `closed` event makes the agent call `Hide`, which drops the app's window permission and keeps its ticket. The pid is empty for `closed`. The interface also provides `WindowState`, `HiddenApps`, `RestoreWindow`, `RestoreActivatedWindow`, `WindowsChecked`, `HiddenWindows`, `VerifyLockReport`, and `SaveWindowSnapshots`. `HiddenWindows(generation: s, sequence: s, counts: s) -> b` reports the concealed inventory and says whether the action queue accepted it. `VerifyLockReport` returns one call's result: a status that is confirmed, partial, unconfirmed, or no window layer, the script generation, the matched and concealed counts, and the app ids whose windows stayed visible. `SaveWindowSnapshots(generation: s, sequence: s, snapshots: s) -> b` stores the window-original journal before a hide. Only the current script generation and a newer sequence may replace it, and the text is capped at 1 MiB. `WindowsChecked` carries the generation, the matched and concealed totals, and the apps that still have a visible window. `WindowEvent`, `WindowsChecked`, `HiddenWindows`, `RestoreActivatedWindow`, and `SaveWindowSnapshots` are accepted only from the current owner of `org.kde.KWin`. `RestoreWindow(app: s)` queues a restore from the panel and `RestoreActivatedWindow(app: s)` queues one from the KWin script. Both may authenticate and acknowledge queue admission or an existing pending restore for that app. See [Window management](window-management.md) for the acknowledgement and restoration contracts.

## CLI

```sh
shisa --help
shisa status
shisa doctor
shisa report [-o <path>]
shisa lock [<app-id>]
shisa unlock <app-id>
shisa protect <app-id>
shisa unprotect <app-id>
shisa resolve <app-id>
```

The CLI and settings share the daemon's policy operations. The tray and CLI share the lock contract. The tray can show the measured window result, while the CLI reports daemon success and prints the window result the session agent reports when available. For terminal authentication, `shisa unlock` can start `pkttyagent`. The `resolve` command is read-only and reports derived paths and coverage notes. `--help` and `-h` print the command list and the app-id format to stdout and exit 0. An unknown command prints the same list to stderr and exits 2. `status` names each protected app as authorized or locked, marks paths that are not in effect, and points to `shisa protect` or the settings window when the user has no protected apps. When the caller's own configuration could not be read or parsed and the account has no apps, it says the file could not be read and points at the daemon's log and the settings diagnostics instead. The two cases look the same over the bus, and the hint to add protection would send the user to fix a setting that is already in the file. The daemon reports this per account, so another account's unreadable file does not change what this caller is told. A load that could not read the config directory at all is reported to every caller, because none of them has a policy. `doctor` runs the settings window's health checks from a terminal: whether shisad answers `Diagnostics`, whether its version matches the CLI, whether the app-lock password is set, whether the caller's configuration or the last reload's marks failed, and whether `shisa-agent` owns its session bus name. Each problem line ends with the fix the settings window suggests. A missing `kwriteconfig6` is printed as a note, because only notification hiding needs it. It exits 0 when every check passes and 1 otherwise, including when the session bus could not be asked, because an unanswered check proves nothing. The password check is the daemon's flag that a hash is set. It does not prove that PAM accepts the password, and the CLI does not read the credential files. Every call has a five-second timeout. Code: [doctor.rs](../../crates/shisa-cli/src/doctor.rs), `report`. `protect` reads the app back with `ListApps` after the daemon saves the change and names configured paths that are not marked. It exits 1 when no path is in effect and 0 with a warning when only some are. Output follows the interface language above. The public text says authorization, while tickets remain the internal term for the same time-limited permission.

All commands that take an app ID reject empty or invalid UTF-8 arguments with usage status 2. Only `shisa lock` with no argument selects all apps. Failed policy writes report the daemon error.

[`shisa report`](../../crates/shisa-cli/src/report.rs) collects the CLI, daemon, and package versions, KWin and Plasma versions, session type, `doctor` output, and up to 500 journal entries per Shisa service from the current boot. The package query uses `ID` or `ID_LIKE` from `os-release` and tries all three supported package managers if the distribution is unknown. The report notes unavailable checks or logs. When the system journal cannot be read, the CLI prints a command the user can run manually with sudo. Collection uses the caller's existing permissions.

The report ends with the caller's `RecentLaunches` snapshot from shisad. It keeps chronological order and prints only the local time, app ID and daemon outcome for each event. An empty history and an unavailable D-Bus method produce different messages. Run the command soon after reproducing a launch problem because the daemon keeps up to 64 events in memory and loses them on restart.

[`redact_line`](../../crates/shisa-cli/src/report/redact.rs) masks account names, UIDs, home paths, and journal hostnames before writing. It keeps app IDs and journal timestamps for troubleshooting. The report starts with a reminder to review the full file before posting it. By default it creates `./shisa-report-<YYYYmmdd-HHMMSS>.txt` in local time, and `-o` supplies another path. Both forms create a new 0600 file and refuse an existing destination. A report with missing checks or an unhealthy `doctor` still exits 0 if it was written.

### File undo

```sh
shisa-agent notifications status [--format=toml]
shisa-agent notifications reset --apply
```

`status` reports saved application IDs, whether the first backup can be read and verified, and `undo_pending` for an outstanding journal or backup retirement. `reset --apply` requires notification hiding to be off, conditionally restores the saved fields, and retires the backup.

The agent takes no argument other than `notifications`. An unknown first argument prints the usage and exits before the agent opens the session bus, so a mistyped command cannot start a second tray that owns the window bus name.

The settings shell's `undo_file_changes` command coordinates feature-specific undo. Notifications call `DisableNotificationHiding` through the existing settings authorization, then `reset --apply` as the desktop user. The settings page also offers undo when the policy enables notification hiding and there are no saved fields yet. Future features that edit files the user already owns should join this entry point with their own field capture and recovery. See [Window management](window-management.md#undoing-file-changes).

## Verification

See [Tests and verification](../testing.md) for configuration changes and D-Bus permission coverage.

The report's CLI tests cover argument parsing, distribution selection, redaction of journal and diagnostic lines, and how launch decisions and missing history appear. The live report check in the [quality plan](../quality-plan.md#when-to-run-what) covers the installed services and file permissions.

Reading, writing, and the D-Bus permission boundary are covered by the daemon and bus tests and by the sudo settings script, which asserts the 0600 file owned by root, the 0700 directory, that a ticket does not approve a waiting change, and the `SetOption` rules. The release package check runs the same suite. Frontend tests cover folds, conditional help symbols, search, the single-open rule, outside dismissal, and Escape. The bundle also passed an offscreen WebKitGTK check with simulated daemon responses at the minimum window size, and the installed Wayland window's hover help was confirmed. Still open: click pinning and dismissal in the installed package, a real Fedora or Debian installation, and the tray language change.
