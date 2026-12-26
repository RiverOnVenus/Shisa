use super::{
    TrayCell, TrayState, daemon_reads, folders, lock_report, media, notifications,
    publish_ticket_state, read_refusals, resolve_app_names, sync_refusals, ticketed_counts, window,
};
use crate::window::{NoReport, SharedBackend, WindowReport};
use ksni::blocking::Handle;
use shisa_core::dbus::{
    AppRow, LockRefusals, LockReport, ManagerProxyBlocking, WindowSnapshot, method_absent,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use tracing::warn;
use zbus::blocking::Connection;

fn snapshot_or_legacy(
    result: zbus::Result<WindowSnapshot>,
    legacy: impl FnOnce() -> zbus::Result<WindowSnapshot>,
) -> zbus::Result<WindowSnapshot> {
    match result {
        Err(error) if method_absent(&error) => legacy(),
        result => result,
    }
}

#[derive(Clone)]
pub(super) struct RefreshQueue {
    wake: mpsc::SyncSender<()>,
    reapply: Arc<AtomicBool>,
}

impl RefreshQueue {
    pub(super) fn start(
        conn: Connection,
        handle: Handle<TrayState>,
        backend: SharedBackend,
        tracker: Arc<Mutex<window::Tracker>>,
        ticket_sync: Arc<Mutex<()>>,
    ) -> Self {
        Self::spawn(move |reapply| {
            if let Ok(manager) = ManagerProxyBlocking::new(&conn) {
                refresh_with(
                    &handle,
                    &manager,
                    &backend,
                    &tracker,
                    &ticket_sync,
                    |read, protected, allowed| {
                        media::publish(read, protected, allowed);
                        notifications::sync(read, protected, allowed, &manager);
                        folders::sync_folders();
                    },
                );
            }
            if reapply && let Some(backend) = backend.lock().unwrap().as_mut() {
                backend.reapply();
            }
        })
    }

    fn spawn(mut run: impl FnMut(bool) + Send + 'static) -> Self {
        // One waiting pass covers every signal received before its first read.
        let (wake, pending) = mpsc::sync_channel(1);
        let reapply = Arc::new(AtomicBool::new(false));
        let flag = reapply.clone();
        thread::Builder::new()
            .name("refresh".into())
            .spawn(move || {
                for () in pending {
                    run(flag.swap(false, Ordering::AcqRel));
                }
            })
            .expect("refresh thread");
        Self { wake, reapply }
    }

    pub(super) fn request(&self, reapply: bool) {
        if reapply {
            self.reapply.store(true, Ordering::Release);
        }
        if let Err(mpsc::TrySendError::Disconnected(())) = self.wake.try_send(()) {
            panic!("refresh thread stopped");
        }
    }
}

/// The daemon reads a refresh and a restore make. Tests answer them from a
/// fake daemon that can pause between calls.
pub(super) trait DaemonReads {
    fn has_folders(&self) -> zbus::Result<bool>;
    fn list_apps(&self) -> zbus::Result<Vec<AppRow>>;
    fn relock_seconds(&self) -> zbus::Result<Vec<(String, u64)>>;
    fn snapshot(&self) -> zbus::Result<WindowSnapshot>;
    fn refusals_since_lock(&self) -> zbus::Result<LockRefusals>;
}

impl DaemonReads for ManagerProxyBlocking<'_> {
    fn has_folders(&self) -> zbus::Result<bool> {
        ManagerProxyBlocking::has_folders(self)
    }

    fn list_apps(&self) -> zbus::Result<Vec<AppRow>> {
        ManagerProxyBlocking::list_apps(self)
    }

    fn relock_seconds(&self) -> zbus::Result<Vec<(String, u64)>> {
        ManagerProxyBlocking::relock_seconds(self)
    }

    fn snapshot(&self) -> zbus::Result<WindowSnapshot> {
        snapshot_or_legacy(self.window_snapshot(), || {
            let protected = self.list_apps()?.into_iter().map(|row| row.0).collect();
            Ok((protected, self.window_states()?))
        })
    }

    fn refusals_since_lock(&self) -> zbus::Result<LockRefusals> {
        ManagerProxyBlocking::refusals_since_lock(self)
    }
}

