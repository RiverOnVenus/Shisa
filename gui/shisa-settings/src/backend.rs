//! Backend service abstraction and live D-Bus implementation.
//!
//! Read commands reuse per-bus connections with bounded timeouts. Authenticated
//! changes share one system-bus connection registered with shisad so
//! `SettingsLocked` and daemon owner replacement can terminate the process and
//! revoke polkit's retained authorization.

use crate::icons::{IconResolver, ResolvedIcon};
use crate::state::{
    DiagInfo, FaillockStatus, LaunchEntry, LockRefusalSummary, LockResult, NotificationMode,
    NotificationSettings, NotificationStatus, RecentFilesStatus,
};
use futures_util::StreamExt;
use shisa_core::dbus::{
    AppRow, BUS_NAME, FolderRow, LOCK_UNCONFIRMED, LockReport, ManagerProxy, WINDOW_BUS_NAME,
    WINDOW_INTERFACE, WINDOW_PATH,
};
use shisa_core::i18n::{self, Language};
use shisa_core::plasma_notifications;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zbus::MatchRule;
use zbus::fdo::NameOwnerChanged;
use zbus::message::Type;

pub type R<T> = Result<T, String>;
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type LaunchHistory = (Vec<LaunchEntry>, u64, u64, u64);

const READ_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_READ_TIMEOUT: Duration = Duration::from_secs(5);
const LOCK_ALL_TIMEOUT: Duration = Duration::from_secs(30);

pub trait SettingsBackend: Send + Sync + 'static {
    fn app_version(&self) -> String;
    fn ui_language(&self) -> Language;
    fn set_ui_language(&self, language: Language) -> R<()>;
    fn agent_status(&self) -> BoxFuture<'_, R<bool>>;
    fn list_apps(&self) -> BoxFuture<'_, R<Vec<AppRow>>>;
    fn list_folders(&self) -> BoxFuture<'_, R<Vec<FolderRow>>>;
    fn has_folders(&self) -> BoxFuture<'_, R<bool>>;
    fn folder(&self, action: &'static str, path: String) -> BoxFuture<'_, R<()>>;
    fn list_installed(&self) -> BoxFuture<'_, R<Vec<(String, String, String)>>>;
    fn app_config(&self, app_id: String) -> BoxFuture<'_, R<(u64, bool, bool, u64)>>;
    fn resolve_app(&self, app_id: String) -> BoxFuture<'_, R<(Vec<String>, Vec<String>)>>;
    fn notification_settings(&self, app_id: String) -> BoxFuture<'_, R<NotificationSettings>>;
    fn notification_status(&self) -> BoxFuture<'_, R<NotificationStatus>>;
    fn recent_files_status(&self) -> BoxFuture<'_, R<Option<RecentFilesStatus>>>;
    fn undo_file_changes(&self) -> BoxFuture<'_, R<()>>;
    fn global_config(&self) -> BoxFuture<'_, R<(u64, bool, u64)>>;
    fn clipboard_on_lock(&self) -> BoxFuture<'_, R<Option<bool>>>;
    fn recent_files_disabled(&self) -> BoxFuture<'_, R<Option<bool>>>;
    fn recent_launches(&self) -> BoxFuture<'_, R<LaunchHistory>>;
    fn refusals_since_lock(&self) -> BoxFuture<'_, R<Option<LockRefusalSummary>>>;
    fn faillock_status(&self) -> BoxFuture<'_, R<Option<FaillockStatus>>>;
    fn diagnostics(&self) -> BoxFuture<'_, R<DiagInfo>>;
    fn unlock(&self, app_id: String) -> BoxFuture<'_, R<()>>;
    fn set_protected(&self, app_id: String, on: bool) -> BoxFuture<'_, R<()>>;
    fn set_grace(&self, app_id: String, seconds: u64) -> BoxFuture<'_, R<()>>;
    fn set_autostart(&self, app_id: String, allow: bool) -> BoxFuture<'_, R<()>>;
    fn set_relock(&self, app_id: String, seconds: u64) -> BoxFuture<'_, R<()>>;
    fn set_notification_mode(&self, app_id: String, mode: NotificationMode)
    -> BoxFuture<'_, R<()>>;
    fn set_paths(&self, app_id: String, paths: Vec<String>) -> BoxFuture<'_, R<()>>;
    fn set_clear_on_lock(&self, on: bool) -> BoxFuture<'_, R<()>>;
    fn set_clipboard_on_lock(&self, on: bool) -> BoxFuture<'_, R<()>>;
    fn set_recent_files_disabled(&self, on: bool) -> BoxFuture<'_, R<()>>;
    fn set_prompt_timeout(&self, seconds: u64) -> BoxFuture<'_, R<()>>;
    fn lock(
        &self,
        app_id: String,
        language: Option<Language>,
    ) -> BoxFuture<'_, R<Option<LockResult>>>;
    fn hidden_apps(&self) -> BoxFuture<'_, R<HashMap<String, u32>>>;
    fn restore_hidden(&self, app_id: String) -> BoxFuture<'_, R<()>>;
    fn icon(&self, name: String, px: u32) -> BoxFuture<'_, Option<ResolvedIcon>>;
    fn last_app(&self) -> Option<String> {
        crate::state::read_last_app()
    }
    fn remember_last_app(&self, app_id: &str) {
        crate::state::remember_last_app(app_id);
    }
}

