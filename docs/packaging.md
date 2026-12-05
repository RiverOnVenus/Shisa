# Packaging and installation verification

## Packages

| Distribution | Recipe                    | Build environment      |
| ------------ | ------------------------- | ---------------------- |
| Arch Linux   | `packaging/arch/PKGBUILD` | `archlinux:base-devel` |
| Fedora       | `packaging/nfpm.yaml`     | `fedora:latest`        |
| Debian       | `packaging/nfpm.yaml`     | `debian:12`            |

The [packages workflow](../.github/workflows/packages.yml) builds all three on a published release and on manual dispatch. The tag must match the tagged `PKGBUILD` version. The frontend job runs the settings and KWin script suites. The Arch job runs `makepkg` and `check()` in a fresh Arch Linux image and checks the installed file list. `check()` runs the Rust workspace tests, the settings window's Node and Vitest suites, its Tauri tests, and the Node KWin script tests. It also invokes the opt-in virtual KWin test, which reports a skip when its tools are missing. The Fedora and Debian jobs build in `fedora:latest` and `debian:12`, run the Rust workspace and Tauri suites, and package the four binaries with nfpm. The Arch job keeps the PKGBUILD and the libalpm hook.

The upload job attaches the three x86_64 packages and one combined `SHA256SUMS` to the release. It preserves existing assets, compares them byte for byte, and fails if an existing asset differs from the build. A failed distro build still uploads the packages that succeeded, then fails the job. Delete the partial `SHA256SUMS` from the release before re-running so the full checksum file can replace it.

A manual run builds test packages and uploads Actions artifacts, not release assets. Use **Actions → Build packages → Run workflow** for all three, or **Actions → Build Arch package → Run workflow** from the [Arch package workflow](../.github/workflows/arch-package.yml) for Arch only. The workflow assumes release assets can be added after publication.

A release build must not depend on the host. The v0.1.1 build failed twice on a test that needed a systemd user manager to export `WAYLAND_DISPLAY` and on one that resolved `/usr/bin/flatpak` from the host. Both tests now skip in containers or resolve their own paths.

The Fedora RPM depends on `polkit`, `dbus`, `webkit2gtk4.1`, `gtk3`, `hicolor-icon-theme`, and `systemd`. The Debian DEB depends on `polkitd`, `dbus`, `libwebkit2gtk-4.1-0`, `libgtk-3-0`, `hicolor-icon-theme`, and `systemd`. The DEB recommends `libkf6config-bin` and the RPM recommends `kf6-kconfig` for `kwriteconfig6`, which hides the notifications of locked apps. The Arch package lists `kconfig` as an optional dependency for the same purpose. Without it the agent logs the failure and leaves notifications alone. Both packages install the system and user units, the polkit action and rule, the D-Bus policy, the sysusers entry, the desktop file, and the icons. Their postinstall creates the `shisa-lock` account, reloads the D-Bus policy, reloads a running `shisad`, and prints the password and service commands. If an active D-Bus cannot be reloaded, the postinstall prints a warning and asks for a reboot instead of discarding the failure. They do not enable a service or set a password.

## Release procedure

The source archive and its checksum depend on the tag, so keep this order.

