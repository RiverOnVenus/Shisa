//! Hide the notifications of protected apps while their windows are hidden
//! (docs/subsystems/window-management.md#hiding-notifications).
//!
//! Plasma has per-app notification settings in `plasmanotifyrc`, under
//! `[Applications][<desktop id>]`. Its notification applet watches the file
//! through `KConfigWatcher` and filters both the popups and the history
//! through proxy models, so a change written with KConfig's notify flag hides
//! the popups on screen and the history entries at once, and clearing it
//! brings the history back. This was checked on Plasma 6.8.3.
//!
//! Before the first change to an app, the original values of the three keys
//! are saved in the same group under [`SAVED_KEY`]. The record survives an
//! agent crash and a reboot without a second file in the user's home, and a
//! later agent can restore the values from it.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use tracing::{debug, warn};

/// Plasma's per-app switches for popups, the history, and task manager badges.
pub const KEYS: [&str; 3] = ["ShowPopups", "ShowInHistory", "ShowBadges"];
/// The original values of [`KEYS`] before Shisa changed them, for example
/// `ShowPopups:default,ShowInHistory:true,ShowBadges:default`. Plasma ignores
/// keys it does not know.
pub const SAVED_KEY: &str = "ShisaSaved";
/// Marks a key that had no value of its own and used Plasma's default.
const DEFAULT: &str = "default";
const HIDDEN: &str = "false";
/// The file name `kwriteconfig6 --file` resolves in the config directory.
const CONFIG_FILE: &str = "plasmanotifyrc";
/// Plasma's file is a few kilobytes. The bound keeps a corrupt file from
/// taking the agent's memory.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// Absolute, so a user-writable directory early in PATH cannot supply it.
const KWRITECONFIG: &str = "/usr/bin/kwriteconfig6";

/// The agent's one concealer. The refresh thread and the action thread both
/// change the window state, and the lock serializes their writes.
static CONCEALER: LazyLock<Mutex<Concealer<PlasmaStore>>> =
    LazyLock::new(|| Mutex::new(Concealer::new(PlasmaStore::new())));

/// Numbers the `WindowStates` reads. The refresh and a tray restore read
/// under the gate lock, so the numbers follow the daemon's order, but they
/// publish after releasing it. Without the number an older restore could
/// land after a newer lock and show a locked app's notifications.
static READS: AtomicU64 = AtomicU64::new(1);

/// Number a `WindowStates` read. Call it while holding the lock that orders
/// the reads.
pub fn next_read() -> u64 {
    READS.fetch_add(1, Ordering::Relaxed)
}

/// See [`Concealer::set_enabled`].
pub fn set_enabled(apps: Vec<String>) {
    CONCEALER.lock().unwrap().set_enabled(apps);
}

/// See [`Concealer::sync`].
pub fn sync(read: u64, protected: &[String], allowed: &[String]) {
    CONCEALER.lock().unwrap().sync(read, protected, allowed);
}

/// See [`Concealer::covers`].
pub fn covers() -> bool {
    CONCEALER.lock().unwrap().covers()
}

/// The `[Applications][<id>]` groups of `plasmanotifyrc`, key to value.
pub type Groups = HashMap<String, HashMap<String, String>>;

/// Plasma's notification settings.
pub trait Store {
    /// Read the per-app groups. An error means the state is unknown, so the
    /// caller changes nothing.
    fn read(&self) -> io::Result<Groups>;
    /// Write one key of an app's group, or delete it with `None`, and tell
    /// Plasma about the change.
    fn write(&self, app: &str, key: &str, value: Option<&str>) -> io::Result<()>;
    /// Whether writes can work at all. A lock result relies on it before
    /// the first write fails.
    fn ready(&self) -> bool;
}

/// Hides and restores notifications as the window state changes.
pub struct Concealer<S> {
    store: S,
    /// Apps with `hide_notifications` on. `None` until the first successful
    /// read, so an unknown setting neither hides nor restores anything.
    enabled: Option<HashSet<String>>,
    /// The protected apps of the last refresh.
    protected: Vec<String>,
    /// The apps whose windows may show, from the last refresh.
    allowed: Option<Vec<String>>,
    /// The number of the `WindowStates` read behind `allowed`.
    read: u64,
    /// Whether the last pass read the file and every write succeeded.
    applied: bool,
}

