//! Disables recent-file and recent-location recording in KDE and GTK configs.
//!
//! Original values and whole-file snapshots live under
//! `$XDG_STATE_HOME/shisa/recent-files` so turning the feature off restores
//! only the fields Shisa still controls.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::commands::{self, Tool};
use crate::dbus::{ManagerProxyBlocking, RecentFilesFileStatus};
use crate::files::{WriteDurability, read_small_file, write_atomic};
use crate::privacy::{HEALTH_NOTE, HEALTH_OK, HEALTH_PROBLEM, HealthCheckItem, ModuleFileStatus};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;

const LIMIT: u64 = 1024 * 1024;
const VERSION: u8 = 1;
const CHECKSUM_PREFIX: &str = "# sha256 ";
const DISABLED: &str = "false";
const GSETTINGS_ID: &str = "gsettings/remember-recent-files";
const GSETTINGS_SCHEMA: &str = "org.gnome.desktop.privacy";
const GSETTINGS_KEY: &str = "remember-recent-files";

struct Target {
    id: &'static str,
    path: &'static str,
    group: &'static str,
    key: &'static str,
    disabled: &'static str,
    kconfig: bool,
}

const TARGETS: [Target; 5] = [
    Target {
        id: "kdeglobals",
        path: "kdeglobals",
        group: "RecentDocuments",
        key: "UseRecent",
        disabled: "false",
        kconfig: true,
    },
    Target {
        id: "kactivitymanagerd-pluginsrc",
        path: "kactivitymanagerd-pluginsrc",
        group: "Plugin-org.kde.ActivityManager.Resources.Scoring",
        key: "what-to-remember",
        disabled: "2",
        kconfig: true,
    },
    Target {
        id: "krunnerrc",
        path: "krunnerrc",
        group: "Plugins",
        key: "krunner_recentdocumentsEnabled",
        disabled: "false",
        kconfig: true,
    },
    Target {
        id: "gtk-3.0/settings.ini",
        path: "gtk-3.0/settings.ini",
        group: "Settings",
        key: "gtk-recent-files-enabled",
        disabled: "false",
        kconfig: false,
    },
    Target {
        id: "gtk-4.0/settings.ini",
        path: "gtk-4.0/settings.ini",
        group: "Settings",
        key: "gtk-recent-files-enabled",
        disabled: "false",
        kconfig: false,
    },
];

fn target(id: &str) -> Option<&'static Target> {
    TARGETS.iter().find(|target| target.id == id)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Original {
    Absent,
    Value { value: String },
}

impl Original {
    fn from_value(value: Option<String>) -> Self {
        match value {
            Some(value) => Self::Value { value },
            None => Self::Absent,
        }
    }

    fn value(&self) -> Option<&str> {
        match self {
            Self::Absent => None,
            Self::Value { value } => Some(value),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    fingerprint: String,
    originally_absent: bool,
    mode: Option<u32>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    group: String,
    key: String,
    original: Original,
    snapshot: Option<Snapshot>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u8,
    files: BTreeMap<String, Saved>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: VERSION,
            files: BTreeMap::new(),
        }
    }
}

