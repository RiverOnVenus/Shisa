//! Per-user notification backups and recovery for Plasma's `plasmanotifyrc`.

mod plasma;
mod state;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use serde::Serialize;
use shisa_core::dbus::{ManagerProxyBlocking, method_unavailable};
use tracing::{debug, warn};

use plasma::{ConfigLock, Edits, Groups, Image, Plasma};
use state::{Apps, Journal, Original, PendingRestore};

const KEYS: [&str; 3] = ["ShowPopups", "ShowInHistory", "ShowBadges"];
const HIDDEN: &str = "false";
/// The per-app record release 0.1.10 kept in `plasmanotifyrc` before the
/// private journal existed. A later release migrates it, then removes it.
const LEGACY_KEY: &str = "ShisaSaved";
/// A legacy record entry for a key that had no value of its own.
const DEFAULT_VALUE: &str = "default";

static CONCEALER: LazyLock<Mutex<Concealer>> = LazyLock::new(Mutex::default);
static READS: AtomicU64 = AtomicU64::new(1);

/// Number a `WindowStates` read while holding the lock that orders the
/// reads. The threads publish after releasing it, so an older reply could
/// otherwise undo the notifications change of a newer one.
pub fn next_read() -> u64 {
    READS.fetch_add(1, Ordering::Relaxed)
}

pub fn sync(
    read: u64,
    protected: &[String],
    allowed: &[String],
    manager: &ManagerProxyBlocking<'_>,
) {
    CONCEALER
        .lock()
        .unwrap()
        .sync(read, protected, allowed, manager);
}

pub fn covers() -> bool {
    CONCEALER.lock().unwrap().covers
}

#[derive(Default)]
struct Concealer {
    read: u64,
    covers: bool,
    /// One pass per process looks for `ShisaSaved` records. After the first
    /// successful pass there is nothing left to migrate.
    legacy_checked: bool,
}

impl Concealer {
    fn sync(
        &mut self,
        read: u64,
        protected: &[String],
        allowed: &[String],
        manager: &ManagerProxyBlocking<'_>,
    ) {
        if read < self.read {
            debug!(read, last = self.read, "dropping an older window state");
            return;
        }
        self.read = read;
        self.covers = false;
        if let Err(error) = self.apply(protected, allowed, manager) {
            warn!("notification settings: {error}");
        }
    }

    fn apply(
        &mut self,
        protected: &[String],
        allowed: &[String],
        manager: &ManagerProxyBlocking<'_>,
    ) -> io::Result<()> {
        let recovery = Recovery::for_user()?;
        let journal = Journal::open(&recovery.dir)?;
        // Read policy after taking the journal lock. A queued refresh with
        // an older policy must not hide notifications again after reset.
        let enabled: HashSet<_> = match manager.hide_notifications() {
            Ok(apps) => apps.into_iter().collect(),
            Err(error) if method_unavailable(&error) => HashSet::new(),
            Err(error) => return Err(io::Error::other(error)),
        };
        let hidden: HashSet<_> = protected
            .iter()
            .filter(|app| enabled.contains(*app) && !allowed.contains(app))
            .cloned()
            .collect();
        let check_legacy = !self.legacy_checked;
        let applied = recovery.sync(journal, &hidden, check_legacy)?;
        self.legacy_checked = true;
        self.covers =
            applied && !protected.is_empty() && protected.iter().all(|app| enabled.contains(app));
        Ok(())
    }
}

struct Recovery {
    dir: PathBuf,
    plasma: Plasma,
}

impl Recovery {
    fn for_user() -> io::Result<Self> {
        Ok(Self {
            dir: xdg_home("XDG_STATE_HOME", ".local/state")?.join("shisa/notifications"),
            plasma: Plasma::new(xdg_home("XDG_CONFIG_HOME", ".config")?),
        })
    }