impl<S: Store> Concealer<S> {
    pub fn new(store: S) -> Self {
        Concealer {
            store,
            enabled: None,
            protected: Vec::new(),
            allowed: None,
            read: 0,
            applied: false,
        }
    }

    /// Record the apps with the option on. A daemon without the method has
    /// the option off for every app, which restores anything a newer agent
    /// left hidden.
    pub fn set_enabled(&mut self, apps: Vec<String>) {
        self.enabled = Some(apps.into_iter().collect());
    }

    /// Whether every protected app of the last refresh hides its
    /// notifications while hidden, so the lock result does not need the Do
    /// Not Disturb reminder. A failed pass or a missing `kwriteconfig6`
    /// keeps the reminder, because the notifications may still show.
    pub fn covers(&self) -> bool {
        let Some(enabled) = &self.enabled else {
            return false;
        };
        self.applied
            && self.store.ready()
            && !self.protected.is_empty()
            && self.protected.iter().all(|app| enabled.contains(app))
    }

    /// Bring the notification settings in line with the window state.
    /// `allowed` must be a fresh `WindowStates` reply. A failed daemon read
    /// must skip the call instead of passing an empty list, which would hide
    /// every protected app's notifications.
    /// `read` is the number [`next_read`] gave that reply. An older reply
    /// than the last one applied is dropped.
    pub fn sync(&mut self, read: u64, protected: &[String], allowed: &[String]) {
        if self.stale(read) {
            return;
        }
        self.protected = protected.to_vec();
        self.allowed = Some(allowed.to_vec());
        self.apply();
    }

    fn stale(&mut self, read: u64) -> bool {
        if read < self.read {
            debug!(read, last = self.read, "dropping an older window state");
            return true;
        }
        self.read = read;
        false
    }

    fn apply(&mut self) {
        self.applied = false;
        let (Some(enabled), Some(allowed)) = (&self.enabled, &self.allowed) else {
            return;
        };
        let hidden: HashSet<&str> = self
            .protected
            .iter()
            .filter(|app| enabled.contains(*app) && !allowed.contains(app))
            .map(String::as_str)
            .collect();
        let groups = match self.store.read() {
            Ok(groups) => groups,
            Err(e) => {
                warn!("notification settings: {e}");
                return;
            }
        };
        let empty = HashMap::new();
        let mut applied = true;
        for app in &hidden {
            // KConfig escapes such a group name and `parse_groups` cannot
            // read it back, so the record could never be found to restore.
            if !plain_group_name(app) {
                warn!(
                    app,
                    "the app id needs escaping in plasmanotifyrc, leaving its notifications alone"
                );
                applied = false;
                continue;
            }
            if let Err(e) = conceal(&self.store, app, groups.get(*app).unwrap_or(&empty)) {
                warn!(app, "hiding notifications: {e}");
                applied = false;
            }
        }
        // Restore from the saved record rather than from memory, so an app
        // hidden by an earlier agent, or unprotected while hidden, is found.
        for (app, group) in &groups {
            if group.contains_key(SAVED_KEY)
                && !hidden.contains(app.as_str())
                && let Err(e) = reveal(&self.store, app, group)
            {
                warn!(app, "restoring notifications: {e}");
                applied = false;
            }
        }
        self.applied = applied;
    }
}

