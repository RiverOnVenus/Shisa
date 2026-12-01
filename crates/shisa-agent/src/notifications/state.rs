use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shisa_core::files::{WriteDurability, read_small_file, write_atomic};

use super::plasma::{Changes, Image};
use super::{KEYS, invalid, plain_group_name, recordable};

pub const LIMIT: u64 = 1024 * 1024;
const VERSION: u8 = 1;
const CHECKSUM_PREFIX: &str = "# sha256 ";

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Original {
    Absent,
    Value { value: String },
}

impl Original {
    pub fn from_value(value: Option<String>) -> Self {
        match value {
            Some(value) => Self::Value { value },
            None => Self::Absent,
        }
    }

    pub fn value(&self) -> Option<&str> {
        match self {
            Self::Absent => None,
            Self::Value { value } => Some(value),
        }
    }
}

pub type Apps = BTreeMap<String, BTreeMap<String, Original>>;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    fingerprint: String,
    originally_absent: bool,
    mode: Option<u32>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PendingHide {
    pub before: String,
    pub apps: BTreeSet<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PendingRestore {
    pub before: String,
    pub changes: Changes,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    version: u8,
    slot: Option<u8>,
    snapshot: Option<Snapshot>,
    pub pending_hide: Option<PendingHide>,
    pub pending_restore: Option<PendingRestore>,
    pub apps: Apps,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: VERSION,
            slot: None,
            snapshot: None,
            pending_hide: None,
            pending_restore: None,
            apps: Apps::new(),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u8,
    slot: Option<u8>,
}

pub struct Journal {
    dir: PathBuf,
    _lock: File,
    manifest_present: bool,
    pub state: State,
}

impl Journal {
    pub fn open(dir: &Path) -> io::Result<Self> {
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
            return Err(invalid("notification journal lock is not a regular file"));
        }
        check_mode(&metadata, 0o600)?;
        check_inode(&path, &metadata)?;
        lock.lock()?;

        let manifest = read_record::<Manifest>(&dir.join("manifest.toml"))?;
        if let Some(manifest) = &manifest
            && (manifest.version != VERSION || manifest.slot.is_some_and(|slot| slot > 1))
        {
            return Err(invalid("invalid notification backup manifest"));
        }
        let slot = manifest.as_ref().and_then(|manifest| manifest.slot);
        if manifest.is_none() {
            for slot in 0..=1 {
                if exists(&state_path(dir, slot))? || exists(&snapshot_path(dir, slot))? {
                    return Err(invalid(
                        "notification backup slots exist without a manifest",
                    ));
                }
            }
        }
        let state = match slot {
            Some(slot) => read_record::<State>(&state_path(dir, slot))?
                .ok_or_else(|| invalid("notification backup state is missing from its slot"))?,
            None => State::default(),
        };
        state.validate(slot)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            _lock: lock,
            manifest_present: manifest.is_some(),
            state,
        })
    }

    pub fn snapshot_fingerprint(&self) -> Option<&str> {
        self.state
            .snapshot
            .as_ref()
            .map(|info| info.fingerprint.as_str())
    }

    pub fn snapshot_originally_absent(&self) -> bool {
        self.state
            .snapshot
            .as_ref()
            .is_some_and(|info| info.originally_absent)
    }

    pub fn read_snapshot(&self) -> io::Result<Option<Image>> {
        let (Some(info), Some(slot)) = (&self.state.snapshot, self.state.slot) else {
            return Ok(None);
        };
        let bytes = read_private(&snapshot_path(&self.dir, slot))?
            .ok_or_else(|| invalid("notification snapshot is missing"))?;
        let image = Image {
            bytes,
            mode: info.mode,
        };
        if (info.originally_absent && !image.bytes.is_empty())
            || image.fingerprint() != info.fingerprint
        {
            return Err(invalid("notification snapshot does not match its state"));
        }
        Ok(Some(image))
    }

    pub fn save(&mut self) -> io::Result<()> {
        if let Some(slot) = self.state.slot {
            return write_record(&self.dir, &state_path(&self.dir, slot), &self.state);
        }
        self.publish(None)
    }

    pub fn new_cycle(&mut self, image: &Image) -> io::Result<()> {
        self.publish(Some(image))
    }

    pub fn clear(&mut self) -> io::Result<()> {
        if self.state.snapshot.is_some() || !self.state.apps.is_empty() {
            self.state.apps.clear();
            self.publish(None)?;
        }
        if let Some(slot) = self.state.slot {
            remove_if_present(&state_path(&self.dir, 1 - slot))?;
            remove_if_present(&snapshot_path(&self.dir, 1 - slot))?;
        }
        sync_dir(&self.dir)
    }

    fn publish(&mut self, snapshot: Option<&Image>) -> io::Result<()> {
        let slot = self.state.slot.map_or(0, |current| 1 - current);
        let old_slot = self.state.slot;
        let old_snapshot = self.state.snapshot.take();
        self.state.slot = Some(slot);
        self.state.snapshot = snapshot.map(|image| Snapshot {
            fingerprint: image.fingerprint(),
            originally_absent: image.mode.is_none(),
            mode: image.mode,
        });
        if let Err(error) = self.write_slot(slot, snapshot) {
            self.state.slot = old_slot;
            self.state.snapshot = old_snapshot;
            return Err(error);
        }
        Ok(())
    }

    fn write_slot(&mut self, slot: u8, snapshot: Option<&Image>) -> io::Result<()> {
        let state_bytes = encode(&self.state)?;
        if let Some(image) = snapshot {
            check_size(&image.bytes)?;
        }
        if !self.manifest_present {
            // An empty manifest marks a first publication interrupted before
            // the final switch. Its unused slot is ignored.
            write_record(
                &self.dir,
                &self.dir.join("manifest.toml"),
                &Manifest {
                    version: VERSION,
                    slot: None,
                },
            )?;
            self.manifest_present = true;
        }
        let path = snapshot_path(&self.dir, slot);
        if let Some(image) = snapshot {
            write_private(&self.dir, &path, &image.bytes)?;
        } else {
            remove_if_present(&path)?;
        }
        write_private(&self.dir, &state_path(&self.dir, slot), &state_bytes)?;
        write_record(
            &self.dir,
            &self.dir.join("manifest.toml"),
            &Manifest {
                version: VERSION,
                slot: Some(slot),
            },
        )
    }
}

