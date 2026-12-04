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

Action `io.github.RiverOnVenus.Shisa.launch` uses `allow_active=auth_admin`, `allow_inactive=auth_admin`, and `allow_any=no`, so each launch authorization and each `Unlock` asks again. Action `io.github.RiverOnVenus.Shisa.change` uses `auth_admin_keep` for both. A successful change authorization is kept for the subject and action for `ExpirationSeconds` (300 seconds by default in `polkitd.conf`), so consecutive settings changes do not ask for the password again.

polkit converts the `system-bus-name` subject to the caller's `unix-process` (PID and start time) before it stores or looks up a retained change authorization. The decision therefore belongs to the settings process, not to one connection, and it is not tied to the request details, so it also covers a change to another app from the same window. polkit removes it when the process vanishes or the period expires.

The settings window calls `RegisterSettings` on its shared system-bus connection and watches for `SettingsLocked`. A global `Lock`, including Lock protected apps from the tray or the CLI, and a screen lock send that signal to the registered window, which exits. Exiting ends the process-keyed decision, so a desktop handed over after Lock protected apps cannot change protection without the app-lock password. A registered window whose change arrives after the lock is refused with `settings locked, reopen Shisa Settings`. The window snapshots `SettingsGeneration` before and after it subscribes and registers, so a lock in that gap exits it even though the daemon had no destination to signal. A second read that fails because the daemon vanished also exits it, since the replacement instance starts with an empty settings registry and cannot revoke the retained decision. If the window misses a later signal, the period still bounds the decision.

The settings window also watches the owner of the daemon's bus name. A daemon restart creates an empty settings registry, and the bus keeps this window's signal subscription alive across the owner change, so the window exits when the owner changes. That ends the process-keyed decision instead of leaving a window whose later changes a lock cannot refuse.

A screen lock invalidates registered settings clients under the same commit mutex as the generation change. A delayed signal cannot extend the invalidated client's authorization. The signal destinations are captured at lock time. An established settings watcher also exits if its lock signal stream closes.

Each account has a shared limit for registered and locked connections. A lock keeps these slots until the connections end. Registration removes only names the bus confirmed were disconnected. The daemon refuses new registrations while the slots are full. The settings window submits changes only through its confirmed registration and sends them to the exact daemon instance that registered it.

The installed rule `49-shisa-admin.rules` selects `unix-user:shisa-lock` for those actions only. The administrator sets or changes its separate password with `sudo passwd shisa-lock`. The account starts locked and has no login shell or home directory.

Use `unix-process` with the pending exec caller's PID and start time for launches. Use `system-bus-name` with the caller's unique bus name for settings changes and `Unlock`. Avoid `unix-session` due to [polkit issue #699](https://github.com/polkit-org/polkit/issues/699). For processes in `user@.service`, polkit can find the user's graphical session by UID.

The prompt receives the app ID and display name, and the policy substitutes `$(app)` into the action message. Global changes use Shisa Settings as the display name. The desktop agent and compositor manage prompt focus. Alt+Tab can switch to it.

Each check is bound to a request ID. Launch authorization resumes the waiting execs and issues a ticket. Concurrent launches of the same app share one check. A settings authorization applies the requested change alone. A later change from the same window and action can reuse polkit's retained decision. Pending settings changes and explicit unlocks are limited to four per user and 32 globally, and a request over either limit is refused before its event is queued. A check also keeps a live slot from the same budget until its check and cancellation calls return, so a request that has already left the wait table still counts while its thread is stuck. Live launch checks have a separate limit of 64 per user and 256 overall, apart from the held-exec limits in [Launch gating](launch-gate.md), and a launch check that finds its budget full is refused at once.

## Completion and cancellation

- Authorization resumes the pending operation. A prompt dismissal or a polkit refusal rejects it and records `denied`.
- A lock refuses an answer that was already on its way. Each held launch and explicit unlock records the user's and the app's lock generation when it starts. A global lock advances the user's generation, a single-app lock advances that app's, and a screen lock advances the user's launch generation only when it clears state. Settings changes also record a separate settings generation, which every global or screen lock advances even when launch tickets are kept. An answer that crosses the lock is refused, and a revoked held launch is denied. A settings change checks both generations and writes the file under the same mutex a lock takes, so the change either lands before the lock or not at all. The activity record reports `revoked` for a launch the lock denied.
- The default wait is 60 seconds, configurable with `prompt_timeout_seconds`. On expiry the daemon rejects the operation and calls `CancelCheckAuthorization` on the same persistent bus connection that started it. Late approval cannot authorize the request. The activity record reports `timeout` or `cancelled`. Every method call on that connection carries a timeout of the request's remaining wait plus two seconds, so a check thread cannot wait on the bus forever.
- A check error, including a bus error, rejects the request immediately and records `failed`.

The system PAM policy controls failure accounting. On systems using `pam_faillock`, incorrect passwords, cancellation, and timeout can count against the separate `shisa-lock` account. The threshold and lockout duration depend on the system. On Arch, `pam_faillock` defaults to `deny=3` and `unlock_time=600`, so an untouched lockout ends after about ten minutes. To clear the count immediately, run `sudo faillock --user shisa-lock --reset`. The reset changes neither the password nor the login account.

The CLI waits up to five seconds for `pkttyagent` to close its registration notification descriptor before requesting authorization.

When there is no graphical authentication agent, `shisa unlock <app-id>` can start `/usr/bin/pkttyagent --process <its-pid> --notify-fd <fd>` for terminal authentication. The absolute path keeps a user-writable directory earlier in PATH from supplying the helper, and Arch, Fedora, and Debian install it there. Unlock applies only to protected apps. The ticket cannot authorize a settings change.

## Verification

See [Tests and verification](../testing.md) for integration tests and live prompt checks.

The KDE agent prompts for a launch and for a settings change, `pkttyagent` covers a terminal `shisa unlock`, and `pam_faillock` counts a failed or timed-out check against `shisa-lock` without affecting the login account. A retained settings authorization lasts the grace period for the same window and ends when that window closes, when a global lock arrives, and when every graphical session locks. An isolated KWin session with the fake logind service confirmed that a screen-lock hint closes the settings window. The installed `0.1.11-1.1` package was checked on 2026-11-30 against the real system bus, `polkitd`, the KDE agent, and PAM: launch and settings prompts, a wrong and a correct password, the `shisa-lock` faillock count, `pkttyagent`, the grace period, and a timed-out launch. The `0.1.13-1.1` worktree package prompted through the real KDE agent for a launch, a CLI unlock, and a restore-panel unlock on 2026-12-04. Still open: a live manual lock while an authentication request is already waiting, a wrong-password check on that build, and a settings-change prompt.
