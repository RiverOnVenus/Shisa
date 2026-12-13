# Code standards

Formatting, lint, and automated test commands are enforced by CI. This page
keeps the Shisa-specific rules that still need implementation or review
judgment. Each rule names evidence a reviewer can check.

## Changes

- Keep a change within its stated goal. Change the cases the fix is meant to
  change and preserve neighboring behavior.
  **Check:** Identify the affected inputs and adjacent cases. Read every caller
  and the other branches of the same operation. Look for the same predicate or
  failure mode in sibling paths.
- Follow the whole behavior from its entry point to its result. A correct
  helper does not prove that callers, state, side effects, and user feedback
  agree.
  **Check:** Trace a representative operation through daemon, agent, settings,
  CLI, and KWin as applicable. Confirm that each caller handles the outcome.
- Recheck everything derived from a changed rule. Limits, defaults, timeouts,
  lists, persisted fields, and asynchronous ordering can affect other callers
  and saved or cached state.
  **Check:** Search for consumers and copies of the changed value. Update the
  policy model when its contract changes, along with affected tests and docs.

## Code and data

- A failed read, parse, or identity lookup means unknown or failed. It does not
  mean empty, absent, or permission to reduce existing protection.
  **Check:** When a last-known-good policy exists, verify the error path keeps
  it. Test missing, malformed, and unreadable inputs separately when their
  behavior differs.
- Do not use `unwrap()` or `expect()` for failures possible during normal
  daemon, D-Bus, filesystem, or desktop operation. Preserve enough operation
  context to diagnose errors without exposing credentials or private data.
- Preserve user data that the changed feature does not own. Updates should
  respect existing user values, unrelated fields, file ownership, and mode.
  **Check:** Exercise an existing user override and unrelated data when a
  change edits a persisted file.
- Use names and types that make invalid states and ownership boundaries clear.
  Follow the surrounding module's established naming and error conventions.
- Verify behavior owned by KWin, polkit, systemd, PAM, or Tauri from primary
  documentation, source, or a focused probe. Record versions when behavior is
  version-dependent.

## User interface

- Make UI design self-evident. Omit any text that is optional or adds no
  information. Every word kept in the interface must convey concrete
  information or guide the user's action.
  **Check:** Review every new or changed label, subtitle, helper text, and
  empty state against its surrounding controls. Remove copy that only repeats a
  heading, control label, or obvious state.

## Tests and verification

- A regression test must fail on the old behavior for the reported reason and
  pass with the fix. A guard test must reject a broken input without failing
  because of unrelated environmental noise.
  **Check:** Temporarily restore the old behavior or inject the targeted fault
  and confirm the test catches it.
- Test behavior at the relevant boundaries. For settings and parsers, cover
  omitted values and explicit values such as zero or false when applicable.
  For asynchronous flows, cover stale results, errors, cancellation, and
  ordering where they can change the outcome.
- Keep automated desktop and privileged tests isolated. Use mocked services,
  private buses, temporary files, or a virtual KWin session. Use the manual
  verification plan for checks that require a live desktop or privileged
  session, and record what was and was not exercised.

## Comments and documentation

- Write source comments and Rust documentation comments in English. Explain
  why a constraint or ordering requirement exists, what callers must
  guarantee, and how important failures behave. Do not paraphrase the next
  line of code.
- Document public-interface requirements that are not clear from the
  signature. Put a `// SAFETY:` comment on every `unsafe` block and explain the
  conditions that make it safe. Update or remove comments when behavior changes.
- Update subsystem documentation when a contract, state transition,
  compatibility rule, failure behavior, or user-visible behavior changes.
  Link to code and tests instead of copying details already defined by types
  or implementation.