impl State {
    fn validate(&self) -> io::Result<()> {
        if self.version != VERSION {
            return Err(invalid("invalid recent-files backup state"));
        }
        for (id, saved) in &self.files {
            let original_valid = saved.original.value().is_none_or(recordable);
            if id == GSETTINGS_ID {
                if saved.group != GSETTINGS_SCHEMA
                    || saved.key != GSETTINGS_KEY
                    || saved.snapshot.is_some()
                    || !original_valid
                {
                    return Err(invalid("invalid recent-files backup state"));
                }
                continue;
            }
            let Some(target) = target(id) else {
                return Err(invalid("invalid recent-files backup state"));
            };
            let snapshot_valid = saved.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.originally_absent == snapshot.mode.is_none()
                    && snapshot.mode.is_none_or(|mode| mode <= 0o7777)
                    && valid_fingerprint(&snapshot.fingerprint)
            });
            if saved.group != target.group
                || saved.key != target.key
                || !original_valid
                || !snapshot_valid
            {
                return Err(invalid("invalid recent-files backup state"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Image {
    bytes: Vec<u8>,
    mode: Option<u32>,
}

impl Image {
    fn fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.mode.unwrap_or(u32::MAX).to_le_bytes());
        hash.update(&self.bytes);
        format!("{:x}", hash.finalize())
    }

    fn read(path: &Path) -> io::Result<Self> {
        let mut mode = None;
        match read_small_file(path, LIMIT, |_, metadata| {
            check_inode(path, metadata)?;
            mode = Some(metadata.permissions().mode() & 0o7777);
            Ok(())
        }) {
            Ok(bytes) => Ok(Self { bytes, mode }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs::symlink_metadata(path) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
                    _ => Err(invalid(format!(
                        "{} changed or is a symlink",
                        path.display()
                    ))),
                }
            }
            Err(error) => Err(error),
        }
    }

    fn text(&self, name: &str) -> io::Result<String> {
        String::from_utf8(self.bytes.clone()).map_err(|_| invalid(format!("{name} is not UTF-8")))
    }
}

struct Journal {
    dir: PathBuf,
    _lock: File,
    state: State,
}

impl Journal {
    fn open(dir: &Path) -> io::Result<Self> {
        ensure_dir(dir)?;
        check_mode(&fs::symlink_metadata(dir)?, 0o700)?;
        let path = dir.join("lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        let metadata = lock.metadata()?;
        if !metadata.is_file() {
            return Err(invalid("recent-files journal lock is not a regular file"));
        }
        check_mode(&metadata, 0o600)?;
        check_inode(&path, &metadata)?;
        lock.lock()?;

        let state = read_record::<State>(&dir.join("state.toml"))?.unwrap_or_default();
        state.validate()?;
        Ok(Self {
            dir: dir.to_path_buf(),
            _lock: lock,
            state,
        })
    }

    fn save(&mut self) -> io::Result<()> {
        write_record(&self.dir, &self.dir.join("state.toml"), &self.state)
    }

    fn write_snapshot(&self, id: &str, bytes: &[u8]) -> io::Result<()> {
        write_private(&self.dir, &snapshot_path(&self.dir, id), bytes)
    }

    fn retire(&mut self) -> io::Result<()> {
        remove_if_present(&self.dir.join("state.toml"))?;
        for id in self.state.files.keys() {
            remove_if_present(&snapshot_path(&self.dir, id))?;
        }
        self.state.files.clear();
        sync_dir(&self.dir)
    }
}

struct Recovery {
    dir: PathBuf,
    config: PathBuf,
    gsettings: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Changed {
    file: &'static str,
    group: &'static str,
    key: &'static str,
    kconfig: bool,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
struct Status {
    pending: bool,
    files: Vec<String>,
    gsettings: bool,
}

impl Recovery {
    fn for_user() -> io::Result<Self> {
        Ok(Self {
            dir: xdg_home("XDG_STATE_HOME", ".local/state")?.join("shisa/recent-files"),
            config: xdg_home("XDG_CONFIG_HOME", ".config")?,
            gsettings: commands::resolve(Tool::GSettings),
        })
    }

    fn status(&self) -> io::Result<Status> {
        let state = match fs::symlink_metadata(&self.dir) {
            Ok(metadata) => {
                if !metadata.is_dir() {
                    return Err(invalid("recent-files backup directory is not a directory"));
                }
                check_mode(&metadata, 0o700)?;
                read_record::<State>(&self.dir.join("state.toml"))?.unwrap_or_default()
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => State::default(),
            Err(error) => return Err(error),
        };
        state.validate()?;
        let files = TARGETS
            .iter()
            .filter(|target| state.files.contains_key(target.id))
            .map(|target| self.config.join(target.path).to_string_lossy().into_owned())
            .collect();
        Ok(Status {
            pending: !state.files.is_empty(),
            files,
            gsettings: state.files.contains_key(GSETTINGS_ID),
        })
    }

    fn sync(&self, disabled: bool) -> io::Result<Vec<Changed>> {
        let mut journal = Journal::open(&self.dir)?;
        let mut changed = Vec::new();
        if disabled {
            self.disable(&mut journal, &mut changed)?;
        } else {
            self.restore(&mut journal, &mut changed)?;
        }
        Ok(changed)
    }

    fn disable(&self, journal: &mut Journal, changed: &mut Vec<Changed>) -> io::Result<()> {
        for target in &TARGETS {
            let path = self.config.join(target.path);
            let image = Image::read(&path)?;
            let text = image.text(target.path)?;
            let current = field_value(&text, target.group, target.key)?;
            if current.as_deref() == Some(target.disabled) {
                continue;
            }
            if let Some(value) = &current
                && !recordable(value)
            {
                return Err(invalid(format!(
                    "cannot preserve {}/{} in {}",
                    target.group, target.key, target.path
                )));
            }
            let next_text = patch_field(&text, target.group, target.key, Some(target.disabled))?;
            let next = Image {
                bytes: next_text.into_bytes(),
                mode: Some(image.mode.unwrap_or(0o600)),
            };
            if !journal.state.files.contains_key(target.id) {
                journal.write_snapshot(target.id, &image.bytes)?;
                journal.state.files.insert(
                    target.id.to_owned(),
                    Saved {
                        group: target.group.to_owned(),
                        key: target.key.to_owned(),
                        original: Original::from_value(current),
                        snapshot: Some(Snapshot {
                            fingerprint: image.fingerprint(),
                            originally_absent: image.mode.is_none(),
                            mode: image.mode,
                        }),
                    },
                );
                journal.save()?;
            }
            if let Some(parent) = path.parent() {
                ensure_dir(parent)?;
            }
            replace_image(&path, &image, &next)?;
            changed.push(Changed {
                file: target.path,
                group: target.group,
                key: target.key,
                kconfig: target.kconfig,
            });
        }
        self.disable_gsettings(journal, changed)
    }

    fn disable_gsettings(
        &self,
        journal: &mut Journal,
        changed: &mut Vec<Changed>,
    ) -> io::Result<()> {
        let Some(current) = self.gsettings_get()? else {
            return Ok(());
        };
        if current == DISABLED {
            return Ok(());
        }
        if !recordable(&current) {
            return Err(invalid(format!(
                "cannot preserve {GSETTINGS_SCHEMA}/{GSETTINGS_KEY}"
            )));
        }
        if !journal.state.files.contains_key(GSETTINGS_ID) {
            journal.state.files.insert(
                GSETTINGS_ID.to_owned(),
                Saved {
                    group: GSETTINGS_SCHEMA.to_owned(),
                    key: GSETTINGS_KEY.to_owned(),
                    original: Original::Value { value: current },
                    snapshot: None,
                },
            );
            journal.save()?;
        }
        self.gsettings_set(DISABLED)?;
        changed.push(Changed {
            file: GSETTINGS_ID,
            group: GSETTINGS_SCHEMA,
            key: GSETTINGS_KEY,
            kconfig: false,
        });
        Ok(())
    }

    fn restore(&self, journal: &mut Journal, changed: &mut Vec<Changed>) -> io::Result<()> {
        if journal.state.files.is_empty() {
            return Ok(());
        }
        for target in &TARGETS {
            let Some(saved) = journal.state.files.get(target.id) else {
                continue;
            };
            if saved.original.value() == Some(DISABLED) {
                continue;
            }
            let path = self.config.join(target.path);
            let image = Image::read(&path)?;
            let text = image.text(target.path)?;
            let current = field_value(&text, target.group, target.key)?;
            if current.as_deref() != Some(target.disabled) {
                continue;
            }
            let next_text = patch_field(&text, target.group, target.key, saved.original.value())?;
            let next = Image {
                bytes: next_text.into_bytes(),
                mode: Some(image.mode.unwrap_or(0o600)),
            };
            replace_image(&path, &image, &next)?;
            changed.push(Changed {
                file: target.path,
                group: target.group,
                key: target.key,
                kconfig: target.kconfig,
            });
        }
        self.restore_gsettings(journal, changed)?;
        journal.retire()
    }

    fn restore_gsettings(
        &self,
        journal: &mut Journal,
        changed: &mut Vec<Changed>,
    ) -> io::Result<()> {
        let Some(saved) = journal.state.files.get(GSETTINGS_ID) else {
            return Ok(());
        };
        let Some(original) = saved.original.value() else {
            return Ok(());
        };
        if original == DISABLED {
            return Ok(());
        }
        if self.gsettings.is_none() {
            return Err(io::Error::other(
                "gsettings is missing; cannot restore recent-files setting",
            ));
        }
        let Some(current) = self.gsettings_get()? else {
            return Ok(());
        };
        if current != DISABLED {
            return Ok(());
        }
        self.gsettings_set(original)?;
        changed.push(Changed {
            file: GSETTINGS_ID,
            group: GSETTINGS_SCHEMA,
            key: GSETTINGS_KEY,
            kconfig: false,
        });
        Ok(())
    }

    fn gsettings_get(&self) -> io::Result<Option<String>> {
        let Some(binary) = &self.gsettings else {
            return Ok(None);
        };
        let output = Command::new(binary)
            .args(["get", GSETTINGS_SCHEMA, GSETTINGS_KEY])
            .output()
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("could not run {}: {error}", binary.display()),
                )
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr = stderr.trim();
            if stderr.contains("No such schema") || stderr.contains("No such key") {
                return Ok(None);
            }
            return Err(io::Error::other(format!(
                "{} get failed: {stderr}",
                binary.display()
            )));
        }
        let value = String::from_utf8(output.stdout)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(Some(value.trim().to_owned()))
    }

    fn gsettings_set(&self, value: &str) -> io::Result<()> {
        let Some(binary) = &self.gsettings else {
            return Ok(());
        };
        let output = Command::new(binary)
            .args(["set", GSETTINGS_SCHEMA, GSETTINGS_KEY, value])
            .output()
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("could not run {}: {error}", binary.display()),
                )
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(io::Error::other(format!(
                "{} set failed: {}",
                binary.display(),
                stderr.trim()
            )));
        }
        if self.gsettings_get()?.as_deref() != Some(value) {
            return Err(invalid(format!(
                "gsettings did not store {value} for {GSETTINGS_SCHEMA} {GSETTINGS_KEY}"
            )));
        }
        Ok(())
    }
}

pub fn sync(disabled: bool) -> io::Result<()> {
    let recovery = Recovery::for_user()?;
    let changed = recovery.sync(disabled)?;
    apply_runtime(&changed);
    Ok(())
}

pub fn sync_from_daemon(connection: &zbus::blocking::Connection) -> io::Result<()> {
    let manager = ManagerProxyBlocking::new(connection).map_err(io::Error::other)?;
    let disabled = manager
        .get_global_config()
        .map_err(io::Error::other)?
        .disable_recent_files;
    sync(disabled)
}

fn apply_runtime(changed: &[Changed]) {
    notify_config_changes(changed);
    if !changed
        .iter()
        .any(|change| change.file == "kactivitymanagerd-pluginsrc")
    {
        return;
    }
    let systemctl = commands::resolve_or_default(Tool::Systemctl);
    let status = Command::new(&systemctl)
        .args(["--user", "try-restart", "plasma-kactivitymanagerd.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => warn!("kactivitymanagerd restart failed: {status}"),
        Err(error) => warn!("could not restart kactivitymanagerd: {error}"),
    }
}

fn notify_config_changes(changed: &[Changed]) {
    let kconfig: Vec<_> = changed.iter().filter(|change| change.kconfig).collect();
    if kconfig.is_empty() {
        return;
    }
    let Ok(connection) = zbus::blocking::Connection::session() else {
        return;
    };
    for change in kconfig {
        let payload: BTreeMap<&str, Vec<&[u8]>> =
            BTreeMap::from([(change.group, vec![change.key.as_bytes()])]);
        let path = kconfig_path(change.file);
        if let Err(error) = connection.emit_signal(
            None::<&str>,
            path.as_str(),
            "org.kde.kconfig.notify",
            "ConfigChanged",
            &(payload,),
        ) {
            warn!(
                "could not announce config change for {}: {error}",
                change.file
            );
        }
    }
}

fn kconfig_path(file: &str) -> String {
    format!("/{file}")
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '/' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn patch_field(text: &str, group: &str, key: &str, value: Option<&str>) -> io::Result<String> {
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut header = None;
    let mut in_group = false;
    let mut found = None;
    for (index, line) in lines.iter().enumerate() {
        if let Some(name) = section_name(line) {
            in_group = name == group;
            if in_group && header.is_none() {
                header = Some(index);
            }
            continue;
        }
        if !in_group || line.trim_start().starts_with('#') {
            continue;
        }
        if let Some((raw_key, _)) = line.split_once('=')
            && raw_key.trim() == key
        {
            if found.is_some() {
                return Err(invalid(format!("duplicate entry {group}/{key}")));
            }
            found = Some(index);
        }
    }
    match (value, found, header) {
        (Some(new_value), Some(index), _) => {
            let line = &lines[index];
            let (raw_key, raw_value) = line
                .split_once('=')
                .ok_or_else(|| invalid(format!("cannot parse entry {group}/{key}")))?;
            let leading = raw_value.len() - raw_value.trim_start().len();
            let trailing = raw_value.trim_end().len().max(leading);
            lines[index] = format!(
                "{raw_key}={}{new_value}{}",
                &raw_value[..leading],
                &raw_value[trailing..]
            );
        }
        (Some(new_value), None, Some(header)) => {
            let mut end = lines.len();
            for (index, line) in lines.iter().enumerate().skip(header + 1) {
                if section_name(line).is_some() {
                    end = index;
                    break;
                }
            }
            let mut insert = end;
            while insert > header + 1 && lines[insert - 1].trim().is_empty() {
                insert -= 1;
            }
            if insert > 0 && !lines[insert - 1].ends_with('\n') {
                lines[insert - 1].push_str(eol);
            }
            lines.insert(insert, format!("{key}={new_value}{eol}"));
        }
        (Some(new_value), None, None) => {
            let mut result = lines.concat();
            if !result.is_empty() {
                if !result.ends_with('\n') {
                    result.push_str(eol);
                }
                result.push_str(eol);
            }
            result.push_str(&format!("[{group}]{eol}{key}={new_value}{eol}"));
            return Ok(result);
        }
        (None, Some(index), _) => {
            lines.remove(index);
        }
        (None, None, _) => {}
    }
    Ok(lines.concat())
}

fn field_value(text: &str, group: &str, key: &str) -> io::Result<Option<String>> {
    let mut in_group = false;
    let mut found = None;
    for line in text.split_inclusive('\n') {
        if let Some(name) = section_name(line) {
            in_group = name == group;
            continue;
        }
        if !in_group || line.trim_start().starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_value)) = line.split_once('=') else {
            continue;
        };
        if raw_key.trim() != key {
            continue;
        }
        if found.is_some() {
            return Err(invalid(format!("duplicate entry {group}/{key}")));
        }
        found = Some(raw_value.trim().to_owned());
    }
    Ok(found)
}

fn section_name(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    trimmed
        .strip_prefix('[')
        .and_then(|line| line.strip_suffix(']'))
}

fn recordable(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn replace_image(path: &Path, expected: &Image, next: &Image) -> io::Result<()> {
    if Image::read(path)? != *expected {
        return Err(invalid(format!(
            "{} changed during the operation",
            path.display()
        )));
    }
    let dir = path
        .parent()
        .ok_or_else(|| invalid("config file has no parent directory"))?;
    let mode = next
        .mode
        .ok_or_else(|| invalid("missing permissions for the config file"))?;
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    temporary.write_all(&next.bytes)?;
    temporary
        .as_file()
        .set_permissions(Permissions::from_mode(mode))?;
    if temporary.as_file().metadata()?.permissions().mode() & 0o7777 != mode {
        return Err(invalid("could not preserve the config file permissions"));
    }
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    sync_dir(dir)
}

fn snapshot_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("snapshot-{}", id.replace('/', "_")))
}

