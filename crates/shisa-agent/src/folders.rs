//! Prompts to unlock a locked protected folder when Dolphin opens it.
//!
//! Dolphin has no plugin hook or D-Bus signal for directory navigation, but
//! each main window exposes `org.kde.dolphin.MainWindow.isUrlOpen` and the
//! KXmlGui actions `view_redisplay` and `go_back` on the session bus. KWin
//! notifies this watcher whenever a Dolphin window opens, activates, or
//! changes caption, and a slow fallback poll covers same-basename child
//! directories and sessions without KWin.

use crate::lock_ops::daemon_reads;
use shisa_core::dbus::ManagerProxyBlocking;
use std::collections::{BTreeSet, HashSet};
use std::env;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;
use tracing::{debug, warn};
use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

const DOLPHIN_SERVICE_PREFIX: &str = "org.kde.dolphin-";
const DOLPHIN_IFACE: &str = "org.kde.dolphin.MainWindow";
const QACTION_IFACE: &str = "org.qtproject.Qt.QAction";
const QWIDGET_IFACE: &str = "org.qtproject.Qt.QWidget";
const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const INTROSPECT_IFACE: &str = "org.freedesktop.DBus.Introspectable";

/// Keep a stalled Dolphin window from holding the folder watcher.
const DOLPHIN_CALL_TIMEOUT: Duration = Duration::from_millis(500);
/// Recheck briefly after a Dolphin window event that did not yet expose its
/// D-Bus window object or target URL (for example a freshly launched window).
const FOLLOWUP_POLL: Duration = Duration::from_millis(150);
/// Fallback poll while locked folders exist and at least one Dolphin window is
/// open, covering navigation into a child folder with the same basename.
const ACTIVE_POLL: Duration = Duration::from_millis(500);
/// Fallback poll while locked folders exist and no Dolphin window is open.
const IDLE_POLL: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Inbox {
    folders_dirty: bool,
    dolphin_wake: bool,
}

type SharedInbox = Arc<(Mutex<Inbox>, Condvar)>;

/// Instance-owned Dolphin folder unlock watcher without process-global statics.
pub(crate) struct FolderRuntime {
    inbox: SharedInbox,
}

impl FolderRuntime {
    pub(crate) fn start(on_unlock_failed: impl Fn() + Send + 'static) -> Self {
        let inbox: SharedInbox = Arc::new((
            Mutex::new(Inbox {
                folders_dirty: true,
                dolphin_wake: false,
            }),
            Condvar::new(),
        ));
        let worker_inbox = Arc::clone(&inbox);
        thread::Builder::new()
            .name("folders".into())
            .spawn(move || run_loop(&worker_inbox, on_unlock_failed))
            .expect("folders thread");
        Self { inbox }
    }

    pub(crate) fn sync_folders(&self) {
        self.inbox.0.lock().unwrap().folders_dirty = true;
        self.inbox.1.notify_all();
    }

