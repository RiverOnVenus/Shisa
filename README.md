<div align="center">

<img src="data/icons/shisa.svg" width="96" height="96" alt="Shisa icon">

# Shisa

### An app lock for KDE Plasma 6 on Wayland.

Hide private windows before lending your unlocked desktop, then require a separate app-lock password to bring them back or launch their apps again.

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

**Set the app-lock password and start both services.**

```sh
sudo passwd shisa-lock
sudo systemctl enable --now shisad.service
systemctl --user daemon-reload
systemctl --user enable --now shisa-agent.service
```

<sub>The app-lock password belongs to the `shisa-lock` account and is separate from your login password. After an upgrade, restart both services and reopen Shisa Settings. Run `shisa doctor` to check the services, the password, and the configuration from a terminal. The Fedora and Debian packages are built in CI and have no live KDE verification yet.</sub>

**Protect your apps.** Open **Shisa Settings** and turn on **Require authentication before launch** for each app you want to protect.

**Before lending the desktop**, right-click the tray icon and choose **Lock protected apps**. Protected windows are hidden and their launch tickets are revoked. If no protected app has notification hiding enabled, the confirmation can suggest Do Not Disturb to silence popups. With mixed settings, it warns that notifications arriving during Do Not Disturb remain visible in history.

**When you get the desktop back**, click a protected app's own tray icon if it opens the app's window. Enter the app-lock password when prompted and the window comes to the front. You can also open **Restore windows** from the Shisa tray icon and pick an app. Windows return with their state and unsaved content.

## What it does

### Launch protection

Starting a protected app from the menu, a terminal, a file association, or D-Bus activation asks for the app-lock password. Flatpak and Portable apps resolve to the program the sandbox starts, so the rule follows the app, not the launcher. An authorized launch resumes with its original arguments, environment, and terminal.

### Lock and restore

**Lock protected apps** hides every protected window, keeps the processes running, and revokes their launch tickets. Run `shisa lock` for the same lock from a terminal, or assign a key in **KDE System Settings → Shortcuts** by searching for **Shisa** and binding **Lock protected apps** (the package installs the desktop action under `/usr/share/kglobalaccel/` with no default shortcut; re-login once after a fresh install if it does not appear immediately). Restoration keeps unsaved content. The restore panel brings a window to the front, opening one minimized main window if needed.

Closing a protected app's last window drops its window permission. Reopening it within the grace period uses the existing ticket. After the grace period or a manual lock, opening it from the app's own tray icon or the restore panel asks for the app-lock password.

General also has **Clear clipboard on lock**, off by default. When enabled, a global lock clears the current clipboard and Klipper history through `org.kde.klipper`, so a copied code or link does not wait in the paste menu. It applies while Plasma's Klipper is running. Locking one app does not clear the clipboard.

### Focus-loss hiding

Off by default. With **Hide when focus is lost** on, a protected window hides when it loses focus but keeps its launch ticket, so it can return without a password within the grace period, five minutes by default.

### Notification hiding

Off by default. Each app's **Notification hiding** control has three modes: **Off**, **With windows**, and **Always**. With windows hides the app's popups, history entries, and task manager unread badges while its windows are hidden and restores them when the windows return. Always keeps them hidden even while the window is visible. It uses Plasma's per-app notification settings and needs the optional `kconfig` package on Arch (`kf6-kconfig` on Fedora, `libkf6config-bin` on Debian). Only notifications Plasma can match to the app are covered.

### Tray states

The tray icon is a keyhole inside a ring, and the ring carries the state:

|                                   Icon                                    | Color          | Meaning                                                               |
| :-----------------------------------------------------------------------: | -------------- | --------------------------------------------------------------------- |
|   <img src="docs/images/tray-ready.svg" width="24" height="24" alt="">    | Green          | No hidden windows and no app in its grace period                      |
|   <img src="docs/images/tray-locked.svg" width="24" height="24" alt="">   | Blue           | There are hidden windows and no app in its grace period               |
| <img src="docs/images/tray-restorable.svg" width="24" height="24" alt=""> | Amber          | At least one protected app can launch or restore without the password |
|   <img src="docs/images/tray-mixed.svg" width="24" height="24" alt="">    | Blue and amber | Both exist, and each arc's length follows its app count               |
|  <img src="docs/images/tray-offline.svg" width="24" height="24" alt="">   | Red            | shisad is offline                                                     |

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

app-id is the desktop file name without .desktop, for example org.kde.dolphin.
Use shisa status or Shisa Settings to see protected apps.
```

## Protection scope

Shisa leaves desktop entries, app binaries, processes, and app data untouched. Its limits:

- A copied binary, a direct call to the sandbox runtime, or a configuration the resolver cannot read can escape launch protection.
- App data is not encrypted. Programs under the same account can read it and can interfere with window hiding.
- Clipboard cleanup covers Klipper only. Other clipboard managers are left alone.
- Notifications stay visible unless an app's **Notification hiding** is set to **With windows** or **Always**. Notifications that arrive during Do Not Disturb still enter the history.

See the [threat model](docs/architecture.md#threat-model) for the full list.

## Uninstall

Before removing the package, open **Shisa Settings → General → File changes** and choose **Undo changes**. It restores the notification settings Shisa changed.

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

The package leaves `/etc/shisa`, the `shisa-lock` account, and user state behind. To remove them too:

```sh
sudo rm -rf /etc/shisa
sudo userdel shisa-lock
rm -rf ~/.config/shisa
rm -rf ~/.local/state/shisa
```

`/etc/shisa` holds the root-owned policy, and `shisa-lock` is the polkit account. Both are created at runtime, so the package manager does not own or remove them.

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