1. Bump the workspace, settings, and Tauri versions, open a pull request titled `release: X.Y.Z`, and merge it.
2. Tag the merged commit `vX.Y.Z` and push the tag.
3. Create the GitHub release for the tag as a draft. A draft has the upload URL but does not trigger the packages workflow.
4. Run `packaging/arch/release.sh` from `packaging/arch/`. It builds `shisa-X.Y.Z.tar.gz` from the tag, writes its sha256 into `PKGBUILD`, writes `.SRCINFO`, and prints the upload URL. Upload that exact tarball to the draft release before `makepkg` can download it.
5. Commit the checksum.
6. Publish the release with generated notes. Publication triggers the packages workflow. The [release notes workflow](../.github/workflows/release-notes-label.yml) adds `skip-changelog` to release and post-release housekeeping pull requests and removes it when a pull request is retitled away from housekeeping, and [.github/release.yml](../.github/release.yml) keeps that label out of the generated notes. Check that only feature pull requests appear.
7. Once the packages workflow finishes, record the result in [Verification state](#verification-state). Title the follow-up pull requests `packaging: X.Y.Z checksum and release record` or `docs: record the X.Y.Z release`.
8. Copy `PKGBUILD`, `shisa.install`, and `.SRCINFO` to the AUR checkout and build once in a clean chroot with `extra-x86_64-build` or `paru -S --chroot aur/shisa`.

`make-source.sh` refuses a tag whose workspace `Cargo.toml`, settings `Cargo.toml`, `package.json`, and `tauri.conf.json` do not all name the PKGBUILD version. The settings window compares its own version with `shisad`'s, so a manifest that lags behind would leave a permanent mismatch notice on a correct install.

If hashing or generating the package metadata fails, `release.sh` leaves the existing `PKGBUILD` and `.SRCINFO` in place.

The source archive excludes `packaging/`, so the checksum commit does not change the tarball or the checksum.

## Build a local test package

Run these commands from the repository root on Arch Linux:

```sh
build_dir=$(mktemp -d "${TMPDIR:?}/shisa-arch.XXXXXXXX")
packaging/arch/prepare-build.sh --worktree "$build_dir"
(cd "$build_dir" && SRCDEST="$build_dir" makepkg)
```

The source archive includes modified tracked files and non-ignored additions. Deleted files and `packaging/` are excluded. The script stages its own checksum and sets a decimal test `pkgrel` in the copied recipe. The repository's `PKGBUILD` stays unchanged. Install needed build dependencies separately if they are missing. Both the source archive and the generated package stay in the build directory.

A later formal package with the same base `pkgrel` sorts below the local decimal test build. Install the formal package explicitly with `pacman -U` if switching back from the test build.

## Build a Fedora or Debian package locally

Run the build on the distribution you are packaging for. A package built on Arch links Arch's glibc and WebKitGTK, so it is only useful for inspecting the file list, not for installing on Fedora or Debian. The CI builds inside the matching container. Build the four binaries and the settings assets first, then package them with nfpm. The version comes from the PKGBUILD for a worktree build or from the release tag in CI.

```sh
version=$(sed -n 's/^pkgver=//p' packaging/arch/PKGBUILD)
out=$(mktemp -d "${TMPDIR:?}/shisa-nfpm.XXXXXXXX")
mkdir -p "$out/bin"
(cd gui/shisa-settings && npm ci && npm run build)
cargo build --release --locked
(cd gui/shisa-settings/src-tauri && cargo build --release --locked --features custom-protocol)
install -Dm755 target/release/shisad target/release/shisa target/release/shisa-agent "$out/bin/"
install -Dm755 gui/shisa-settings/src-tauri/target/release/shisa-settings "$out/bin/"

docker run --rm \
  --user "$(id -u):$(id -g)" \
  -e HOME=/tmp \
  -e VERSION="$version" \
  -e ARCH=amd64 \
  -e BINDIR=/out/bin \
  -v "$PWD:/src:ro" \
  -v "$out:/out" \
  -w /src \
  goreleaser/nfpm:v2.49.0 package --config packaging/nfpm.yaml --packager deb --target /out
```

Change `--packager deb` to `--packager rpm` for the Fedora package. The local package uses the same recipes as CI.

## Verification state

The table records the latest actual run, not what the recipes should do. Per-change run details live in the [verification log](testing.md#verification-log).

| Area                                 | State                                                                                                                                                                                                                                                                                                                                                                                                                                | Evidence                                                                                                                                                                                                       |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Arch build and `check()`             | Verified through 0.1.14 on 2026-12-05. A worktree build from `b7acca3` passed `check()` on 2026-12-04 after the virtual KWin restart fix.                                                                                                                                                                                                                                                                                            | Packages workflow run 47467864854 passed all five jobs. The offline 0.1.10-1.1 worktree build also passed the release checks, and its extracted CLI and agent passed private-bus and virtual KWin lock checks. |
| Arch install and upgrade             | Verified through 0.1.14-1.1 on 2026-12-05.                                                                                                                                                                                                                                                                                                                                                                                           | `pacman -U` upgraded 0.1.14-1 to 0.1.14-1.1, both services restarted and stayed active, and `pacman -Qkk` found 0 altered files out of 76. The published 0.1.14 release archive itself was not installed.     |
| Arch live window, tray, and settings | The tray restore from a protected app's own icon passed on the 0.1.14-1.1 worktree package through the real KDE polkit agent. A real KDE polkit launch, CLI unlock and panel restore passed on 0.1.13-1.1. The tray showed all four states, the settings language and help popovers worked, a screen lock closed the settings window, and a portal file dialog stayed selectable while its caller was locked. Field undo passed on installed 0.1.11-1.1. A wrong-password `faillock` check and a settings-change prompt remain on 0.1.11-1.1. | Live Plasma Wayland confirmation with config comparison and `shisa doctor`.                                                                                                                                    |
| Fedora RPM                           | Built and payload-checked through 0.1.14. Live KDE and SELinux checks pending.                                                                                                                                                                                                                                                                                                                                                       | Packages workflow run 47467864854                                                                                                                                                                              |
| Debian DEB                           | Built and payload-checked through 0.1.14. Live KDE and AppArmor checks pending.                                                                                                                                                                                                                                                                                                                                                      | Packages workflow run 47467864854                                                                                                                                                                              |
| Source archive checksum              | Matches the PKGBUILD for 0.1.2, 0.1.3, 0.1.5, 0.1.6, 0.1.7, 0.1.8, 0.1.9, 0.1.10, 0.1.11, 0.1.12, 0.1.13, and 0.1.14                                                                                                                                                                                                                                                                                                                 | `sha256sum` against the release archive                                                                                                                                                                        |
| Clean chroot build                   | Verified on 2026-11-30 for 0.1.11.                                                                                                                                                                                                                                                                                                                                                                                                   | `extra-x86_64-build` in a clean chroot, `check()` passed, source sha256 matched the PKGBUILD.                                                                                                                  |
| AUR package                          | 0.1.13-1 is published. The 0.1.14 update is pending.                                                                                                                                                                                                                                                                                                                                                                                 | AUR RPC on 2026-12-05.                                                                                                                                                                                         |

The 0.1.9 release attached `shisa-0.1.9-1-x86_64.pkg.tar.zst`, `shisa-0.1.9-1.x86_64.rpm`, `shisa_0.1.9-1_amd64.deb`, `SHA256SUMS`, and `shisa-0.1.9.tar.gz`. All three packages matched `SHA256SUMS`, and the source archive's sha256 matched the PKGBUILD. The Fedora and Debian live KDE checks are the main open package checks. The postinstall D-Bus reload warning has only been exercised with a fake `systemctl`. A 2026-11-28 worktree install ran the package postinstall scripts, restarted both services, and left all 55 installed files unchanged under `pacman -Qkk`. The [verification log](testing.md#verification-log) has the tag commit, earlier release runs, and per-build results.

The 0.1.11 release attached `shisa-0.1.11-1-x86_64.pkg.tar.zst`, `shisa-0.1.11-1.x86_64.rpm`, `shisa_0.1.11-1_amd64.deb`, `SHA256SUMS`, and `shisa-0.1.11.tar.gz`. The packages workflow passed all five jobs. The source archive's sha256 `0690c284de4bf6edc31a2552c27dc6129e1af1612b364c27a0540eaf949f5075` matches the PKGBUILD. The Fedora and Debian live KDE checks remain open.

The 0.1.12 release attached `shisa-0.1.12-1-x86_64.pkg.tar.zst` (sha256 `e276d107ce0f0708adfde295828f07e32cc93f72de2ad450db990f0401e02a4b`), `shisa-0.1.12-1.x86_64.rpm` (`18517bc0c89f715be8fc7858d9a8fcea437afded282a56c3b7876cf28ae77a3b`), `shisa_0.1.12-1_amd64.deb` (`967c169a4de9eed1db090850eafad2af5c64f998380f6296a3271f8e4a13de94`), `SHA256SUMS` (`9bbe6ee6ff48d21bac529b8b4cccbbf4fee59717007bed79b525868e36faf643`), and `shisa-0.1.12.tar.gz` (`2dab3dd97507b65895071c195691c6dd57190949a1add79fa9cd281bae74decb`). Packages workflow run 46458022496 passed all five jobs. `sha256sum -c SHA256SUMS` verified all three packages, and the source archive matched the PKGBUILD. Fedora and Debian live KDE checks remain open. At the time of that release, the AUR was at 0.1.8-1.

The 0.1.13 release passed all five packaging jobs. The downloaded Arch, Fedora, and Debian packages matched `SHA256SUMS`, and the source archive matched the merged PKGBUILD. The [release verification log](testing.md#2026-12-03--0113-release) records the asset checksums.

The 0.1.14 release attached `shisa-0.1.14-1-x86_64.pkg.tar.zst` (sha256 `3c7535b1e02b0df7e81a8bfc6ed1c27b7c1866ae210a8f9091dbe5917ae48412`), `shisa-0.1.14-1.x86_64.rpm` (`665736defef1d7ca45aef038d46e506d5a9b7257d22564ec73ff5f14d491d614`), `shisa_0.1.14-1_amd64.deb` (`e6de738af856afd41537a20ce6144bd737bc8ab870166282642f2d59d3fb5b5c`), `SHA256SUMS` (`45ffc49311741387b8baafe8b36749fdad737c2fd81dbe48e98c81f296b8aaed`), and `shisa-0.1.14.tar.gz` (`9206213f97ff537f9ecfc55b4f7f9d93724b0e727b8ab45f177ee00e71916d47`). Packages workflow run 47467864854 passed all five jobs. `sha256sum -c SHA256SUMS` verified all three packages, and the source archive matched the PKGBUILD. Fedora and Debian live KDE checks remain open. At the time of that release, the AUR was at 0.1.13-1.

The repository-audit Arch package passed `check()` and payload inspection. Its extracted CLI and session agent passed smoke tests, including the agent's virtual KWin integration test. It was installed with `pacman -U`; both services restarted active, `pacman -Qkk` reported 0 changed files out of 55, and the running daemon reported `0.1.10`. An isolated KWin Wayland session verified launch, lock, window concealment, restore-panel restoration, notification file undo, and settings exit on a screen-lock hint. The actions were dispatched through AT-SPI, not a physical pointer.

## Distribution-specific verification

The Fedora and Debian packages are built by CI, but their window layer and Fedora's SELinux policy are not verified on a live KDE session yet. Treat them as untested until the checks below are recorded.

- Fedora KDE: install the RPM, set the password, enable both services, lock a protected window, restore it inside and outside the grace period, and check `ausearch -m avc -ts recent` for SELinux denials from `fanotify_init`, `fanotify_mark`, `/proc/<pid>/exe`, or `/etc/shadow`. If a denial appears, the package needs a policy module or a documented unconfined service label.
- Debian KDE: install the DEB and run the same window checks. AppArmor has no Shisa profile, so no policy change is expected.
- The Debian 12 builder provides a binary build baseline. Debian 12's [stock desktop is Plasma 5](https://packages.debian.org/bookworm/plasma-workspace). Debian 13's [Plasma 6 desktop](https://packages.debian.org/trixie/plasma-workspace) and [KConfig editor package](https://packages.debian.org/trixie/libkf6config-bin) provide a target for the live verification.
- Both: record the KWin version from `kwin_wayland --version` with the result. The window script is tested against KWin 6.8.3 on Arch.
- The Fedora RPM is built on the current `fedora:latest` image and the Debian DEB on `debian:12`. The Fedora package therefore targets that Fedora release and newer. A broader Fedora range needs an older build image.

The live checks remain pending for the published 0.1.14 release package. A worktree package from main `b7acca3` installed as 0.1.13-1.1 and passed the live checks on 2026-12-04. The postinstall D-Bus reload warning was exercised with a fake `systemctl`.

## Installation and upgrade verification

With approval, install with `pacman -U` on Arch, `dnf install` for the RPM, or `apt install` for the DEB. Set a separate app-lock password on first install as shown in the [README](../README.md#quick-start). The packages do not restart a running `shisad`, `shisa-agent`, or settings window, so after an upgrade:

1. With approval, restart `shisad.service` and the user unit `shisa-agent.service`.
2. Close the settings window, clear `$XDG_RUNTIME_DIR/shisa-settings`, and reopen it from `/usr/bin/shisa-settings`.
3. Restart `plasma-plasmashell.service` after a tray icon change so Plasma drops its cached pixmaps. The agent does not need a restart unless its binary changed.
4. Run `pacman -Qkk shisa`, `rpm -V shisa`, or `dpkg -V shisa`. On Arch, expect 0 changed files.
5. Confirm `/etc/shisa/users` is 0700 and the files under it are 0600. The 0.1.3 install script migrated these modes.
6. Check that `Diagnostics` reports the package version and that both services are active.

The libalpm hook marks a replaced protected file's new inode during the transaction, before the daemon's 30-second poll. A frontend-only package does not need a service restart, because the settings assets are compiled into the Tauri binary. Follow [Tests and verification](testing.md) for the behavioral checks after an upgrade.

`/etc/shisa` and `/etc/shisa/users` are created by `shisad.service` at startup, not by the install script. Uninstall keeps both, plus the `shisa-lock` account. Remove them by hand if needed. The old `/etc/pam.d/shisa` is no longer part of the package. A modified copy is left as `.pacsave` and `post_upgrade` only warns about it.

Before uninstalling, use **Undo changes** in **General → File changes**. The Arch, Fedora, and Debian removal hooks print the instruction. Run it while the settings app and shisad are still installed.

## Dependency advisories

On 2026-11-22, the two open Dependabot alerts were reviewed.

- `atty` GHSA-g98v-hv3f-hcfr / RUSTSEC-2021-0145 entered only as a build dependency of `ksni 0.2.2`: `dbus-codegen 0.9.1` and `clap 2.34.0` pulled in `atty 0.2.14`. The agent now uses `ksni 0.3.7`, which speaks zbus directly. `cargo tree -i atty` reports that no package matches, and `Cargo.lock` contains neither `atty` nor `dbus-codegen` nor `clap 2`. The advisory is Windows-only and build-time, so the agent binary's runtime behavior is unchanged. The change was verified with the full check list and a local `0.1.3-1.1` package that installed with `pacman -Qkk` reporting 0 changed files out of 49, and with live tray, menu, settings, and restore checks.
- `glib` GHSA-wrw7-89jp-8q8g / RUSTSEC-2024-0429 is recorded in `gui/shisa-settings/src-tauri/Cargo.lock` as `glib 0.18.5` through `tauri 2.12.5` and `gtk 0.18.2`. The advisory is patched only in `glib >= 0.20.0`, which needs the gtk-rs 0.20 stack. On 2026-11-22 the newest stable `tauri 2.12.7`, `wry 0.57.3`, `tao 0.37.3` and `muda 0.21.2` all still require `gtk ^0.18`, and `tauri 3.0.0-alpha.6` does too. `tao`'s development branch requires `gtk 0.19`, which the advisory does not cover, and the gtk-rs `0.18` branch still passes `&p` to `g_variant_get_child`. `glib 0.18.5` is the last 0.18 release. Shisa does not call `VariantStrIter`. The alert was dismissed as tolerable risk on 2026-11-22. Revisit it when a stable Tauri release moves to gtk-rs 0.20, then upgrade and confirm `cargo tree -i glib` reports `>= 0.20`.
