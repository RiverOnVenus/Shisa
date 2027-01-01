//! Lock verification and daemon read abstractions shared with race tests.

use crate::lock_ops::{daemon_reads, lock_report};
use crate::window::{Backend, NoReport, WindowReport};
#[cfg(test)]
use shisa_core::dbus::{AgentSnapshot, AppStatus};
use shisa_core::dbus::{ManagerProxyBlocking, WindowLockReport};

/// The daemon reads a refresh and a restore make. Tests answer them from a
/// fake daemon that can pause between calls.
#[cfg(test)]
pub(crate) trait DaemonReads {
    fn has_folders(&self) -> zbus::Result<bool>;
    fn list_apps(&self) -> zbus::Result<Vec<AppStatus>>;
    fn agent_snapshot(&self) -> zbus::Result<AgentSnapshot>;
}

#[cfg(test)]
impl DaemonReads for ManagerProxyBlocking<'_> {
    fn has_folders(&self) -> zbus::Result<bool> {
        ManagerProxyBlocking::has_folders(self)
    }

    fn list_apps(&self) -> zbus::Result<Vec<AppStatus>> {
        ManagerProxyBlocking::list_apps(self)
    }

    fn agent_snapshot(&self) -> zbus::Result<AgentSnapshot> {
        ManagerProxyBlocking::get_agent_snapshot(self)
    }
}

/// Verify that all protected windows are concealed on the owned window
/// backend. Double-checks `GetAgentSnapshot` before and after verification so
/// an unlock racing the check produces `LOCK_UNCONFIRMED` rather than a false
/// confirmation.
pub(crate) fn verify_backend_lock(backend: Option<&mut (dyn Backend + '_)>) -> WindowLockReport {
    let (generation, check) = (|| -> Option<(u64, Result<WindowReport, NoReport>)> {
        // No backend means the agent has no window layer at all, for example
        // because the session has no runtime directory. Say so instead of
        // reporting a state that was never checked.
        let Some(backend) = backend else {
            return Some((0, Err(NoReport::NoWindowLayer)));
        };
        // Keep reads short so a hung shisad does not hold lock verification.
        let conn = daemon_reads().ok()?;
        let manager = ManagerProxyBlocking::new(&conn).ok()?;
        let snapshot = manager.get_agent_snapshot().ok()?;
        if !snapshot.window_allowed.is_empty() {
            return None;
        }
        let check = backend.verify(&snapshot.protected_apps, &snapshot.window_allowed);
        // An unlock can complete while the backend is applying the check.
        let current = manager.get_agent_snapshot().ok()?;
        if current.protected_apps != snapshot.protected_apps || !current.window_allowed.is_empty() {
            return None;
        }
        Some(check)
    })()
    .unwrap_or((0, Err(NoReport::Unconfirmed)));
    lock_report(generation, check)
}
