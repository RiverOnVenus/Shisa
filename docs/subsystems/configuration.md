# Configuration and interfaces

## Configuration

The daemon owns `/etc/shisa/users/<username>.toml`. The
[configuration types and parser tests](../../crates/shisa-core/src/config.rs)
define fields, defaults, limits, and a working example. Daemon writes
require a usable path, while a manually configured app with no paths
remains visible as an incomplete entry.

A bad read, parse, or account lookup preserves the last good policy and
re-marks its paths. A missing file means the account has no configuration.
On cold start a broken account has no previous policy, while other valid
accounts can still load. The daemon retries unsuccessful reads and marks
through [path revalidation](launch-gate.md#protected-path-resolution).

Policy contains private app and path information. The daemon rejects an
unsafe config directory and writes the new policy as root through
[`write_atomic`](../../crates/shisa-core/src/files.rs). A published file has
synced data and metadata. The parent directory is not synced, so the rename
can be lost on power failure. The same byte limit applies to reads and writes.

Notification fields are omitted when disabled. An older daemon that does
not recognize a saved field rejects the file. Downgrading with notification
hiding enabled therefore requires editing the file as well, since a cold
start has no last good policy to fall back to. The
[window layer](window-management.md#hiding-notifications) applies the modes.

`clear_clipboard_on_lock` is also omitted when false. Enabling it makes a
global `Lock` clear the current clipboard and Klipper history in the user's
session (see [Lock protected apps](window-management.md#lock-protected-apps-and-its-result)).

`grace_until_lock` (in `[global]` or per `[[apps]]`) and `unlock_all_on_auth`
(in `[global]`) are likewise omitted when false for downgrade compatibility.
When `grace_until_lock = true`, granted tickets do not expire on a timer and
remain valid until locked, changed, or restarted. An explicit per-app
`grace_seconds` overrides a global `grace_until_lock`. When
`unlock_all_on_auth = true`, authenticating one protected app also grants
tickets (without revealing hidden windows) to every other protected app whose
effective grace is non-zero. Both are returned in `GetGlobalConfig` and
`GetAppConfig` (`a{sv}` dictionaries) and updated through `SetOption`.

`disable_recent_files` is omitted when false. Enabling it makes the settings
window ask the agent to sync the user configuration after the authenticated
change. The agent sets `[RecentDocuments] UseRecent=false` in `kdeglobals`,
`[Plugin-org.kde.ActivityManager.Resources.Scoring] what-to-remember=2` in
`kactivitymanagerd-pluginsrc` (NoApplications),
`[Plugins] krunner_recentdocumentsEnabled=false` in `krunnerrc`, and
`[Settings] gtk-recent-files-enabled=false` in `gtk-3.0/settings.ini` and
`gtk-4.0/settings.ini` under `$XDG_CONFIG_HOME`. When `gsettings` and the
`org.gnome.desktop.privacy` schema are available it also sets
`remember-recent-files=false`, which GTK 3 on Wayland reads through GSettings
and GTK 4 reads through the settings portal; those sources override the
settings files. Before the first write it records each original value or
absence and a whole-file snapshot for the config files in
`$XDG_STATE_HOME/shisa/recent-files`, with a 0700 directory and 0600 checksummed
state. The GSettings original is stored in the same state without a file
snapshot. Turning the setting off restores fields that still hold Shisa's
values (`false` or `2`) and leaves later edits and unrelated settings. Existing
records and application-private lists stay. Changed KConfig files receive an
`org.kde.kconfig.notify.ConfigChanged` signal under their sanitized D-Bus path,
and a change to `kactivitymanagerd-pluginsrc` restarts
`plasma-kactivitymanagerd.service`.

### Interface language

`$XDG_CONFIG_HOME/shisa/ui.toml` belongs to the desktop user so changing
language needs no settings authorization. The
[locale reader](../../crates/shisa-core/src/i18n.rs) falls back to the session
locale if the choice is unavailable. It checks the opened file's owner and
type before reading, even when the daemon reads on behalf of the account.

The choice changes Shisa's text. Desktop entry names and polkit action
templates continue to follow the session locale. The restore window reads
the choice at open time. The tray can refresh it while running. D-Bus errors
carry stable `io.github.RiverOnVenus.Shisa.Error.*` names defined in
[`shisa_core::error`](../../crates/shisa-core/src/error.rs) alongside an
English diagnostic string, and clients map the structured error code directly
to Chinese or English text in [`shisa_core::i18n`](../../crates/shisa-core/src/i18n.rs).

### Settings interface

The [settings view](../../gui/shisa-settings/src/ui/app.rs) and
[component tests](../../gui/shisa-settings/src/ui/app/tests.rs) define the
controls, focus behavior, and search. Inactive coverage remains visible when
advanced controls are folded. Per-app and global settings load from
`GetAppConfig` and `GetGlobalConfig` and write through `SetOption`.

## System D-Bus

The shared [`Manager` proxy and structured types](../../crates/shisa-core/src/dbus.rs)
define the client contract. [`ManagerIface`](../../crates/shisad/src/bus/iface.rs)
defines the daemon's introspection data and scopes state to the caller's bus
credentials.

- `ListApps` exposes both configured and successfully marked paths (`AppStatus`)
  so a configured app with no effective coverage is distinguishable from an
  unprotected app.
- `GetGlobalConfig` returns the caller's global settings as an `a{sv}`
  dictionary (`GlobalConfigSnapshot`), including `grace_seconds`,
  `grace_until_lock`, `clear_on_screen_lock`, `prompt_timeout_seconds`,
  `unlock_all_on_auth`, `clear_clipboard_on_lock`, and `disable_recent_files`.
- `GetAppConfig(app_id)` returns the caller's effective per-app settings as an
  `a{sv}` dictionary (`AppConfigSnapshot`), including `grace_seconds`,
  `grace_until_lock`, `autostart`, `protected`, `relock_after_unfocus_seconds`,
  and `notification_hiding`.
- `GetAgentSnapshot` returns an atomic snapshot (`AgentSnapshot`) of
  `protected_apps`, `window_allowed`, `relock_seconds`, `notification_hiding`,
  `clear_clipboard_on_lock`, `disable_recent_files`, and
  `next_ticket_expiry_ms` under one policy lock.
- `SetOption(app_id, key, value)` changes one option through the same
  authentication as other settings. After changing `disable_recent_files`, the
  settings window asks the session agent to sync user files via
  `SyncRecentFiles` (or runs the shared locked library helper in-process when
  the agent is absent).
- `HasFolders` checks for a per-UID registry. `ListFolders` returns
  `FolderStatus` entries. `Folder` changes a registration or its lock state.
  The agent refreshes on `FoldersChanged`. [Folder registrations](folder-protection.md)
  live separately from the app policy in `/var/lib/shisa-folders`.
- A launch ticket cannot authorize settings. The settings window must
  register against the daemon instance it will call. A global or screen lock
  ends retained settings authorization. See
  [Authentication](authentication.md#policy-and-identity).
- `Lock` revokes both the launch ticket and window allowance. A global lock
  also emits `GlobalLocked` to the session agent, which reads
  `GetAgentSnapshot` and clears Klipper when `clear_clipboard_on_lock` is
  enabled. `Hide` keeps the ticket, and `Unhide` requires it. Changing a grace
  period drops the ticket while preserving the window allowance.
- The CLI's local resolver fallback is reserved for an absent service.
  A timeout or permission error keeps the daemon error path. A lock timeout
  must avoid a second window check or notification.

### Diagnostics

[`LaunchDecision`, `LaunchHistory`, and `DaemonDiagnostics`](../../crates/shisa-core/src/dbus.rs)
define the fields and zero sentinels. The activity history is per caller and
lives in memory. Diagnostics uses wall-clock timestamps, while the
authorization wait uses a monotonic deadline.

The password readiness flag reports whether the account hash is set. It
cannot verify PAM and reports ready if shadow cannot be read. The daemon
returns only the flag. A healthy daemon and a missing session agent are
separate results, because the daemon can gate launches without the tray or
window layer. Package upgrades can also leave a running daemon older than
the settings app until it restarts.

## Session D-Bus

[`WindowService`](../../crates/shisa-agent/src/window/service.rs) defines the
agent's service. Window reports, journal writes, and activation restores
from the script are accepted only from the current KWin bus owner. A
restore acknowledgment means the request is queued or already pending.
See [Window management](window-management.md) for its completion contract.

## CLI

`shisa --help` and [the user guide](../../README.md#command-line-usage)
list commands. `shisa lock` with no app ID selects all apps and registered
folders. `shisa folder list` reports individual folder states. An empty
explicit argument is a usage error. `status` tells the caller if their
policy could not be read, since the same empty app list can also mean
protection has yet to be configured.

[`shisa report`](../../crates/shisa-cli/src/report.rs) uses the caller's
existing permissions. It distinguishes missing checks or logs from empty
results, and recent launch decisions are lost when the daemon restarts.
It writes a new 0600 file and refuses to replace an existing destination.
[Redaction](../../crates/shisa-cli/src/report/redact.rs) masks account and
host details while keeping app IDs and timestamps for troubleshooting.
The user reviews the full report before sharing it.

### File undo

The settings **Undo changes** action first obtains daemon authorization to
disable notification hiding and recent-files recording, then invokes
`UndoFileChanges("")` on the session agent's `Window` service (which delegates
to every registered file-modifying module in
[Privacy modules](privacy-modules.md)). When the session agent is absent,
`shisa-settings` runs the same locked
[`shisa_core::notifications`](../../crates/shisa-core/src/notifications.rs)
and [`shisa_core::recent_files`](../../crates/shisa-core/src/recent_files.rs)
routines in-process as the desktop user instead of spawning a subprocess.
This also works when there are no saved fields or the session agent is
stopped. See [Undoing file changes](window-management.md#undoing-file-changes)
for conditional recovery.

## Verification

[Private-bus tests](../../crates/shisad/tests/bus.rs) exercise caller scoping,
configuration operations, and lock notifications. The
[manual checks](../quality-plan.md) cover ownership and installed-service
behavior, including the live report.