/// Save the values to restore, then turn the three switches off. The record
/// is written first: a crash between the two steps must leave a record to
/// restore from, never changed values without one.
///
/// A key that does not read false while the app is hidden was changed by
/// the user, or was never hidden. Its current value, or `default` when the
/// key is gone, replaces the saved one before the switch goes off again, so
/// a change made while hidden survives a later refresh. A key that reads
/// false keeps its saved value.
fn conceal(store: &impl Store, app: &str, group: &HashMap<String, String>) -> io::Result<()> {
    let old = group.get(SAVED_KEY).map(|text| parse_saved(text));
    let mut values = Vec::with_capacity(KEYS.len());
    for key in KEYS {
        let value = match group.get(key).map(String::as_str) {
            Some(HIDDEN) => match &old {
                // No record yet: the user had the switch off.
                None => HIDDEN,
                Some(Some(saved)) => saved.get(key).map_or(DEFAULT, String::as_str),
                // A damaged record falls back to Plasma's default, as
                // `reveal` would.
                Some(None) => DEFAULT,
            },
            Some(value) => {
                // A value the record cannot hold would come back as Plasma's
                // default, so the user's setting would be lost. Leave the app
                // alone instead.
                if !recordable(value) {
                    return Err(io::Error::other(format!(
                        "{key} has a value the saved record cannot hold, leaving the app's settings alone"
                    )));
                }
                value
            }
            None => DEFAULT,
        };
        values.push(format!("{key}:{value}"));
    }
    let saved = values.join(",");
    if group.get(SAVED_KEY) != Some(&saved) {
        store.write(app, SAVED_KEY, Some(&saved))?;
        debug!(app, saved, "saved notification settings");
    }
    for key in KEYS {
        if group.get(key).map(String::as_str) != Some(HIDDEN) {
            store.write(app, key, Some(HIDDEN))?;
        }
    }
    Ok(())
}

/// Put the original values back and drop the record. A key the user changed
/// while it was hidden keeps the user's value. The record goes last, so an
/// interrupted restore is retried.
fn reveal(store: &impl Store, app: &str, group: &HashMap<String, String>) -> io::Result<()> {
    let saved = parse_saved(group.get(SAVED_KEY).map_or("", String::as_str));
    if saved.is_none() {
        warn!(
            app,
            "unreadable saved notification settings, restoring the defaults"
        );
    }
    for key in KEYS {
        if group.get(key).map(String::as_str) != Some(HIDDEN) {
            continue;
        }
        let original = saved
            .as_ref()
            .and_then(|saved| saved.get(key).cloned())
            .unwrap_or_else(|| DEFAULT.to_string());
        match original.as_str() {
            HIDDEN => {}
            DEFAULT => store.write(app, key, None)?,
            value => store.write(app, key, Some(value))?,
        }
    }
    store.write(app, SAVED_KEY, None)?;
    debug!(app, "restored notification settings");
    Ok(())
}

/// Whether a value can be stored in the record and written back unchanged.
/// KConfig reads `true`, `on`, `yes`, `1` and their opposites in any case as
/// booleans. Anything else alphanumeric is kept as written. A separator or a
/// KConfig escape would not survive the round trip.
fn recordable(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Parse the saved record. `None` when it is not one Shisa wrote.
fn parse_saved(text: &str) -> Option<HashMap<&'static str, String>> {
    let mut saved = HashMap::new();
    for item in text.split(',') {
        let (key, value) = item.split_once(':')?;
        let key = KEYS.into_iter().find(|known| *known == key)?;
        if !recordable(value) {
            return None;
        }
        saved.insert(key, value.to_string());
    }
    (saved.len() == KEYS.len()).then_some(saved)
}

/// Whether KConfig writes the id as a group name without escaping it.
fn plain_group_name(app: &str) -> bool {
    !app.is_empty() && !app.contains(['[', ']', '\\']) && !app.chars().any(char::is_control)
}

/// Read the `[Applications][<id>]` groups of a KConfig file. Keys with a
/// locale suffix and group names KConfig had to escape are not Shisa's and
/// are skipped.
pub fn parse_groups(text: &str) -> Groups {
    let mut groups = Groups::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            current = line
                .strip_prefix("[Applications][")
                .and_then(|rest| rest.strip_suffix(']'))
                .filter(|id| plain_group_name(id))
                .map(str::to_string);
            continue;
        }
        let Some(app) = &current else {
            continue;
        };
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.contains('[') {
            continue;
        }
        groups
            .entry(app.clone())
            .or_default()
            .insert(key.to_string(), value.trim().to_string());
    }
    groups
}

/// The user's `plasmanotifyrc`, written through `kwriteconfig6` so Plasma's
/// own locking, escaping, and change notification apply.
pub struct PlasmaStore {
    /// The config directory, passed to kwriteconfig6 as `XDG_CONFIG_HOME`.
    dir: Option<PathBuf>,
    /// Off in tests, which have no Plasma session to notify.
    notify: bool,
}

