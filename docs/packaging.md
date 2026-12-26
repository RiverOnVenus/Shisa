# Packaging and installation verification

## Packages

| Distribution | Recipe                    | Build environment      |
| ------------ | ------------------------- | ---------------------- |
| Arch Linux   | `packaging/arch/PKGBUILD` | `archlinux:base-devel` |
| Fedora       | `packaging/nfpm.yaml`     | `fedora:latest`        |
| Debian       | `packaging/nfpm.yaml`     | `debian:12`            |

The [packages workflow](../.github/workflows/packages.yml) builds all three packages on a published release and on manual dispatch. The tag must match the tagged `PKGBUILD` version. All three builds run the Rust workspace tests, including GPUI tests with mock services. The KWin job runs the Node.js script suite. The Arch job runs `makepkg`, checks the file list and includes the libalpm hook. Its `check()` also runs the KWin script tests and the virtual KWin test, which skips when its tools are missing. The Fedora and Debian jobs build in `fedora:latest` and `debian:12` and package the five binaries with nfpm.

All three recipes include `/usr/bin/shisa-folders`, the system unit `shisa-folders.service`, and the Dolphin service menu at `/usr/share/kio/servicemenus/shisa-folder.desktop`. `shisad.service` starts the helper through `Wants=`. The helper follows stops and restarts of `shisad.service` through `PartOf=`. Only the helper unit allows `mount` and `umount2` for [folder protection](subsystems/folder-protection.md).

The upload job attaches the three x86_64 packages and one combined `SHA256SUMS` to the release. It preserves existing assets, compares them byte for byte, and fails if an existing asset differs from the build. A failed distro build still uploads the packages that succeeded, then fails the job. Delete the partial `SHA256SUMS` from the release before re-running so the full checksum file can replace it.

A manual run builds test packages and uploads Actions artifacts, not release assets. Use **Actions → Build packages → Run workflow** for all three, or **Actions → Build Arch package → Run workflow** from the [Arch package workflow](../.github/workflows/arch-package.yml) for Arch only. The workflow assumes release assets can be added after publication.

A release build must not depend on the host. The v0.1.1 build failed twice on a test that needed a systemd user manager to export `WAYLAND_DISPLAY` and on one that resolved `/usr/bin/flatpak` from the host. Both tests now skip in containers or resolve their own paths.

The [RPM and DEB manifests](../packaging/nfpm.yaml) list the GPUI runtime libraries for Wayland, XCB, XKB, Fontconfig and Vulkan alongside polkit, D-Bus, systemd and the icon theme. Install a Vulkan driver for the graphics hardware. The DEB recommends `libkf6config-bin` and the RPM recommends `kf6-kconfig` for `kwriteconfig6`, which hides the notifications of locked apps. The Arch package lists `kconfig` as an optional dependency for the same purpose. Without it the agent logs the failure and leaves notifications alone. Both packages install the system and user units, the polkit action and rule, the D-Bus policy, the sysusers entry, the desktop file, and the icons. Their postinstall creates the `shisa-lock` account, reloads the D-Bus policy, reloads a running `shisad`, and prints the password and service commands. If an active D-Bus cannot be reloaded, the postinstall prints a warning and asks for a reboot instead of discarding the failure. They do not enable a service or set a password.

## Release procedure

The source archive and its checksum depend on the tag, so keep this order.