fn err(e: impl std::fmt::Display) -> String {
    i18n::error_text(&e.to_string(), i18n::current())
}

#[derive(Clone, Default)]
struct Links {
    system: Slot,
    session: Slot,
}

#[derive(Clone, Default)]
struct Slot(Arc<futures_util::lock::Mutex<Option<zbus::Connection>>>);

#[derive(Clone, Copy)]
enum Side {
    System,
    Session,
}

impl Links {
    async fn system(&self) -> R<zbus::Connection> {
        self.system.connection(Side::System, READ_TIMEOUT).await
    }

    async fn session(&self) -> R<zbus::Connection> {
        self.session
            .connection(Side::Session, SESSION_READ_TIMEOUT)
            .await
    }
}

impl Slot {
    async fn connection(&self, side: Side, timeout: Duration) -> R<zbus::Connection> {
        if let Some(conn) = self.0.lock().await.as_ref()
            && !conn.is_closed()
        {
            return Ok(conn.clone());
        }
        let builder = match side {
            Side::System => zbus::connection::Builder::system(),
            Side::Session => zbus::connection::Builder::session(),
        }
        .map_err(err)?
        .method_timeout(timeout);
        let conn = builder.build().await.map_err(err)?;
        let mut slot = self.0.lock().await;
        if let Some(existing) = slot.as_ref()
            && !existing.is_closed()
        {
            return Ok(existing.clone());
        }
        *slot = Some(conn.clone());
        Ok(conn)
    }
}

#[derive(Clone, Default)]
pub struct Bus {
    connection: Arc<futures_util::lock::Mutex<Option<zbus::Connection>>>,
    registration: Arc<Mutex<Option<SettingsRegistration>>>,
}

#[derive(Clone)]
struct SettingsRegistration {
    connection: zbus::Connection,
    owner: String,
}

impl Bus {
    async fn connection(&self) -> R<zbus::Connection> {
        if let Some(conn) = self.connection.lock().await.as_ref()
            && !conn.is_closed()
        {
            return Ok(conn.clone());
        }
        let conn = zbus::Connection::system().await.map_err(err)?;
        let mut slot = self.connection.lock().await;
        if let Some(existing) = slot.as_ref()
            && !existing.is_closed()
        {
            return Ok(existing.clone());
        }
        *slot = Some(conn.clone());
        Ok(conn)
    }

    pub async fn settings_manager(&self) -> R<ManagerProxy<'static>> {
        let registration = self
            .registration
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(registration) = registration.filter(|entry| !entry.connection.is_closed()) else {
            return Err(match i18n::current() {
                Language::ZhCn => "Shisa 设置尚未注册，请稍后重试。".into(),
                Language::En => "Shisa Settings has not registered yet. Try again shortly.".into(),
            });
        };
        ManagerProxy::builder(&registration.connection)
            .destination(registration.owner)
            .map_err(err)?
            .build()
            .await
            .map_err(err)
    }
}

pub mod appearance {
    use zbus::zvariant::OwnedValue;

    pub const NAMESPACE: &str = "org.freedesktop.appearance";
    pub const KEY: &str = "color-scheme";

    #[zbus::proxy(
        interface = "org.freedesktop.portal.Settings",
        default_service = "org.freedesktop.portal.Desktop",
        default_path = "/org/freedesktop/portal/desktop",
        gen_blocking = false
    )]
    pub trait Settings {
        fn read(&self, namespace: &str, key: &str) -> zbus::Result<OwnedValue>;

        #[zbus(signal)]
        fn setting_changed(
            &self,
            namespace: String,
            key: String,
            value: OwnedValue,
        ) -> zbus::Result<()>;
    }

    /// `Some(true)` dark, `Some(false)` light, `None` no preference or absent portal.
    pub fn scheme(value: OwnedValue) -> Option<bool> {
        match u32::try_from(value).ok()? {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        }
    }
}