    pub(crate) fn notify_dolphin(&self, _pid: u32) {
        self.inbox.0.lock().unwrap().dolphin_wake = true;
        self.inbox.1.notify_all();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct DolphinWindow {
    pub(crate) service: String,
    pub(crate) object_path: String,
}

pub(crate) trait DolphinClient {
    fn windows(&mut self) -> Vec<DolphinWindow>;
    fn is_url_open(&mut self, window: &DolphinWindow, url: &str) -> Result<bool, ()>;
    fn refresh_folder(&mut self, window: &DolphinWindow, url: &str);
    fn go_back(&mut self, window: &DolphinWindow, path: &str, url: &str);
}

#[derive(Default)]
pub(crate) struct Watcher {
    locked: BTreeSet<String>,
    seen: HashSet<(DolphinWindow, String)>,
}

impl Watcher {
    pub(crate) fn has_locked(&self) -> bool {
        !self.locked.is_empty()
    }

    /// Replace the known locked folder set. Any folder that was already open
    /// in Dolphin when it became locked (or when the agent started) is marked
    /// seen so locking a folder never triggers an immediate unlock prompt.
    pub(crate) fn sync_locked(
        &mut self,
        next_locked: BTreeSet<String>,
        dolphin: &mut impl DolphinClient,
    ) {
        self.seen.retain(|(_, path)| next_locked.contains(path));
        let newly_locked: Vec<&String> = next_locked
            .iter()
            .filter(|path| !self.locked.contains(*path))
            .collect();
        if !newly_locked.is_empty() {
            let windows = dolphin.windows();
            let live: HashSet<&DolphinWindow> = windows.iter().collect();
            self.seen.retain(|(win, _)| live.contains(win));
            for win in &windows {
                for path in &newly_locked {
                    let url = file_url(path);
                    if dolphin.is_url_open(win, &url) == Ok(true) {
                        self.seen.insert((win.clone(), (*path).clone()));
                    }
                }
            }
        }
        self.locked = next_locked;
    }

    /// Scan open Dolphin windows for a newly entered locked folder.
    /// Returns whether any Dolphin window exists and at most one newly
    /// opened `(window, path)` pair to authenticate.
    pub(crate) fn poll(
        &mut self,
        dolphin: &mut impl DolphinClient,
    ) -> (bool, Option<(DolphinWindow, String)>) {
        if self.locked.is_empty() {
            self.seen.clear();
            return (false, None);
        }
        let windows = dolphin.windows();
        let live: HashSet<&DolphinWindow> = windows.iter().collect();
        self.seen.retain(|(win, _)| live.contains(win));
        let mut trigger = None;
        for win in &windows {
            for path in &self.locked {
                let key = (win.clone(), path.clone());
                let already_seen = self.seen.contains(&key);
                if !already_seen && trigger.is_some() {
                    continue;
                }
                let url = file_url(path);
                match dolphin.is_url_open(win, &url) {
                    Ok(false) => {
                        self.seen.remove(&key);
                    }
                    Ok(true) if !already_seen => {
                        self.seen.insert(key);
                        trigger = Some((win.clone(), path.clone()));
                    }
                    Ok(true) | Err(()) => {}
                }
            }
        }
        (!windows.is_empty(), trigger)
    }

    pub(crate) fn handle_unlock_result(
        &mut self,
        window: &DolphinWindow,
        path: &str,
        unlocked: bool,
        dolphin: &mut impl DolphinClient,
    ) {
        let url = file_url(path);
        if unlocked {
            self.locked.remove(path);
            self.seen.retain(|(_, existing)| existing != path);
            let mut refreshed = HashSet::new();
            if dolphin.is_url_open(window, &url) == Ok(true) {
                dolphin.refresh_folder(window, &url);
                refreshed.insert(window.clone());
            }
            for other in dolphin.windows() {
                if refreshed.insert(other.clone()) && dolphin.is_url_open(&other, &url) == Ok(true)
                {
                    dolphin.refresh_folder(&other, &url);
                }
            }
        } else {
            // Keep `(window, path)` in `seen` until a later poll observes
            // `isUrlOpen == false`, so cancelling auth never re-prompts in a loop.
            dolphin.go_back(window, path, &url);
        }
    }
}

/// Encode an absolute filesystem path as a `file://` URL matching Qt's
/// `QUrl::fromUserInput` expectations for spaces, `#`, `?`, `%`, and UTF-8.
pub(crate) fn file_url(path: &str) -> String {
    let mut url = String::with_capacity("file://".len() + path.len());
    url.push_str("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            url.push(byte as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            url.push('%');
            url.push(HEX[(byte >> 4) as usize] as char);
            url.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    url
}

/// Extract `/dolphin/Dolphin_*` child window paths from `/dolphin`
/// introspection XML.
pub(crate) fn parse_dolphin_nodes(xml: &str) -> Vec<String> {
    let mut nodes = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<node") {
        rest = &rest[start + "<node".len()..];
        let Some(end) = rest.find('>') else {
            break;
        };
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        let name = extract_attr(tag, "name");
        if let Some(name) = name
            && name.starts_with("Dolphin_")
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            let path = format!("/dolphin/{name}");
            if !nodes.contains(&path) {
                nodes.push(path);
            }
        }
    }
    nodes.sort();
    nodes
}

fn extract_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    for quote in ['"', '\''] {
        let needle = format!("{attr}={quote}");
        if let Some(pos) = tag.find(&needle) {
            let value = &tag[pos + needle.len()..];
            if let Some(end) = value.find(quote) {
                return Some(&value[..end]);
            }
        }
    }
    None
}

