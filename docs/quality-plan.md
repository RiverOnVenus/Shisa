# Manual checks

| Change | Check |
| --- | --- |
| Policy state, actions, or transitions in `crates/shisad/src/policy.rs` | Update `model/src/lib.rs` in the same change when the modeled contract changes. Run the bounded model and refinement. Refinement only covers traces in the current model, so review whether new states and actions are represented. |
| Regression tests | Run the new test against the old behavior. Use `cargo mutants` on the affected policy file to assess broader regression coverage. |
| `decide`, `prune`, `list_apps`, or config parsing and writing | Run the [performance checks](performance.md#how-to-measure) on a quiet host. |
| Desktop scans, daemon bus reads, or settings and restore panel status paths | Run `perf_latency` and `perf_ui` from the [performance checks](performance.md#how-to-measure) on a quiet host. |
| Fanotify, D-Bus, polkit, PAM, session handling, config ownership or reload | Run the [privileged daemon scripts](testing.md#privileged-daemon-scripts) in an isolated session. |
| Window layer, notification hiding, or report collection | Follow the [live desktop procedure](testing.md#live-desktop-procedure). For `shisa report`, check mode 0600, system and user journal access, recent launch decisions, and redaction. |
| Release | Exercise the relevant live paths and [distribution packages](testing.md#distribution-packages). |

The [Quality workflow](../.github/workflows/quality.yml) runs the bounded
model and refinement on policy-related changes. Review model scope when a
change introduces a state or transition outside its current action set.