pub enum AppearanceUpdate {
    Initial(Option<bool>),
    Changed(Option<bool>),
}

pub fn spawn_appearance_watch(tx: async_channel::Sender<AppearanceUpdate>) {
    smol::spawn(async move {
        let Ok(conn) = zbus::Connection::session().await else {
            return;
        };
        let Ok(settings) = appearance::SettingsProxy::new(&conn).await else {
            return;
        };
        let changes = settings.receive_setting_changed().await;
        let initial = async {
            let scheme = settings
                .read(appearance::NAMESPACE, appearance::KEY)
                .await
                .ok()
                .and_then(appearance::scheme);
            let _ = tx.send(AppearanceUpdate::Initial(scheme)).await;
        };
        let live = async {
            let Ok(mut changes) = changes else { return };
            while let Some(signal) = changes.next().await {
                let Ok(args) = signal.args() else { continue };
                if args.namespace == appearance::NAMESPACE
                    && args.key == appearance::KEY
                    && tx
                        .send(AppearanceUpdate::Changed(appearance::scheme(args.value)))
                        .await
                        .is_err()
                {
                    break;
                }
            }
        };
        futures_util::join!(live, initial);
    })
    .detach();
}

#[zbus::proxy(
    interface = "io.github.RiverOnVenus.Shisa.Window",
    default_service = "io.github.RiverOnVenus.Shisa.Window",
    default_path = "/io/github/RiverOnVenus/Shisa/Window",
    gen_blocking = false
)]
trait WindowAgent {
    fn hidden_apps(&self) -> zbus::Result<HashMap<String, u32>>;
    fn restore_window(&self, app: &str) -> zbus::Result<()>;
    fn lock_all(&self) -> zbus::Result<LockReport>;
    fn notifications_status(&self) -> zbus::Result<String>;
    fn recent_files_status(&self) -> zbus::Result<String>;
}

fn lock_all_fallback_allowed(error: &zbus::Error) -> bool {
    shisa_core::dbus::service_absent(error) || shisa_core::dbus::method_absent(error)
}

async fn lock_all_via_agent() -> Option<zbus::Result<LockReport>> {
    let connection = zbus::connection::Builder::session()
        .ok()?
        .method_timeout(LOCK_ALL_TIMEOUT)
        .build()
        .await
        .ok()?;
    let agent = WindowAgentProxy::new(&connection).await.ok()?;
    Some(agent.lock_all().await)
}

async fn agent_command(command: &'static str, args: Vec<String>) -> R<String> {
    smol::unblock(move || {
        let output = std::process::Command::new("/usr/bin/shisa-agent")
            .arg(command)
            .args(args)
            .output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
        }
        String::from_utf8(output.stdout).map_err(|error| error.to_string())
    })
    .await
}

async fn notification_command(args: Vec<String>) -> R<String> {
    agent_command("notifications", args).await
}

async fn recent_files_command(args: Vec<String>) -> R<String> {
    agent_command("recent-files", args).await
}

async fn read_notification_status() -> R<NotificationStatus> {
    let output = notification_command(vec!["status".into(), "--format=toml".into()]).await?;
    toml::from_str(&output).map_err(|error| error.message().into())
}

async fn read_recent_files_status() -> R<RecentFilesStatus> {
    let output = recent_files_command(vec!["status".into(), "--format=toml".into()]).await?;
    toml::from_str(&output).map_err(|error| error.message().into())
}

async fn check_lock_windows() -> LockReport {
    let checked = async {
        let session = zbus::connection::Builder::session()?
            .method_timeout(Duration::from_secs(5))
            .build()
            .await?;
        let proxy =
            zbus::Proxy::new(&session, WINDOW_BUS_NAME, WINDOW_PATH, WINDOW_INTERFACE).await?;
        proxy
            .call::<_, _, LockReport>("VerifyLockReport", &())
            .await
    }
    .await;
    match checked {
        Ok(reply) => reply,
        Err(_) => (LOCK_UNCONFIRMED, 0, 0, 0, Vec::new()),
    }
}

pub fn owner_replaced(name: &str, current: &str, signal_name: &str, new_owner: &str) -> bool {
    signal_name == name && new_owner != current
}