impl PlasmaStore {
    pub fn new() -> Self {
        PlasmaStore {
            dir: config_home(),
            notify: true,
        }
    }

    #[cfg(test)]
    fn at(config_home: &Path) -> Self {
        PlasmaStore {
            dir: Some(config_home.to_path_buf()),
            notify: false,
        }
    }
}

impl PlasmaStore {
    fn dir(&self) -> io::Result<&Path> {
        self.dir
            .as_deref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no config directory"))
    }
}

impl Store for PlasmaStore {
    fn read(&self) -> io::Result<Groups> {
        let path = self.dir()?.join(CONFIG_FILE);
        match shisa_core::files::read_small_text(&path, MAX_CONFIG_BYTES, |_, _| Ok(())) {
            Ok(text) => Ok(parse_groups(&text)),
            // Plasma creates the file on its first per-app setting. Before
            // that, no app has a group.
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Groups::new()),
            Err(e) => Err(e),
        }
    }

    fn write(&self, app: &str, key: &str, value: Option<&str>) -> io::Result<()> {
        let mut command = Command::new(KWRITECONFIG);
        // The file name stays relative: KConfig derives the D-Bus path of
        // its change notification from it, and Plasma's watcher listens on
        // the one for `plasmanotifyrc`. Setting the directory keeps the write
        // on the file `read` parses.
        command
            .env("XDG_CONFIG_HOME", self.dir()?)
            .args(["--file", CONFIG_FILE])
            .args(["--group", "Applications", "--group", app, "--key", key]);
        if self.notify {
            command.arg("--notify");
        }
        match value {
            None => command.arg("--delete"),
            Some(HIDDEN) => command.args(["--type", "bool", HIDDEN]),
            Some(value) => command.arg(value),
        };
        let output = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| io::Error::new(e.kind(), format!("{KWRITECONFIG}: {e}")))?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "{KWRITECONFIG} exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }

    fn ready(&self) -> bool {
        self.dir.is_some() && Path::new(KWRITECONFIG).is_file()
    }
}