1. Update the workspace version and `pkgver` in the PKGBUILD, open a pull request titled `release: X.Y.Z`, and merge it.
2. Tag the merged commit `vX.Y.Z` and push the tag.
3. Create the GitHub release for the tag as a draft. A draft has the upload URL but does not trigger the packages workflow.
4. Run `packaging/arch/release.sh` from `packaging/arch/`. It builds `shisa-X.Y.Z.tar.gz` from the tag, writes its sha256 into `PKGBUILD`, writes `.SRCINFO`, and prints the upload URL. Upload that exact tarball to the draft release before `makepkg` can download it.
5. Commit the checksum.
6. Publish the release with generated notes. Publication triggers the packages workflow. The [release notes workflow](../.github/workflows/release-notes-label.yml) adds `skip-changelog` to release and post-release housekeeping pull requests and removes it when a pull request is retitled away from housekeeping, and [.github/release.yml](../.github/release.yml) keeps that label out of the generated notes. Check that only feature pull requests appear.
7. Once the packages workflow finishes, record the result in [Verification state](#verification-state). Title the follow-up pull requests `packaging: X.Y.Z checksum and release record` or `docs: record the X.Y.Z release`.
8. Copy `PKGBUILD`, `shisa.install`, and `.SRCINFO` to the AUR checkout and build once in a clean chroot with `extra-x86_64-build` or `paru -S --chroot aur/shisa`.

`make-source.sh` checks the tagged workspace version against the PKGBUILD. All five binaries inherit that version, which the settings window compares with the running daemon.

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

Build on the target distribution so the binaries link against compatible system libraries. CI builds inside the matching container. Build all five binaries with Cargo, then package them with nfpm. The version comes from the PKGBUILD for a worktree build or from the release tag in CI.

```sh
version=$(sed -n 's/^pkgver=//p' packaging/arch/PKGBUILD)
out=$(mktemp -d "${TMPDIR:?}/shisa-nfpm.XXXXXXXX")
mkdir -p "$out/bin"
cargo build --release --locked
install -Dm755 target/release/shisad target/release/shisa target/release/shisa-agent "$out/bin/"
install -Dm755 target/release/shisa-settings target/release/shisa-folders "$out/bin/"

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

| Area                                 | State                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Evidence                                                                                                                                                                                     |
| ------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Arch build and `check()`             | Verified through 0.1.17 on 2026-12-26. The release tag archive was built with `makepkg` including `check()` in CI.                                                                                                                                                                                                                                                                                                                                                                                                                            | Packages workflow run 51961676228 passed all five jobs.                                                                                                                                      |
| Arch install and upgrade             | Verified through `0.1.16-1.1` worktree package on 2026-12-25 (formal release archive through 0.1.15-1 on 2026-12-12).                                                                                                                                                                                                                                                                                                                                                                                                                          | `pacman -U` installed `0.1.16-1.1` over `0.1.15-1.1`, `pacman -Qkk` found 0 altered files out of 83, `shisad.service`, `shisa-folders.service` and `shisa-agent.service` ran active across restart and host reboot, and `shisa doctor` reported all checks normal. |
| Arch live window, tray, and settings | On 2026-12-25 (`0.1.16-1.1` worktree package, Plasma 6.8.4 Wayland, PipeWire 1.6.12), folder protection (systemd, Dolphin menu, KDE polkit, unlock/relock, screen-lock relock, reboot relock), GPUI settings (Wayland clicks, Chinese IME, polkit cancel/approve, single-instance reactivation), and PipeWire playback muting (mute/restore and pre-muted preservation) passed. Earlier runs confirmed tray restore on `0.1.14-1.1`, tray states and portal file dialog on `0.1.13-1.1`, and field undo, wrong-password `faillock` and settings prompts on `0.1.11-1.1`. | Live Plasma Wayland confirmation with `shisa doctor` and `shisa folder list`.                                                                                                                |
| Fedora RPM                           | Built and payload-checked through 0.1.17. Live KDE and SELinux checks pending.                                                                                                                                                                                                                                                                                                                                                                                                                                                                | Packages workflow run 51961676228                                                                                                                                                            |
| Debian DEB                           | Built and payload-checked through 0.1.17. Live KDE and AppArmor checks pending.                                                                                                                                                                                                                                                                                                                                                                                                                                                               | Packages workflow run 51961676228                                                                                                                                                            |
| Source archive checksum              | Matches the PKGBUILD for 0.1.2, 0.1.3, 0.1.5, 0.1.6, 0.1.7, 0.1.8, 0.1.9, 0.1.10, 0.1.11, 0.1.12, 0.1.13, 0.1.14, 0.1.15, 0.1.16, and 0.1.17                                                                                                                                                                                                                                                                                                                                                                                                                  | `sha256sum` against the release archive                                                                                                                                                      |
| Clean chroot build                   | Verified on 2026-11-30 for 0.1.11.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `extra-x86_64-build` in a clean chroot, `check()` passed, source sha256 matched the PKGBUILD.                                                                                                |
| AUR package                          | 0.1.16-1 is published. The 0.1.17 update was not published.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | AUR RPC on 2026-12-26.                                                                                                                                                                       |

The 0.1.9 release attached `shisa-0.1.9-1-x86_64.pkg.tar.zst`, `shisa-0.1.9-1.x86_64.rpm`, `shisa_0.1.9-1_amd64.deb`, `SHA256SUMS`, and `shisa-0.1.9.tar.gz`. All three packages matched `SHA256SUMS`, and the source archive's sha256 matched the PKGBUILD. The Fedora and Debian live KDE checks are the main open package checks. The postinstall D-Bus reload warning has only been exercised with a fake `systemctl`. A 2026-11-28 worktree install ran the package postinstall scripts, restarted both services, and left all 55 installed files unchanged under `pacman -Qkk`. The [verification log](testing.md#verification-log) has the tag commit, earlier release runs, and per-build results.

The 0.1.11 release attached `shisa-0.1.11-1-x86_64.pkg.tar.zst`, `shisa-0.1.11-1.x86_64.rpm`, `shisa_0.1.11-1_amd64.deb`, `SHA256SUMS`, and `shisa-0.1.11.tar.gz`. The packages workflow passed all five jobs. The source archive's sha256 `0690c284de4bf6edc31a2552c27dc6129e1af1612b364c27a0540eaf949f5075` matches the PKGBUILD. The Fedora and Debian live KDE checks remain open.

The 0.1.12 release attached `shisa-0.1.12-1-x86_64.pkg.tar.zst` (sha256 `e276d107ce0f0708adfde295828f07e32cc93f72de2ad450db990f0401e02a4b`), `shisa-0.1.12-1.x86_64.rpm` (`18517bc0c89f715be8fc7858d9a8fcea437afded282a56c3b7876cf28ae77a3b`), `shisa_0.1.12-1_amd64.deb` (`967c169a4de9eed1db090850eafad2af5c64f998380f6296a3271f8e4a13de94`), `SHA256SUMS` (`9bbe6ee6ff48d21bac529b8b4cccbbf4fee59717007bed79b525868e36faf643`), and `shisa-0.1.12.tar.gz` (`2dab3dd97507b65895071c195691c6dd57190949a1add79fa9cd281bae74decb`). Packages workflow run 46458022496 passed all five jobs. `sha256sum -c SHA256SUMS` verified all three packages, and the source archive matched the PKGBUILD. Fedora and Debian live KDE checks remain open. At the time of that release, the AUR was at 0.1.8-1.

The 0.1.13 release passed all five packaging jobs. The downloaded Arch, Fedora, and Debian packages matched `SHA256SUMS`, and the source archive matched the merged PKGBUILD. The [release verification log](testing.md#2026-12-03--0113-release) records the asset checksums.

The 0.1.14 release attached `shisa-0.1.14-1-x86_64.pkg.tar.zst` (sha256 `3c7535b1e02b0df7e81a8bfc6ed1c27b7c1866ae210a8f9091dbe5917ae48412`), `shisa-0.1.14-1.x86_64.rpm` (`665736defef1d7ca45aef038d46e506d5a9b7257d22564ec73ff5f14d491d614`), `shisa_0.1.14-1_amd64.deb` (`e6de738af856afd41537a20ce6144bd737bc8ab870166282642f2d59d3fb5b5c`), `SHA256SUMS` (`45ffc49311741387b8baafe8b36749fdad737c2fd81dbe48e98c81f296b8aaed`), and `shisa-0.1.14.tar.gz` (`9206213f97ff537f9ecfc55b4f7f9d93724b0e727b8ab45f177ee00e71916d47`). Packages workflow run 47467864854 passed all five jobs. `sha256sum -c SHA256SUMS` verified all three packages, and the source archive matched the PKGBUILD. Fedora and Debian live KDE checks remain open. At the time of that release, the AUR was at 0.1.13-1.

The 0.1.15 release attached `shisa-0.1.15-1-x86_64.pkg.tar.zst` (sha256 `891a24e31a781ae2756031200e32602d635c26001541505f96e19b340150f533`), `shisa-0.1.15-1.x86_64.rpm` (`4edb87269d2b36ec71c30766f14d7cf813335ba6218b9b51722c3f1539481f80`), `shisa_0.1.15-1_amd64.deb` (`094dd71201e335f3732b348c89dd5dc62f84c0f142eaa743a2534bd25e3b0bbc`), `SHA256SUMS` (`5a4b3ba4912533f4584691a9c5643558e543acc7d678679f0322284d96ce0f7f`), and `shisa-0.1.15.tar.gz` (`0a88c37cabf82d0e2e418d0824a419fce5745374d8444ac95ba9bc2b5bcab32e`). Packages workflow run 48959184948 passed all five jobs. `sha256sum -c SHA256SUMS` verified all three packages, and the source archive matched the PKGBUILD. The generated notes list pull requests #103 to #116 and exclude release pull request #117. The AUR was left at 0.1.14-1.

The 0.1.16 release attached `shisa-0.1.16-1-x86_64.pkg.tar.zst` (sha256 `e0ac47e57d18657b2d347142bdd7056dff0d1c1380665c66426f65f2dba7bcbb`), `shisa-0.1.16-1.x86_64.rpm` (`1a0c4f457874d8198b023b422bbf1c902f7d86f9c2dd1834b88305278aa21441`), `shisa_0.1.16-1_amd64.deb` (`c6290d0405e5fc2635c69d12544f2a378669e6fd119fb660d9bbe258d5db2c6c`), `SHA256SUMS` (`c0ec511e436111697a732ac775b0674f6a905ab1f69a6450fdc479702937858f`), and `shisa-0.1.16.tar.gz` (`8573f45cb7acde122e130d544853779080d584675e37d74dbf684162c823155e`). Packages workflow run 50500802768 passed all five jobs. `sha256sum -c SHA256SUMS` verified all three packages, and the source archive matched the PKGBUILD. The generated notes list pull requests #119 to #121 and exclude release pull request #122. The AUR was left at 0.1.15-1.

The 0.1.17 release attached `shisa-0.1.17-1-x86_64.pkg.tar.zst` (sha256 `2b664150171ddabb6f8f36c6efdd24be9d18e9f285e14ea1cea856a4a48386a6`), `shisa-0.1.17-1.x86_64.rpm` (`e7d97fad5f756a04ab624e9789e5bd7cf8393821c00a165ce61b7be77ba9a42f`), `shisa_0.1.17-1_amd64.deb` (`61e92be8c4c6cd4c989a095122426fa780a0f7a7b659225a073eadfc187a68d3`), `SHA256SUMS` (`c7f337783921418e00691c965da02de2a63736d2823eeaa631723b225922294d`), and `shisa-0.1.17.tar.gz` (`948be5d7d5599dd4cea568e1a2f47b98626e0a5cf7a32151841d24b76343ac56`). Packages workflow run 51961676228 passed all five jobs. `sha256sum -c SHA256SUMS` verified all three packages, and the source archive matched the PKGBUILD. The generated notes list pull requests #124 to #127 and exclude release pull request #128. At the time of that release, the AUR was at 0.1.16-1.

The repository-audit Arch package passed `check()` and payload inspection. Its extracted CLI and session agent passed smoke tests, including the agent's virtual KWin integration test. It was installed with `pacman -U`; both services restarted active, `pacman -Qkk` reported 0 changed files out of 55, and the running daemon reported `0.1.10`. An isolated KWin Wayland session verified launch, lock, window concealment, restore-panel restoration, notification file undo, and settings exit on a screen-lock hint. The actions were dispatched through AT-SPI, not a physical pointer.

## Distribution-specific verification

The Fedora and Debian packages are built by CI, but their window layer and Fedora's SELinux policy are not verified on a live KDE session yet. Treat them as untested until the checks below are recorded.

- Fedora KDE: install the RPM, set the password, enable both services, lock a protected window, restore it inside and outside the grace period, and check `ausearch -m avc -ts recent` for SELinux denials from `fanotify_init`, `fanotify_mark`, `/proc/<pid>/exe`, or `/etc/shadow`. If a denial appears, the package needs a policy module or a documented unconfined service label.
- Debian KDE: install the DEB and run the same window checks. AppArmor has no Shisa profile, so no policy change is expected.
- The Debian 12 builder provides a binary build baseline. Debian 12's [stock desktop is Plasma 5](https://packages.debian.org/bookworm/plasma-workspace). Debian 13's [Plasma 6 desktop](https://packages.debian.org/trixie/plasma-workspace) and [KConfig editor package](https://packages.debian.org/trixie/libkf6config-bin) provide a target for the live verification.
- Both: record the KWin version from `kwin_wayland --version` with the result. The window script is tested against KWin 6.8.3 on Arch.
- The Fedora RPM is built on the current `fedora:latest` image and the Debian DEB on `debian:12`. The Fedora package therefore targets that Fedora release and newer. A broader Fedora range needs an older build image.

The published `0.1.17-1` release package was not installed locally. The `0.1.16-1.1` worktree package (including the isolated folder-client test fix) passed local `makepkg` `check()` and live Arch Plasma 6.8.4 Wayland verification on 2026-12-25. The postinstall D-Bus reload warning was exercised with a fake `systemctl`.

## Installation and upgrade verification

With approval, install with `pacman -U` on Arch, `dnf install` for the RPM, or `apt install` for the DEB. Set a separate app-lock password on first install as shown in the [README](../README.md#quick-start). The packages do not restart a running `shisad`, `shisa-agent`, or settings window, so after an upgrade:

1. With approval, restart `shisad.service` and the user unit `shisa-agent.service`.
2. Close both settings and restore windows, then run `/usr/bin/shisa-settings`.
3. Restart `plasma-plasmashell.service` after a tray icon change so Plasma drops its cached pixmaps. The agent does not need a restart unless its binary changed.
4. Run `pacman -Qkk shisa`, `rpm -V shisa`, or `dpkg -V shisa`. On Arch, expect 0 changed files.
5. Confirm `/etc/shisa/users` is 0700 and the files under it are 0600. The 0.1.3 install script migrated these modes.
6. Check that `Diagnostics` reports the package version and that `shisad.service`, `shisa-folders.service` and the user unit `shisa-agent.service` are active.
7. In an approved test session, use a disposable local folder to check the Dolphin menu, password prompts and `shisa folder list`. Verify that `shisa lock` locks the folder again. Unprotect the test folder and confirm its original contents are accessible.

The libalpm hook marks a replaced protected file's new inode during the transaction, before the daemon's 30-second poll. A settings-only package does not need a service restart, because the settings assets are compiled into `shisa-settings`. Follow [Tests and verification](testing.md) for the behavioral checks after an upgrade.

`/etc/shisa` and `/etc/shisa/users` are created by `shisad.service` at startup, not by the install script. Uninstall keeps both, plus the `shisa-lock` account. Remove them by hand if needed. The old `/etc/pam.d/shisa` is no longer part of the package. A modified copy is left as `.pacsave` and `post_upgrade` only warns about it.

Before uninstalling, remove each user's registrations with **Unprotect** in **Extensions → Folder protection** and use **Undo changes** in **Extensions → File changes** to restore Shisa's notification and recent-file settings. Run both while the services are available. A clean stop releases mounts. The package manager leaves the private registry directory `/var/lib/shisa-folders` in place, so remove it manually after stopping the services and verifying no cover mounts remain (see [Manual recovery](subsystems/folder-protection.md#manual-recovery)).

## Dependency advisories

On 2026-11-22, the two open Dependabot alerts were reviewed.

- `atty` GHSA-g98v-hv3f-hcfr / RUSTSEC-2021-0145 entered only as a build dependency of `ksni 0.2.2`: `dbus-codegen 0.9.1` and `clap 2.34.0` pulled in `atty 0.2.14`. The agent now uses `ksni 0.3.7`, which speaks zbus directly. `cargo tree -i atty` reports that no package matches, and `Cargo.lock` contains neither `atty` nor `dbus-codegen` nor `clap 2`. The advisory is Windows-only and build-time, so the agent binary's runtime behavior is unchanged. The change was verified with the full check list and a local `0.1.3-1.1` package that installed with `pacman -Qkk` reporting 0 changed files out of 49, and with live tray, menu, settings, and restore checks.
- The former Tauri shell pulled in `glib 0.18.5` (GHSA-wrw7-89jp-8q8g / RUSTSEC-2024-0429) through GTK. The GPUI migration removed that dependency and the separate shell lockfile.