fn owner_changes_rule() -> zbus::Result<MatchRule<'static>> {
    Ok(MatchRule::builder()
        .msg_type(Type::Signal)
        .sender("org.freedesktop.DBus")?
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg(0, BUS_NAME)?
        .build())
}

async fn name_owner(conn: &zbus::Connection, name: &str) -> Option<String> {
    let reply = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &(name,),
        )
        .await
        .ok()?;
    reply.body().deserialize::<String>().ok()
}

/// Registers this process with shisad and invokes `on_lock` when `SettingsLocked`
/// arrives or the daemon owner changes, so the process exits and ends polkit's
/// retained `auth_admin_keep` authorization.
pub fn spawn_lock_watch(bus: Bus, on_lock: Arc<dyn Fn() + Send + Sync>) {
    smol::spawn(async move {
        let mut last: Option<String> = None;
        loop {
            match watch_lock(&bus, &on_lock).await {
                Ok(true) => return,
                Ok(false) => last = None,
                Err(e) => {
                    if last.as_deref() != Some(e.as_str()) {
                        eprintln!("Shisa: lock watch: {e}");
                        last = Some(e);
                    }
                }
            }
            async_io::Timer::after(Duration::from_secs(2)).await;
        }
    })
    .detach();
}

async fn watch_lock(bus: &Bus, on_lock: &Arc<dyn Fn() + Send + Sync>) -> Result<bool, String> {
    let conn = bus.connection().await?;
    let manager = ManagerProxy::new(&conn).await.map_err(err)?;
    let mut owners =
        zbus::MessageStream::for_match_rule(owner_changes_rule().map_err(err)?, &conn, None)
            .await
            .map_err(err)?;
    let Some(current) = name_owner(&conn, BUS_NAME).await else {
        return Ok(false);
    };
    let generation = manager.settings_generation().await.map_err(err)?;
    let mut locked = manager.receive_settings_locked().await.map_err(err)?;
    manager.register_settings().await.map_err(err)?;
    match manager.settings_generation().await {
        Ok(gen_after) if gen_after == generation => {}
        _ => {
            on_lock();
            return Ok(true);
        }
    }
    if name_owner(&conn, BUS_NAME).await.as_deref() != Some(current.as_str()) {
        on_lock();
        return Ok(true);
    }
    *bus.registration.lock().unwrap_or_else(|e| e.into_inner()) = Some(SettingsRegistration {
        connection: conn.clone(),
        owner: current.clone(),
    });
    let owner_bus = bus.clone();
    let owner_exit = on_lock.clone();
    let registered_owner = current.clone();
    smol::spawn(async move {
        while let Some(message) = owners.next().await {
            let Ok(message) = message else { continue };
            let Some(signal) = NameOwnerChanged::from_message(message) else {
                continue;
            };
            let Ok(args) = signal.args() else { continue };
            let new_owner = match &**args.new_owner() {
                Some(name) => name.as_str(),
                None => "",
            };
            if owner_replaced(BUS_NAME, &registered_owner, args.name().as_str(), new_owner) {
                *owner_bus
                    .registration
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                owner_exit();
                return;
            }
        }
    })
    .detach();
    let _ = locked.next().await;
    *bus.registration.lock().unwrap_or_else(|e| e.into_inner()) = None;
    on_lock();
    Ok(true)
}

#[derive(Clone, Default)]
pub struct LiveBackend {
    links: Links,
    bus: Bus,
    icons: IconResolver,
    retained: Arc<AtomicBool>,
}

impl LiveBackend {
    pub fn new(bus: Bus) -> Self {
        Self {
            links: Links::default(),
            bus,
            icons: IconResolver::default(),
            retained: Arc::new(AtomicBool::new(false)),
        }
    }

    /// True after a change call was attempted in this process. polkit may
    /// have stored its retained `auth_admin_keep` decision even when the
    /// change later failed.
    pub fn retains_authorization(&self) -> bool {
        self.retained.load(Ordering::Acquire)
    }

    fn changed(&self, result: zbus::Result<()>) -> R<()> {
        self.retained.store(true, Ordering::Release);
        result.map_err(err)
    }

    /// Read a status document from the resident agent. None when the session
    /// agent is not reachable; callers then use the CLI.
    async fn agent_status(&self, recent: bool) -> Option<zbus::Result<String>> {
        let connection = self.links.session().await.ok()?;
        let agent = WindowAgentProxy::new(&connection).await.ok()?;
        Some(if recent {
            agent.recent_files_status().await
        } else {
            agent.notifications_status().await
        })
    }
}

