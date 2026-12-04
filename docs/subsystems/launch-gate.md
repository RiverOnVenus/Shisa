# Launch gating

## Mechanism

shisad uses fanotify `FAN_OPEN_EXEC_PERM`. The kernel pauses the caller while opening an executable and waits for the daemon's decision. This event has been available since Linux 5.0 and requires `CAP_SYS_ADMIN`.

Marks apply to the inodes of protected files. Unmarked applications launch without involving Shisa. Before marking an open descriptor, shisad checks that it refers to a regular file and excludes shells, interpreters, systemd, and Shisa executables. The check compares the opened inode with the known system programs as well as names, so renaming a hard link does not hide a shell or interpreter. The check and the mark refer to the same inode even if the path is replaced in between.

Symlinks and hard links to the same inode are covered. A copied binary has a different inode. If the bounded fanotify queue overflows, Linux can allow discarded permission events without a decision. The daemon logs `FAN_Q_OVERFLOW`. See the [threat model](../architecture.md#threat-model).

## Protected path resolution

shisa-core derives protected paths from an app's desktop entry. Settings lists the result and lets the user edit it.

- Native apps use the executable from each `Exec` line, including desktop actions. Resolve it through `PATH` and then resolve the filesystem path. A `PATH` entry with no execute bit at all is skipped, so an ordinary data file cannot shadow the program actually started.
- Wrapper scripts are marked at the script inode. Executing the wrapper triggers the event. Passing it as a file argument to an interpreter does not.
- Shared runtimes such as Electron are left unmarked to avoid locking unrelated apps. The resolver marks app-specific wrappers and settings reports the coverage gap for direct runtime invocation.
- Flatpak resolution reads the app command from deployment metadata and marks the entry executable. The shared `flatpak` executable stays unmarked. The parser accepts global options before `run`. Resolution follows `--user` and `--system` to the matching default root and uses `current/active` and the metadata command. The user root is `flatpak` under the effective `XDG_DATA_HOME`, which defaults to `~/.local/share`. The system root is `/var/lib/flatpak`. A `--branch` or `--arch` that differs from the `current` link, a `--command` that names another file, a named `--installation`, or an explicit `--app-path` is not confirmed. The default entry is still listed so the app can be protected and its paths edited, and settings says the marked entry may differ from the binary that runs and asks for the actual path. Inode marks also apply inside the sandbox's mount namespace.
- Portable resolution reads the app id from `PORTABLE_CONF`, or its legacy name `_portableConfig`, and reads the configuration with Portable's own precedence: an absolute config path, then `$XDG_CONFIG_HOME/portable/info/<id>/config.toml`, then `/usr/lib/portable/info/<id>/config.toml`. An absolute path outside the system directories must belong to the account, the same rule as a desktop file read on its behalf. A relative value is treated as an app id because the launcher's working directory is not known. It marks `[exec].target`. An absolute target under `/usr/bin` is looked up in the app's private `bin` layer when `exec.overlay` is set, like a bare target. Other absolute targets are used as they are. A bare target is looked up first in the private layer when `exec.overlay` is set, then in `PATH`. A relative target is left unresolved because it depends on the sandbox's working directory. The shared `portable` binary stays unmarked, and a target that resolves back to it is not marked either.
- For `env VAR=value program`, skip `env` and its assignments when locating the executable.
- Desktop entries that launch the same executable can share a protected path. To distinguish a shared runtime, group commands by inode, then compare the first argument that is neither an option nor a desktop field code, together with any `env` assignments. Different `app.asar` arguments are one example. Entries shadowed by an earlier data directory for the same desktop ID do not count as separate apps. Entry points that execute different inodes require separate marks.

The resolver reads `XDG_DATA_HOME`, `XDG_DATA_DIRS`, `XDG_CONFIG_HOME`, `PATH`, and the locale (`LC_ALL`, `LC_MESSAGES`, `LANG`) from the user's systemd manager process and falls back to standard directories if the manager is missing. Only the process in the account's `user@<uid>.service/init.scope` with the account's real uid supplies that environment. A file read on the account's behalf is judged by the path of the opened descriptor. A root-owned resolved path under `/usr`, `/opt`, or `/var/lib/flatpak` may be read for any account. Anything else must belong to the account. A symlink in a system directory that leads elsewhere therefore does not bypass the owner check. A scan visits at most 8,192 directory entries and reads at most 8 MiB of text. It follows symlinked desktop files, skips symlinked directories, and does not descend below three directory levels. For localized `Name[locale]` it tries `lang_COUNTRY` before `lang`.

The daemon checks protected paths every 30 seconds and refreshes marks when an inode changes or a missing path reappears. A path that remains unavailable does not cause repeated full reloads. This covers Flatpak deployments, Portable targets, and manual file replacement. A configuration file that failed to read or parse is retried on the same tick, backing off to half an hour while the failure repeats. Each failed reload refreshes marks from the last good policy. A successful mark covers an executable replaced during the failure. A failed mark preserves prior coverage when the path still resolves to a known marked inode. Repairing the file restores the configured policy without a signal. The Arch package also ships a post-transaction hook that reloads a running daemon after a pacman upgrade. The Fedora and Debian packages run the same reload from their package postinstall, and the 30-second path check covers an upgrade whose package script did not run.

The system-directory read exception applies only to files owned by root. The mark-time exclusion check uses the inode from the opened descriptor's `fstat` even if its path changes.

## Launch decisions

Before exec completes, `/proc/<pid>/exe` still identifies the caller's old process image.

1. Look up the app by the executable inode. Allow unknown inodes and apps unprotected for the caller's UID.
2. Allow execution from an existing app instance or when the caller's current image is itself a protected executable of the same app.
3. For a valid ticket, allow the launch and register an instance.
4. Otherwise, suspend the request and ask polkit. Authorization issues a ticket, registers an instance, and resumes the original exec with its original arguments, environment, terminal, and cgroup. Refusal, cancellation, and timeout return `EPERM` to the caller.

A permission event whose file descriptor cannot be inspected is denied. The event exists only for a marked inode, so an unidentified file cannot be assumed unprotected.

Waiting callers sleep in exec and can be killed by a signal. The default wait is 60 seconds. The event loop answers every event and delegates authentication to separate work. Excess pending launches are refused once they reach 64 per app or 256 per user.

On daemon exit the kernel releases pending events and removes marks. systemd uses `Restart=always`, and the tray reports daemon availability. The service uses `Type=notify` and `WatchdogSec=10` with a heartbeat every five seconds to recover from event-loop stalls. Root can temporarily disable launch protection by stopping `shisad` from a TTY.

## Tickets and instances

Tickets are stored in memory by user and app. The grace period starts on authorization. A zero grace period allows the pending launch once. An explicit `shisa unlock` without a pending launch issues a one-use ticket that expires after the configured wait limit.

Manual locking revokes tickets and window allowance. It also refuses authentication that was already waiting: the launch records the user's and app's lock generations when it is decided, and an answer that crosses a lock is denied. Focus-loss hiding revokes only the window allowance, so the ticket and its grace period survive the hide. When all active graphical sessions for a user are locked, shisad clears both states unless `clear_on_screen_lock` is disabled. It reacts to logind signals and checks `LockedHint` every two seconds as a fallback, which limits how long a complete missed lock cycle can go unobserved. A session whose properties cannot be read keeps its last known state and marks that sweep unknown for its user, so a logind error cannot look like a complete lock. Daemon restart clears tickets. Ticket expiry alone affects subsequent launches and leaves existing window allowance in place.

An instance records the PID and start time of the admitted process. Its descendants qualify while that process is alive. The descendant check walks at most 64 ancestors, so a process deeper in the tree than that is not recognised as part of the instance and asks for authentication. Grace-period expiry and screen locking leave instances intact. After a daemon restart the instance table is empty, but an already-running app can still execute its own protected image.

## Autostart

Protected autostart apps prompt by default. With `autostart = "allow"`, the daemon allows a matching `app-<id>@autostart.service` cgroup during the first 30 seconds of the session, using systemd escaping such as `\x2d` for hyphens. Settings explains that processes under the same account can imitate this unit name.

## Coverage limits

Already-open windows are handled by [window management](window-management.md). Launch gating covers executions of marked inodes. Copied binaries, direct runtime invocation, app data access, and Steam game executables without configured protected paths fall outside that coverage. Portable's `/usr/bin` is a read-only overlay of the host directories. An absolute target such as `/opt/wechat/wechat` is a bind mount of the host inode, so a mark applies inside the sandbox. A target in the app-private `bin` layer is reached through overlayfs. The verification below exercised execution from that layer through the real user service. A denied Portable launch can also leave Portable's controller and an empty sandbox alive, so a later launch connects to that sandbox without executing the target again. The daemon sends `LaunchRefused` to the session agent, which resolves the controller's sandbox id from the desktop entry and its selected Portable config, then stops it. A retry starts cleanly. The signal is omitted while the app still has a live instance, so a refused second launch cannot stop a running sandbox. If the agent is not running, stop the controller manually with `busctl --user call top.kimiblock.portable.<id> /top/kimiblock/portable/daemon top.kimiblock.Portable.Controller Stop` before retrying. Use separate system accounts to isolate application data.

## Verification

The policy-core rules on this page are cataloged with their checks in
[Policy invariants](../invariants.md).

Resolver tests cover a shared runtime reached through different hard links and the owner check for files under system roots. The revalidation test covers two configured paths converging on one marked inode, which leaves the previous inode stale even though both paths still lead to a mark.

See [Tests and verification](../testing.md) for allow, deny, file replacement, and terminal entry-point checks. Live checks confirmed that execution from inside a Flatpak sandbox hits the host inode mark and that hard links and symlinks share coverage. Isolated Flatpak runs under a custom `XDG_DATA_HOME` checked allow and deny on the default branch and on a non-default branch with its path set explicitly. See [Arch packaging](../packaging.md#installation-and-upgrade-verification) for the upgrade re-marking check.

The repository-audit package passed `tests/gate.sh` with 0 failures in a private virtual KWin session. That run covered EPERM denial, symlink and hard-link execution, instances, one-use tickets, replacement by rename, the 30-second re-mark, SIGHUP reload, a broken config, a non-root config, KWrite's desktop-entry denial and allow, and daemon shutdown. The 0.1.13-1.1 worktree package passed a real KDE polkit WeChat launch on 2026-12-04. Cancelling the prompt left no Portable sandbox, and the retry opened after authentication.

Portable resolution is covered by resolver tests for config precedence, absolute and bare targets, the private `bin` layer, path lookup, broken and missing configs, the app-id path guard, and a target that resolves back to the runtime. Against the installed packages, `com.tencent.wechat` resolves to `/opt/wechat/wechat`, and Discord and QQ resolve to their wrapper plus the private `bin` layer. An isolated read-only overlay with the host `/usr/bin` below the app-private `bin` layer produced a fanotify file identity matching the registered private-layer inode. Portable 20.2 also launched a temporary app through the real user service manager with that layout. The temporary shisad saw the marked private-layer executable, rejected it on refusal, and ran it on approval. The temporary app required an explicit stop between the two attempts. The latest installed chat apps and the agent's automatic cleanup were outside this run.

The service sandbox keeps the system bus, the SIGHUP reload, and interception working under `SystemCallFilter=@system-service fanotify_init fanotify_mark` with `SystemCallErrorNumber=EPERM`. On systemd 262.2, `systemd-analyze syscall-filter` lists `fanotify_init` and `fanotify_mark` in `@privileged` only, not in `@mount`, so the unit has to name them explicitly.
