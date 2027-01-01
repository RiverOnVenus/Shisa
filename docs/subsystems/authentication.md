# Authentication

## Flow

```mermaid
sequenceDiagram
  participant X as Caller
  participant K as Kernel
  participant S as shisad
  participant P as polkitd
  participant A as Desktop authentication agent
  X->>K: execve(protected app)
  K->>S: Permission event
  S->>S: Check instances and tickets
  alt Authentication required
    S->>P: CheckAuthorization(subject, action, details)
    P->>A: Start authentication
    A-->>P: User input, helper runs PAM
    P-->>S: Authorization result
  end
  S->>K: Allow or deny
  K-->>X: Resume exec or return EPERM
```

## Policy and identity

shisad calls `CheckAuthorization` as root. The desktop agent prompts for the password, and polkit's helper hands it to PAM. Shisa has no password store or authentication UI.

The [polkit action file](../../data/io.github.RiverOnVenus.Shisa.policy)
sets the prompt cadence. Launch and `Unlock` ask each time they need a
polkit decision. A settings authorization can be retained for the same
process until polkit's `ExpirationSeconds` elapses.

[Folder protection](folder-protection.md) uses separate `folder-protect`,
`folder-unlock` and `folder-remove` actions. Each uses `auth_admin` for
local sessions, with no retained authorization or launch ticket. Locking
an existing registration needs no prompt. Before dispatching an authorized
operation, `ManagerIface::folder` checks the caller's settings generation
and folder operation counter again. A global lock, screen lock or intervening
folder operation invalidates the pending authorization.

polkit converts the `system-bus-name` subject to the caller's `unix-process` (PID and start time) before it stores or looks up a retained change authorization. The decision therefore belongs to the settings process, not to one connection, and it is not tied to the request details, so it also covers a change to another app from the same window. polkit removes it when the process vanishes or the period expires.

The settings process calls `RegisterSettings` on a dedicated system-bus connection and watches for `SettingsLocked`. A global `Lock`, including Lock protected apps from the tray or the CLI, and a screen lock send that signal to the registered process. When the process has attempted a settings change and may hold polkit's retained `auth_admin_keep` decision, it exits immediately to end that process-keyed decision, so a desktop handed over after Lock protected apps cannot change protection without the app-lock password. When the process has not attempted a change, it holds no retained decision, so it closes the invalidated registration connection (allowing the daemon to prune its slot), remains resident, and registers a fresh connection for future changes. A registered process whose change arrives after the lock is refused with `settings locked, reopen Shisa Settings`. The process snapshots `SettingsGeneration` before and after it subscribes and registers, so a lock in that gap invalidates the registration even though the daemon had no destination to signal. A second read that fails because the daemon vanished also invalidates it, exiting if a change was attempted or rewatching otherwise. If the process misses a later signal, the period still bounds the decision.

The process stays resident after its windows close, and `shisa-agent` prewarms a windowless resident instance (`--background`) after graphical-session startup, so tray clicks open a window without repeating process startup and system font loading. Any settings change attempt marks the process before sending the privileged request because polkit can store its retained decision even when the change later fails or a lock arrives mid-prompt, so closing the last window or receiving an invalidation after a change attempt exits the process immediately and ends that decision. A process that has not made a change holds no retained decision.

The settings process also watches the owner of the daemon's bus name. A daemon restart creates an empty settings registry, and the bus keeps this subscription alive across the owner change, so an owner change invalidates the registration, exiting when a change was attempted and closing and reregistering otherwise. That ends any process-keyed decision instead of leaving a process whose later changes a lock cannot refuse.

A screen lock invalidates registered settings clients under the same commit mutex as the generation change. A delayed signal cannot extend the invalidated client's authorization. The signal destinations are captured at lock time. An established settings watcher also exits if its lock signal stream closes.

Each account has a shared limit for registered and locked connections. A lock keeps these slots until the connections end. Registration removes only names the bus confirmed were disconnected. The daemon refuses new registrations while the slots are full. The settings process submits changes only through its confirmed registration and sends them to the exact daemon instance that registered it.