impl State {
    fn validate(&self, slot: Option<u8>) -> io::Result<()> {
        if self.version != VERSION
            || self.slot != slot
            || self.snapshot.as_ref().is_some_and(|snapshot| {
                !valid_fingerprint(&snapshot.fingerprint)
                    || snapshot.originally_absent != snapshot.mode.is_none()
                    || snapshot.mode.is_some_and(|mode| mode > 0o7777)
            })
            || self.pending_restore.as_ref().is_some_and(|pending| {
                self.snapshot.is_none() || !valid_fingerprint(&pending.before)
            })
            || self.pending_hide.as_ref().is_some_and(|pending| {
                self.pending_restore.is_some()
                    || !valid_fingerprint(&pending.before)
                    || pending.apps.is_empty()
                    || pending.apps.iter().any(|app| !self.apps.contains_key(app))
            })
            || self.apps.iter().any(|(app, originals)| {
                !plain_group_name(app)
                    || originals.is_empty()
                    || originals.iter().any(|(key, original)| {
                        !KEYS.contains(&key.as_str())
                            || original.value().is_some_and(|value| !recordable(value))
                    })
            })
        {
            return Err(invalid("invalid notification backup state"));
        }
        Ok(())
    }
}

pub fn valid_fingerprint(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn state_path(dir: &Path, slot: u8) -> PathBuf {
    dir.join(format!("state-{slot}.toml"))
}

fn snapshot_path(dir: &Path, slot: u8) -> PathBuf {
    dir.join(format!("snapshot-{slot}"))
}

fn read_record<T: for<'de> Deserialize<'de>>(path: &Path) -> io::Result<Option<T>> {
    let Some(bytes) = read_private(path)? else {
        return Ok(None);
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid("backup record is not UTF-8"))?;
    let (header, body) = text
        .split_once('\n')
        .ok_or_else(|| invalid("missing notification backup checksum"))?;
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
    write_private(dir, path, &encode(value)?)
}

fn encode(value: &impl Serialize) -> io::Result<Vec<u8>> {
    let body = toml::to_string(value).map_err(io::Error::other)?;
    let checksum = Sha256::digest(body.as_bytes());
    let bytes = format!("{CHECKSUM_PREFIX}{checksum:x}\n{body}").into_bytes();
    check_size(&bytes)?;
    Ok(bytes)
}

fn write_private(dir: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic(path, &dir.join(".write"), bytes, WriteDurability::SyncFile)?;
    sync_dir(dir)
}

pub fn check_size(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() as u64 > LIMIT {
        return Err(invalid(
            "notification configuration or backup exceeds 1 MiB",
        ));
    }
    Ok(())
}

pub fn check_inode(path: &Path, opened: &fs::Metadata) -> io::Result<()> {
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
            "notification backup requires mode {mode:04o}"
        )));
    }
    Ok(())
}

