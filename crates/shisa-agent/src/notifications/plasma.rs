use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use shisa_core::files::read_small_file;

use super::state::{LIMIT, check_inode, check_size, ensure_dir, remove_if_present, sync_dir};
use super::{invalid, plain_group_name};

const CONFIG_FILE: &str = "plasmanotifyrc";
const KWRITECONFIG: &str = "/usr/bin/kwriteconfig6";
const LOCK_OWNER: &str = "shisa-notifications";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Image {
    pub bytes: Vec<u8>,
    pub mode: Option<u32>,
}

impl Image {
    pub fn fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.mode.unwrap_or(u32::MAX).to_le_bytes());
        hash.update(&self.bytes);
        format!("{:x}", hash.finalize())
    }

    pub fn read(path: &Path) -> io::Result<Self> {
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

    pub fn groups(&self) -> io::Result<Groups> {
        let text =
            std::str::from_utf8(&self.bytes).map_err(|_| invalid("plasmanotifyrc is not UTF-8"))?;
        Ok(parse_groups(text))
    }
}

pub type Changes = BTreeMap<String, Vec<String>>;
pub type Groups = BTreeMap<String, BTreeMap<String, String>>;
pub type Edits = BTreeMap<String, BTreeMap<String, Option<String>>>;

pub struct Plasma {
    dir: PathBuf,
}

impl Plasma {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn read(&self) -> io::Result<Image> {
        Image::read(&self.dir.join(CONFIG_FILE))
    }

    pub fn lock(&self) -> io::Result<ConfigLock> {
        ensure_dir(&self.dir)?;
        ConfigLock::acquire(self.dir.join(format!("{CONFIG_FILE}.lock")))
    }

    pub fn stage(&self, original: &Image, edits: &Edits, private_dir: &Path) -> io::Result<Image> {
        // Let KConfig handle its own syntax in a private copy. Holding the
        // real lock across the read and publish makes the field checks apply
        // to the exact file that will be replaced.
        let stage = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(private_dir)?;
        let path = stage.path().join(CONFIG_FILE);
        if original.mode.is_some() {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            file.write_all(&original.bytes)?;
        }
        for (app, keys) in edits {
            for (key, value) in keys {
                let mut command = Command::new(KWRITECONFIG);
                command
                    .env("XDG_CONFIG_HOME", stage.path())
                    .args(["--file", CONFIG_FILE])
                    .args(["--group", "Applications", "--group", app, "--key", key]);
                match value {
                    None => command.arg("--delete"),
                    Some(value) => command.args(["--", value]),
                };
                let output = command
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .output()?;
                if !output.status.success() {
                    return Err(io::Error::other(format!(
                        "{KWRITECONFIG} refused to change {app}/{key} ({})",
                        output.status
                    )));
                }
            }
        }
        let candidate = Image::read(&path)?;
        let groups = candidate.groups()?;
        for (app, keys) in edits {
            for (key, value) in keys {
                let actual = groups.get(app).and_then(|group| group.get(key));
                if actual != value.as_ref() {
                    return Err(invalid(format!("KConfig did not write {app}/{key}")));
                }
            }
        }
        // KConfig's writer can rewrite unrelated lines and drop comments.
        // Apply the validated keys to the original text instead.
        patch_entries(original, edits)
    }

    /// Apply edits to the text without KConfig. Used to rebuild the pre-change
    /// file recorded by an older release: those edits are never written to
    /// Plasma, only stored as the original snapshot.
    pub fn patch(&self, original: &Image, edits: &Edits) -> io::Result<Image> {
        patch_entries(original, edits)
    }