/// The config directory KConfig uses for this process.
fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// An in-memory `plasmanotifyrc` that records every write.
    #[derive(Default)]
    struct Fake {
        groups: RefCell<Groups>,
        writes: RefCell<Vec<(String, String, Option<String>)>>,
        broken: bool,
        no_tool: bool,
    }

    impl Fake {
        fn with(app: &str, entries: &[(&str, &str)]) -> Self {
            let fake = Fake::default();
            fake.groups.borrow_mut().insert(
                app.into(),
                entries
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            );
            fake
        }

        fn value(&self, app: &str, key: &str) -> Option<String> {
            self.groups.borrow().get(app)?.get(key).cloned()
        }

        fn keys(&self, app: &str) -> Vec<String> {
            let mut keys: Vec<_> = self
                .groups
                .borrow()
                .get(app)
                .map(|g| g.keys().cloned().collect())
                .unwrap_or_default();
            keys.sort();
            keys
        }
    }

    impl Store for &Fake {
        fn read(&self) -> io::Result<Groups> {
            if self.broken {
                return Err(io::Error::other("unreadable"));
            }
            Ok(self.groups.borrow().clone())
        }

        fn write(&self, app: &str, key: &str, value: Option<&str>) -> io::Result<()> {
            self.writes
                .borrow_mut()
                .push((app.into(), key.into(), value.map(str::to_string)));
            let mut groups = self.groups.borrow_mut();
            let group = groups.entry(app.into()).or_default();
            match value {
                Some(value) => {
                    group.insert(key.into(), value.into());
                }
                None => {
                    group.remove(key);
                }
            }
            if group.is_empty() {
                groups.remove(app);
            }
            Ok(())
        }

        fn ready(&self) -> bool {
            !self.no_tool
        }
    }

    fn ids(apps: &[&str]) -> Vec<String> {
        apps.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_hidden_app_is_concealed_and_restored_to_plasmas_defaults() {
        let fake = Fake::with("chat", &[("Seen", "true")]);
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["chat"]));

        concealer.sync(1, &ids(&["chat"]), &[]);
        for key in KEYS {
            assert_eq!(fake.value("chat", key).as_deref(), Some("false"));
        }
        assert_eq!(
            fake.value("chat", SAVED_KEY).as_deref(),
            Some("ShowPopups:default,ShowInHistory:default,ShowBadges:default")
        );
        // The record is written before any switch changes.
        assert_eq!(fake.writes.borrow()[0].1, SAVED_KEY);

        concealer.sync(2, &ids(&["chat"]), &ids(&["chat"]));
        assert_eq!(fake.keys("chat"), vec!["Seen".to_string()]);
        // The record is removed after the switches are back.
        assert_eq!(fake.writes.borrow().last().unwrap().1, SAVED_KEY);
    }

    #[test]
    fn explicit_user_values_are_restored() {
        let fake = Fake::with(
            "chat",
            &[("ShowPopups", "false"), ("ShowInHistory", "true")],
        );
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["chat"]));
        concealer.sync(3, &ids(&["chat"]), &[]);
        concealer.sync(4, &ids(&["chat"]), &ids(&["chat"]));
        assert_eq!(fake.value("chat", "ShowPopups").as_deref(), Some("false"));
        assert_eq!(fake.value("chat", "ShowInHistory").as_deref(), Some("true"));
        assert_eq!(fake.value("chat", "ShowBadges"), None);
        assert_eq!(fake.value("chat", SAVED_KEY), None);
    }

    #[test]
    fn other_kconfig_booleans_are_restored_as_written() {
        let fake = Fake::with("chat", &[("ShowPopups", "1"), ("ShowBadges", "Yes")]);
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["chat"]));
        concealer.sync(5, &ids(&["chat"]), &[]);
        assert_eq!(fake.value("chat", "ShowPopups").as_deref(), Some("false"));
        concealer.sync(6, &ids(&["chat"]), &ids(&["chat"]));
        assert_eq!(fake.value("chat", "ShowPopups").as_deref(), Some("1"));
        assert_eq!(fake.value("chat", "ShowBadges").as_deref(), Some("Yes"));
        assert_eq!(fake.value("chat", "ShowInHistory"), None);
        assert_eq!(fake.value("chat", SAVED_KEY), None);
    }

    #[test]
    fn a_value_the_record_cannot_hold_leaves_the_app_alone() {
        let fake = Fake::with("chat", &[("ShowPopups", "tr ue")]);
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["chat"]));
        concealer.sync(7, &ids(&["chat"]), &[]);
        assert!(fake.writes.borrow().is_empty());
        assert_eq!(fake.value("chat", "ShowPopups").as_deref(), Some("tr ue"));
    }

    #[test]
    fn a_change_made_while_hidden_survives_another_refresh() {
        let fake = Fake::with("chat", &[("ShowPopups", "false")]);
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["chat"]));
        concealer.sync(1, &ids(&["chat"]), &[]);
        {
            let mut groups = fake.groups.borrow_mut();
            let group = groups.get_mut("chat").unwrap();
            group.insert("ShowPopups".into(), "true".into());
            group.remove("ShowInHistory");
        }
        concealer.sync(2, &ids(&["chat"]), &[]);
        for key in KEYS {
            assert_eq!(fake.value("chat", key).as_deref(), Some("false"));
        }
        concealer.sync(3, &ids(&["chat"]), &ids(&["chat"]));
        assert_eq!(fake.value("chat", "ShowPopups").as_deref(), Some("true"));
        assert_eq!(fake.value("chat", "ShowInHistory"), None);
        assert_eq!(fake.value("chat", "ShowBadges"), None);
        assert_eq!(fake.value("chat", SAVED_KEY), None);
    }

    #[test]
    fn a_value_the_user_changed_while_hidden_is_kept() {
        let fake = Fake::default();
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["chat"]));
        concealer.sync(8, &ids(&["chat"]), &[]);
        fake.groups
            .borrow_mut()
            .get_mut("chat")
            .unwrap()
            .insert("ShowPopups".into(), "true".into());
        concealer.sync(9, &ids(&["chat"]), &ids(&["chat"]));
        assert_eq!(fake.value("chat", "ShowPopups").as_deref(), Some("true"));
        assert_eq!(fake.value("chat", "ShowInHistory"), None);
    }

    #[test]
    fn a_second_sync_in_the_same_state_writes_nothing() {
        let fake = Fake::default();
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["chat"]));
        concealer.sync(10, &ids(&["chat"]), &[]);
        let count = fake.writes.borrow().len();
        concealer.sync(11, &ids(&["chat"]), &[]);
        assert_eq!(fake.writes.borrow().len(), count);
        concealer.sync(12, &ids(&["chat"]), &ids(&["chat"]));
        let count = fake.writes.borrow().len();
        concealer.sync(13, &ids(&["chat"]), &ids(&["chat"]));
        assert_eq!(fake.writes.borrow().len(), count);
    }

    #[test]
    fn only_enabled_and_hidden_apps_are_concealed() {
        let fake = Fake::default();
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["chat", "mail"]));
        concealer.sync(14, &ids(&["chat", "mail", "other"]), &ids(&["mail"]));
        assert!(fake.value("chat", SAVED_KEY).is_some());
        assert!(fake.value("mail", SAVED_KEY).is_none());
        assert!(fake.value("other", SAVED_KEY).is_none());
    }

    #[test]
    fn an_unknown_option_or_config_changes_nothing() {
        let fake = Fake::default();
        let mut concealer = Concealer::new(&fake);
        concealer.sync(15, &ids(&["chat"]), &[]);
        assert!(fake.writes.borrow().is_empty());

        let broken = Fake {
            broken: true,
            ..Fake::default()
        };
        let mut concealer = Concealer::new(&broken);
        concealer.set_enabled(ids(&["chat"]));
        concealer.sync(16, &ids(&["chat"]), &[]);
        assert!(broken.writes.borrow().is_empty());
    }

    #[test]
    fn a_record_left_by_an_earlier_agent_is_restored_when_the_option_is_off() {
        let fake = Fake::with(
            "gone",
            &[
                (
                    SAVED_KEY,
                    "ShowPopups:true,ShowInHistory:default,ShowBadges:default",
                ),
                ("ShowPopups", "false"),
                ("ShowInHistory", "false"),
                ("ShowBadges", "false"),
            ],
        );
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(Vec::new());
        concealer.sync(17, &[], &[]);
        assert_eq!(fake.keys("gone"), vec!["ShowPopups".to_string()]);
        assert_eq!(fake.value("gone", "ShowPopups").as_deref(), Some("true"));
    }

    #[test]
    fn a_damaged_record_falls_back_to_the_defaults() {
        let fake = Fake::with(
            "chat",
            &[
                (SAVED_KEY, "garbage"),
                ("ShowPopups", "false"),
                ("Seen", "true"),
            ],
        );
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(Vec::new());
        concealer.sync(18, &[], &[]);
        assert_eq!(fake.keys("chat"), vec!["Seen".to_string()]);
    }

    #[test]
    fn a_restore_shows_the_notifications_again() {
        let fake = Fake::default();
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["chat"]));
        concealer.sync(19, &ids(&["chat"]), &[]);
        concealer.sync(20, &ids(&["chat"]), &ids(&["chat"]));
        assert!(fake.keys("chat").is_empty());
    }

    #[test]
    fn an_older_window_state_is_dropped() {
        let fake = Fake::default();
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["chat"]));
        // A restore read the allowance first, then a lock read the newer
        // state and published before the restore did.
        concealer.sync(20, &ids(&["chat"]), &[]);
        concealer.sync(19, &ids(&["chat"]), &ids(&["chat"]));
        assert_eq!(fake.value("chat", "ShowPopups").as_deref(), Some("false"));
        concealer.sync(21, &ids(&["chat"]), &ids(&["chat"]));
        assert!(fake.keys("chat").is_empty());
    }

    #[test]
    fn an_app_id_kconfig_would_escape_is_left_alone() {
        let fake = Fake::default();
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["a]b"]));
        concealer.sync(1, &ids(&["a]b"]), &[]);
        assert!(fake.writes.borrow().is_empty());
        assert!(!concealer.covers());
        assert!(parse_groups("[Applications][a\\x5db]\nShowPopups=false\n").is_empty());
    }

    #[test]
    fn covers_requires_a_working_store() {
        let fake = Fake {
            no_tool: true,
            ..Fake::default()
        };
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["chat"]));
        concealer.sync(1, &ids(&["chat"]), &ids(&["chat"]));
        assert!(!concealer.covers());

        let fake = Fake::with("chat", &[("ShowPopups", "tr ue")]);
        let mut concealer = Concealer::new(&fake);
        concealer.set_enabled(ids(&["chat"]));
        concealer.sync(1, &ids(&["chat"]), &ids(&["chat"]));
        assert!(concealer.covers());
        concealer.sync(2, &ids(&["chat"]), &[]);
        assert!(!concealer.covers());
    }

    #[test]
    fn covers_requires_every_protected_app() {
        let fake = Fake::default();
        let mut concealer = Concealer::new(&fake);
        concealer.sync(21, &ids(&["chat"]), &ids(&["chat"]));
        assert!(!concealer.covers());
        concealer.set_enabled(ids(&["chat"]));
        concealer.sync(22, &ids(&["chat"]), &ids(&["chat"]));
        assert!(concealer.covers());
        concealer.sync(23, &ids(&["chat", "mail"]), &ids(&["chat", "mail"]));
        assert!(!concealer.covers());
        concealer.sync(24, &[], &[]);
        assert!(!concealer.covers());
    }

    #[test]
    fn saved_records_are_parsed_strictly() {
        assert!(parse_saved("ShowPopups:default,ShowInHistory:true,ShowBadges:false").is_some());
        assert!(parse_saved("ShowPopups:default,ShowInHistory:true").is_none());
        assert!(parse_saved("ShowPopups:1,ShowInHistory:Yes,ShowBadges:off").is_some());
        assert!(parse_saved("ShowPopups:a b,ShowInHistory:true,ShowBadges:false").is_none());
        assert!(parse_saved("ShowPopups:,ShowInHistory:true,ShowBadges:false").is_none());
        assert!(parse_saved("Other:true,ShowInHistory:true,ShowBadges:false").is_none());
        assert!(parse_saved("").is_none());
    }

    #[test]
    fn groups_are_read_from_kconfig_text() {
        let groups = parse_groups(
            "[General]\nShowPopups=false\n\n[Applications][chat]\nSeen=true\nShowPopups=false\nName[de]=x\n\n[Applications][a\\x5db]\nSeen=true\n[Services][chat]\nShowPopups=false\n",
        );
        assert_eq!(groups.len(), 1);
        let chat = &groups["chat"];
        assert_eq!(chat.get("ShowPopups").map(String::as_str), Some("false"));
        assert_eq!(chat.get("Seen").map(String::as_str), Some("true"));
        assert!(!chat.contains_key("Name[de]"));
    }

    /// The real kwriteconfig6 writes a file `parse_groups` reads back. Skipped
    /// where KConfig is not installed, as on a CI runner without Plasma.
    #[test]
    fn kwriteconfig_round_trip() {
        if !Path::new(KWRITECONFIG).exists() {
            eprintln!("skipped: {KWRITECONFIG} is not installed");
            return;
        }
        let dir = std::env::temp_dir().join(format!("shisa-notify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = PlasmaStore::at(&dir);
        assert!(store.read().unwrap().is_empty());
        let mut concealer = Concealer::new(store);
        concealer.set_enabled(ids(&["org.example.Chat"]));
        concealer.sync(24, &ids(&["org.example.Chat"]), &[]);
        let groups = PlasmaStore::at(&dir).read().unwrap();
        let group = &groups["org.example.Chat"];
        for key in KEYS {
            assert_eq!(group.get(key).map(String::as_str), Some("false"), "{key}");
        }
        // KConfig must hand the record back unescaped, or a restore would
        // fall back to the defaults instead of the saved values.
        assert_eq!(
            group.get(SAVED_KEY).map(String::as_str),
            Some("ShowPopups:default,ShowInHistory:default,ShowBadges:default")
        );
        concealer.sync(25, &ids(&["org.example.Chat"]), &ids(&["org.example.Chat"]));
        assert!(PlasmaStore::at(&dir).read().unwrap().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