    fn sync(
        &self,
        mut journal: Journal,
        hidden: &HashSet<String>,
        check_legacy: bool,
    ) -> io::Result<bool> {
        let idle = hidden.is_empty()
            && journal.state.apps.is_empty()
            && journal.state.pending_restore.is_none();
        if idle && !check_legacy {
            return Ok(true);
        }
        let lock = self.plasma.lock()?;
        let mut current = self.plasma.read()?;
        if journal.state.pending_restore.is_some() {
            self.finish_interrupted(&mut journal, &current)?;
        }
        let mut groups = current.groups()?;

        if check_legacy
            && let Some(migrated) = self.migrate_legacy(&mut journal, &lock, &current, &groups)?
        {
            current = migrated;
            groups = current.groups()?;
        }

        if let Some(revealed) = self.reveal(&mut journal, &lock, &current, &groups, |app| {
            !hidden.contains(app)
        })? {
            current = revealed;
            groups = current.groups()?;
        }

        let needs_original = journal.snapshot.is_none() && journal.state.apps.is_empty();
        let mut edits = Edits::new();
        for app in hidden {
            if !plain_group_name(app) {
                warn!(
                    app,
                    "cannot hide notifications for an escaped KConfig group"
                );
                continue;
            }
            let group = groups.get(app);
            if let Some(originals) = journal.state.apps.get(app) {
                // The journal holds originals, but that only means a pass
                // recorded them. If the file still shows a recorded original,
                // the journal write landed without the replacing commit: the
                // agent exited between the two or the replace failed. Finish
                // that concealment instead of treating the app as hidden for
                // the rest of the interval. Any other value is a user edit and
                // is left alone.
                for (key, original) in originals {
                    let value = group
                        .and_then(|group| group.get(key.as_str()))
                        .map(String::as_str);
                    if value == Some(HIDDEN) || group.is_some_and(|group| has_variant(group, key)) {
                        continue;
                    }
                    if value == original.value() {
                        edits
                            .entry(app.clone())
                            .or_default()
                            .insert(key.clone(), Some(HIDDEN.into()));
                    }
                }
                continue;
            }
            let mut originals = BTreeMap::new();
            for key in KEYS {
                if group.is_some_and(|group| has_variant(group, key)) {
                    continue;
                }
                let original = group.and_then(|group| group.get(key));
                if original.is_some_and(|value| value == HIDDEN) {
                    continue;
                }
                if original.is_some_and(|value| !recordable(value)) {
                    return Err(invalid(format!(
                        "cannot preserve the KConfig value of {app}/{key}"
                    )));
                }
                originals.insert(key.to_owned(), Original::from_value(original.cloned()));
                edits
                    .entry(app.clone())
                    .or_default()
                    .insert(key.to_owned(), Some(HIDDEN.into()));
            }
            if !originals.is_empty() {
                journal.state.apps.insert(app.clone(), originals);
            }
        }

        if !edits.is_empty() {
            let next = self.plasma.stage(&current, &edits, &self.dir)?;
            if needs_original {
                journal.new_cycle(&current)?;
            } else {
                journal.save()?;
            }
            self.commit(&lock, &current, &next)?;
            groups = next.groups()?;
        }
        Ok(plasma::editor_available()
            && hidden.iter().all(|app| {
                groups.get(app).is_some_and(|group| {
                    KEYS.iter().all(|key| {
                        !has_variant(group, key)
                            && group.get(*key).is_some_and(|value| value == HIDDEN)
                    })
                })
            }))
    }

    /// Move the per-app records of release 0.1.10 into the journal and delete
    /// them from Plasma's file. Without this an upgrade while an app is hidden
    /// leaves its switches off forever: the new journal starts empty, the
    /// recorded values are gone, and Undo has no backup. The old format had no
    /// whole-file copy, so the backup is rebuilt by reversing the concealment
    /// the records describe. That is the file before Shisa's first change,
    /// except for keys the user edited later, which stay as they are.
    fn migrate_legacy(
        &self,
        journal: &mut Journal,
        lock: &ConfigLock,
        current: &Image,
        groups: &Groups,
    ) -> io::Result<Option<Image>> {
        let mut live = Edits::new();
        let mut original = Edits::new();
        let mut recorded = false;
        for (app, group) in groups {
            let Some(saved) = group.get(LEGACY_KEY) else {
                continue;
            };
            if !plain_group_name(app) {
                continue;
            }
            let originals = match parse_legacy(saved) {
                Some(originals) => originals,
                None => {
                    warn!(
                        app,
                        "unreadable ShisaSaved notification record, restoring Plasma's defaults"
                    );
                    KEYS.iter()
                        .map(|key| ((*key).to_owned(), Original::Absent))
                        .collect()
                }
            };
            if !journal.state.apps.contains_key(app) {
                journal.state.apps.insert(app.clone(), originals.clone());
                recorded = true;
            }
            live.entry(app.clone())
                .or_default()
                .insert(LEGACY_KEY.to_owned(), None);
            original
                .entry(app.clone())
                .or_default()
                .insert(LEGACY_KEY.to_owned(), None);
            for (key, value) in &originals {
                if !has_variant(group, key) && group.get(key).is_some_and(|value| value == HIDDEN) {
                    original
                        .entry(app.clone())
                        .or_default()
                        .insert(key.clone(), value.value().map(str::to_owned));
                }
            }
        }
        if live.is_empty() {
            return Ok(None);
        }
        if journal.snapshot.is_none() {
            let snapshot = self.plasma.patch(current, &original)?;
            journal.new_cycle(&snapshot)?;
        } else if recorded {
            journal.save()?;
        }
        let next = self.plasma.stage(current, &live, &self.dir)?;
        self.commit(lock, current, &next)?;
        Ok(Some(next))
    }