impl SettingsBackend for LiveBackend {
    fn app_version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_owned()
    }

    fn ui_language(&self) -> Language {
        i18n::current()
    }

    fn set_ui_language(&self, language: Language) -> R<()> {
        i18n::save(language).map_err(err)
    }

    fn agent_status(&self) -> BoxFuture<'_, R<bool>> {
        Box::pin(async {
            let Ok(connection) = self.links.session().await else {
                return Ok(false);
            };
            Ok(connection
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "NameHasOwner",
                    &(WINDOW_BUS_NAME,),
                )
                .await
                .ok()
                .and_then(|reply| reply.body().deserialize::<bool>().ok())
                .unwrap_or(false))
        })
    }

    fn list_apps(&self) -> BoxFuture<'_, R<Vec<AppRow>>> {
        Box::pin(async {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            manager.list_apps().await.map_err(err)
        })
    }

    fn has_folders(&self) -> BoxFuture<'_, R<bool>> {
        Box::pin(async {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            match manager.has_folders().await {
                Ok(has_folders) => Ok(has_folders),
                Err(error) if shisa_core::dbus::method_absent(&error) => Ok(false),
                Err(error) => Err(err(error)),
            }
        })
    }

    fn list_folders(&self) -> BoxFuture<'_, R<Vec<FolderRow>>> {
        Box::pin(async {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            manager.list_folders().await.map_err(err)
        })
    }

    fn folder(&self, action: &'static str, path: String) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let manager = self.bus.settings_manager().await?;
            manager.folder(action, &path).await.map_err(err)
        })
    }

    fn list_installed(&self) -> BoxFuture<'_, R<Vec<(String, String, String)>>> {
        Box::pin(async {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            manager.list_installed().await.map_err(err)
        })
    }

    fn app_config(&self, app_id: String) -> BoxFuture<'_, R<(u64, bool, bool, u64)>> {
        Box::pin(async move {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            manager.app_config(&app_id).await.map_err(err)
        })
    }

    fn resolve_app(&self, app_id: String) -> BoxFuture<'_, R<(Vec<String>, Vec<String>)>> {
        Box::pin(async move {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            manager.resolve_app(&app_id).await.map_err(err)
        })
    }

    fn notification_settings(&self, app_id: String) -> BoxFuture<'_, R<NotificationSettings>> {
        Box::pin(async move {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            let apps = manager.notification_hiding().await.map_err(err)?;
            let mode = apps
                .iter()
                .find(|(id, _)| id == &app_id)
                .map(|(_, always)| {
                    if *always {
                        NotificationMode::Always
                    } else {
                        NotificationMode::WithWindows
                    }
                })
                .unwrap_or(NotificationMode::Off);
            let recognized =
                smol::unblock(move || plasma_notifications::recognized_apps().contains(&app_id))
                    .await;
            Ok(NotificationSettings { mode, recognized })
        })
    }

    fn notification_status(&self) -> BoxFuture<'_, R<NotificationStatus>> {
        Box::pin(async {
            let mut status: NotificationStatus = match self.agent_status(false).await {
                Some(Ok(text)) => match toml::from_str(&text) {
                    Ok(status) => status,
                    Err(_) => read_notification_status().await?,
                },
                _ => read_notification_status().await?,
            };
            if !status.undo_pending {
                let conn = self.links.system().await?;
                let manager = ManagerProxy::new(&conn).await.map_err(err)?;
                status.undo_pending = !manager.notification_hiding().await.map_err(err)?.is_empty();
            }
            Ok(status)
        })
    }

    fn recent_files_status(&self) -> BoxFuture<'_, R<Option<RecentFilesStatus>>> {
        Box::pin(async {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            let disabled = match manager.disable_recent_files().await {
                Ok(disabled) => disabled,
                Err(error) if shisa_core::dbus::method_absent(&error) => return Ok(None),
                Err(error) => return Err(err(error)),
            };
            let mut status: RecentFilesStatus = match self.agent_status(true).await {
                Some(Ok(text)) => match toml::from_str(&text) {
                    Ok(status) => status,
                    Err(_) => read_recent_files_status().await?,
                },
                _ => read_recent_files_status().await?,
            };
            status.pending |= disabled;
            Ok(Some(status))
        })
    }

    fn undo_file_changes(&self) -> BoxFuture<'_, R<()>> {
        Box::pin(async {
            let status = read_notification_status().await?;
            if let Some(error) = status.config_error {
                return Err(error);
            }
            let manager = self.bus.settings_manager().await?;
            self.changed(manager.disable_notification_hiding().await)?;
            notification_command(vec!["reset".into(), "--apply".into()]).await?;
            match manager.disable_recent_files().await {
                Ok(disabled) => {
                    let saved = read_recent_files_status().await?;
                    if disabled || saved.pending {
                        if disabled {
                            self.changed(
                                manager
                                    .set_option(
                                        "",
                                        "disable_recent_files",
                                        zbus::zvariant::Value::from(false),
                                    )
                                    .await,
                            )?;
                        }
                        recent_files_command(vec!["sync".into()]).await?;
                    }
                }
                Err(error) if shisa_core::dbus::method_absent(&error) => {}
                Err(error) => return Err(err(error)),
            }
            Ok(())
        })
    }

    fn global_config(&self) -> BoxFuture<'_, R<(u64, bool, u64)>> {
        Box::pin(async {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            manager.global_config().await.map_err(err)
        })
    }

    fn clipboard_on_lock(&self) -> BoxFuture<'_, R<Option<bool>>> {
        Box::pin(async {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            match manager.clear_clipboard_on_lock().await {
                Ok(on) => Ok(Some(on)),
                Err(error) if shisa_core::dbus::method_absent(&error) => Ok(None),
                Err(error) => Err(err(error)),
            }
        })
    }

    fn recent_files_disabled(&self) -> BoxFuture<'_, R<Option<bool>>> {
        Box::pin(async {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            match manager.disable_recent_files().await {
                Ok(on) => Ok(Some(on)),
                Err(error) if shisa_core::dbus::method_absent(&error) => Ok(None),
                Err(error) => Err(err(error)),
            }
        })
    }

    fn recent_launches(&self) -> BoxFuture<'_, R<LaunchHistory>> {
        Box::pin(async {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            let (rows, requests, allowed, denied) = manager.recent_launches().await.map_err(err)?;
            let entries = rows
                .into_iter()
                .map(|(id, at, app, pid, kind, until, resolved_at)| LaunchEntry {
                    id,
                    at,
                    app,
                    pid,
                    kind,
                    until,
                    resolved_at,
                })
                .collect();
            Ok((entries, requests, allowed, denied))
        })
    }

    fn refusals_since_lock(&self) -> BoxFuture<'_, R<Option<LockRefusalSummary>>> {
        Box::pin(async {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            match manager.refusals_since_lock().await {
                Ok((generation, count, apps)) => Ok(Some(LockRefusalSummary {
                    generation,
                    count,
                    apps,
                })),
                Err(error) if shisa_core::dbus::method_absent(&error) => Ok(None),
                Err(error) => Err(err(error)),
            }
        })
    }

    fn faillock_status(&self) -> BoxFuture<'_, R<Option<FaillockStatus>>> {
        Box::pin(async {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            match manager.faillock_status().await {
                Ok((known, locked, failures, deny, remaining_seconds)) => {
                    Ok(Some(FaillockStatus {
                        known,
                        locked,
                        failures,
                        deny,
                        remaining_seconds,
                    }))
                }
                Err(error) if shisa_core::dbus::method_absent(&error) => Ok(None),
                Err(error) => Err(err(error)),
            }
        })
    }

    fn diagnostics(&self) -> BoxFuture<'_, R<DiagInfo>> {
        Box::pin(async {
            let conn = self.links.system().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            let (
                version,
                started,
                reloaded,
                failed,
                apps,
                marked,
                config,
                admin_ready,
                config_failed,
            ) = manager.diagnostics().await.map_err(err)?;
            Ok(DiagInfo {
                version,
                started,
                reloaded,
                failed,
                apps,
                marked,
                config,
                admin_ready,
                config_failed,
            })
        })
    }

    fn unlock(&self, app_id: String) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let conn = self.bus.connection().await?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            manager.unlock(&app_id).await.map_err(err)
        })
    }

    fn set_protected(&self, app_id: String, on: bool) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let manager = self.bus.settings_manager().await?;
            self.changed(manager.set_protected(&app_id, on).await)
        })
    }

    fn set_grace(&self, app_id: String, seconds: u64) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let manager = self.bus.settings_manager().await?;
            self.changed(
                manager
                    .set_option(
                        &app_id,
                        "grace_seconds",
                        zbus::zvariant::Value::from(seconds),
                    )
                    .await,
            )
        })
    }

    fn set_autostart(&self, app_id: String, allow: bool) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let manager = self.bus.settings_manager().await?;
            self.changed(
                manager
                    .set_option(&app_id, "autostart", zbus::zvariant::Value::from(allow))
                    .await,
            )
        })
    }

    fn set_relock(&self, app_id: String, seconds: u64) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let manager = self.bus.settings_manager().await?;
            self.changed(
                manager
                    .set_option(
                        &app_id,
                        "relock_after_unfocus_seconds",
                        zbus::zvariant::Value::from(seconds),
                    )
                    .await,
            )
        })
    }

    fn set_notification_mode(
        &self,
        app_id: String,
        mode: NotificationMode,
    ) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let manager = self.bus.settings_manager().await?;
            self.changed(
                manager
                    .set_option(
                        &app_id,
                        "notification_hiding",
                        zbus::zvariant::Value::from(mode.as_str()),
                    )
                    .await,
            )
        })
    }

    fn set_paths(&self, app_id: String, paths: Vec<String>) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let manager = self.bus.settings_manager().await?;
            self.changed(
                manager
                    .set_option(&app_id, "paths", zbus::zvariant::Value::from(paths))
                    .await,
            )
        })
    }

    fn set_clear_on_lock(&self, on: bool) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let manager = self.bus.settings_manager().await?;
            self.changed(
                manager
                    .set_option("", "clear_on_screen_lock", zbus::zvariant::Value::from(on))
                    .await,
            )
        })
    }

    fn set_clipboard_on_lock(&self, on: bool) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let manager = self.bus.settings_manager().await?;
            self.changed(
                manager
                    .set_option(
                        "",
                        "clear_clipboard_on_lock",
                        zbus::zvariant::Value::from(on),
                    )
                    .await,
            )
        })
    }

    fn set_recent_files_disabled(&self, on: bool) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let manager = self.bus.settings_manager().await?;
            self.changed(
                manager
                    .set_option("", "disable_recent_files", zbus::zvariant::Value::from(on))
                    .await,
            )?;
            agent_command("recent-files", vec!["sync".into()])
                .await
                .map(|_| ())
        })
    }

    fn set_prompt_timeout(&self, seconds: u64) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let manager = self.bus.settings_manager().await?;
            self.changed(
                manager
                    .set_option(
                        "",
                        "prompt_timeout_seconds",
                        zbus::zvariant::Value::from(seconds),
                    )
                    .await,
            )
        })
    }

    fn lock(
        &self,
        app_id: String,
        language: Option<Language>,
    ) -> BoxFuture<'_, R<Option<LockResult>>> {
        Box::pin(async move {
            let lang = language.unwrap_or_else(i18n::current);
            if app_id.is_empty()
                && let Some(result) = lock_all_via_agent().await
            {
                match result {
                    Ok(report) => return Ok(Some(LockResult::from_reply(&report, lang))),
                    Err(error) if lock_all_fallback_allowed(&error) => {}
                    Err(error) => return Err(err(error)),
                }
            }
            let conn = zbus::Connection::system().await.map_err(err)?;
            let manager = ManagerProxy::new(&conn).await.map_err(err)?;
            manager.lock(&app_id).await.map_err(err)?;
            if !app_id.is_empty() {
                return Ok(None);
            }
            let report = check_lock_windows().await;
            Ok(Some(LockResult::from_reply(&report, lang)))
        })
    }

    fn hidden_apps(&self) -> BoxFuture<'_, R<HashMap<String, u32>>> {
        Box::pin(async {
            let connection = self.links.session().await?;
            let agent = WindowAgentProxy::new(&connection).await.map_err(err)?;
            agent.hidden_apps().await.map_err(err)
        })
    }

    fn restore_hidden(&self, app_id: String) -> BoxFuture<'_, R<()>> {
        Box::pin(async move {
            let connection = self.links.session().await?;
            let agent = WindowAgentProxy::new(&connection).await.map_err(err)?;
            let apps = agent.hidden_apps().await.map_err(err)?;
            if apps.get(&app_id).copied().unwrap_or_default() == 0 {
                return Err(match i18n::current() {
                    Language::ZhCn => "这个窗口已不在列表中".into(),
                    Language::En => "this window is no longer in the list".into(),
                });
            }
            let system = self.bus.connection().await?;
            let manager = ManagerProxy::new(&system).await.map_err(err)?;
            if !manager
                .window_states()
                .await
                .map_err(err)?
                .contains(&app_id)
            {
                let (restored, generations) = manager.unhide(&app_id).await.map_err(err)?;
                if !restored {
                    manager
                        .unlock_if_current(&app_id, generations)
                        .await
                        .map_err(err)?;
                }
            }
            agent.restore_window(&app_id).await.map_err(err)
        })
    }

    fn icon(&self, name: String, px: u32) -> BoxFuture<'_, Option<ResolvedIcon>> {
        let resolver = self.icons.clone();
        Box::pin(async move { smol::unblock(move || resolver.resolve(&name, px)).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shisa_core::dbus::{LOCK_CONFIRMED, LOCK_NO_LAYER, LOCK_PARTIAL};
    use zbus::zvariant::{OwnedValue, Value};

    fn owned(value: Value<'_>) -> OwnedValue {
        value.try_into().unwrap()
    }

    #[test]
    fn changing_settings_requires_a_confirmed_registration() {
        let bus = Bus::default();
        assert!(smol::block_on(bus.settings_manager()).is_err());
    }

    #[test]
    fn a_change_attempt_marks_possible_retained_authorization() {
        let backend = LiveBackend::new(Bus::default());
        assert!(!backend.retains_authorization());
        let call = zbus::Message::method_call("/Test", "Change")
            .unwrap()
            .build(&())
            .unwrap();
        let reply = zbus::Message::error(&call.header(), "org.freedesktop.DBus.Error.Failed")
            .unwrap()
            .build(&"denied")
            .unwrap();
        assert!(backend.changed(Err(zbus::Error::from(reply))).is_err());
        assert!(backend.retains_authorization());
        let fresh = LiveBackend::new(Bus::default());
        assert!(fresh.changed(Ok(())).is_ok());
        assert!(fresh.retains_authorization());
    }

    #[test]
    fn only_an_absent_agent_allows_a_direct_lock() {
        let call = zbus::Message::method_call("/Test", "LockAll")
            .unwrap()
            .build(&())
            .unwrap();
        let error = |name: &str| {
            let reply = zbus::Message::error(&call.header(), name)
                .unwrap()
                .build(&"test error")
                .unwrap();
            zbus::Error::from(reply)
        };
        for name in [
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "org.freedesktop.DBus.Error.NameHasNoOwner",
            "org.freedesktop.DBus.Error.UnknownMethod",
            "org.freedesktop.DBus.Error.UnknownInterface",
        ] {
            assert!(lock_all_fallback_allowed(&error(name)), "{name}");
        }
        for name in [
            "org.freedesktop.DBus.Error.Failed",
            "org.freedesktop.DBus.Error.NoReply",
            "org.freedesktop.DBus.Error.TimedOut",
            "org.freedesktop.DBus.Error.AccessDenied",
        ] {
            assert!(!lock_all_fallback_allowed(&error(name)), "{name}");
        }
    }

    #[test]
    fn a_new_daemon_owner_invalidates_the_registration() {
        assert!(owner_replaced("shisa", "old", "shisa", "new"));
        assert!(owner_replaced("shisa", "old", "shisa", ""));
        assert!(!owner_replaced("shisa", "old", "shisa", "old"));
        assert!(!owner_replaced("shisa", "old", "other", "new"));
    }

    #[test]
    fn a_lock_report_carries_the_summary_and_when_to_wait_for_inventory() {
        let full = LockResult::from_reply(&(LOCK_CONFIRMED, 7, 2, 2, Vec::new()), Language::ZhCn);
        assert_eq!(full.summary, "已锁定。已隐藏 2 个窗口。");
        assert!(full.wait_for_inventory);

        for report in [
            (LOCK_CONFIRMED, 7, 0, 0, Vec::new()),
            (LOCK_NO_LAYER, 0, 0, 0, Vec::new()),
            (
                LOCK_PARTIAL,
                8,
                1,
                0,
                vec![("shisa.test.missing".into(), 1)],
            ),
        ] {
            assert!(!LockResult::from_reply(&report, Language::En).wait_for_inventory);
        }
        let unknown = LockResult::from_reply(&(99, 0, 0, 0, Vec::new()), Language::En);
        assert!(unknown.wait_for_inventory);
        assert_eq!(
            unknown.summary,
            "Could not confirm whether windows were hidden. Check your desktop before lending this computer."
        );
    }

    #[test]
    fn the_portal_scheme_maps_to_dark_and_light() {
        assert_eq!(appearance::scheme(owned(Value::from(1u32))), Some(true));
        assert_eq!(appearance::scheme(owned(Value::from(2u32))), Some(false));
        assert_eq!(appearance::scheme(owned(Value::from(0u32))), None);
        assert_eq!(appearance::scheme(owned(Value::from(3u32))), None);
        assert_eq!(appearance::scheme(owned(Value::from("dark"))), None);
    }
}
