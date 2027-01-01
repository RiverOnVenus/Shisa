# Privacy modules

`shisa-agent` hosts desktop-session privacy extensions behind a single-owner
coordinator and a static module registry. This page documents the coordinator
boundary, the [`PrivacyModule`](../../crates/shisa-agent/src/privacy.rs)
contract, and how to add a new KDE privacy module with isolated tests.

## Coordinator and worker boundary

Core session state lives exclusively in
[`CoordinatorState`](../../crates/shisa-agent/src/coordinator.rs) on the main
thread. Ingress sources (the async system-bus watcher in
[`runtime.rs`](../../crates/shisa-agent/src/runtime.rs), the `inotify` watcher
in [`ui_watch.rs`](../../crates/shisa-agent/src/ui_watch.rs), the session-bus
[`WindowService`](../../crates/shisa-agent/src/window/service.rs), and `ksni`
tray callbacks) push messages into a three-lane priority
[`Mailbox`](../../crates/shisa-agent/src/actions.rs):

1. **Internal lane**: daemon signals, `ui.toml` updates, and worker completion
   events. Never blocked by session-bus callers.
2. **Trusted lane** (bounded at 64 items): tray clicks and KWin-authenticated
   window reports. Preempts untrusted callers so a `RestoreWindow` flood cannot
   delay `LockAll` or drop last-window close reports (BP-39, BP-40).
3. **Untrusted lane** (bounded at 56 items): ordinary session-bus calls
   (`RestoreWindow`, `VerifyLockReport`, `LockAll`). Rejects excess requests
   with `TooManyPendingWindowActions`.

Blocking I/O runs on dedicated boundary workers in
[`workers.rs`](../../crates/shisa-agent/src/workers.rs):

- `daemon-io`: serializes short-timeout `shisad` reads and `Hide` calls,
  assigning a strictly monotonic `seq` matching real server read order.
  Results carry the `lock_epoch` active when the read began so stale pre-lock
  replies are dropped (BP-16).
- `window`: exclusively owns `Option<Box<dyn Backend>>` (KWin scripting),
  handling window concealment, restoration, activation, and lock verification.
- `lock`: executes `Lock("")`, requests verification from `window`, and sends
  desktop notifications without blocking `daemon-io` or the coordinator.
- `restore`: executes polkit-backed `Unhide` and `UnlockIfCurrent` prompts,
  honoring [`RestoreGate`](../../crates/shisa-agent/src/actions.rs) generation
  invalidation on lock (BP-60).
- `privacy`: owns [`PrivacyRegistry`](../../crates/shisa-agent/src/privacy.rs)
  and processes coalesced `SessionSnapshot` reconciliations, discrete
  `PrivacyEvent` notifications, and unified session-bus status, file-undo, and
  health-check queries.

## Module contract

Every desktop privacy capability implements
[`PrivacyModule`](../../crates/shisa-agent/src/privacy.rs) and is registered
statically in `default_registry` in
[`privacy/modules.rs`](../../crates/shisa-agent/src/privacy/modules.rs):

- `meta(&self) -> ModuleMeta`: stable unique ID, English and Chinese names,
  required external tools or desktop capabilities, and whether the module
  modifies user-owned configuration files (`modifies_user_files`).
- `start(&mut self, ctx: &ModuleContext)` / `shutdown(&mut self)`: lifecycle
  hooks for modules that own a persistent boundary worker (such as `media` and
  `folders`). Modules must hold their own state instances rather than
  process-global `static` mutable state.
- `reconcile(&mut self, snapshot: &SessionSnapshot)`: declarative, idempotent
  convergence toward the latest coordinator snapshot. `PrivacyRegistry` drops
  snapshots whose `seq` is older than the last applied sequence (BP-45).
- `on_event(&mut self, event: &PrivacyEvent, snapshot: &SessionSnapshot)`:
  discrete one-shot or external stimulus hooks (for example `GlobalLocked`
  clipboard cleanup, `LaunchRefused` Portable cleanup, KWin PID reports, and
  Dolphin window activity).