fn read_record<T: for<'de> Deserialize<'de>>(path: &Path) -> io::Result<Option<T>> {
    let Some(bytes) = read_private(path)? else {
        return Ok(None);
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid("backup record is not UTF-8"))?;
    let (header, body) = text
        .split_once('\n')
        .ok_or_else(|| invalid("missing recent-files backup checksum"))?;
    let checksum = format!("{:x}", Sha256::digest(body.as_bytes()));
    if header.strip_prefix(CHECKSUM_PREFIX) != Some(checksum.as_str()) {
        return Err(invalid(format!(
            "{} has an invalid checksum",
            path.display()
        )));
    }
    toml::from_str(body)
        .map(Some)
        .map_err(|error| invalid(format!("{}: {}", path.display(), error.message())))
}

fn read_private(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match read_small_file(path, LIMIT, |_, metadata| {
        check_mode(metadata, 0o600)?;
        check_inode(path, metadata)
    }) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !exists(path)? => Ok(None),
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!("{}: {error}", path.display()),
        )),
    }
}

fn write_record(dir: &Path, path: &Path, value: &impl Serialize) -> io::Result<()> {
    let body = toml::to_string(value).map_err(io::Error::other)?;
    let checksum = Sha256::digest(body.as_bytes());
    let bytes = format!("{CHECKSUM_PREFIX}{checksum:x}\n{body}").into_bytes();
    check_size(&bytes)?;
    write_private(dir, path, &bytes)
}