pub fn ensure_dir(path: &Path) -> io::Result<()> {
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

pub fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(bytes: &[u8]) -> Image {
        Image {
            bytes: bytes.to_vec(),
            mode: Some(0o640),
        }
    }

    #[test]
    fn only_the_published_slot_is_authoritative() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("state/shisa/notifications");
        let original = image(b"first original");
        let mut journal = Journal::open(&dir).unwrap();
        journal.new_cycle(&original).unwrap();
        drop(journal);

        write_private(&dir, &snapshot_path(&dir, 1), b"incomplete cycle").unwrap();
        write_private(&dir, &state_path(&dir, 1), b"not TOML").unwrap();
        let mut journal = Journal::open(&dir).unwrap();
        assert_eq!(journal.read_snapshot().unwrap(), Some(original));
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        for entry in fs::read_dir(&dir).unwrap() {
            assert_eq!(entry.unwrap().metadata().unwrap().mode() & 0o777, 0o600);
        }
        let next = image(b"next original");
        journal.new_cycle(&next).unwrap();
        drop(journal);
        assert_eq!(
            Journal::open(&dir).unwrap().read_snapshot().unwrap(),
            Some(next)
        );
    }

    #[test]
    fn an_empty_manifest_ignores_an_interrupted_publication() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("notifications");
        ensure_dir(&dir).unwrap();
        write_record(
            &dir,
            &dir.join("manifest.toml"),
            &Manifest {
                version: VERSION,
                slot: None,
            },
        )
        .unwrap();
        write_private(&dir, &snapshot_path(&dir, 0), b"incomplete").unwrap();
        assert!(
            Journal::open(&dir)
                .unwrap()
                .read_snapshot()
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn clear_retires_the_snapshot_and_a_new_cycle_captures_again() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("notifications");
        let original = image(b"original");
        let mut journal = Journal::open(&dir).unwrap();
        journal.new_cycle(&original).unwrap();
        journal.clear().unwrap();
        assert!(journal.read_snapshot().unwrap().is_none());
        assert!(journal.state.apps.is_empty());
        drop(journal);
        let mut journal = Journal::open(&dir).unwrap();
        assert!(journal.read_snapshot().unwrap().is_none());
        let next = image(b"new original");
        journal.new_cycle(&next).unwrap();
        assert_eq!(journal.read_snapshot().unwrap(), Some(next));
    }

    #[test]
    fn size_limits_are_checked_before_publication_and_on_read() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("notifications");
        let mut journal = Journal::open(&dir).unwrap();
        let oversized = image(&vec![b'x'; LIMIT as usize + 1]);
        assert!(journal.new_cycle(&oversized).is_err());
        assert!(!dir.join("manifest.toml").exists());
        journal.state.apps.insert(
            "a".repeat(LIMIT as usize),
            BTreeMap::from([("ShowPopups".into(), Original::Absent)]),
        );
        assert!(journal.new_cycle(&Image::default()).is_err());
        journal.state.apps.clear();
        let maximum = image(&vec![b'x'; LIMIT as usize]);
        journal.new_cycle(&maximum).unwrap();
        drop(journal);
        fs::write(snapshot_path(&dir, 0), &oversized.bytes).unwrap();
        assert!(Journal::open(&dir).unwrap().read_snapshot().is_err());
    }

    use proptest::prelude::*;

    fn recordable_value() -> impl Strategy<Value = String> {
        prop_oneof![
            prop::sample::select(vec![
                "true", "false", "1", "0", "yes", "no", "on", "off", "True", "False", "YES", "NO",
                "On", "Off",
            ])
            .prop_map(str::to_owned),
            proptest::string::string_regex("[A-Za-z0-9]{1,16}").unwrap(),
        ]
    }

    fn escaped_name() -> impl Strategy<Value = String> {
        (
            proptest::string::string_regex("[A-Za-z0-9.]{0,8}").unwrap(),
            prop::sample::select(vec!['[', ']', '\\', '\u{7}']),
            proptest::string::string_regex("[A-Za-z0-9.]{0,8}").unwrap(),
        )
            .prop_map(|(prefix, escaped, suffix)| format!("{prefix}{escaped}{suffix}"))
    }

    /// KConfig reads all of these as booleans. A record that accepted only
    /// one spelling made the whole journal unreadable, so every switch was
    /// restored to Plasma's default instead of the user's value.
    #[test]
    fn every_kconfig_boolean_spelling_is_recordable() {
        for value in [
            "true", "false", "1", "0", "yes", "no", "on", "off", "True", "False", "YES", "NO",
            "On", "Off",
        ] {
            assert!(recordable(value), "{value}");
        }
    }

    proptest! {
        #[test]
        fn a_recordable_value_survives_the_record(value in recordable_value()) {
            prop_assert!(recordable(&value));
            let mut state = State::default();
            state.apps.insert(
                "chat".to_owned(),
                BTreeMap::from([(
                    "ShowPopups".to_owned(),
                    Original::Value { value: value.clone() },
                )]),
            );
            state.validate(None).unwrap();
            let bytes = encode(&state).unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            let (_, body) = text.split_once('\n').unwrap();
            let decoded: State = toml::from_str(body).unwrap();
            prop_assert_eq!(decoded.apps, state.apps);
        }

        /// An app id with KConfig group syntax cannot be read back, so it must
        /// never enter the journal in the first place.
        #[test]
        fn an_escaped_group_name_cannot_enter_the_record(app in escaped_name()) {
            prop_assert!(!plain_group_name(&app));
            let mut state = State::default();
            state.apps.insert(
                app,
                BTreeMap::from([(
                    "ShowPopups".to_owned(),
                    Original::Value {
                        value: "false".to_owned(),
                    },
                )]),
            );
            prop_assert!(state.validate(None).is_err());
        }
    }
}
