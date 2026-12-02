# Review lessons

This page records what merged work got wrong and the rule that would have
prevented it. It is not the defect register.
[Historical defects](bug-properties.md) maps a fixed defect to the check that
now covers it. This page changes how the next review reads a change.

Read this page before editing code. A rule that appears on three or more days
moves to [Code standards](code-standards.md) and is removed from here.

## 2026-12-02 — An unknown argument selected the default mode

`shisa-agent` treated every first argument other than `notifications` as a
request to start the agent. A stray `shisa-agent --help` therefore started a
second tray and could take the window bus name from the real agent. The
incident is in the [verification log](testing.md#verification-log).

Rule: a command refuses an unknown argument before it opens a bus, a tray, or a
window. The parser returns a usage mode, and the process exits before any side
effect. `only_the_notifications_subcommand_reaches_the_agent` covers the mode
table.

## 2026-12-02 — A guard must fail on the failure it claims to catch

The first `tests/meta.sh` systemd check treated any `systemd-analyze` output as
a failure. The first CI run showed that the runner's own `xfs_scrub_all.service`
and `system-xfs_scrub.slice` emit `CPUAccounting=` warnings, so the check
failed for unrelated units. Filtering only by "output exists" also missed the
real requirement: a malformed line in the unit under test is the failure that
matters.

Rule: test a guard against both a real break and the environment's noise. Name
the unit under test in the output, and prove that a broken input still fails.

## 2026-12-02 — A manual audit that needs no browser belongs in CI

The 2026-11-29 repository audit ran shell syntax, YAML parsing, XML and SVG
parsing, `desktop-file-validate`, `systemd-analyze verify`, and local
documentation link checks by hand. None of them needed a desktop session or
root, so they were easy to forget on the next change.

Rule: a deterministic check that needs no privileged access or desktop session
goes in `tests/meta.sh` and runs on every push. A check that needs a live
session stays in the manual matrix with its trigger.

## 2026-11-30 — A restore must preserve the file mode and unrelated fields

Field undo restored the snapshot's older file mode instead of preserving the
mode the file had when the user confirmed. BP-06 in the
[defect register](bug-properties.md) records the fixed defect. The rule is
broader than notification hiding: a feature that edits a user-owned file
records only the fields it changes, preserves every other byte and the current
mode, and tests "edit it, then undo".
