# Reviewing contributions

Shisa protects windows and launches with a root daemon, polkit, fanotify,
systemd, and KWin. A small change to one of those paths can weaken the
protection for every user. Read this page before running a contributed change.

## Look for harm first

Stop and ask the maintainer before reviewing the rest of a change that:

- touches `crates/shisad`, the fanotify marks, the policy core, the polkit
  action or rule, the D-Bus policy, a systemd unit, `packaging/scripts`, or
  `.github/`,
- adds a network address, an upload, telemetry, or sends a credential, token,
  cookie, or file anywhere it did not go before,
- reads or writes a credential file, a keyring entry, or a user file the goal
  does not need,
- adds a dependency, a git replace, an install script, a binary, a minified or
  encoded blob, or code built from a string at runtime,
- weakens a protection, changes the threat model, or removes a check without a
  matching documentation change.

Say which line stopped the review. Do not run the change on a machine with real
accounts or a live session until the maintainer clears it.

## Close without a full review

Close with a short reason a change that:

- reverses a decision the maintainer already made,
- is a resubmission of a change closed for its idea, with nothing new to answer
  the reason it was closed,
- is one of several near-identical changes opened at once.

## Review the change

- Run it on current `main`. Reading the diff is not a review.
- Follow the whole path from the entry point to the state and side effects it
  changes. Check the other callers of a changed operation.
- Check that a new test fails on the old behavior and passes with the change.
- Run the checks in the [quality plan](quality-plan.md) for the affected
  subsystem. Record what was run and what was not.
- Check that the affected [subsystem reference](subsystems/README.md) is
  updated when a contract changes.

## Credit what a reporter gave

If a fix uses a reporter's patch, test fixture, request body, error text, or
root cause, credit them in the commit or issue. A report that only says
something is broken is named in the body with its issue number. Do not add a
generated-by trailer.

## Blocking an author

Shisa does not keep a block list yet. If low-value or deceptive changes become
a pattern, the maintainer decides, and the evidence goes in the issue or pull
request. An agent may propose a block but does not apply one.