    fn reveal(
        &self,
        journal: &mut Journal,
        lock: &ConfigLock,
        current: &Image,
        groups: &Groups,
        selected: impl Fn(&str) -> bool,
    ) -> io::Result<Option<Image>> {
        let (apps, edits) = field_plan(&journal.state.apps, groups, selected);
        if apps.is_empty() {
            return Ok(None);
        }
        let next = if edits.is_empty() {
            self.plasma.sync()?;
            None
        } else {
            let next = self.plasma.stage(current, &edits, &self.dir)?;
            self.commit(lock, current, &next)?;
            Some(next)
        };
        for app in apps {
            journal.state.apps.remove(&app);
        }
        journal.save()?;
        Ok(next)
    }

    fn commit(&self, lock: &ConfigLock, current: &Image, next: &Image) -> io::Result<()> {
        self.check_current(current)?;
        self.plasma.replace(next, lock)?;
        plasma::notify(&plasma::changed_groups(current, next));
        Ok(())
    }

    fn check_current(&self, expected: &Image) -> io::Result<()> {
        if self.plasma.read()? != *expected {
            return Err(invalid("plasmanotifyrc changed during the operation"));
        }
        Ok(())
    }

    fn finish_interrupted(&self, journal: &mut Journal, current: &Image) -> io::Result<()> {
        match restore_phase(journal, current) {
            "applied" => self.finish_full(journal),
            "ready" => Err(invalid(
                "reset was interrupted; run notifications reset --apply to resume",
            )),
            _ => Err(invalid(
                "plasmanotifyrc changed after an interrupted reset; current settings were kept",
            )),
        }
    }

    fn finish_full(&self, journal: &mut Journal) -> io::Result<()> {
        self.plasma.sync()?;
        if let Some(pending) = journal.state.pending_restore.take() {
            plasma::notify(&pending.changes);
        }
        journal.state.apps.clear();
        journal.save()
    }

    fn status(&self) -> io::Result<Status> {
        let journal = Journal::open(&self.dir)?;
        let current = self.plasma.read()?;
        Ok(Status {
            snapshot_available: journal.snapshot.is_some(),
            snapshot_originally_absent: journal
                .snapshot
                .as_ref()
                .is_some_and(|image| image.mode.is_none()),
            restore_phase: restore_phase(&journal, &current),
            apps: journal.state.apps.into_keys().collect(),
            config_error: current.groups().err().map(|error| error.to_string()),
        })
    }

    fn reset(&self, confirm_disabled: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let mut journal = Journal::open(&self.dir)?;
        confirm_disabled()?;
        let lock = self.plasma.lock()?;
        let mut current = self.plasma.read()?;
        // The GUI enables Undo only once the agent has migrated, but a direct
        // reset against a fresh upgrade must not report success while the
        // 0.1.10 records are still in the file.
        if journal.snapshot.is_none() && journal.state.apps.is_empty() {
            let groups = current.groups()?;
            if let Some(migrated) = self.migrate_legacy(&mut journal, &lock, &current, &groups)? {
                current = migrated;
            }
        }
        let phase = restore_phase(&journal, &current);
        if phase == "conflict" {
            return Err(invalid(
                "plasmanotifyrc changed after an interrupted reset; current settings were kept",
            ));
        }
        if phase == "applied" {
            self.finish_full(&mut journal)?;
            return journal.clear();
        }
        let Some(snapshot) = journal.snapshot.clone() else {
            if journal.state.apps.is_empty() && journal.state.pending_restore.is_none() {
                return journal.clear();
            }
            return Err(invalid("No original notification file backup is available"));
        };
        self.apply_full(&mut journal, &lock, &current, &snapshot)?;
        journal.clear()
    }

    fn apply_full(
        &self,
        journal: &mut Journal,
        lock: &ConfigLock,
        current: &Image,
        snapshot: &Image,
    ) -> io::Result<()> {
        let phase = restore_phase(journal, current);
        if phase == "applied" {
            return self.finish_full(journal);
        }
        if current == snapshot && journal.state.apps.is_empty() {
            return Ok(());
        }
        if journal.state.pending_restore.is_none() {
            journal.state.pending_restore = Some(PendingRestore {
                before: current.fingerprint(),
                changes: plasma::changed_groups(current, snapshot),
            });
            journal.save()?;
        }
        self.check_current(current)?;
        if current != snapshot {
            self.plasma.replace(snapshot, lock)?;
        }
        self.finish_full(journal)
    }
}

