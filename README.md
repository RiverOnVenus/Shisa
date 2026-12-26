<div align="center">

<img src="data/icons/shisa.svg" width="96" height="96" alt="Shisa icon">

# Shisa

### App lock for KDE Plasma 6 on Wayland

Hide protected windows and require a separate app-lock password to restore them or launch protected apps before lending your unlocked desktop. Optional extensions add folder protection, recent-file controls, and clipboard cleanup.

[![Test](https://github.com/RiverOnVenus/Shisa/actions/workflows/test.yml/badge.svg)](https://github.com/RiverOnVenus/Shisa/actions/workflows/test.yml)
[![Release](https://img.shields.io/github/v/release/RiverOnVenus/Shisa?label=release&color=111111)](https://github.com/RiverOnVenus/Shisa/releases)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-111111)](LICENSE)

English · [简体中文](README.zh-CN.md)

<br>

<img src="docs/images/settings.png" width="900" alt="Shisa Settings: a list of protected apps with authentication switches">

</div>

## Who it is for

Use it when you lend an unlocked desktop to a child, family member, or friend for a while. It stops casual snooping, not someone determined to get around it. It is not a screen lock or a user isolation tool. Use the screen lock when you leave the computer, and separate system accounts when people need separate data.

## Quick start

**Install.** Download the package for your distribution from [GitHub Releases](https://github.com/RiverOnVenus/Shisa/releases), install `shisa` from the AUR on Arch Linux, or [build a local test package](docs/packaging.md#build-a-local-test-package).

```sh
# Arch Linux (AUR)
paru -S shisa

# Arch Linux (release package)
sudo pacman -U ./shisa-<version>-1-x86_64.pkg.tar.zst

# Fedora
sudo dnf install ./shisa-<version>-1.x86_64.rpm

# Debian or Ubuntu
sudo apt install ./shisa_<version>-1_amd64.deb
```

**Set the app-lock password and start the services.** `shisad.service` starts `shisa-folders.service` automatically.

```sh
sudo passwd shisa-lock
sudo systemctl enable --now shisad.service
systemctl --user daemon-reload
systemctl --user enable --now shisa-agent.service
```

<sub>The app-lock password belongs to the `shisa-lock` account and is separate from your login password. After an upgrade, restart `shisad.service` and the user unit `shisa-agent.service`, then reopen Shisa Settings. Run `shisa doctor` to check the daemon, session agent, password and configuration. The Fedora and Debian packages are built in CI and have no live KDE verification yet.</sub>

**Protect your apps.** Open **Shisa Settings** and turn on **Require authentication before launch** for each app you want to protect.

**Optional extensions.** Under **Shisa Settings → Extensions**, you can also protect folders, stop recent files and locations from being recorded, and clear the clipboard on lock.

**Before lending the desktop**, right-click the tray icon and choose **Lock protected apps**, or **Lock apps and folders** when you use folder protection. Shisa hides protected windows, revokes launch tickets, and locks registered folders. If no protected app has notification hiding enabled, the confirmation can suggest Do Not Disturb to silence popups. With mixed settings, it warns that notifications arriving during Do Not Disturb remain visible in history.

**When you get the desktop back**, click a protected app's own tray icon if it opens the app's window. Enter the app-lock password when prompted and the window comes to the front. You can also open **Restore windows** from the Shisa tray icon and pick an app. Windows return with their state and unsaved content.

## What it does

### Launch protection

Starting a protected app from the menu, a terminal, a file association, or D-Bus activation asks for the app-lock password. Flatpak and Portable apps resolve to the program the sandbox starts, so the rule follows the app, not the launcher. An authorized launch resumes with its original arguments, environment, and terminal.

### Lock and restore

**Lock protected apps** hides every protected window, keeps the processes running, and revokes their launch tickets. Run `shisa lock` for the same lock from a terminal, or assign a key in **KDE System Settings → Shortcuts** by searching for **Shisa** and binding **Lock protected apps** (the package installs the desktop action under `/usr/share/kglobalaccel/` with no default shortcut; re-login once after a fresh install if it does not appear immediately). Restoration keeps unsaved content. The restore panel brings a window to the front, opening one minimized main window if needed.

Closing a protected app's last window drops its window permission. Reopening it within the grace period uses the existing ticket. After the grace period or a manual lock, opening it from the app's own tray icon or the restore panel asks for the app-lock password.

### Focus-loss hiding

Off by default. With **Hide when focus is lost** on, a protected window hides when it loses focus but keeps its launch ticket, so it can return without a password within the grace period, five minutes by default.

### Notification hiding

Off by default. Each app's **Notification hiding** control has three modes: **Off**, **With windows**, and **Always**. With windows hides the app's popups, history entries, and task manager unread badges while its windows are hidden and restores them when the windows return. Always keeps them hidden even while the window is visible. It uses Plasma's per-app notification settings and needs the optional `kconfig` package on Arch (`kf6-kconfig` on Fedora, `libkf6config-bin` on Debian). Only notifications Plasma can match to the app are covered.

### Playback muting

On by default. When a protected app's windows are locked, the session agent mutes its playback streams on PipeWire (including `pipewire-pulse`) and restores their previous mute state when the windows return. On native PulseAudio it falls back to `pactl` unless `module-stream-restore` is loaded. Set `SHISA_PAUSE_MEDIA=1` in the agent's environment before starting it to also pause matching MPRIS players (which stay paused after restore). See [Hiding playback](docs/subsystems/window-management.md#hiding-playback) for matching and state details.

### Tray states

The tray icon is a keyhole inside a ring, and the ring carries the state:

|                                   Icon                                    | Color          | Meaning                                                               |
| :-----------------------------------------------------------------------: | -------------- | --------------------------------------------------------------------- |
|   <img src="docs/images/tray-ready.svg" width="24" height="24" alt="">    | Green          | No hidden windows and no app in its grace period                      |
|   <img src="docs/images/tray-locked.svg" width="24" height="24" alt="">   | Blue           | There are hidden windows and no app in its grace period               |
| <img src="docs/images/tray-restorable.svg" width="24" height="24" alt=""> | Amber          | At least one protected app can launch or restore without the password |
|   <img src="docs/images/tray-mixed.svg" width="24" height="24" alt="">    | Blue and amber | Both exist, and each arc's length follows its app count               |
|  <img src="docs/images/tray-offline.svg" width="24" height="24" alt="">   | Red            | shisad is offline                                                     |

## Extensions

Optional features under **Shisa Settings → Extensions**.

### Folder protection

Folder protection requires a build that includes `shisa-folders`. Choose up to 64 non-overlapping folders in your own `/home/<user>` or under a local mount you own, on ext4, Btrfs, XFS or F2FS. The path must stay on that mount, use directories you own and contain no symbolic links. Leave the home directory itself, mount roots and mount points out of the selection.

```sh
shisa folder protect "$HOME/Videos/Private"
shisa folder list
shisa folder unlock "$HOME/Videos/Private"
shisa folder lock "$HOME/Videos/Private"
shisa folder unprotect "$HOME/Videos/Private"
```

Protecting a folder locks it immediately. Protect, unlock and unprotect each require the app-lock password. Locking a folder that is not protected yet registers and locks it with the same authentication. Unlock keeps the registration. Unprotect removes it and leaves the files in place. Opening a locked folder directly in Dolphin (such as double-clicking it) prompts for authentication and refreshes the view once unlocked, in addition to the right-click **Shisa** menu (Lock folder, Unlock folder, Remove folder protection), Shisa Settings, and the CLI. `shisa lock` locks all registered folders. A screen lock also locks them when **Revoke authorization on screen lock** is enabled. An app's grace period has no effect on folders.

Shisa covers the path with a bind mount without reading or encrypting the files. Open files, cached previews and apps in an existing private mount namespace may retain access. Check **Folder protection** or `shisa folder list` before handing over the desktop. The tray ring reports app and window state only. If a path is unavailable, restore the original folder and retry the lock, or remove its registration before protecting a replacement.

### Recent files and locations

**Recent files and locations** stops KDE and GTK apps from recording recently opened files and locations. Existing records and app-private lists stay. Turning the switch off restores the configuration fields while keeping later edits and unrelated settings. Shisa keeps the first snapshots of changed config files under `$XDG_STATE_HOME/shisa/recent-files` for manual recovery. A change to the KDE setting restarts `plasma-kactivitymanagerd.service`.

### Clear clipboard on lock

Off by default. When enabled, a global lock clears the current clipboard and Klipper history through `org.kde.klipper`, so a copied code or link does not wait in the paste menu. It applies while Plasma's Klipper is running. Locking one app does not clear the clipboard.

### File changes

Features that edit user configuration files, including notification hiding and recent files and locations, are listed under **File changes**. **Undo changes** turns the affected features off and restores the fields Shisa still controls while keeping later unrelated edits.

## Command-line usage

Run `shisa -h` to list the commands:

```text
usage:
  shisa status             show protected apps and authorization
  shisa doctor             check the services, password, and config, with fixes
  shisa report [-o <path>]  collect redacted diagnostics, logs, and recent launch decisions
  shisa lock [<app-id>]    revoke every authorization, or one app's
  shisa unlock <app-id>    authenticate now and skip the prompt inside the grace period
  shisa protect <app-id>   protect an app (asks for the app-lock password)
  shisa unprotect <app-id> stop protecting an app
  shisa resolve <app-id>   show the launch entries a desktop file resolves to
  shisa folder list        show protected folders and their current state
  shisa folder protect|lock|unlock|unprotect <path>  protect, lock, unlock, or unprotect; locking a new folder protects it first

app-id is the desktop file name without .desktop, for example org.kde.dolphin.
Use shisa status or Shisa Settings to see protected apps.
```

## Protection scope

Shisa leaves desktop entries, app binaries, processes, and app data untouched. Its limits:

- A copied binary, a direct call to the sandbox runtime, or a configuration the resolver cannot read can escape launch protection.
- App data is not encrypted. Programs under the same account can read it and can interfere with window hiding.
- Clipboard cleanup covers Klipper only. Other clipboard managers are left alone.
- **Recent files and locations** stops new KDE and GTK records only. Existing records, application-private lists, and same-account config edits are outside it.
- Notifications stay visible unless an app's **Notification hiding** is set to **With windows** or **Always**. Notifications that arrive during Do Not Disturb still enter the history.
- Playback muting applies after a stream is matched, so a short sound can play before mute takes effect. Native PulseAudio servers running `module-stream-restore` and missing `pw-dump`/`pw-cli`/`pactl` tools leave playback unchanged. The Plasma volume panel can still list muted stream names.

See the [threat model](docs/architecture.md#threat-model) for the full list.

## Uninstall

Before stopping the services, choose **Unprotect** for each folder under **Shisa Settings → Extensions → Folder protection**, then choose **Undo changes** under **Extensions → File changes** to restore Shisa's notification and recent-file settings. A clean stop releases folder mounts. Registrations left in `/var/lib/shisa-folders` can lock those paths again when the service next starts.

Stop the services and remove the package:

```sh
systemctl --user disable --now shisa-agent.service
sudo systemctl disable --now shisad.service

# Arch Linux
sudo pacman -Rns shisa

# Fedora
sudo dnf remove shisa

# Debian or Ubuntu
sudo apt purge shisa
```

The package leaves `/etc/shisa`, `/var/lib/shisa-folders`, the `shisa-lock` account, and user state behind. Remove `/var/lib/shisa-folders` only after stopping the services and verifying no folder cover mounts remain (see [Manual recovery](docs/subsystems/folder-protection.md#manual-recovery) if a failed stop left mounts in place):

```sh
sudo rm -rf /etc/shisa
sudo rm -rf /var/lib/shisa-folders
sudo userdel shisa-lock
rm -rf ~/.config/shisa
rm -rf ~/.local/state/shisa
```

`/etc/shisa` holds the root-owned policy, `/var/lib/shisa-folders` holds folder-protection registrations and cover directories, and `shisa-lock` is the polkit account. All three are created at runtime, so the package manager does not own or remove them.

## Development

Run `cargo test --workspace --locked` to check the Rust workspace, including the GPUI settings app. Build the app with `cargo build --release --locked -p shisa-settings` from the repository root. The binary is `target/release/shisa-settings`.

## Documentation

|                                                   |                                              |
| :------------------------------------------------ | :------------------------------------------- |
| [Developer documentation](docs/README.md)         | Architecture, code standards, and tests      |
| [Packaging guide](docs/packaging.md)              | Distribution builds and upgrade verification |
| [Threat model](docs/architecture.md#threat-model) | What Shisa covers and what it does not       |

## License

Copyright (C) 2026 RiverOnVenus.

[GPL-3.0-or-later](LICENSE)