fn write_private(dir: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    check_size(bytes)?;
    write_atomic(path, &dir.join(".write"), bytes, WriteDurability::SyncFile)?;
    sync_dir(dir)
}

fn check_size(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() as u64 > LIMIT {
        return Err(invalid(
            "recent-files configuration or backup exceeds 1 MiB",
        ));
    }
    Ok(())
}

fn check_inode(path: &Path, opened: &fs::Metadata) -> io::Result<()> {
    let current = fs::symlink_metadata(path)?;
    if current.file_type().is_symlink()
        || current.ino() != opened.ino()
        || current.dev() != opened.dev()
    {
        return Err(invalid(format!(
            "{} changed or is a symlink",
            path.display()
        )));
    }
    Ok(())
}

fn check_mode(metadata: &fs::Metadata, mode: u32) -> io::Result<()> {
    if metadata.mode() & 0o7777 != mode {
        return Err(invalid(format!(
            "recent-files backup requires mode {mode:04o}"
        )));
    }
    Ok(())
}

fn valid_fingerprint(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn ensure_dir(path: &Path) -> io::Result<()> {
    if !path.is_dir() {
        let parent = path
            .parent()
            .ok_or_else(|| invalid("invalid directory path"))?;
        ensure_dir(parent)?;
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(0o700))?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
            Err(error) => return Err(error),
        }
    }
    if let Some(parent) = path.parent() {
        sync_dir(parent)?;
    }
    Ok(())
}

fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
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

pub fn status() -> io::Result<RecentFilesFileStatus> {
    let recovery = Recovery::for_user()?;
    let status = recovery.status()?;
    Ok(RecentFilesFileStatus {
        pending: status.pending,
        files: status.files,
        gsettings: status.gsettings,
    })
}

pub fn file_status() -> io::Result<ModuleFileStatus> {
    let status = status()?;
    let mut targets = status.files;
    if status.gsettings {
        targets.push(GSETTINGS_ID.to_owned());
    }
    let item_count = targets.len() as u32;
    Ok(ModuleFileStatus {
        module_id: "recent-files".to_owned(),
        name_en: "Recent files and locations".to_owned(),
        name_zh: "最近文件和位置".to_owned(),
        pending: status.pending,
        targets,
        item_count,
        item_unit: "settings".to_owned(),
        snapshot_available: status.pending,
        error: String::new(),
    })
}

pub fn health_checks() -> Vec<HealthCheckItem> {
    let mut items = Vec::new();
    let gsettings_ok = commands::is_available(Tool::GSettings);
    if gsettings_ok {
        items.push(HealthCheckItem {
            module_id: "recent-files".to_owned(),
            check_id: "gsettings".to_owned(),
            severity: HEALTH_OK,
            summary_en: "gsettings is available for GTK recent-files settings".to_owned(),
            summary_zh: "gsettings 可用于同步 GTK 最近文件设置".to_owned(),
            fix_en: String::new(),
            fix_zh: String::new(),
        });
    } else {
        items.push(HealthCheckItem {
            module_id: "recent-files".to_owned(),
            check_id: "gsettings".to_owned(),
            severity: HEALTH_NOTE,
            summary_en: "gsettings is missing; GTK recent-files schema sync is skipped".to_owned(),
            summary_zh: "未找到 gsettings，将跳过 GTK 最近文件配置同步".to_owned(),
            fix_en: "Install glib2 if you want GTK recent-files syncing".to_owned(),
            fix_zh: "如需同步 GTK 最近文件设置，请安装 glib2".to_owned(),
        });
    }
    if let Err(error) = status() {
        items.push(HealthCheckItem {
            module_id: "recent-files".to_owned(),
            check_id: "journal".to_owned(),
            severity: HEALTH_PROBLEM,
            summary_en: format!("recent-files backup journal error: {error}"),
            summary_zh: format!("最近文件备份日志异常：{error}"),
            fix_en: "Inspect $XDG_STATE_HOME/shisa/recent-files".to_owned(),
            fix_zh: "请检查 $XDG_STATE_HOME/shisa/recent-files".to_owned(),
        });
    }
    items
}

pub fn sync_now() -> io::Result<()> {
    let connection = zbus::blocking::Connection::system().map_err(io::Error::other)?;
    sync_from_daemon(&connection)
}

