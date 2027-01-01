//! The session bus API for the restore panel, settings UI, CLI, and KWin script.

use super::kwin::{KWinOwner, MAX_SNAPSHOT_BYTES, Ready, SNAPSHOT_FILE, parse_counts};
use super::{SessionPrivacyOps, WindowEvent, WindowEvents};
use crate::actions::{Action, ActionSender};
use futures_channel::oneshot;
use shisa_core::dbus::{
    NotificationFileStatus, RecentFilesFileStatus, WINDOW_BUS_NAME, WINDOW_PATH, WindowLockReport,
};
use shisa_core::error::{ErrorCode, ShisaError};
use shisa_core::privacy::{HealthCheckItem, ModuleFileStatus, ModuleStatusReport};
use std::collections::HashMap;
use std::env;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::warn;
use zbus::Connection as AsyncConnection;
use zbus::blocking::{Connection, connection::Builder};
use zbus::message::Header;

pub(super) fn start(
    events: Arc<WindowEvents>,
    actions: ActionSender,
    ready: Arc<Ready>,
    privacy_ops: Arc<dyn SessionPrivacyOps>,
) -> Option<Connection> {
    let kwin_owner = Arc::new(KWinOwner::default());
    let service = WindowService {
        events,
        actions,
        ready,
        kwin_owner: Arc::clone(&kwin_owner),
        privacy_ops,
    };
    match Builder::session()
        .and_then(|builder| serve(builder, service))
        .and_then(|builder| builder.build())
    {
        Ok(conn) => {
            kwin_owner.watch(&conn);
            Some(conn)
        }
        Err(error) => {
            warn!("window gate: session bus: {error}");
            None
        }
    }
}