/// Match Dolphin's `windowTitle` against a folder path, handling both default
/// basename titles and full-path / tilde titles (with or without app suffix).
pub(crate) fn title_matches_folder(title: &str, path: &str, home: Option<&Path>) -> bool {
    let clean = title
        .trim()
        .strip_suffix("— Dolphin")
        .or_else(|| title.trim().strip_suffix("- Dolphin"))
        .unwrap_or(title)
        .trim()
        .trim_end_matches('/');
    if clean.is_empty() {
        return false;
    }
    let normalized = path.trim_end_matches('/');
    if clean == normalized {
        return true;
    }
    if Path::new(normalized)
        .file_name()
        .and_then(|name| name.to_str())
        == Some(clean)
    {
        return true;
    }
    if let Some(home) = home
        && let Ok(rel) = Path::new(normalized).strip_prefix(home)
        && let Some(rel) = rel.to_str()
    {
        let tilde = if rel.is_empty() {
            "~".to_string()
        } else {
            format!("~/{rel}")
        };
        if clean == tilde {
            return true;
        }
    }
    false
}

struct SessionDolphin {
    conn: Option<Connection>,
    home: Option<PathBuf>,
}

impl SessionDolphin {
    fn new() -> Self {
        Self {
            conn: None,
            home: env::var_os("HOME").map(PathBuf::from),
        }
    }

    #[cfg(test)]
    fn with_connection(conn: Connection, home: Option<PathBuf>) -> Self {
        Self {
            conn: Some(conn),
            home,
        }
    }

    fn connection(&mut self) -> Option<&Connection> {
        if self.conn.as_ref().is_some_and(Connection::is_closed) {
            self.conn = None;
        }
        if self.conn.is_none() {
            match zbus::blocking::connection::Builder::session()
                .and_then(|builder| builder.method_timeout(DOLPHIN_CALL_TIMEOUT).build())
            {
                Ok(conn) => self.conn = Some(conn),
                Err(error) => debug!("dolphin watcher session bus: {error}"),
            }
        }
        self.conn.as_ref()
    }

    fn window_title(&mut self, window: &DolphinWindow) -> Option<String> {
        let conn = self.connection()?;
        let reply = conn
            .call_method(
                Some(window.service.as_str()),
                window.object_path.as_str(),
                Some(PROPS_IFACE),
                "Get",
                &(QWIDGET_IFACE, "windowTitle"),
            )
            .ok()?;
        let value = reply.body().deserialize::<OwnedValue>().ok()?;
        String::try_from(value).ok()
    }

    fn action_enabled(&mut self, window: &DolphinWindow, action: &str) -> bool {
        let Some(conn) = self.connection() else {
            return false;
        };
        let path = format!("{}/actions/{action}", window.object_path);
        conn.call_method(
            Some(window.service.as_str()),
            path.as_str(),
            Some(PROPS_IFACE),
            "Get",
            &(QACTION_IFACE, "enabled"),
        )
        .ok()
        .and_then(|reply| reply.body().deserialize::<OwnedValue>().ok())
        .and_then(|value| bool::try_from(value).ok())
        .unwrap_or(false)
    }

    fn trigger_action(&mut self, window: &DolphinWindow, action: &str) {
        let Some(conn) = self.connection() else {
            return;
        };
        let path = format!("{}/actions/{action}", window.object_path);
        if let Err(error) = conn.call_method(
            Some(window.service.as_str()),
            path.as_str(),
            Some(QACTION_IFACE),
            "trigger",
            &(),
        ) {
            debug!("dolphin action {action} on {}: {error}", window.service);
        }
    }
}

