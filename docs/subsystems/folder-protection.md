# Folder protection

The [user guide](../../README.md#folder-protection) covers Settings, Dolphin and the CLI. A lock restricts new lookups through a directory path. Shisa never walks the directory tree or rewrites the files. The amount of video data therefore does not determine the work of a lock or unlock.

## Registration and access

The [manager](../../crates/shisad/src/bus.rs) derives the UID from the system bus. `Folder(action, path)` accepts four operations for that account.

| Operation   | Authorization    | Effect                                                            |
| ----------- | ---------------- | ----------------------------------------------------------------- |
| `protect`   | `folder-protect` | Record the original directory, then lock it.                      |
| `lock`      | None             | Cover a registered directory. Repeated locks keep a single mount. |
| `unlock`    | `folder-unlock`  | Detach the cover and keep the registration.                       |
| `unprotect` | `folder-remove`  | Release the cover before deleting the registration.               |

The [registry](../../crates/shisad/src/folders/registry.rs) holds up to 64 disjoint paths per non-root UID. The home directory must resolve through NSS to `/home/<user>`. A path under the home directory must be a strict descendant on the same mount. Other paths must sit below a supported mount whose root the account owns. Each candidate must pass ownership checks from the home directory or that mount root down. The helper accepts ext4, Btrfs, XFS and F2FS when the kernel supplies mount IDs and directory creation times. It refuses symbolic links, mount points and paths through other mounts.

The [Linux backend](../../crates/shisad/src/folders/linux.rs) opens one component at a time with `O_PATH`, `O_DIRECTORY` and `O_NOFOLLOW`. Before covering a directory it checks the recorded filesystem identity, inode and creation time. Btrfs uses `f_fsid`, which incorporates the subvolume. Other supported filesystems use the device number. A new directory at the same name requires a new registration.

Each slot has its own root-owned, mode-000 directory. The helper bind mounts it over the target using pinned descriptors and checks the resulting state. Before detaching a mount it compares the mounted directory's device and inode with the slot's cover. If a parent moved, release also checks the current path and mount ID from `/proc/self/mountinfo`. A failed check can leave the registration in place. Restore the original path before retrying.

## Lock triggers and failures

`Lock("")` revokes app access and requests a lock of every registered folder for the caller. A screen lock triggers folder locking when all graphical sessions for the user are locked and `clear_on_lock` is enabled. Both bulk locks emit `FoldersChanged` to the user's session agent after running the helper. An app-specific lock, focus loss or ticket expiry leaves folders alone. Unlocking the screen leaves the folders locked.

`ListFolders` reports the observed state of each path. A registered folder can be `unlocked` if the initial mount failed. `unavailable` means the helper could not verify the path, identity or mount. A batch lock continues after an individual failure and reports an error without rolling back successful locks. Inspect `shisa folder list` before handing over the desktop.

## Opening a locked folder in Dolphin

When the user opens a locked folder in Dolphin (for example by double-clicking it in a directory view, activating it in Places, or opening it from Plasma Desktop Folder View), the [session agent folder watcher](../../crates/shisa-agent/src/folders.rs) observes the navigation through Dolphin's session D-Bus interface (`org.kde.dolphin.MainWindow.isUrlOpen`) and wakes immediately on KWin Dolphin window events (`DolphinActivity` in [`gate-script.js`](../../crates/shisa-agent/src/gate-script.js)). It calls `Folder("unlock", path)` on `shisad`, which presents the desktop polkit prompt for `folder-unlock`.

- **Approved:** `shisad` detaches the cover mount and the watcher focuses the folder's view with `openDirectories` and reloads it with `actions/view_redisplay`.
- **Cancelled or refused:** if Dolphin is still displaying the locked folder and its `go_back` action is enabled, the watcher navigates back to the previous directory. Otherwise the open view stays suppressed until Dolphin navigates away, preventing repeated prompts.
- **Already open on lock:** folders that were already open in a Dolphin window when locked or when `shisa-agent` started are marked seen and do not prompt until Dolphin leaves and re-enters the folder.

The Dolphin context menu (`shisa-folder.servicemenu`, with Lock folder, Unlock folder, and Remove folder protection), Shisa Settings, and `shisa folder unlock` remain available for explicit unlocking or for file dialogs outside Dolphin. `shisa folder lock` protects an unregistered folder first.

## Service lifetime

[`shisad.service`](../../data/shisad.service) requests [`shisa-folders.service`](../../data/shisa-folders.service) at startup. The separate helper performs mounts outside the daemon's filesystem sandbox. Only root can reach `/run/shisa-folders/control` through its private parent directory. The [helper](../../crates/shisad/src/folders/main.rs) serializes requests and stores registrations in `/var/lib/shisa-folders/<uid>`. These files contain private paths and survive package removal.

At startup the helper attempts to lock every registration, including folders previously unlocked. It logs failures and continues serving requests. A clean stop runs `--release` with `SERVICE_RESULT=success` and releases covers while retaining registrations. After a failure, the stop hook leaves existing mounts in place for recovery. A service restart can briefly expose paths between release and relock.

## Manual recovery

When a failed stop or broken registration leaves a folder covered, an unprivileged account cannot detach the bind mount. Recover as root:

1. Stop the daemon and helper so mounts are not reapplied while cleaning up (a clean stop of `shisad.service` may already release healthy covers through `PartOf=`):
   ```sh
   sudo systemctl stop shisad.service shisa-folders.service
   ```
2. Find any remaining cover mounts. Each cover directory lives under `/var/lib/shisa-folders/cover-<uid>-<slot>`, so field 4 (the mount root) in `/proc/self/mountinfo` ends with `/cover-<uid>-<slot>`, or `/cover-<uid>-<slot>//deleted` if the cover directory was removed before unmounting:
   ```sh
   sudo awk '$4 ~ /\/cover-[0-9]+-[0-9]+(\/\/deleted)?$/' /proc/self/mountinfo
   ```
3. Detach each confirmed Shisa cover mount at its target path (field 5 of `mountinfo`, decoding `\040`, `\011`, `\012`, and `\134` escapes if present). If a process still holds a reference inside the cover mount, use `umount -l` only after verifying the path is a Shisa cover, then re-run step 2 to confirm no cover mounts remain:
   ```sh
   sudo umount "<mount-target-path>"
   ```
4. Remove the affected user's registration file and empty cover directories only after step 2 reports no remaining cover mounts for that UID:
   ```sh
   sudo rm -f "/var/lib/shisa-folders/<uid>"
   sudo find /var/lib/shisa-folders -maxdepth 1 -type d -name 'cover-<uid>-*' -empty -delete
   ```
   When uninstalling permanently and step 2 reports no remaining cover mounts for any user, remove `/var/lib/shisa-folders` completely with `sudo rm -rf /var/lib/shisa-folders`.

## Protection limits

File contents remain unencrypted. Existing file or directory descriptors, alternate paths and cached previews can still expose data. A process in an already private mount namespace can retain the old view and open new files through it. A lock depends on the mount reaching the process that opens the path.

## Verification

[Registry tests](../../crates/shisad/src/folders/registry/tests.rs) cover overlaps, replacement, restart and partial failures. `folder_authentication_cannot_commit_after_a_lock` and `global_lock_uses_isolated_folder_service_only_when_registered` check revocation and `FoldersChanged` delivery on a private D-Bus. [Dolphin watcher tests](../../crates/shisa-agent/src/folders.rs) and [KWin script tests](../../crates/shisa-agent/tests/gate_script.test.mjs) cover double-click prompting, refresh, back-navigation on cancel, and suppression of folders already open at lock time. `folder_controls_refresh_after_each_change` uses a mock settings backend. The [isolated mount test](../testing.md#isolated-folder-mounts) exercises the helper with the real kernel. See the [verification log](../testing.md#verification-log) for integration gaps.