The installed rule `49-shisa-admin.rules` selects `unix-user:shisa-lock` for those actions only. The administrator sets or changes its separate password with `sudo passwd shisa-lock`. The account starts locked and has no login shell or home directory.

Use `unix-process` with the pending exec caller's PID and start time for launches. Use `system-bus-name` with the caller's unique bus name for settings changes and `Unlock`. Avoid `unix-session` due to [polkit issue #699](https://github.com/polkit-org/polkit/issues/699). For processes in `user@.service`, polkit can find the user's graphical session by UID.

The prompt receives the app ID and display name, and the policy substitutes `$(app)` into the action message. When `unlock_all_on_auth` is enabled and authenticating the app will also grant tickets to other protected apps, the substituted display name notes that other protected apps will also be unlocked. Global changes use Shisa Settings as the display name. The desktop agent and compositor manage prompt focus. Alt+Tab can switch to it.

Concurrent launches of one app share a check. The daemon reserves live
worker capacity until the authorization and cancellation calls return, even
if the request already left the wait table. The launch and settings check
budgets are independent.

## Completion and cancellation

- Authorization resumes the pending operation. A prompt dismissal or a polkit refusal rejects it and records `denied`.
- A lock refuses an answer that was already on its way. Each held launch and explicit unlock records the user's and the app's lock generation when it starts. A global lock advances the user's generation, a single-app lock advances that app's, and a screen lock advances the user's launch generation only when it clears state. Settings changes also record a separate settings generation, which every global or screen lock advances even when launch tickets are kept. An answer that crosses the lock is refused, and a revoked held launch is denied. The session agent's restore pins the generations it read with its ticket check, so a lock that starts while the restore waits in the agent's queue is refused when the request registers, not only when its answer arrives. A settings change checks both generations and writes the file under the same mutex a lock takes, so the change either lands before the lock or not at all. The activity record reports `revoked` for a launch the lock denied.
- The default wait is 60 seconds, configurable with `prompt_timeout_seconds`. On expiry the daemon rejects the operation and calls `CancelCheckAuthorization` on the same persistent bus connection that started it. Late approval cannot authorize the request. The activity record reports `timeout` or `cancelled`. Every method call on that connection carries a timeout of the request's remaining wait plus two seconds, so a check thread cannot wait on the bus forever.
- A check error, including a bus error, rejects the request immediately and records `failed`.

The system PAM policy controls failure accounting. On systems using `pam_faillock`, incorrect passwords, cancellation, and timeout can count against the separate `shisa-lock` account. The threshold and lockout duration depend on the system. On Arch, `pam_faillock` defaults to `deny=3` and `unlock_time=600`, so an untouched lockout ends after about ten minutes. To clear the count immediately, run `sudo faillock --user shisa-lock --reset`. The reset changes neither the password nor the login account.

`shisad` exposes `FaillockStatus` on the manager D-Bus interface by reading `/etc/security/faillock.conf` and `/var/run/faillock/shisa-lock` (Linux-PAM `struct tally` records, verified on `pam 1.7.3-1`) on its blocking worker pool. If the tally or config file cannot be read or parsed, it reports `known = false` rather than claiming unlocked. `shisa doctor`, `shisa-settings` (health indicator, General notice, Diagnostics, and authentication error banners), `Restore`, `shisa-cli` (`unlock`/`protect`/`unprotect`), and `shisa-agent` (rate-limited desktop notification on launch refusal or tray unlock failure) check this status and show the remaining duration alongside `sudo faillock --user shisa-lock --reset`.

When there is no graphical authentication agent, `shisa unlock <app-id>` can start `/usr/bin/pkttyagent --process <its-pid> --notify-fd <fd>` for terminal authentication. The absolute path keeps a user-writable directory earlier in PATH from supplying the helper, and Arch, Fedora, and Debian install it there. Unlock applies only to protected apps. The ticket cannot authorize a settings change.

## Verification

See [Tests and verification](../testing.md) for integration tests and live prompt checks.

The [verification log](../testing.md#verification-log) records tests
against the real KDE agent, `pkttyagent`, and PAM. A live manual lock while
an authentication request is already waiting remains a separate check.