    pub fn replace(&self, image: &Image, _lock: &ConfigLock) -> io::Result<()> {
        check_size(&image.bytes)?;
        let path = self.dir.join(CONFIG_FILE);
        if let Some(mode) = image.mode {
            let mut temporary = tempfile::NamedTempFile::new_in(&self.dir)?;
            temporary.write_all(&image.bytes)?;
            temporary
                .as_file()
                .set_permissions(Permissions::from_mode(mode))?;
            if temporary.as_file().metadata()?.permissions().mode() & 0o7777 != mode {
                return Err(invalid(
                    "could not preserve the permissions of plasmanotifyrc",
                ));
            }
            temporary.as_file().sync_all()?;
            temporary.persist(&path).map_err(|error| error.error)?;
        } else {
            remove_if_present(&path)?;
        }
        self.sync()
    }

    pub fn sync(&self) -> io::Result<()> {
        sync_dir(&self.dir)
    }
}

pub fn editor_available() -> bool {
    Path::new(KWRITECONFIG).is_file()
}

fn patch_entries(original: &Image, edits: &Edits) -> io::Result<Image> {
    let text =
        std::str::from_utf8(&original.bytes).map_err(|_| invalid("plasmanotifyrc is not UTF-8"))?;
    let original_groups = original.groups()?;
    let mut pending = edits.clone();
    let mut result = String::new();
    let mut app = None;
    let mut section = (0, 0);
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            finish_section(
                &mut result,
                &mut pending,
                app,
                &original_groups,
                edits,
                section,
            );
            app = trimmed
                .strip_prefix("[Applications][")
                .and_then(|header| header.strip_suffix(']'))
                .filter(|app| plain_group_name(app));
            section = (result.len(), result.len() + line.len());
        }
        if !trimmed.starts_with('#')
            && let Some(app) = app
            && let Some((key, value)) = line.split_once('=')
            && edits
                .get(app)
                .is_some_and(|keys| keys.contains_key(key.trim()))
        {
            let edited = pending
                .get_mut(app)
                .and_then(|keys| keys.remove(key.trim()))
                .ok_or_else(|| invalid("duplicate notification entry in plasmanotifyrc"))?;
            if let Some(edited) = edited {
                let leading = value.len() - value.trim_start().len();
                let trailing = value.trim_end().len().max(leading);
                result.push_str(key);
                result.push('=');
                result.push_str(&value[..leading]);
                result.push_str(&edited);
                result.push_str(&value[trailing..]);
            }
        } else {
            result.push_str(line);
        }
    }
    finish_section(
        &mut result,
        &mut pending,
        app,
        &original_groups,
        edits,
        section,
    );
    for (app, keys) in pending {
        if keys.is_empty() {
            continue;
        }
        if original_groups.contains_key(&app) {
            return Err(invalid(
                "could not locate notification entries in plasmanotifyrc",
            ));
        }
        if !result.is_empty() && !result.ends_with('\n') {
            result.push('\n');
        }
        result.push_str(&format!("[Applications][{app}]\n"));
        for (key, value) in keys {
            if let Some(value) = value {
                result.push_str(&format!("{key}={value}\n"));
            }
        }
    }
    let bytes = result.into_bytes();
    check_size(&bytes)?;
    Ok(Image {
        bytes,
        mode: Some(original.mode.unwrap_or(0o600)),
    })
}

fn finish_section(
    result: &mut String,
    pending: &mut Edits,
    app: Option<&str>,
    groups: &Groups,
    edits: &Edits,
    (header, contents): (usize, usize),
) {
    let Some(keys) = app.and_then(|app| pending.get_mut(app)) else {
        return;
    };
    let original = app.and_then(|app| groups.get(app));
    keys.retain(|key, value| {
        if original.is_some_and(|group| group.contains_key(key)) {
            return true;
        }
        if let Some(value) = value {
            if !result.ends_with('\n') {
                result.push('\n');
            }
            result.push_str(&format!("{key}={value}\n"));
        }
        false
    });
    if result[contents..].trim().is_empty()
        && app
            .and_then(|app| edits.get(app))
            .is_some_and(|keys| keys.values().all(Option::is_none))
    {
        result.truncate(header);
    }
}

