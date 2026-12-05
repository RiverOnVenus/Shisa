# Historical defects and their checks

[`tests/coverage.tsv`](../tests/coverage.tsv) maps defect IDs to their checks.
The [verification log](testing.md#verification-log) records the original
failures and the runs that exercised them.

- BP-05 was retired when the legacy full-restore journal was removed.
- BP-35 concerns a pending settings authorization that crosses a lock. The
  private-bus tests cover invalidated clients and deferred signal delivery.
  They do not hold the authorization answer across the lock.
- BP-38 still needs a live `pkttyagent` prompt.
- BP-48 still needs a real second restore-window request against the running
  settings process to exercise the Tauri single-instance and GTK boundary.
- BP-52 was exercised with a fake `systemctl`. An actual package upgrade
  where an active D-Bus refuses the reload remains unverified.
