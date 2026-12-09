# Deletion audit

This page records what a measured deletion pass found on 2026-12-01. The
original goal was to delete half of the codebase. That target has no safe
meaning for a working security tool, so the pass measured what could be
removed without dropping a feature or a test that protects one.

## Baseline

- `crates/**/*.rs`: 22105 lines before the pass.
- `model/**/*.rs`: 1591 lines. This is the specification model, not shipped
  code.
- Settings shell and test JavaScript: 5597 lines.
- Four Rust crates: `shisa-core`, `shisad`, `shisa-agent`, `shisa-cli`.

## Method

- Dependencies: every entry in each crate's `Cargo.toml` was checked against
  a source reference. No dependency was unused.
- Dead code: the workspace already denies Rust warnings, and no
  `#[allow(dead_code)]` or `#[allow(unused)]` exists. `TODO`, `FIXME`, and
  `HACK` markers were searched. The only hits were in generated build output.
- Public surface: every `pub` item in `shisa-core` was checked for a
  reference in a binary or the settings shell. The ones with no outside
  reference are used by the fuzz target, a test, or a public function
  signature, so they are not dead.
- Compatibility: older-daemon and older-journal paths were checked against
  the single-user rule in the project instructions.
- Coverage: the workspace tests were built with
  `-Cinstrument-coverage` on the nightly toolchain and reported with
  `llvm-cov`. The `shisad` unit-test binary covers `policy.rs` at 99% of
  lines and `load.rs` at 92%. `gate.rs`, `logind.rs`, `polkit.rs`, and
  `events.rs` are exercised by the private-bus and live tests, not by that
  one binary, so their unit-test percentage is not a dead-code signal.
- Duplicate code: the largest modules were reviewed for copy-paste blocks.
  Shared text already lives in `shisa-core`. No block large enough to delete
  was found.

## Removed

The pass removed two compatibility layers that the single-user rule does not
allow:

- `method_missing` and the `UnknownMethod` or `UnknownInterface` fallbacks in
  the CLI, agent, and settings shell. The only remaining predicate is
  `service_absent` for `ServiceUnknown` and `NameHasNoOwner`, which the CLI
  uses to run its local resolve when shisad is not on the bus. A method the
  service does not implement, a timeout, or a permission error now keeps its
  normal error path.
- The `pending_restore` journal path and `restore_phase`. The current agent
  never wrote `pending_restore`. It only recovered an older agent's
  interrupted full-file reset, which the single-user upgrade path does not
  need. `notifications status` no longer reports the phase, and the settings
  shell no longer checks it.

The code and documentation changes removed 259 lines and added 69, for a net
reduction of 190 lines before this report. `crates/**/*.rs` went from 22105 to
21934 lines, about 0.8%. The workspace passed 310 tests in 23 suites, the
settings shell passed 9, and Clippy, formatting, and `tests/docs.sh` were
clean.

## Remaining candidates

These were inspected and left in place:

- **Desktop and Portable error paths.** The resolver has many branches for
  malformed desktop files, truncated scans, symlinks, and missing Portable
  configs. They are not dead: they keep a bad file from becoming a protected
  path. Deleting them would remove a safety property to improve a line count.
- **Gate, logind, polkit, and event loops.** Their unit-test coverage is low
  because their checks run on a private bus or in the live session. The
  integration tests and the verification log exercise them. They are not
  compatibility code.
- **Public visibility.** `for_account`, `from_locale`, `saved_as`, and
  `save_to` in `shisa-core` are only used inside their crate and by tests.
  They could become `pub(crate)`, but that changes no executable line count.
  It is a cleanup, not a deletion.
- **Notification crash recovery.** `pending_hide`, the journal slots, and the
  snapshot are written and read by the current agent. They recover a crash,
  not an older format, so they stay.

## Follow-up: modules added after 2026-12-01

A second pass on 2026-12-09 looked at the code added after the first audit:
the report and redaction module, the tray restore path and its KWin script
changes, the Flatpak parser split, the Portable cleanup module, and the race
tests. The pass also searched all Rust files for repeated normalized blocks
of eight lines or more.

- **Dead code.** Every function in those modules has a caller or a test. No
  `#[allow(dead_code)]`, `TODO`, or `FIXME` exists in them, and Clippy is
  clean with `--all-targets`.
- **Flatpak parsing.** `flatpak_entry` walked the `flatpak run` arguments once
  for the app id and again for the flags. Both now come from one walk
  (`flatpak_run_options`). The path-safety checks for the metadata command and
  for `--command` repeated the resolver's `normal_relative` and
  `single_component`; they now call those helpers. The accepted and rejected
  values are unchanged, including the `current/active` and metadata
  comparisons.
- **Portable test entries.** The desktop resolver tests built the same
  `PORTABLE_CONF` desktop entry eleven times. Ten now use a `portable_app`
  helper. The desktop entry name is not read by the resolver, and the
  assertions cover ids, paths, and notes.

The pass removed 59 lines net: 58 from the desktop test table and 1 from the
Flatpak module. The policy index work in the same change adds 189 lines net,
so the whole change is 130 lines net larger. The deletion is about 0.2% of
`crates/**/*.rs`, not a single-digit percentage of the whole tree. The newer modules are about 1,500 lines and each part is
used: the report collection, the ticket and polkit restore path, the Flatpak
branch and command confirmation, the coalescing Portable worker, and the race
tests all cover a behavior that no shorter code would preserve.

## Conclusion

The measured safe deletion is about 0.8% of the Rust sources, not 10 to 15%.
Reaching the higher number would mean deleting a feature, an error path, or
the tests around it. The policy core and its tests are the most valuable part
of the tree, and the compatibility layers were the only part that the
single-user rule made genuinely obsolete. Future effort is better spent on
the performance budget and on keeping the property and model checks current.