fn serve(builder: Builder<'_>, service: WindowService) -> zbus::Result<Builder<'_>> {
    builder
        .name(WINDOW_BUS_NAME)?
        .serve_at(WINDOW_PATH, service)
}

struct WindowService {
    events: Arc<WindowEvents>,
    actions: ActionSender,
    ready: Arc<Ready>,
    kwin_owner: Arc<KWinOwner>,
    privacy_ops: Arc<dyn SessionPrivacyOps>,
}

#[zbus::interface(name = "io.github.RiverOnVenus.Shisa.Window")]
impl WindowService {
    fn hidden_apps(&self) -> HashMap<String, u32> {
        self.events.hidden_apps()
    }

    async fn privacy_modules_status(&self) -> Result<Vec<ModuleStatusReport>, ShisaError> {
        self.privacy_ops
            .privacy_modules_status()
            .await
            .map_err(|_| ShisaError::from_code(ErrorCode::RequestDropped))?
    }

    async fn file_changes_status(&self) -> Result<Vec<ModuleFileStatus>, ShisaError> {
        self.privacy_ops
            .file_changes_status()
            .await
            .map_err(|_| ShisaError::from_code(ErrorCode::RequestDropped))?
    }

    async fn undo_file_changes(&self, module_id: String) -> Result<(), ShisaError> {
        self.privacy_ops
            .undo_file_changes(module_id)
            .await
            .map_err(|_| ShisaError::from_code(ErrorCode::RequestDropped))?
    }

    async fn privacy_health_checks(&self) -> Result<Vec<HealthCheckItem>, ShisaError> {
        self.privacy_ops
            .privacy_health_checks()
            .await
            .map_err(|_| ShisaError::from_code(ErrorCode::RequestDropped))?
    }

    async fn notifications_status(&self) -> Result<NotificationFileStatus, ShisaError> {
        self.privacy_ops
            .notifications_status()
            .await
            .map_err(|_| ShisaError::from_code(ErrorCode::RequestDropped))?
    }

    async fn reset_notifications(&self) -> Result<(), ShisaError> {
        self.privacy_ops
            .reset_notifications()
            .await
            .map_err(|_| ShisaError::from_code(ErrorCode::RequestDropped))?
    }

    async fn recent_files_status(&self) -> Result<RecentFilesFileStatus, ShisaError> {
        self.privacy_ops
            .recent_files_status()
            .await
            .map_err(|_| ShisaError::from_code(ErrorCode::RequestDropped))?
    }

    async fn sync_recent_files(&self) -> Result<(), ShisaError> {
        self.privacy_ops
            .sync_recent_files()
            .await
            .map_err(|_| ShisaError::from_code(ErrorCode::RequestDropped))?
    }

    fn restore_window(&self, app: String) -> Result<(), ShisaError> {
        self.actions.queue_restore(app)
    }

    /// The result of this call's fresh window check, for the panel and CLI.
    async fn verify_lock_report(&self) -> Result<WindowLockReport, ShisaError> {
        let (reply, wait) = oneshot::channel();
        self.actions.send(Action::VerifyLockReport(reply))?;
        wait.await
            .map_err(|_| ShisaError::from_code(ErrorCode::WindowCheckDropped))
    }

    async fn lock_all(&self) -> Result<WindowLockReport, ShisaError> {
        let (reply, wait) = oneshot::channel();
        self.actions.send(Action::LockAllWithReply(reply))?;
        wait.await
            .map_err(|_| ShisaError::from_code(ErrorCode::LockResultDropped))?
    }

    fn window_state(&self) -> String {
        self.ready.payload()
    }

    async fn wait_window_state(
        &self,
        instance: &str,
        revision: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> String {
        let (Ok(instance), Ok(revision)) = (instance.parse(), revision.parse()) else {
            return String::new();
        };
        if !self.kwin_owner.matches(conn, &hdr).await {
            return String::new();
        }
        self.ready.wait_for_state((instance, revision)).await
    }

    /// KWin activated a locked window, for example from its app's tray icon.
    /// The restore checks the ticket and asks polkit if one is needed.
    async fn restore_activated_window(
        &self,
        app: String,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> Result<(), ShisaError> {
        if !self.kwin_owner.matches(conn, &hdr).await {
            return Err(ShisaError::from_code(ErrorCode::OnlyKwinAllowed));
        }
        self.events.trusted_actions.queue_restore(app)
    }

    /// The script waits for this write before changing a newly concealed window.
    async fn save_window_snapshots(
        &self,
        generation: &str,
        sequence: &str,
        snapshots: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> bool {
        if !self.kwin_owner.matches(conn, &hdr).await {
            return false;
        }
        if snapshots.len() as u64 > MAX_SNAPSHOT_BYTES {
            return false;
        }
        let (Ok(generation), Ok(sequence)) = (generation.parse(), sequence.parse()) else {
            return false;
        };
        let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") else {
            return false;
        };
        self.ready.save_snapshots(
            &PathBuf::from(runtime).join("shisa").join(SNAPSHOT_FILE),
            generation,
            sequence,
            snapshots,
        )
    }

    async fn windows_checked(
        &self,
        generation: &str,
        matched: &str,
        hidden: &str,
        missed: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) {
        if !self.kwin_owner.matches(conn, &hdr).await {
            return;
        }
        if let (Ok(generation), Ok(matched), Ok(hidden)) =
            (generation.parse(), matched.parse(), hidden.parse())
        {
            self.ready
                .note(generation, matched, hidden, parse_counts(missed));
        }
    }

    async fn hidden_windows(
        &self,
        generation: &str,
        sequence: &str,
        counts: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> bool {
        if !self.kwin_owner.matches(conn, &hdr).await {
            return false;
        }
        let (Ok(generation), Ok(sequence)) = (generation.parse(), sequence.parse()) else {
            return false;
        };
        self.events
            .publish_hidden((generation, sequence), parse_counts(counts))
    }

    async fn media_windows(
        &self,
        generation: &str,
        sequence: &str,
        windows: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> bool {
        if !self.kwin_owner.matches(conn, &hdr).await {
            return false;
        }
        let (Ok(generation), Ok(sequence)) = (generation.parse(), sequence.parse()) else {
            return false;
        };
        if !self.ready.expects(generation) || windows.len() > 128 * 1024 {
            return false;
        }
        let Ok(windows) = serde_json::from_str(windows) else {
            return false;
        };
        self.events
            .publish_media_windows((generation, sequence), windows)
    }

    /// The app lost or regained focus, or its last window closed. A last
    /// close drops window permission while keeping the launch ticket.
    async fn window_event(
        &self,
        app_id: String,
        _pid: String,
        event: String,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) -> zbus::fdo::Result<bool> {
        if !self.kwin_owner.matches(conn, &hdr).await {
            return Ok(false);
        }
        let event = match event.as_str() {
            "unfocused" => WindowEvent::Unfocused,
            "focused" => WindowEvent::Focused,
            "closed" => WindowEvent::LastWindowClosed,
            _ => return Ok(true),
        };
        Ok(self.events.apply(&app_id, event))
    }

    /// KWin observed a Dolphin window open, activate, or change caption.
    /// The folder watcher checks whether Dolphin navigated into a locked
    /// folder and prompts to unlock it.
    async fn dolphin_activity(
        &self,
        pid: &str,
        _sequence: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &AsyncConnection,
    ) {
        if !self.kwin_owner.matches(conn, &hdr).await {
            return;
        }
        if let Ok(pid) = pid.parse::<u32>()
            && pid > 0
        {
            self.events.notify_dolphin(pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::RecvItem;
    use shisa_core::dbus::WINDOW_INTERFACE;
    use shisa_core::error::ShisaResult;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::time::Duration;
    use zbus::blocking::Proxy;

    struct PrivateBus(Child);

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct DummyPrivacyOps;

    impl SessionPrivacyOps for DummyPrivacyOps {
        fn privacy_modules_status(
            &self,
        ) -> oneshot::Receiver<ShisaResult<Vec<ModuleStatusReport>>> {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Ok(Vec::new()));
            rx
        }

        fn file_changes_status(&self) -> oneshot::Receiver<ShisaResult<Vec<ModuleFileStatus>>> {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Ok(Vec::new()));
            rx
        }

        fn undo_file_changes(&self, _module_id: String) -> oneshot::Receiver<ShisaResult<()>> {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Ok(()));
            rx
        }

        fn privacy_health_checks(&self) -> oneshot::Receiver<ShisaResult<Vec<HealthCheckItem>>> {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Ok(Vec::new()));
            rx
        }

        fn notifications_status(&self) -> oneshot::Receiver<ShisaResult<NotificationFileStatus>> {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Ok(NotificationFileStatus::default()));
            rx
        }

        fn reset_notifications(&self) -> oneshot::Receiver<ShisaResult<()>> {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Ok(()));
            rx
        }

        fn recent_files_status(&self) -> oneshot::Receiver<ShisaResult<RecentFilesFileStatus>> {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Ok(RecentFilesFileStatus::default()));
            rx
        }

        fn sync_recent_files(&self) -> oneshot::Receiver<ShisaResult<()>> {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Ok(()));
            rx
        }
    }

    #[test]
    fn only_the_kwin_owner_can_publish_to_the_shared_inventory() {
        let address = format!("unix:tmpdir={}", std::env::temp_dir().display());
        let mut bus = PrivateBus(
            Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address", "--address"])
                .arg(address)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut address = String::new();
        BufReader::new(bus.0.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let connect = || {
            Builder::address(address.trim())
                .unwrap()
                .method_timeout(Duration::from_secs(3))
        };
        let (events, actions, mailbox) = super::super::tests::events_with_actions();
        let kwin_owner = Arc::new(KWinOwner::default());
        let service = WindowService {
            events: Arc::new(events),
            actions,
            ready: Arc::default(),
            kwin_owner: Arc::clone(&kwin_owner),
            privacy_ops: Arc::new(DummyPrivacyOps),
        };
        let _service = serve(connect(), service).unwrap().build().unwrap();
        kwin_owner.watch(&_service);
        let kwin = connect().name("org.kde.KWin").unwrap().build().unwrap();
        let client = connect().build().unwrap();
        let window = Proxy::new(&client, WINDOW_BUS_NAME, WINDOW_PATH, WINDOW_INTERFACE).unwrap();
        let script = Proxy::new(&kwin, WINDOW_BUS_NAME, WINDOW_PATH, WINDOW_INTERFACE).unwrap();
        let report = ("1", "1", "2\tapp");

        assert!(!window.call::<_, _, bool>("HiddenWindows", &report).unwrap());
        assert!(mailbox.try_recv().is_none());
        assert!(script.call::<_, _, bool>("HiddenWindows", &report).unwrap());
        let counts = HashMap::from([("app".to_owned(), 2u32)]);
        assert!(matches!(
            mailbox.try_recv(),
            Some(RecvItem::Action(Action::HiddenWindows((1, 1), reported))) if reported == counts
        ));
        assert_eq!(
            window
                .call::<_, _, HashMap<String, u32>>("HiddenApps", &())
                .unwrap(),
            counts
        );
    }

    #[test]
    fn lock_all_waits_for_the_action_loop_result() {
        let mut bus = PrivateBus(
            Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address", "--address"])
                .arg(format!("unix:tmpdir={}", std::env::temp_dir().display()))
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut address = String::new();
        BufReader::new(bus.0.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let address = address.trim().to_string();
        let connect = || {
            Builder::address(address.as_str())
                .unwrap()
                .method_timeout(Duration::from_secs(3))
        };
        let (events, actions, mailbox) = super::super::tests::events_with_actions();
        let kwin_owner = Arc::new(KWinOwner::default());
        let service = WindowService {
            events: Arc::new(events),
            actions,
            ready: Arc::default(),
            kwin_owner: Arc::clone(&kwin_owner),
            privacy_ops: Arc::new(DummyPrivacyOps),
        };
        let _service = serve(connect(), service).unwrap().build().unwrap();
        kwin_owner.watch(&_service);
        let caller = std::thread::spawn(move || {
            let connection = Builder::address(address.as_str())
                .unwrap()
                .method_timeout(Duration::from_secs(3))
                .build()
                .unwrap();
            let proxy =
                Proxy::new(&connection, WINDOW_BUS_NAME, WINDOW_PATH, WINDOW_INTERFACE).unwrap();
            proxy.call::<_, _, WindowLockReport>("LockAll", &())
        });
        let RecvItem::Action(Action::LockAllWithReply(reply)) =
            mailbox.recv_until(Some(std::time::Instant::now() + Duration::from_secs(3)))
        else {
            panic!("LockAll must ask the coordinator to perform the lock");
        };
        let report = WindowLockReport {
            status: 0,
            generation: 3,
            matched: 1,
            hidden: 1,
            missed: Vec::new(),
        };
        reply.send(Ok(report.clone())).unwrap();
        assert_eq!(caller.join().unwrap().unwrap(), report);
    }

    #[test]
    fn privacy_module_endpoints_serve_status_file_changes_health_and_undo() {
        let mut bus = PrivateBus(
            Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address", "--address"])
                .arg(format!("unix:tmpdir={}", std::env::temp_dir().display()))
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut address = String::new();
        BufReader::new(bus.0.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let connect = || {
            Builder::address(address.trim())
                .unwrap()
                .method_timeout(Duration::from_secs(3))
        };

        let mailbox =
            Arc::new(crate::actions::Mailbox::<crate::coordinator::InternalEvent>::default());
        let privacy = crate::workers::PrivacyWorkerHandle::start(mailbox);
        // Queue a status call before `initialize` to verify the worker holds
        // early requests until the registry finishes registering all modules.
        let early_status = privacy.privacy_modules_status();
        privacy.initialize(false, false);
        assert_eq!(
            futures_lite::future::block_on(early_status)
                .unwrap()
                .unwrap()
                .len(),
            7
        );

        let (events, actions, _mailbox) = super::super::tests::events_with_actions();
        let kwin_owner = Arc::new(KWinOwner::default());
        let service = WindowService {
            events: Arc::new(events),
            actions,
            ready: Arc::default(),
            kwin_owner: Arc::clone(&kwin_owner),
            privacy_ops: Arc::new(privacy.clone()),
        };
        let _service = serve(connect(), service).unwrap().build().unwrap();
        let client = connect().build().unwrap();
        let proxy = Proxy::new(&client, WINDOW_BUS_NAME, WINDOW_PATH, WINDOW_INTERFACE).unwrap();

        let modules: Vec<ModuleStatusReport> = proxy.call("PrivacyModulesStatus", &()).unwrap();
        let ids: Vec<&str> = modules.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "clipboard",
                "portable",
                "recent-files",
                "notifications",
                "media",
                "folders",
                "windows"
            ]
        );

        let checks: Vec<HealthCheckItem> = proxy.call("PrivacyHealthChecks", &()).unwrap();
        assert!(
            checks.iter().any(|c| c.module_id == "notifications"),
            "expected notifications health check: {checks:?}"
        );

        let err = proxy
            .call::<_, _, ()>("UndoFileChanges", &("nonexistent-module",))
            .unwrap_err();
        assert!(err.to_string().contains("unknown privacy module"));
        privacy.shutdown();
    }
}