fn notification_hiding_disabled() -> io::Result<()> {
    let connection = zbus::blocking::Connection::system().map_err(io::Error::other)?;
    let manager = ManagerProxyBlocking::new(&connection).map_err(io::Error::other)?;
    if !manager
        .hide_notifications()
        .map_err(io::Error::other)?
        .is_empty()
    {
        return Err(invalid(
            "turn off Shisa notification hiding before resetting its file changes",
        ));
    }
    Ok(())
}

fn restore_phase(journal: &Journal, current: &Image) -> &'static str {
    let Some(pending) = &journal.state.pending_restore else {
        return "none";
    };
    if journal.snapshot.as_ref() == Some(current) {
        "applied"
    } else if current.fingerprint() == pending.before {
        "ready"
    } else {
        "conflict"
    }
}

fn field_plan(
    apps: &Apps,
    groups: &Groups,
    selected: impl Fn(&str) -> bool,
) -> (Vec<String>, Edits) {
    let mut edits = Edits::new();
    let mut restored = Vec::new();
    for (app, originals) in apps.iter().filter(|(app, _)| selected(app)) {
        restored.push(app.clone());
        let Some(group) = groups.get(app) else {
            continue;
        };
        for (key, original) in originals {
            if !has_variant(group, key)
                && group.get(key).is_some_and(|value| value == HIDDEN)
                && original.value() != Some(HIDDEN)
            {
                edits
                    .entry(app.clone())
                    .or_default()
                    .insert(key.clone(), original.value().map(str::to_owned));
            }
        }
    }
    (restored, edits)
}

fn recordable(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// Parse a `ShisaSaved` value written by 0.1.10, for example
/// `ShowPopups:default,ShowInHistory:true,ShowBadges:default`. `None` when it
/// is not one Shisa wrote, which the old release treated as Plasma's defaults.
fn parse_legacy(text: &str) -> Option<BTreeMap<String, Original>> {
    let mut originals = BTreeMap::new();
    for item in text.split(',') {
        let (key, value) = item.split_once(':')?;
        let key = KEYS.into_iter().find(|known| *known == key)?;
        if !recordable(value) {
            return None;
        }
        originals.insert(
            key.to_owned(),
            if value == DEFAULT_VALUE {
                Original::Absent
            } else {
                Original::Value {
                    value: value.to_owned(),
                }
            },
        );
    }
    (originals.len() == KEYS.len()).then_some(originals)
}

fn has_variant(group: &BTreeMap<String, String>, key: &str) -> bool {
    group.keys().any(|candidate| {
        candidate
            .strip_prefix(key)
            .is_some_and(|suffix| suffix.starts_with('['))
    })
}

fn plain_group_name(app: &str) -> bool {
    !app.is_empty() && !app.contains(['[', ']', '\\']) && !app.chars().any(char::is_control)
}

fn xdg_home(variable: &str, fallback: &str) -> io::Result<PathBuf> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(fallback)))
        .filter(|path| path.is_absolute())
        .ok_or_else(|| invalid(format!("cannot determine {variable}")))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[derive(Serialize)]
struct Status {
    snapshot_available: bool,
    snapshot_originally_absent: bool,
    restore_phase: &'static str,
    apps: Vec<String>,
    config_error: Option<String>,
}

fn print_toml(value: &impl Serialize) -> io::Result<()> {
    let text = toml::to_string(value).map_err(io::Error::other)?;
    io::stdout().write_all(text.as_bytes())
}

pub fn command(args: &[String]) -> io::Result<()> {
    let Some((action, options)) = args.split_first() else {
        return Err(usage());
    };
    let recovery = Recovery::for_user()?;
    match action.as_str() {
        "status" if options.is_empty() || options == ["--format=toml"] => {
            let status = recovery.status()?;
            if !options.is_empty() {
                return print_toml(&status);
            }
            if status.snapshot_available {
                println!("Original notification file backup is available.");
            } else {
                println!("No original notification file backup is available.");
            }
            if status.restore_phase != "none" {
                println!("Interrupted reset: {}", status.restore_phase);
            }
            if !status.apps.is_empty() {
                println!("Saved notification fields: {}", status.apps.join(", "));
            }
            if let Some(error) = status.config_error {
                return Err(invalid(error));
            }
            Ok(())
        }
        "reset" if options == ["--apply"] => {
            recovery.reset(notification_hiding_disabled)?;
            println!("Shisa's notification file changes were reset.");
            Ok(())
        }
        _ => Err(usage()),
    }
}

fn usage() -> io::Error {
    invalid("Usage: shisa-agent notifications status [--format=toml] | reset --apply")
}