impl DolphinClient for SessionDolphin {
    fn windows(&mut self) -> Vec<DolphinWindow> {
        let Some(conn) = self.connection() else {
            return Vec::new();
        };
        let Ok(reply) = conn.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "ListNames",
            &(),
        ) else {
            return Vec::new();
        };
        let Ok(mut names) = reply.body().deserialize::<Vec<String>>() else {
            return Vec::new();
        };
        names.retain(|name| name.starts_with(DOLPHIN_SERVICE_PREFIX));
        names.sort();
        let mut windows = Vec::new();
        for service in names {
            let Ok(reply) = conn.call_method(
                Some(service.as_str()),
                "/dolphin",
                Some(INTROSPECT_IFACE),
                "Introspect",
                &(),
            ) else {
                continue;
            };
            let Ok(xml) = reply.body().deserialize::<String>() else {
                continue;
            };
            for object_path in parse_dolphin_nodes(&xml) {
                windows.push(DolphinWindow {
                    service: service.clone(),
                    object_path,
                });
            }
        }
        windows
    }

    fn is_url_open(&mut self, window: &DolphinWindow, url: &str) -> Result<bool, ()> {
        let Some(conn) = self.connection() else {
            return Err(());
        };
        conn.call_method(
            Some(window.service.as_str()),
            window.object_path.as_str(),
            Some(DOLPHIN_IFACE),
            "isUrlOpen",
            &(url,),
        )
        .map_err(|_| ())?
        .body()
        .deserialize::<bool>()
        .map_err(|_| ())
    }

    fn refresh_folder(&mut self, window: &DolphinWindow, url: &str) {
        if let Some(conn) = self.connection() {
            let dirs = vec![url];
            if let Err(error) = conn.call_method(
                Some(window.service.as_str()),
                window.object_path.as_str(),
                Some(DOLPHIN_IFACE),
                "openDirectories",
                &(dirs, false),
            ) {
                debug!("dolphin openDirectories on {}: {error}", window.service);
            }
        }
        self.trigger_action(window, "view_redisplay");
    }

    fn go_back(&mut self, window: &DolphinWindow, path: &str, url: &str) {
        if self.is_url_open(window, url) != Ok(true) {
            return;
        }
        let Some(title) = self.window_title(window) else {
            return;
        };
        if !title_matches_folder(&title, path, self.home.as_deref()) {
            return;
        }
        if self.action_enabled(window, "go_back") {
            self.trigger_action(window, "go_back");
        }
    }
}

fn read_locked_folders() -> Result<BTreeSet<String>, String> {
    let conn = daemon_reads().map_err(|error| error.to_string())?;
    let manager = ManagerProxyBlocking::new(&conn).map_err(|error| error.to_string())?;
    let rows = manager.list_folders().map_err(|error| error.to_string())?;
    Ok(rows
        .into_iter()
        .filter_map(|row| (row.state == "locked").then_some(row.path))
        .collect())
}

fn unlock_folder(path: &str, on_unlock_failed: &impl Fn()) -> bool {
    let conn = match Connection::system() {
        Ok(conn) => conn,
        Err(error) => {
            warn!("folder unlock system bus: {error}");
            return false;
        }
    };
    let manager = match ManagerProxyBlocking::new(&conn) {
        Ok(manager) => manager,
        Err(error) => {
            warn!("folder unlock proxy: {error}");
            return false;
        }
    };
    match manager.folder("unlock", path) {
        Ok(()) => true,
        Err(error) => {
            debug!("folder unlock ({path}): {error}");
            on_unlock_failed();
            false
        }
    }
}