pub fn command(args: &[String]) -> io::Result<()> {
    match args {
        [action] if action == "sync" => sync_now(),
        [action, format] if action == "status" && format == "--format=toml" => {
            let status = status()?;
            let text = toml::to_string(&status).map_err(io::Error::other)?;
            io::stdout().write_all(text.as_bytes())
        }
        _ => Err(invalid(
            "Usage: shisa-agent recent-files sync | status --format=toml",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fixture {
        _root: tempfile::TempDir,
        recovery: Recovery,
        gsettings_store: Option<PathBuf>,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir_all(root.path().join("config")).unwrap();
            let recovery = Recovery {
                dir: root.path().join("state/shisa/recent-files"),
                config: root.path().join("config"),
                gsettings: None,
            };
            Self {
                _root: root,
                recovery,
                gsettings_store: None,
            }
        }

        fn with_gsettings() -> Self {
            let mut fixture = Self::new();
            let store = fixture._root.path().join("gsettings-store");
            let binary = fixture._root.path().join("gsettings");
            let script = format!(
                "#!/bin/sh\nstore='{}'\ncase \"$1\" in\nget)\n  if [ -f \"$store\" ]; then cat \"$store\"; else echo true; fi\n  ;;\nset)\n  printf '%s\\n' \"$4\" > \"$store\"\n  ;;\n*)\n  exit 2\n  ;;\nesac\n",
                store.display()
            );
            fs::write(&binary, script).unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
            fixture.recovery.gsettings = Some(binary);
            fixture.gsettings_store = Some(store);
            fixture
        }

        fn gsettings(&self) -> String {
            fs::read_to_string(self.gsettings_store.as_ref().unwrap())
                .unwrap()
                .trim()
                .to_owned()
        }

        fn set_gsettings(&self, value: &str) {
            fs::write(self.gsettings_store.as_ref().unwrap(), format!("{value}\n")).unwrap();
        }

        fn path(&self, id: &str) -> PathBuf {
            self.recovery.config.join(target(id).unwrap().path)
        }

        fn write(&self, id: &str, text: &str, mode: u32) {
            let path = self.path(id);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }

        fn read(&self, id: &str) -> String {
            fs::read_to_string(self.path(id)).unwrap()
        }

        fn value(&self, id: &str) -> io::Result<Option<String>> {
            let target = target(id).unwrap();
            let image = Image::read(&self.path(id))?;
            let text = image.text(target.path)?;
            field_value(&text, target.group, target.key)
        }

        fn state(&self) -> State {
            Journal::open(&self.recovery.dir).unwrap().state
        }
    }

    #[test]
    fn status_reports_saved_files_without_creating_the_journal() {
        let fixture = Fixture::with_gsettings();
        assert_eq!(
            fixture.recovery.status().unwrap(),
            Status {
                pending: false,
                files: vec![],
                gsettings: false,
            }
        );
        assert!(!fixture.recovery.dir.exists());

        fixture.recovery.sync(true).unwrap();
        let status = fixture.recovery.status().unwrap();
        assert!(status.pending);
        assert!(status.gsettings);
        assert_eq!(
            status.files,
            TARGETS
                .iter()
                .map(|target| {
                    fixture
                        .recovery
                        .config
                        .join(target.path)
                        .to_string_lossy()
                        .into_owned()
                })
                .collect::<Vec<_>>()
        );

        fixture.recovery.sync(false).unwrap();
        assert_eq!(
            fixture.recovery.status().unwrap(),
            Status {
                pending: false,
                files: vec![],
                gsettings: false,
            }
        );
    }

    #[test]
    fn disable_records_and_restore_returns_the_original_files() {
        let fixture = Fixture::new();
        let kdeglobals = "# keep\r\n[General]\r\nfoo=bar\r\n\r\n[RecentDocuments]\r\nMaxEntries=300\r\nUseRecent = true  \r\n";
        let krunnerrc =
            "[Plugins]\nkrunner_recentdocumentsEnabled=true\nkrunner_shellEnabled=true\n";
        let gtk3 = "# gtk\n[Settings]\ngtk-theme-name=Breeze\n";
        fixture.write("kdeglobals", kdeglobals, 0o640);
        fixture.write("krunnerrc", krunnerrc, 0o600);
        fixture.write("gtk-3.0/settings.ini", gtk3, 0o644);

        let changed = fixture.recovery.sync(true).unwrap();
        assert_eq!(changed.len(), 5);
        assert!(changed.iter().any(|change| change.file == "kdeglobals"));
        assert!(
            !fs::read_to_string(fixture.recovery.dir.join("state.toml"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture.read("kdeglobals"),
            kdeglobals.replace("true", "false")
        );
        assert_eq!(
            fixture.read("krunnerrc"),
            krunnerrc.replace(
                "recentdocumentsEnabled=true",
                "recentdocumentsEnabled=false"
            )
        );
        assert_eq!(
            fixture.read("gtk-3.0/settings.ini"),
            gtk3.replace("Breeze", "Breeze\ngtk-recent-files-enabled=false")
        );
        assert_eq!(
            fixture
                .value("kactivitymanagerd-pluginsrc")
                .unwrap()
                .as_deref(),
            Some("2")
        );
        assert_eq!(
            fixture.value("gtk-4.0/settings.ini").unwrap().as_deref(),
            Some("false")
        );
        assert_eq!(
            fs::metadata(fixture.path("kdeglobals"))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777,
            0o640
        );
        assert_eq!(
            fs::metadata(fixture.path("kactivitymanagerd-pluginsrc"))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777,
            0o600
        );
        let state = fixture.state();
        assert_eq!(state.files.len(), 5);
        assert_eq!(state.files["kdeglobals"].original.value(), Some("true"));
        assert_eq!(state.files["krunnerrc"].original.value(), Some("true"));
        assert_eq!(
            state.files["kactivitymanagerd-pluginsrc"].original,
            Original::Absent
        );
        assert_eq!(
            fs::read(fixture.recovery.dir.join("snapshot-kdeglobals")).unwrap(),
            kdeglobals.as_bytes()
        );
        assert_eq!(
            fs::read(
                fixture
                    .recovery
                    .dir
                    .join("snapshot-kactivitymanagerd-pluginsrc")
            )
            .unwrap(),
            b""
        );

        assert!(fixture.recovery.sync(true).unwrap().is_empty());

        let changed = fixture.recovery.sync(false).unwrap();
        assert_eq!(changed.len(), 5);
        assert_eq!(fixture.read("kdeglobals"), kdeglobals);
        assert_eq!(fixture.read("krunnerrc"), krunnerrc);
        assert_eq!(fixture.read("gtk-3.0/settings.ini"), gtk3);
        assert_eq!(fixture.value("kactivitymanagerd-pluginsrc").unwrap(), None);
        assert_eq!(fixture.value("gtk-4.0/settings.ini").unwrap(), None);
        assert!(!fixture.recovery.dir.join("state.toml").exists());
        for target in &TARGETS {
            assert!(!snapshot_path(&fixture.recovery.dir, target.id).exists());
        }
        assert!(fixture.state().files.is_empty());
    }

    #[test]
    fn pluginsrc_keeps_history_settings_and_restores_its_value() {
        let fixture = Fixture::new();
        let original = "[Plugin-org.kde.ActivityManager.Resources.Scoring]\nkeep-history-for=1\nwhat-to-remember=0\n";
        fixture.write("kactivitymanagerd-pluginsrc", original, 0o600);
        fixture.recovery.sync(true).unwrap();
        assert_eq!(
            fixture
                .value("kactivitymanagerd-pluginsrc")
                .unwrap()
                .as_deref(),
            Some("2")
        );
        assert_eq!(
            fixture.read("kactivitymanagerd-pluginsrc"),
            original.replace("what-to-remember=0", "what-to-remember=2")
        );
        fixture.recovery.sync(false).unwrap();
        assert_eq!(fixture.read("kactivitymanagerd-pluginsrc"), original);
    }

    #[test]
    fn restore_keeps_later_edits_and_unrelated_settings() {
        let fixture = Fixture::new();
        fixture.write("kdeglobals", "[RecentDocuments]\nUseRecent=true\n", 0o600);
        fixture.write(
            "krunnerrc",
            "[Plugins]\nkrunner_recentdocumentsEnabled=true\nkrunner_shellEnabled=true\n",
            0o600,
        );
        fixture.recovery.sync(true).unwrap();
        fixture.write("kdeglobals", "[RecentDocuments]\nUseRecent=true\n", 0o600);
        fixture.write(
            "krunnerrc",
            "[Plugins]\nkrunner_recentdocumentsEnabled=false\nkrunner_shellEnabled=true\n[Other]\nNew=1\n",
            0o600,
        );

        fixture.recovery.sync(false).unwrap();
        assert_eq!(
            fixture.read("kdeglobals"),
            "[RecentDocuments]\nUseRecent=true\n"
        );
        assert_eq!(
            fixture.read("krunnerrc"),
            "[Plugins]\nkrunner_recentdocumentsEnabled=true\nkrunner_shellEnabled=true\n[Other]\nNew=1\n"
        );
        assert!(fixture.state().files.is_empty());
    }

    #[test]
    fn disable_overwrites_a_later_flip_and_restores_the_first_original() {
        let fixture = Fixture::new();
        fixture.write("kdeglobals", "[RecentDocuments]\nUseRecent=true\n", 0o600);
        fixture.recovery.sync(true).unwrap();
        fixture.write("kdeglobals", "[RecentDocuments]\nUseRecent=true\n", 0o600);

        let changed = fixture.recovery.sync(true).unwrap();
        assert!(changed.iter().any(|change| change.file == "kdeglobals"));
        assert_eq!(
            fixture.value("kdeglobals").unwrap().as_deref(),
            Some("false")
        );

        fixture.recovery.sync(false).unwrap();
        assert_eq!(
            fixture.read("kdeglobals"),
            "[RecentDocuments]\nUseRecent=true\n"
        );
    }

    #[test]
    fn an_existing_value_is_not_recorded_again_when_it_already_disables_recording() {
        let fixture = Fixture::new();
        fixture.write("kdeglobals", "[RecentDocuments]\nUseRecent=false\n", 0o600);
        fixture.recovery.sync(true).unwrap();
        assert!(!fixture.state().files.contains_key("kdeglobals"));
        fixture.recovery.sync(false).unwrap();
        assert_eq!(
            fixture.read("kdeglobals"),
            "[RecentDocuments]\nUseRecent=false\n"
        );
    }

    #[test]
    fn corrupt_private_state_stops_changes() {
        let fixture = Fixture::new();
        fixture.write("kdeglobals", "[RecentDocuments]\nUseRecent=true\n", 0o600);
        fixture.recovery.sync(true).unwrap();
        let disabled = fixture.read("kdeglobals");
        let state = fixture.recovery.dir.join("state.toml");
        let text = fs::read_to_string(&state).unwrap();
        fs::write(
            &state,
            text.replace("value = \"true\"", "value = \"false\""),
        )
        .unwrap();
        assert!(fixture.recovery.sync(true).is_err());
        assert!(fixture.recovery.sync(false).is_err());
        assert_eq!(fixture.read("kdeglobals"), disabled);

        fs::write(&state, b"corrupt").unwrap();
        assert!(fixture.recovery.sync(false).is_err());
        assert_eq!(fixture.read("kdeglobals"), disabled);
    }

    #[test]
    fn symlinked_config_is_refused() {
        let fixture = Fixture::new();
        let actual = fixture.recovery.config.join("actual");
        fs::write(&actual, "[RecentDocuments]\nUseRecent=true\n").unwrap();
        symlink(&actual, fixture.path("kdeglobals")).unwrap();
        assert!(fixture.recovery.sync(true).is_err());
        assert_eq!(
            fs::read_to_string(&actual).unwrap(),
            "[RecentDocuments]\nUseRecent=true\n"
        );
        assert!(fixture.state().files.is_empty());
    }

    #[test]
    fn unusual_original_values_and_duplicates_are_refused() {
        let fixture = Fixture::new();
        fixture.write(
            "kdeglobals",
            "[RecentDocuments]\nUseRecent=\"yes\"\n",
            0o600,
        );
        assert!(fixture.recovery.sync(true).is_err());
        assert_eq!(
            fixture.read("kdeglobals"),
            "[RecentDocuments]\nUseRecent=\"yes\"\n"
        );

        fixture.write(
            "kdeglobals",
            "[RecentDocuments]\nUseRecent=true\nUseRecent=false\n",
            0o600,
        );
        assert!(fixture.recovery.sync(true).is_err());
    }

    #[test]
    fn patching_preserves_formatting_and_handles_missing_sections() {
        let text = "# head\r\n[One]\r\na=1\r\n\r\n[RecentDocuments]\r\nMaxEntries=300\r\n\r\n[Two]\r\nb=2\r\n";
        let patched = patch_field(text, "RecentDocuments", "UseRecent", Some("false")).unwrap();
        assert_eq!(
            patched,
            "# head\r\n[One]\r\na=1\r\n\r\n[RecentDocuments]\r\nMaxEntries=300\r\nUseRecent=false\r\n\r\n[Two]\r\nb=2\r\n"
        );
        assert_eq!(
            patch_field(&patched, "RecentDocuments", "UseRecent", None).unwrap(),
            text
        );
        let appended =
            patch_field("Existing=1", "RecentDocuments", "UseRecent", Some("false")).unwrap();
        assert_eq!(
            appended,
            "Existing=1\n\n[RecentDocuments]\nUseRecent=false\n"
        );
        assert_eq!(
            patch_field("", "Plugins", "Key", Some("false")).unwrap(),
            "[Plugins]\nKey=false\n"
        );
    }

    #[test]
    fn gsettings_setting_is_disabled_and_restored() {
        let fixture = Fixture::with_gsettings();
        let changed = fixture.recovery.sync(true).unwrap();
        assert!(changed.iter().any(|change| change.file == GSETTINGS_ID));
        assert_eq!(fixture.gsettings(), "false");
        let state = fixture.state();
        assert_eq!(state.files[GSETTINGS_ID].original.value(), Some("true"));
        assert!(state.files[GSETTINGS_ID].snapshot.is_none());
        assert!(!snapshot_path(&fixture.recovery.dir, GSETTINGS_ID).exists());

        let changed = fixture.recovery.sync(false).unwrap();
        assert!(changed.iter().any(|change| change.file == GSETTINGS_ID));
        assert_eq!(fixture.gsettings(), "true");
        assert!(fixture.state().files.is_empty());
    }

    #[test]
    fn gsettings_restore_keeps_a_later_user_edit() {
        let fixture = Fixture::with_gsettings();
        fixture.recovery.sync(true).unwrap();
        assert_eq!(fixture.gsettings(), "false");
        fixture.set_gsettings("true");

        let changed = fixture.recovery.sync(false).unwrap();
        assert!(!changed.iter().any(|change| change.file == GSETTINGS_ID));
        assert_eq!(fixture.gsettings(), "true");
        assert!(fixture.state().files.is_empty());
    }

    #[test]
    fn missing_gsettings_schema_is_skipped() {
        let mut fixture = Fixture::with_gsettings();
        let binary = fixture._root.path().join("gsettings-missing-schema");
        fs::write(&binary, "#!/bin/sh\necho 'No such schema' >&2\nexit 1\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        fixture.recovery.gsettings = Some(binary);
        let changed = fixture.recovery.sync(true).unwrap();
        assert!(!changed.iter().any(|change| change.file == GSETTINGS_ID));
        assert!(!fixture.state().files.contains_key(GSETTINGS_ID));
    }

    #[test]
    fn kconfig_notification_paths_are_sanitized() {
        assert_eq!(kconfig_path("kdeglobals"), "/kdeglobals");
        assert_eq!(
            kconfig_path("kactivitymanagerd-pluginsrc"),
            "/kactivitymanagerd_pluginsrc"
        );
    }

    #[test]
    fn field_value_reads_only_the_target_group() {
        let text = "[Other]\nUseRecent=true\n\n[RecentDocuments]\nUseRecent=no\n";
        assert_eq!(
            field_value(text, "RecentDocuments", "UseRecent").unwrap(),
            Some("no".to_owned())
        );
        assert_eq!(field_value(text, "Missing", "UseRecent").unwrap(), None);
    }
}