fn parse_groups(text: &str) -> Groups {
    config_groups(text)
        .into_iter()
        .filter_map(|(group, entries)| {
            let app = group.strip_prefix("Applications\x1d")?;
            plain_group_name(app).then(|| (app.to_owned(), entries))
        })
        .collect()
}

fn config_groups(text: &str) -> Groups {
    let mut groups = Groups::new();
    let mut current = String::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            current = header
                .strip_suffix("][$i")
                .unwrap_or(header)
                .replace("][", "\x1d");
            continue;
        }
        let (key, value) = match line.split_once('=') {
            Some(entry) => entry,
            None if line.ends_with("[$d]") => (line, ""),
            None => continue,
        };
        groups
            .entry(current.clone())
            .or_default()
            .insert(key.trim().to_owned(), value.trim().to_owned());
    }
    groups
}

pub fn changed_groups(before: &Image, after: &Image) -> Changes {
    let before = config_groups(&String::from_utf8_lossy(&before.bytes));
    let after = config_groups(&String::from_utf8_lossy(&after.bytes));
    let mut changes = Changes::new();
    for (group, entries) in before.iter().chain(&after) {
        for key in entries.keys() {
            if before.get(group).and_then(|entries| entries.get(key))
                != after.get(group).and_then(|entries| entries.get(key))
            {
                changes.entry(group.clone()).or_default().push(key.clone());
            }
        }
    }
    for keys in changes.values_mut() {
        keys.sort_unstable();
        keys.dedup();
    }
    changes
}

#[cfg(test)]
pub fn notify(_: &Changes) {}

#[cfg(not(test))]
pub fn notify(changes: &Changes) {
    let payload: BTreeMap<&str, Vec<&[u8]>> = changes
        .iter()
        .map(|(group, keys)| {
            (
                group.as_str(),
                keys.iter().map(|key| key.as_bytes()).collect(),
            )
        })
        .collect();
    let result = zbus::blocking::Connection::session().and_then(|connection| {
        connection.emit_signal(
            None::<&str>,
            "/plasmanotifyrc",
            "org.kde.kconfig.notify",
            "ConfigChanged",
            &(payload,),
        )
    });
    if let Err(error) = result {
        tracing::warn!("could not tell Plasma to reload notification settings: {error}");
    }
}

pub struct ConfigLock {
    path: PathBuf,
    file: File,
}

impl ConfigLock {
    fn acquire(path: PathBuf) -> io::Result<Self> {
        let parent = path
            .parent()
            .ok_or_else(|| invalid("no Plasma config directory"))?;
        let mut candidate = tempfile::NamedTempFile::new_in(parent)?;
        let app = fs::read_link("/proc/self/exe")?;
        let app = app.file_name().ok_or_else(|| invalid("no process name"))?;
        let hostname = fs::read_to_string("/proc/sys/kernel/hostname")?;
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        writeln!(
            candidate,
            "{}\n{}\n{}\n\n{}\n{LOCK_OWNER}",
            std::process::id(),
            app.to_string_lossy(),
            hostname.trim(),
            boot.trim(),
        )?;
        candidate.as_file().sync_data()?;
        candidate.as_file().lock()?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            // Qt uses an exclusive directory entry plus flock. Publish the
            // initialized, already locked inode so a crash cannot leave an
            // empty lock that neither process recognizes as ours.
            match fs::hard_link(candidate.path(), &path) {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        file: candidate.into_file(),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if Self::clear_abandoned(&path)? {
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "Plasma is using plasmanotifyrc.lock",
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn clear_abandoned(path: &Path) -> io::Result<bool> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() || file.try_lock().is_err() {
            return Ok(false);
        }
        let mut text = String::new();
        if (&file).take(1024).read_to_string(&mut text).is_err()
            || text.lines().nth(5) != Some(LOCK_OWNER)
            || check_inode(path, &metadata).is_err()
        {
            return Ok(false);
        }
        remove_if_present(path)?;
        Ok(true)
    }
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        if let Ok(metadata) = self.file.metadata()
            && check_inode(&self.path, &metadata).is_ok()
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}