fn run_loop(shared_inbox: &SharedInbox, on_unlock_failed: impl Fn()) -> ! {
    let mut watcher = Watcher::default();
    let mut dolphin = SessionDolphin::new();
    let mut has_windows = false;
    let mut followup = false;
    loop {
        let (dirty, woke) = {
            let mut inbox = shared_inbox.0.lock().unwrap();
            while !inbox.folders_dirty && !inbox.dolphin_wake {
                if !watcher.has_locked() {
                    inbox = shared_inbox.1.wait(inbox).unwrap();
                    continue;
                }
                let timeout = if followup {
                    FOLLOWUP_POLL
                } else if has_windows {
                    ACTIVE_POLL
                } else {
                    IDLE_POLL
                };
                let (guard, result) = shared_inbox.1.wait_timeout(inbox, timeout).unwrap();
                inbox = guard;
                if result.timed_out() {
                    break;
                }
            }
            let dirty = std::mem::replace(&mut inbox.folders_dirty, false);
            let woke = std::mem::replace(&mut inbox.dolphin_wake, false);
            (dirty, woke)
        };
        if dirty {
            match read_locked_folders() {
                Ok(locked) => watcher.sync_locked(locked, &mut dolphin),
                Err(error) => debug!("folder list refresh: {error}"),
            }
        }
        let (windows_present, trigger) = watcher.poll(&mut dolphin);
        has_windows = windows_present;
        if let Some((window, path)) = trigger {
            followup = false;
            let unlocked = unlock_folder(&path, &on_unlock_failed);
            watcher.handle_unlock_result(&window, &path, unlocked, &mut dolphin);
        } else {
            followup = woke && watcher.has_locked();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;

    #[derive(Default)]
    struct FakeDolphin {
        windows: Vec<DolphinWindow>,
        open_urls: HashMap<DolphinWindow, HashSet<String>>,
        errors: HashSet<(DolphinWindow, String)>,
        refreshed: Vec<(DolphinWindow, String)>,
        went_back: Vec<(DolphinWindow, String)>,
        auto_back_clears_url: bool,
    }

    impl DolphinClient for FakeDolphin {
        fn windows(&mut self) -> Vec<DolphinWindow> {
            self.windows.clone()
        }

        fn is_url_open(&mut self, window: &DolphinWindow, url: &str) -> Result<bool, ()> {
            if self.errors.contains(&(window.clone(), url.to_string())) {
                return Err(());
            }
            Ok(self
                .open_urls
                .get(window)
                .is_some_and(|urls| urls.contains(url)))
        }

        fn refresh_folder(&mut self, window: &DolphinWindow, url: &str) {
            self.refreshed.push((window.clone(), url.to_string()));
        }

        fn go_back(&mut self, window: &DolphinWindow, path: &str, url: &str) {
            self.went_back.push((window.clone(), path.to_string()));
            if self.auto_back_clears_url
                && let Some(urls) = self.open_urls.get_mut(window)
            {
                urls.remove(url);
            }
        }
    }

    fn window(pid: u32) -> DolphinWindow {
        DolphinWindow {
            service: format!("org.kde.dolphin-{pid}"),
            object_path: "/dolphin/Dolphin_1".into(),
        }
    }

    #[test]
    fn file_url_percent_encodes_special_characters_and_utf8() {
        assert_eq!(
            file_url("/home/user/Videos/Private"),
            "file:///home/user/Videos/Private"
        );
        assert_eq!(
            file_url("/home/user/中文 dir #1 ?x %20"),
            "file:///home/user/%E4%B8%AD%E6%96%87%20dir%20%231%20%3Fx%20%2520"
        );
    }

    #[test]
    fn parse_dolphin_nodes_reads_window_children_only() {
        let xml = r#"
<node>
  <interface name="org.freedesktop.DBus.Peer"/>
  <node name="Dolphin_2"/>
  <node name="Dolphin_1"/>
  <node name="Dolphin_1"/>
  <node name="Other"/>
  <node name="Dolphin_../bad"/>
</node>
"#;
        assert_eq!(
            parse_dolphin_nodes(xml),
            vec!["/dolphin/Dolphin_1", "/dolphin/Dolphin_2"]
        );
    }

    #[test]
    fn title_matches_basename_full_path_and_tilde_path() {
        let home = Path::new("/home/tester");
        let path = "/home/tester/Videos/Private";
        assert!(title_matches_folder("Private", path, Some(home)));
        assert!(title_matches_folder("Private — Dolphin", path, Some(home)));
        assert!(title_matches_folder(path, path, Some(home)));
        assert!(title_matches_folder("~/Videos/Private", path, Some(home)));
        assert!(title_matches_folder(
            "~/Videos/Private — Dolphin",
            path,
            Some(home)
        ));
        assert!(!title_matches_folder("Videos", path, Some(home)));
        assert!(!title_matches_folder("", path, Some(home)));
    }

    #[test]
    fn folder_already_open_when_locked_does_not_prompt_until_reentered() {
        let win = window(100);
        let path = "/home/tester/Private";
        let url = file_url(path);
        let mut dolphin = FakeDolphin {
            windows: vec![win.clone()],
            open_urls: HashMap::from([(win.clone(), HashSet::from([url.clone()]))]),
            ..Default::default()
        };
        let mut watcher = Watcher::default();
        watcher.sync_locked(BTreeSet::from([path.into()]), &mut dolphin);

        // Already open at lock time: suppressed.
        assert_eq!(watcher.poll(&mut dolphin), (true, None));

        // Navigate back to parent: clears suppression.
        dolphin.open_urls.get_mut(&win).unwrap().remove(&url);
        assert_eq!(watcher.poll(&mut dolphin), (true, None));

        // Double-click the locked folder again: triggers unlock.
        dolphin.open_urls.get_mut(&win).unwrap().insert(url);
        assert_eq!(
            watcher.poll(&mut dolphin),
            (true, Some((win, path.to_string())))
        );
    }

    #[test]
    fn successful_unlock_refreshes_open_windows_and_disarms_folder() {
        let w1 = window(101);
        let w2 = window(102);
        let path = "/home/tester/Private";
        let url = file_url(path);
        let mut dolphin = FakeDolphin {
            windows: vec![w1.clone(), w2.clone()],
            open_urls: HashMap::from([
                (w1.clone(), HashSet::from([url.clone()])),
                (w2.clone(), HashSet::from([url.clone()])),
            ]),
            ..Default::default()
        };
        let mut watcher = Watcher::default();
        // Start with the folder locked while Dolphin is in the parent directory.
        dolphin.open_urls.get_mut(&w1).unwrap().remove(&url);
        dolphin.open_urls.get_mut(&w2).unwrap().remove(&url);
        watcher.sync_locked(BTreeSet::from([path.into()]), &mut dolphin);

        // User double-clicks in w1 (and w2 also navigates there).
        dolphin.open_urls.get_mut(&w1).unwrap().insert(url.clone());
        dolphin.open_urls.get_mut(&w2).unwrap().insert(url.clone());
        let (_, trigger) = watcher.poll(&mut dolphin);
        assert_eq!(trigger, Some((w1.clone(), path.to_string())));

        watcher.handle_unlock_result(&w1, path, true, &mut dolphin);
        assert!(!watcher.has_locked());
        assert_eq!(dolphin.refreshed, vec![(w1, url.clone()), (w2, url)]);
        assert!(dolphin.went_back.is_empty());
    }

    #[test]
    fn cancelled_unlock_navigates_back_and_does_not_loop_when_stuck() {
        let win = window(200);
        let path = "/home/tester/Private";
        let url = file_url(path);
        let mut dolphin = FakeDolphin {
            windows: vec![win.clone()],
            ..Default::default()
        };
        let mut watcher = Watcher::default();
        watcher.sync_locked(BTreeSet::from([path.into()]), &mut dolphin);

        // Enter locked folder.
        dolphin
            .open_urls
            .entry(win.clone())
            .or_default()
            .insert(url.clone());
        assert_eq!(
            watcher.poll(&mut dolphin),
            (true, Some((win.clone(), path.to_string())))
        );

        // Cancel when go_back cannot leave the folder (no history): must not loop.
        watcher.handle_unlock_result(&win, path, false, &mut dolphin);
        assert_eq!(dolphin.went_back, vec![(win.clone(), path.to_string())]);
        assert_eq!(watcher.poll(&mut dolphin), (true, None));

        // Transient D-Bus error must not clear suppression either.
        dolphin.errors.insert((win.clone(), url.clone()));
        assert_eq!(watcher.poll(&mut dolphin), (true, None));
        dolphin.errors.remove(&(win.clone(), url.clone()));
        assert_eq!(watcher.poll(&mut dolphin), (true, None));

        // Once the window leaves the folder (e.g. Back succeeded), re-entering prompts again.
        dolphin.open_urls.get_mut(&win).unwrap().remove(&url);
        assert_eq!(watcher.poll(&mut dolphin), (true, None));
        dolphin.open_urls.get_mut(&win).unwrap().insert(url);
        assert_eq!(
            watcher.poll(&mut dolphin),
            (true, Some((win, path.to_string())))
        );
    }

    #[test]
    fn closing_and_reopening_dolphin_on_locked_folder_prompts_again() {
        let win1 = window(301);
        let win2 = window(302);
        let path = "/home/tester/Private";
        let url = file_url(path);
        let mut dolphin = FakeDolphin {
            windows: vec![win1.clone()],
            open_urls: HashMap::from([(win1.clone(), HashSet::from([url.clone()]))]),
            ..Default::default()
        };
        let mut watcher = Watcher::default();
        watcher.sync_locked(BTreeSet::from([path.into()]), &mut dolphin);
        assert_eq!(watcher.poll(&mut dolphin), (true, None));

        // Old window closes, a new Dolphin window opens directly on the locked folder.
        dolphin.windows = vec![win2.clone()];
        dolphin.open_urls.insert(win2.clone(), HashSet::from([url]));
        assert_eq!(
            watcher.poll(&mut dolphin),
            (true, Some((win2, path.to_string())))
        );
    }

    #[test]
    fn session_dolphin_discovers_windows_refreshes_and_goes_back_over_dbus() {
        use std::io::{BufRead, BufReader};
        use std::process::{Child, Command, Stdio};
        use zbus::blocking::connection::Builder;

        struct PrivateBus(Child);
        impl Drop for PrivateBus {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        #[derive(Default)]
        struct MockState {
            open_urls: HashSet<String>,
            title: String,
            go_back_enabled: bool,
            opened_dirs: Vec<Vec<String>>,
            refreshed: usize,
            went_back: usize,
        }

        struct MockMainWindow(Arc<Mutex<MockState>>);
        #[zbus::interface(name = "org.kde.dolphin.MainWindow")]
        impl MockMainWindow {
            #[zbus(name = "isUrlOpen")]
            fn is_url_open(&self, url: &str) -> bool {
                self.0.lock().unwrap().open_urls.contains(url)
            }

            #[zbus(name = "openDirectories")]
            fn open_directories(&self, dirs: Vec<String>, _split_view: bool) {
                self.0.lock().unwrap().opened_dirs.push(dirs);
            }
        }

        struct MockWidget(Arc<Mutex<MockState>>);
        #[zbus::interface(name = "org.qtproject.Qt.QWidget")]
        impl MockWidget {
            #[zbus(property, name = "windowTitle")]
            fn window_title(&self) -> String {
                self.0.lock().unwrap().title.clone()
            }
        }

        struct MockAction {
            state: Arc<Mutex<MockState>>,
            is_back: bool,
        }
        #[zbus::interface(name = "org.qtproject.Qt.QAction")]
        impl MockAction {
            #[zbus(property, name = "enabled")]
            fn enabled(&self) -> bool {
                if self.is_back {
                    self.state.lock().unwrap().go_back_enabled
                } else {
                    true
                }
            }

            #[zbus(name = "trigger")]
            fn trigger(&self) {
                let mut state = self.state.lock().unwrap();
                if self.is_back {
                    state.went_back += 1;
                    state.open_urls.clear();
                    state.title = "Videos".into();
                } else {
                    state.refreshed += 1;
                }
            }
        }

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

        let state = Arc::new(Mutex::new(MockState {
            title: "Videos".into(),
            go_back_enabled: true,
            ..Default::default()
        }));
        let _dolphin_conn = Builder::address(address.as_str())
            .unwrap()
            .name("org.kde.dolphin-99999")
            .unwrap()
            .serve_at("/dolphin/Dolphin_1", MockMainWindow(state.clone()))
            .unwrap()
            .serve_at("/dolphin/Dolphin_1", MockWidget(state.clone()))
            .unwrap()
            .serve_at(
                "/dolphin/Dolphin_1/actions/view_redisplay",
                MockAction {
                    state: state.clone(),
                    is_back: false,
                },
            )
            .unwrap()
            .serve_at(
                "/dolphin/Dolphin_1/actions/go_back",
                MockAction {
                    state: state.clone(),
                    is_back: true,
                },
            )
            .unwrap()
            .build()
            .unwrap();

        let client_conn = Builder::address(address.as_str())
            .unwrap()
            .method_timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let mut dolphin =
            SessionDolphin::with_connection(client_conn, Some(PathBuf::from("/home/tester")));
        let path = "/home/tester/Videos/Private #1";
        let url = file_url(path);

        let mut watcher = Watcher::default();
        watcher.sync_locked(BTreeSet::from([path.into()]), &mut dolphin);
        assert_eq!(watcher.poll(&mut dolphin), (true, None));

        // Simulate double-clicking the locked folder in Dolphin.
        {
            let mut s = state.lock().unwrap();
            s.open_urls.insert(url.clone());
            s.title = "Private #1".into();
        }
        let (has_win, trigger) = watcher.poll(&mut dolphin);
        assert!(has_win);
        let (win, triggered_path) = trigger.expect("locked folder navigation must trigger");
        assert_eq!(win.service, "org.kde.dolphin-99999");
        assert_eq!(win.object_path, "/dolphin/Dolphin_1");
        assert_eq!(triggered_path, path);

        // Cancel: Dolphin navigates back to parent and clears the open URL.
        watcher.handle_unlock_result(&win, path, false, &mut dolphin);
        assert_eq!(state.lock().unwrap().went_back, 1);
        assert_eq!(watcher.poll(&mut dolphin), (true, None));

        // Double-click again and succeed: Dolphin focuses and refreshes the view.
        {
            let mut s = state.lock().unwrap();
            s.open_urls.insert(url.clone());
            s.title = "Private #1".into();
        }
        let (_, trigger) = watcher.poll(&mut dolphin);
        assert_eq!(trigger, Some((win.clone(), path.to_string())));
        watcher.handle_unlock_result(&win, path, true, &mut dolphin);
        {
            let s = state.lock().unwrap();
            assert_eq!(s.opened_dirs, vec![vec![url]]);
            assert_eq!(s.refreshed, 1);
        }
    }
}
