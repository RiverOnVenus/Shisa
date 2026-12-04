# Subsystem design references

These pages describe the current responsibilities, runtime paths, state, and
contracts of each subsystem. Start with the page for the change you are making,
then follow its source links to verify the implementation.

| Subsystem                                                           | Reference                                        |
| ------------------------------------------------------------------- | ------------------------------------------------ |
| Launch gating, path resolution, and fanotify marks                  | [Launch gating](launch-gate.md)                  |
| polkit checks, the app-lock account, and PAM                        | [Authentication](authentication.md)              |
| KWin concealment, the journal, and notification hiding and muting   | [Window management](window-management.md)        |
| Policy files, the D-Bus interface, the CLI, and the settings window | [Configuration and interfaces](configuration.md) |

A subsystem can span several crates. Its reference describes the behavior those
parts provide together. It does not need to list every function.

## Maintain a reference

Update the owning reference in the same change when a change alters a
documented responsibility, interface, state transition, runtime path,
compatibility rule, or failure behavior. An internal refactor that preserves
those contracts does not require a prose change.

Keep each fact in one reference and link to it from the agent instructions or
other pages. Link to source files and named symbols instead of copying
implementation details that change often. Explain field meanings and
constraints that signatures alone do not express.

For a new reference, include:

- responsibilities and boundaries,
- the source of truth,
- the main runtime paths,
- state transitions,
- important constraints,
- verification commands,
- failure and compatibility behavior.

Document current behavior separately from proposed changes. The proposal
belongs in its issue or pull request.

## Describe a change's semantics

For each affected subsystem, explain the observable change with its trigger and
before and after behavior. Include changes to interfaces, state, compatibility,
and failure behavior when relevant. Link the affected reference, the
implementation, and the verification evidence. State when a refactor preserves
the documented behavior.

A documentation update alone does not prove the implementation. Existing tests
and runtime evidence remain necessary for behavior changes.

## Review a change

1. Identify the affected subsystem and its actual runtime path.
2. Compare the claimed before and after behavior with the base and head
   implementation. Trace callers and state transitions beyond the changed
   lines.
3. Check that changed contracts appear in the owning reference and that source
   links still resolve.
4. Check that the cited tests or runtime evidence exercise the claimed
   behavior. Report checks that were not run.
