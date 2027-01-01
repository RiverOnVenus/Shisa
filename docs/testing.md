# Tests and verification

## Coverage matrix

- [Test workflow](../.github/workflows/test.yml) runs the Rust workspace tests,
  including the GPUI settings tests, and checks KWin scripts, repository metadata
  and test registration.
- [Coverage registry](../tests/coverage.tsv) maps policy and regression IDs
  to checks and distinguishes live gaps from test coverage.
- [Quality workflow](../.github/workflows/quality.yml) runs model checking and
  refinement. [Manual checks](quality-plan.md) cover paths requiring a desktop,
  privileged test session, dedicated performance host, or release package.

### Known gaps

These are the checks the matrix does not cover. A green cell is not a full verification of the mechanism.

- **Installed folder protection.** An Arch Plasma 6.8.4 Wayland session on 2026-12-25 verified the installed `0.1.16-1.1` worktree helper under systemd, the Dolphin menu, real KDE polkit prompts, unlock and global relock, screen-lock relocking, and automatic relocking across a host reboot. The isolated mount test passed on Btrfs and XFS locally. ext4, F2FS, and Fedora and Debian live sessions still need coverage.
- **Playback muting.** An Arch Plasma 6.8.4 Wayland session with PipeWire 1.6.12 on 2026-12-25 verified live muting on lock, restoration on unlock, and preserving a stream that was already muted before locking. Native PulseAudio fallback (`pactl` and `module-stream-restore` skipping) and `SHISA_PAUSE_MEDIA=1` MPRIS pausing still need live desktop verification (see [Hiding playback](subsystems/window-management.md#hiding-playback)).
- **No real machine without KWin.** The CLI, agent, and settings tests cover the result for a desktop without KWin's scripting interface. The live result that says there is no window layer has not been seen.
- **Canceled Portable launch.** After a canceled WeChat authentication, Portable kept its controller and bwrap children alive with no `/opt/wechat/wechat` process. A retry would connect to that empty sandbox and not exec the target again, so Shisa would see no new event. The daemon now sends `LaunchRefused` to the agent, which calls `top.kimiblock.Portable.Controller.Stop`. The daemon signal path has a private-bus test, the agent's body decoding has a unit test, and a private session-bus test serves a fake controller and verifies the `Stop` call. The live run confirmed the end-to-end cleanup on 0.1.13-1.1 on 2026-12-04. The full path still has no automated test, and a missing agent leaves the sandbox for the user to stop.
- **Portable inside the sandbox.** The resolver tests and a run against the installed Portable configs cover target selection. The absolute target was exercised live through WeChat. An isolated read-only overlay placed the app-private `bin` layer above the host `/usr/bin` and matched the fanotify event to the registered file identity. A temporary app on the real Portable user service also reached the protected private-layer executable and was denied or run according to the authentication result. The latest installed chat apps were left for live verification. No live window has reported a short app_id that the window alias must translate.
- **Live portal and application dialogs.** The live check opened a real portal file dialog and verified that it stays visible while its caller is locked. Selecting a file in the portal dialog was exercised on 2026-12-04. A save dialog and a same-process application dialog on a live session were not exercised.
- **PAM and `faillock`.** The privileged scripts use `tests/fake-polkit`. The installed package's real KDE agent, `pkttyagent`, and `pam_faillock` were exercised on 2026-11-30. A wrong password was not re-run on the 0.1.13-1.1 worktree package. The settings page's `sudo faillock --user shisa-lock --reset` command has not been run from that page.
- **Fedora and Debian on a real KDE session.** Both packages are built in CI and their payloads were inspected, but neither has been installed on a real KDE session. Fedora SELinux denials from `fanotify_init`, `fanotify_mark`, `/proc/<pid>/exe`, or `/etc/shadow` have not been checked with `ausearch -m avc -ts recent`.
- **The sudo scripts are not in CI.** `tests/gate.sh`, `tests/auth.sh`, `tests/settings.sh`, and `tests/portable-gate.sh` need sudo and a real session. `portable-gate.sh` also needs Portable 20.2 installed and passwordless `sudo -n`.
- **Two apps with one display name.** `duplicate_restore_names_show_ids_in_stable_order` checks both ID rows across refreshes. No live check has two installed apps with the same display name.
- **Tray state colors.** All four states were exercised live on the 0.1.13-1.1 worktree package on 2026-12-04: green with nothing concealed, blue with a concealed window, amber with a ticket, and red with shisad stopped. The offline and recovered icon names were read from StatusNotifierItem. Light and dark rendering at 16x16 and 22x22 still relies on the installed themes, and the launcher mark has no live check yet.
- **Unidentifiable exec denial.** `shisad` denies an event whose file descriptor cannot be inspected. No test seam reaches that branch.
- **`StateChanged` after a ticket-covered launch.** The policy decision is tested. The daemon's signal after that launch is not.
- **Settings language selector.** [`ui_watch.rs`](../crates/shisa-agent/src/ui_watch.rs) watches `$XDG_CONFIG_HOME/shisa` (or `$XDG_CONFIG_HOME` until the `shisa` directory exists) with Linux `inotify`, falling back to a 10-second check only if `inotify` cannot initialize, and `inotify_detects_atomic_rename_even_when_shisa_dir_starts_absent` verifies atomic renames of `ui.toml`. The 2026-12-04 live click verified the older two-second polling loop (and regenerated screenshots for both languages, the English one with a temporary `XDG_CONFIG_HOME` that did not touch the saved choice). Live desktop confirmation of the `inotify` tray menu update is still pending.
- **Live settings clicks.** The GPUI tests exercise pointer and keyboard input against a mock backend. An Arch Plasma 6.8.4 Wayland session on 2026-12-25 verified live pointer clicks, real Chinese input-method entry, system polkit cancel and approve flows, and single-instance reactivation on the installed `0.1.16-1.1` worktree package. Fedora and Debian live sessions remain unverified.
- **Tray menu changes.** The new Restore windows item and the disabled lock labels are covered by `shisa-agent` tests. The live right-click menu was opened on 2026-12-04 and held the three expected items with the lock action enabled. A disabled lock label was not exercised live.
- **Tray ticket poll.** `a_ticket_poll_counts_hidden_and_total_tickets` covers the decision table, and `exact_ticket_expiry_and_relock_timers_wake_without_polling` verifies that [`CoordinatorState`](../crates/shisa-agent/src/coordinator.rs) schedules an exact wakeup from `AgentSnapshot.next_ticket_expiry_ms` (with a 50 ms margin) backed by `StateChanged` signals, a 2-second retry while unconfirmed, a 5-second fallback when `next_ticket_expiry_ms == 0`, and a 10-second fallback while windows are hidden or tickets remain active. No automated test runs this scheduler end-to-end against a live agent, and the live tooltip's unconfirmed branch was not exercised.
- **Package postinstall D-Bus reload.** The warning branch was exercised with a fake `systemctl`. A real upgrade where an active bus refuses a reload was not run.
- **Notification hiding.** Removing the package leaves user files alone. Use **Undo changes** in Extensions before uninstalling. Fedora's `kf6-kconfig` and Debian 13's `libkf6config-bin` provide the editor. The package hooks and live desktop behavior still need verification on Fedora and Debian. The Arch Plasma session confirmed live `ShowInHistory` filtering, all three notification modes, and Undo changes on 2026-12-04.
- **Restore close timing.** `restore_closes_only_after_confirming_the_last_window` checks the confirmation and the 560 ms close using a simulated clock. Live timing still needs verification.
- **Recent files and locations.** Config patching, journal, restore, conflict handling, and the settings controls are covered by unit tests. A live Plasma 6.8.4 session on 2026-12-19 verified the effective fields, KRecentDocument, ActivityManager recording, KIO recent files and locations, and GTK 3 and GTK 4 settings under Wayland and X11. KRunner's recent-documents UI and Fedora and Debian checks have not been exercised live.

## Simulating an app's notification

A live check of notification hiding does not need the app to send anything. Plasma matches a notification to its app through the `desktop-entry` hint, so `notify-send` can deliver one as any installed app:

```sh
notify-send -h string:desktop-entry:com.tencent.wechat -a WeChat -t 0 "标题" "内容"
```

- The id is the desktop entry id without the `.desktop` suffix, the same id the policy file uses. `shisa status` and `ListApps` print it.
- `-t 0` keeps the popup until it is dismissed, which leaves time to look at the screen.
- One call covers the three switches at once, because popups, the history, and badges all read the same group. Check the popup on screen and the entry in the notification applet.
- To check the three modes, set the app to **With windows**, **Always**, and **Off** in Settings and send the same notification each time. With windows hides only while the window is hidden, Always hides while the window is visible, and Off shows it. Check the popup and the history applet.
- Plasma trusts the hint, so the check also fails loudly in the useful direction: a notification sent with the id of an app that has the option off pops up, which shows the popup channel is working and the hidden one is not just a silent desktop.
- `shisa-agent notifications status` shows whether the agent has saved fields and the original file backup. Reading the app's group with `awk '/^\[Applications\]\[<id>\]$/{show=1; next} show && /^\[/{exit} show' ~/.config/plasmanotifyrc` records the three switch transitions of a lock or restore. Do not stop the range at a blank line, because KConfig keeps the keys after a blank line in the same group.
- A missing, unknown, or wrong id leaves the switches untouched, so such a notification always shows. Use it as a control when a hidden notification also fails to appear.

## Verification log

Dated build and live verification records are archived in [Verification log](verification-log.md).

## Running the checks

### Rust and the settings app

```sh
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets
cargo test -p shisa-settings --locked
node --test crates/shisa-agent/tests/*.test.mjs
cargo build --release --locked -p shisa-settings
```

The workspace includes the settings app. Its GPUI tests mount the settings and restore views with a mock backend. The single-instance test uses a private `dbus-daemon`. To capture the windows with a Vulkan renderer and desktop fonts, run `cargo test -p shisa-settings --locked render_settings_windows -- --ignored`. The test writes PNG files to `$TMPDIR`. The KWin script tests use Node.js.

The owner-check tests in `crates/shisad/tests/config_owner.rs` cannot create root-owned files as the normal user, so each re-executes itself under `unshare --user --map-root-user`. They print a skip when user namespaces are unavailable instead of passing a different check. `shisa-core`'s `files_read_for_an_account_must_be_its_own` skips when the test process runs as root, because root can read the file the test expects to be refused. The Fedora and Debian package jobs run their tests as root in the build containers. The renamed-hard-link test in `shisa-core` skips when the filesystem refuses to create the link, which CI's protected hard links do with EPERM for `/usr/bin/bash`.

`shisa-agent`'s test `the_manager_supplies_wayland_display_when_the_agent_lacks_it` needs a live systemd user manager that exports `WAYLAND_DISPLAY`. It skips itself in containers and CI, which have no user manager, so verify that path in a desktop session with `env -u WAYLAND_DISPLAY -u DISPLAY cargo test -p shisa-agent manager`.

### Isolated folder mounts

Run [the folder test](../tests/folders.sh) as a regular user with user namespaces, subordinate UID and GID ranges, `newuidmap`, `newgidmap`, `unshare`, `setpriv`, Bubblewrap and `socat`. Use a scratch directory on a [supported local filesystem](subsystems/folder-protection.md#registration-and-access).

```sh
cargo build --locked -p shisad --bin shisa-folders
tests/folders.sh
```

The script accepts an optional helper binary path. It maps a disposable directory to `/home/test` and supplies private account, runtime and state files. It sends requests directly to the helper, checks access as UID 1000 and verifies cleanup after a parent rename, restart and unrelated mount. The test does not require sudo or an installed service.

### Privileged daemon scripts

After changing `shisad`, also run `tests/gate.sh`, `tests/auth.sh`, and `tests/settings.sh`. Build the release binaries with `cargo build --release` first. All three scripts require sudo, so obtain approval before running them. Use a time limit for the test daemon, use `tests/fake-polkit`, and mark only temporary files. `gate.sh` and `settings.sh` also mark `/usr/bin/kwrite`, and only `gate.sh` launches it. `auth.sh` uses temporary files only. Keep the user's open browser, terminal, and shell outside the test and keep real passwords out of scripts. Report which fanotify and polkit paths the tests exercised.

### Live desktop procedure

1. In an isolated KWin session, open a protected window and an ordinary window. Give the protected window a non-default state first, for example by minimizing it or by adding a KWin rule for opacity or a skip flag. Lock protected apps and verify that the protected window disappears and the ordinary window stays usable. Repeat the operation and check that the acknowledgement reflects the current state. While it is hidden, check `$XDG_RUNTIME_DIR/shisa/window-snapshots.json`, restart `shisa-agent.service`, and verify that the window stays hidden and the journal keeps its entry. Unlock and verify that the original state returns.
2. Test the no-match case and the unconfirmed result when the agent or KWin does not respond. On a desktop without KWin, check that the lock result says there is no window layer instead of calling the state unconfirmed. Check that refocusing cancels the focus-loss timer and that timer expiry hides the window. Check that the ring turns amber while the hidden app's ticket is valid, that its tooltip names how many hidden apps can restore without a prompt, that Lock protected apps or ticket expiry turns it blue, and that a restore within the grace period leaves the ring amber until the ticket expires and then returns it to green. Close the last window of an allowed protected app, for example a tray app's close action, and check that the agent drops its window permission while keeping the ticket and that the ring stays amber during the grace period. Within this period, restore from both the Shisa panel and the app's own tray icon and check that the window appears only after the ticket check and without a password. After ticket expiry or a manual lock, click the app's own tray icon and check that polkit prompts while the window stays hidden. Click again while the prompt is open, cancel, and check that no second prompt opens. Click once more, authenticate, and verify that the window comes to the front. Repeat with the Shisa restore panel. Stopping shisad should turn the ring red.
3. To exercise a failed journal write, create a directory at `$XDG_RUNTIME_DIR/shisa/window-snapshots.tmp`, lock a protected app, and verify that its window still hides while `window-snapshots.json` keeps its previous content. Remove the directory, unlock, and verify that the window returns with the state it had before the lock.
4. Open a file dialog through the portal, for example with `GTK_USE_PORTAL=1 chromium` and Ctrl+O. Lock the app and verify that the app window hides while the `xdg-desktop-portal-kde` dialog stays visible and is not counted by the window check. This is the documented cross-process behavior, not a failure.
5. For live desktop checks, follow the [Arch packaging guide](packaging.md). Verify tray interaction, authentication cancellation, restoration of the original window and unsaved content, foreground activation, taskbar, and Overview as relevant. Real Wayland window clicks require manual input because xdotool cannot inject them.
6. Close both the settings window and the restore panel, and stop any resident `shisa-settings` process, before opening a different build. Otherwise the existing instance handles the activation request.
7. After replacing a tray icon under the same name, restart `plasma-plasmashell.service` so Plasma drops its cached pixmaps. The agent does not need a restart unless its binary changed.
8. Lock two protected apps with open windows, then restore one with a nonzero grace period. Check that the ring turns amber while the other app stays hidden and asks for the password. When the restored app's ticket expires, check that the ring returns to blue.

### Distribution packages

The [packages workflow](../.github/workflows/packages.yml) builds the Arch, Fedora, and Debian packages on a published release and on manual dispatch. Each distribution runs the workspace tests. The KWin job and the Arch package's `check()` also run the KWin script tests. The Fedora and Debian jobs build the binaries in `fedora:latest` and `debian:12` and package them with nfpm.

The Fedora and Debian packages still need a live KDE check and, on Fedora, an SELinux check before they are treated as verified. See [Distribution-specific verification](packaging.md#distribution-specific-verification).

### Fuzzing

The fuzz targets cover the config file parser, the desktop `Exec` splitter, and the fanotify record decoder. They need a nightly toolchain and `cargo-fuzz`, and run for a bounded time, so they are not part of `cargo test`:

```sh
cargo +nightly fuzz run config_parse -- -max_total_time=60
cargo +nightly fuzz run exec_split -- -max_total_time=60
cargo +nightly fuzz run fanotify_event -- -max_total_time=60
```

CI runs all three weekly and on demand (`.github/workflows/fuzz.yml`). See [fuzz/README.md](../fuzz/README.md) for the inputs and how to reproduce an artifact.

## Subsystem references

- [Folder protection and mount recovery](subsystems/folder-protection.md#verification)
- Launch gating, tickets, and protected path resolution: [launch-gate.md](subsystems/launch-gate.md#verification)
- Authentication, polkit actions, and PAM: [authentication.md](subsystems/authentication.md#verification)
- KWin script, lock result, tray, and restore panel: [window-management.md](subsystems/window-management.md#implementation-and-verification)
- Configuration files, D-Bus interfaces, and CLI: [configuration.md](subsystems/configuration.md#verification)
- Package recipes and distribution checks: [packaging.md](packaging.md#distribution-specific-verification)
- Fuzz inputs and artifact reproduction: [fuzz/README.md](../fuzz/README.md)
