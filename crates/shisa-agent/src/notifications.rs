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
use shisa_core::dbus::{ManagerProxyBlocking, method_missing};
use tracing::{debug, warn};

use plasma::{ConfigLock, Edits, Groups, Image, Plasma};
use state::{Apps, Journal, Original, PendingHide};

const KEYS: [&str; 3] = ["ShowPopups", "ShowInHistory", "ShowBadges"];
const HIDDEN: &str = "false";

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
            Err(error) if method_missing(&error) => HashSet::new(),
            Err(error) => return Err(io::Error::other(error)),
        };
        let hidden: HashSet<_> = protected
            .iter()
            .filter(|app| enabled.contains(*app) && !allowed.contains(app))
            .cloned()
            .collect();
        let applied = recovery.sync(journal, &hidden)?;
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

    fn sync(&self, mut journal: Journal, hidden: &HashSet<String>) -> io::Result<bool> {
        let idle = hidden.is_empty()
            && journal.state.apps.is_empty()
            && journal.state.pending_hide.is_none()
            && journal.state.pending_restore.is_none();
        if idle {
            return Ok(true);
        }
        let lock = self.plasma.lock()?;
        let mut current = self.plasma.read()?;
        if journal.state.pending_restore.is_some() {
            self.finish_interrupted(&mut journal, &current)?;
        }
        let mut groups = current.groups()?;
        self.finish_pending_hide(&mut journal, &current)?;

        if let Some(revealed) = self.reveal(&mut journal, &lock, &current, &groups, |app| {
            !hidden.contains(app)
        })? {
            current = revealed;
            groups = current.groups()?;
        }

        let needs_original =
            journal.snapshot_fingerprint().is_none() && journal.state.apps.is_empty();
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
            if journal.state.apps.contains_key(app) {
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
            journal.state.pending_hide = Some(PendingHide {
                before: current.fingerprint(),
                apps: edits.keys().cloned().collect(),
            });
            if needs_original {
                journal.new_cycle(&current)?;
            } else {
                journal.save()?;
            }
            self.commit(&lock, &current, &next)?;
            plasma::notify(&plasma::changed_groups(&current, &next));
            journal.state.pending_hide = None;
            journal.save()?;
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

    fn finish_pending_hide(&self, journal: &mut Journal, current: &Image) -> io::Result<()> {
        let Some(pending) = journal.state.pending_hide.take() else {
            return Ok(());
        };
        // Restart concealment only from its exact pre-write image. A field
        // matching its original alone could be a later user edit.
        if current.fingerprint() == pending.before {
            for app in pending.apps {
                journal.state.apps.remove(&app);
            }
        } else {
            self.plasma.sync()?;
            notify_saved_keys(&journal.state.apps, &pending.apps);
        }
        journal.save()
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
        // A retry after the replacement may have no edits left. The journal
        // still identifies the keys Plasma needs to reload in that case.
        notify_saved_keys(&journal.state.apps, &apps);
        for app in apps {
            journal.state.apps.remove(&app);
        }
        journal.save()?;
        Ok(next)
    }

    fn commit(&self, lock: &ConfigLock, current: &Image, next: &Image) -> io::Result<()> {
        self.check_current(current)?;
        self.plasma.replace(next, lock)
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
        journal.clear()
    }

    fn status(&self) -> io::Result<Status> {
        let journal = Journal::open(&self.dir)?;
        let current = self.plasma.read()?;
        Ok(Status {
            config_path: self.plasma.path().to_string_lossy().into_owned(),
            snapshot_available: journal.read_snapshot().is_ok_and(|image| image.is_some()),
            snapshot_originally_absent: journal.snapshot_originally_absent(),
            undo_pending: journal.snapshot_fingerprint().is_some()
                || !journal.state.apps.is_empty(),
            restore_phase: restore_phase(&journal, &current),
            apps: journal.state.apps.into_keys().collect(),
            config_error: current.groups().err().map(|error| error.to_string()),
        })
    }

    fn reset(&self, confirm_disabled: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let mut journal = Journal::open(&self.dir)?;
        confirm_disabled()?;
        let lock = self.plasma.lock()?;
        let current = self.plasma.read()?;
        let groups = current.groups()?;
        match restore_phase(&journal, &current) {
            "conflict" => {
                return Err(invalid(
                    "plasmanotifyrc changed after an interrupted reset; current settings were kept",
                ));
            }
            "applied" => return self.finish_full(&mut journal),
            "ready" => {
                // Retire old full-file intent before making any field edits.
                journal.state.pending_restore = None;
                journal.save()?;
            }
            _ => {}
        }
        self.finish_pending_hide(&mut journal, &current)?;
        self.reveal(&mut journal, &lock, &current, &groups, |_| true)?;
        journal.clear()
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
    let fingerprint = current.fingerprint();
    if journal.snapshot_fingerprint() == Some(fingerprint.as_str()) {
        "applied"
    } else if fingerprint == pending.before {
        "ready"
    } else {
        "conflict"
    }
}

fn notify_saved_keys<'a>(originals: &Apps, apps: impl IntoIterator<Item = &'a String>) {
    plasma::notify(
        &apps
            .into_iter()
            .filter_map(|app| {
                originals.get(app).map(|keys| {
                    (
                        format!("Applications\x1d{app}"),
                        keys.keys().cloned().collect(),
                    )
                })
            })
            .collect(),
    );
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
    config_path: String,
    snapshot_available: bool,
    snapshot_originally_absent: bool,
    undo_pending: bool,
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
            println!("Shisa's remaining notification settings changes were undone.");
            Ok(())
        }
        _ => Err(usage()),
    }
}

fn usage() -> io::Error {
    invalid("Usage: shisa-agent notifications status [--format=toml] | reset --apply")
}
