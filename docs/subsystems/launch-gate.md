# Launch gating

## Mechanism

shisad uses fanotify `FAN_OPEN_EXEC_PERM`. The kernel pauses the caller while opening an executable and waits for the daemon's decision. This event has been available since Linux 5.0 and requires `CAP_SYS_ADMIN`.

Marks apply to the inodes of protected files. Unmarked applications launch without involving Shisa. Before marking an open descriptor, shisad checks that it refers to a regular file and excludes shells, interpreters, systemd, and Shisa executables. The check compares the opened inode with the known system programs as well as names, so renaming a hard link does not hide a shell or interpreter. The check and the mark refer to the same inode even if the path is replaced in between.

Symlinks and hard links to the same inode are covered. A copied binary has a different inode. If the bounded fanotify queue overflows, Linux can allow discarded permission events without a decision. The daemon logs `FAN_Q_OVERFLOW`. See the [threat model](../architecture.md#threat-model).

## Protected path resolution

The [desktop resolver](../../crates/shisa-core/src/desktop.rs) derives paths
from desktop entries. Settings shows configured paths and which ones are
actually marked. Shared runtimes stay unmarked to avoid gating unrelated apps.
Executing a wrapper triggers its mark. Passing it to an interpreter does not.

- [Flatpak resolution](../../crates/shisa-core/src/desktop/flatpak.rs) uses
  deployment metadata. When the launcher selects an entry the resolver cannot
  confirm, settings warns that the default entry it offers may differ from
  the executable that actually runs.
- Portable's private `bin` layer can shadow host paths. The resolver follows
  Portable's config precedence. Relative targets are left unresolved because
  their meaning can depend on the sandbox's working directory.
- Generated GIO URL handlers are treated as aliases only when their identity
  agrees with the packaged launcher. Otherwise a hidden entry can represent
  a separate app using the same runtime.

The resolver and file reader use the target account's environment and check
ownership after resolving the opened descriptor. The system-directory
exception applies only to root-owned files. The mark-time exclusion check
also uses the opened inode.

[Revalidation](../../crates/shisad/src/load.rs) refreshes marks when the
target changes. A failed reload uses the last good policy, so a bad config
does not stop a replaced executable from being marked again.

## Launch decisions

Before exec completes, `/proc/<pid>/exe` still identifies the caller's old process image.

[`State::decide`](../../crates/shisad/src/policy.rs) chooses the allow reason
or requests authentication. An authorized held exec resumes with its original
arguments, environment, terminal and cgroup. Refusal, cancellation and timeout
return `EPERM`.

A permission event whose file descriptor cannot be inspected is denied. The event exists only for a marked inode, so an unidentified file cannot be assumed unprotected.

Waiting callers sleep in exec and can be killed by a signal. The default wait is 60 seconds. The event loop answers every event and delegates authentication to separate work. Excess pending launches are refused once they reach 64 per app or 256 per user.

On daemon exit the kernel releases pending events and removes marks. systemd uses `Restart=always`, and the tray reports daemon availability. The service uses `Type=notify` and `WatchdogSec=10` with a heartbeat every five seconds to recover from event-loop stalls. Root can temporarily disable launch protection by stopping `shisad` from a TTY.

## Tickets and instances

Tickets are stored in memory by user and app. The grace period starts on authorization. A zero grace period allows the pending launch once. An explicit `shisa unlock` without a pending launch issues a one-use ticket that expires after the configured wait limit. Setting `grace_until_lock = true` (globally or per app) issues tickets with no expiry timer, so they stay valid until a manual lock, screen lock (when `clear_on_screen_lock` is enabled), policy change, or daemon restart.

When `unlock_all_on_auth = true` is set in `[global]`, authenticating any protected app also issues launch tickets for every other protected app of that user whose effective grace period is non-zero, using each app's own grace policy. Apps with a zero grace period (`grace_seconds = 0`) are skipped so they continue to prompt on every launch. Window allowance is granted only for the authenticated app itself, so hidden windows of other apps remain concealed until the user launches or restores them without another prompt.

Manual locking revokes tickets and window allowance. It also refuses authentication that was already waiting: the launch records the user's and app's lock generations when it is decided, and an answer that crosses a lock is denied. Focus-loss hiding revokes only the window allowance, so the ticket and its grace period survive the hide. When all active graphical sessions for a user are locked, shisad clears both states unless `clear_on_screen_lock` is disabled. Logind tracking covers every active graphical session, including users who only registered folders. It reacts to logind signals and checks `LockedHint` every two seconds as a fallback, which limits how long a complete missed lock cycle can go unobserved. A failed property read preserves that user's previous complete sweep and skips lock transitions for it, so a later complete sweep still observes the lock. Daemon restart clears tickets. Ticket expiry alone affects subsequent launches and leaves existing window allowance in place.

An instance records the PID and start time of the admitted process. Its descendants qualify while that process is alive. The descendant check walks at most 64 ancestors, so a process deeper in the tree than that is not recognised as part of the instance and asks for authentication. Grace-period expiry and screen locking leave instances intact. After a daemon restart the instance table is empty, but an already-running app can still execute its own protected image.

## Autostart

Protected autostart apps prompt by default. With `autostart = "allow"`, the daemon allows a matching `app-<id>@autostart.service` cgroup during the first 30 seconds of the session, using systemd escaping such as `\x2d` for hyphens. Settings explains that processes under the same account can imitate this unit name.

## Coverage limits

Already-open windows are handled by [window management](window-management.md). Launch gating covers executions of marked inodes. Copied binaries, direct runtime invocation, app data access, and Steam game executables without configured protected paths fall outside that coverage. Portable's `/usr/bin` is a read-only overlay of the host directories. An absolute target such as `/opt/wechat/wechat` is a bind mount of the host inode, so a mark applies inside the sandbox. A target in the app-private `bin` layer is reached through overlayfs. The verification below exercised execution from that layer through the real user service. A denied Portable launch can also leave Portable's controller and an empty sandbox alive, so a later launch connects to that sandbox without executing the target again. The daemon sends `LaunchRefused` to the session agent, which resolves the controller's sandbox id from the desktop entry and its selected Portable config, then stops it. A retry starts cleanly. The signal is omitted while the app still has a live instance, so a refused second launch cannot stop a running sandbox. If the agent is not running, stop the controller manually with `busctl --user call top.kimiblock.portable.<id> /top/kimiblock/portable/daemon top.kimiblock.Portable.Controller Stop` before retrying. Use separate system accounts to isolate application data.

## Verification

The policy-core rules on this page are cataloged with their checks in
[Policy invariants](../invariants.md).

[Resolver tests](../../crates/shisa-core/src/desktop/tests.rs) cover
entry points and path selection. The [verification log](../testing.md#verification-log)
records real kernel, Flatpak, and Portable runs. The
[Arch packaging reference](../packaging.md#installation-and-upgrade-verification)
records upgrade re-marking. [`tests/portable-gate.sh`](../../tests/portable-gate.sh)
exercises Portable's user service and cleans up its temporary instances.

The service sandbox keeps the system bus, the SIGHUP reload, and interception working under `SystemCallFilter=@system-service fanotify_init fanotify_mark` with `SystemCallErrorNumber=EPERM`. On systemd 262.2, `systemd-analyze syscall-filter` lists `fanotify_init` and `fanotify_mark` in `@privileged` only, not in `@mount`, so the unit has to name them explicitly.