pub(super) fn refresh_with(
    tray: &impl TrayCell,
    manager: &impl DaemonReads,
    backend: &SharedBackend,
    tracker: &Mutex<window::Tracker>,
    ticket_sync: &Mutex<()>,
    publish: impl FnOnce(u64, &[String], &[String]),
) {
    {
        // Window read failures must not disable the tray lock action.
        let _sync = ticket_sync.lock().unwrap();
        let Ok(apps) = manager.list_apps() else {
            return;
        };
        let folders = manager.has_folders().ok();
        let _ = tray.update(|tray| {
            let ticketed = ticketed_counts(&apps, &tray.hidden_windows.1);
            tray.protected_count = apps.len();
            if let Some(has_folders) = folders {
                tray.has_folders = has_folders;
            }
            publish_ticket_state(tray, Some(ticketed));
        });
    }
    sync_refusals(
        tray,
        ticket_sync,
        || read_refusals(manager.refusals_since_lock()),
        resolve_app_names,
    );
    // The unfocus delays change with the settings, which a `StateChanged`
    // does not cover. Read them on every refresh. A failed call keeps the
    // last good map: a transient bus error is not a reason to drop the clock
    // of every app.
    match manager.relock_seconds() {
        Ok(relock) => {
            tracker.lock().unwrap().relock = relock.into_iter().collect();
        }
        Err(e) => warn!("relock seconds: {e}"),
    }
    let (read, protected, allowed) = {
        let mut backend = backend.lock().unwrap();
        // A restore may have applied a newer policy during the tray read.
        let (protected, allowed) = match manager.snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                warn!("window snapshot: {error}");
                return;
            }
        };
        let read = notifications::next_read();
        tracker.lock().unwrap().retain_allowed(&allowed);
        if let Some(backend) = backend.as_mut() {
            backend.refresh(&protected, &allowed);
        }
        (read, protected, allowed)
    };
    publish(read, &protected, &allowed);
}

pub(super) fn restore_with(
    app: &str,
    manager: &impl DaemonReads,
    backend: &SharedBackend,
    publish: impl FnOnce(u64, &[String], &[String]),
) -> Option<bool> {
    let (read, protected, allowed, shown) = {
        let mut backend = backend.lock().unwrap();
        let backend = backend.as_mut()?;
        let (protected, allowed) = manager.snapshot().ok()?;
        let read = notifications::next_read();
        let shown =
            allowed.iter().any(|id| id == app) && backend.restore(&protected, &allowed, app);
        (read, protected, allowed, shown)
    };
    // Publish outside the backend lock: the notification writes start
    // kwriteconfig6. The policy is read under the notification journal lock.
    publish(read, &protected, &allowed);
    Some(shown)
}

pub(super) fn check_lock(backend: &SharedBackend) -> LockReport {
    let (generation, check) = (|| -> Option<(u64, Result<WindowReport, NoReport>)> {
        let mut backend = backend.lock().unwrap();
        // No backend means the agent has no window layer at all, for example
        // because the session has no runtime directory. Say so instead of
        // reporting a state that was never checked.
        let Some(backend) = backend.as_mut() else {
            return Some((0, Err(NoReport::NoWindowLayer)));
        };
        // The daemon reads stay short so a hung shisad does not hold the
        // action thread and the caller's report.
        let conn = daemon_reads().ok()?;
        let manager = ManagerProxyBlocking::new(&conn).ok()?;
        let (protected, allowed) = manager.snapshot().ok()?;
        if !allowed.is_empty() {
            return None;
        }
        let check = backend.verify(&protected, &allowed);
        // An unlock can complete while the backend is applying the check.
        let (current, allowed) = manager.snapshot().ok()?;
        if current != protected || !allowed.is_empty() {
            return None;
        }
        Some(check)
    })()
    .unwrap_or((0, Err(NoReport::Unconfirmed)));
    lock_report(generation, check)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn refreshes_while_busy_share_one_followup_and_keep_reapply() {
        for count in [1, 10, 50] {
            let (started, calls) = mpsc::channel();
            let (release, wait) = mpsc::channel::<()>();
            let queue = RefreshQueue::spawn(move |reapply| {
                started.send(reapply).unwrap();
                let _ = wait.recv();
            });
            queue.request(false);
            assert!(!calls.recv_timeout(Duration::from_secs(5)).unwrap());
            for n in 0..count {
                queue.request(n == 0);
            }
            drop(queue);
            drop(release);
            assert!(calls.recv_timeout(Duration::from_secs(5)).unwrap());
            assert_eq!(
                calls.recv_timeout(Duration::from_secs(5)),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
        }
    }

    #[test]
    fn only_old_daemons_fall_back_to_separate_window_reads() {
        let call = zbus::Message::method_call("/Test", "WindowSnapshot")
            .unwrap()
            .build(&())
            .unwrap();
        let error = |name: &str| {
            let reply = zbus::Message::error(&call.header(), name)
                .unwrap()
                .build(&"failed")
                .unwrap();
            zbus::Error::from(reply)
        };
        let snapshot = (vec!["mail".to_owned()], vec![]);
        assert_eq!(
            snapshot_or_legacy(Ok(snapshot.clone()), || unreachable!()).unwrap(),
            snapshot
        );
        assert_eq!(
            snapshot_or_legacy(
                Err(error("org.freedesktop.DBus.Error.UnknownMethod")),
                || Ok(snapshot.clone())
            )
            .unwrap(),
            snapshot
        );
        for name in [
            "org.freedesktop.DBus.Error.TimedOut",
            "org.freedesktop.DBus.Error.AccessDenied",
        ] {
            assert!(snapshot_or_legacy(Err(error(name)), || unreachable!()).is_err());
        }
    }
}