- `status(&self, snapshot: &SessionSnapshot) -> ModuleStatusReport`: runtime
  status for settings and CLI consumers.
- `file_changes(&self)` and `undo_file_changes(&mut self)`: unified reporting
  and field-level recovery for modules with `modifies_user_files == true`.
- `health_checks(&self) -> Vec<HealthCheckItem>`: structured self-checks
  consumed by `shisa doctor` and future onboarding flows.

### Reconcile vs event callbacks

Use `reconcile` whenever the capability has an idempotent target state (such as
notification switches, recent-files keys, muted playback streams, or future
scene-profile toggles and Baloo exclusions). Future scene profiles compose
their effective settings into `SessionSnapshot`, allowing declarative modules
to converge without mode-specific branches.

Use `on_event` only for one-shot actions or external stimuli that must not
repeat on every snapshot refresh (such as clearing Klipper on `GlobalLocked` or
stopping a Portable sandbox on `LaunchRefused`).

## Unified file changes, health checks, and external tools

Shared D-Bus types live in [`shisa_core::privacy`](../../crates/shisa-core/src/privacy.rs)
and are served on `io.github.RiverOnVenus.Shisa.Window`:

- `PrivacyModulesStatus() -> Vec<ModuleStatusReport>`
- `FileChangesStatus() -> Vec<ModuleFileStatus>`
- `UndoFileChanges(module_id: String)` (an empty string undoes every
  file-modifying module)
- `PrivacyHealthChecks() -> Vec<HealthCheckItem>`

The Extensions **File changes** card in
[`gui/shisa-settings/src/ui/file_changes.rs`](../../gui/shisa-settings/src/ui/file_changes.rs)
renders rows directly from `Vec<ModuleFileStatus>`, and
[`shisa doctor`](../../crates/shisa-cli/src/doctor.rs) renders
`Vec<HealthCheckItem>` (`HEALTH_OK` as ok, `HEALTH_NOTE`/`HEALTH_WARN` as
informational notes, `HEALTH_PROBLEM` as failures with fixes).

External system tools must be located through
[`shisa_core::commands`](../../crates/shisa-core/src/commands.rs) rather than
hardcoding `/usr/bin/...` or trusting an arbitrary user `PATH`. Add new tools
to `Tool` in `commands.rs` so resolution stays portable across distributions
and injectable in unit tests via `CommandResolver::with_override`.

## Adding a new KDE privacy module

1. **Choose state ownership and backups**: if the module edits user-owned
   files under `$XDG_CONFIG_HOME`, record original field values and an initial
   snapshot in a `0700` directory under `$XDG_STATE_HOME/shisa/<module-id>`
   with `0600` checksummed records before touching the live file (follow the
   rules in [Window management](window-management.md#hiding-notifications)).
2. **Add any external tools**: add enum variants to `shisa_core::commands::Tool`
   and query availability via `commands::is_available` / `commands::resolve`.
3. **Implement `PrivacyModule`**: add the adapter in
   [`crates/shisa-agent/src/privacy/modules.rs`](../../crates/shisa-agent/src/privacy/modules.rs)
   (or a dedicated module file re-exported there) and register it in
   `default_registry`.
4. **Keep blocking I/O bounded**: `reconcile` and `on_event` execute on the
   `privacy` worker thread. Use short D-Bus and subprocess timeouts, or start
   a module-owned boundary worker inside `start()` when continuous streaming
   monitoring is required.
5. **Write isolated tests**:
   - Unit tests for target-state convergence, malformed or missing user files,
     and idempotent field-level undo using temporary directories (`tempfile`).
   - Private session-bus tests using `dbus-daemon` (see
     [`window/service.rs`](../../crates/shisa-agent/src/window/service.rs) and
     [`clipboard.rs`](../../crates/shisa-agent/src/clipboard.rs)) when calling
     KDE session D-Bus services.
   - Run `cargo fmt --all -- --check`,
     `cargo clippy --workspace --all-targets --locked -- -D warnings`,
     `cargo test --workspace --locked`, `tests/docs.sh`, and `tests/meta.sh`.
