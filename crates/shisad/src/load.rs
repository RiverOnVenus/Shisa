//! Turn the per-user config files into a [`Policy`] and inode marks.

use crate::gate::Gate;
use crate::policy::{AppPolicy, Change, Grace, NotificationHidingMode, Policy, UserPolicy};
use crate::procfs::FileId;
use shisa_core::config::{
    App, Autostart, MAX_GRACE, MAX_PROMPT_TIMEOUT, MAX_PROTECTED_PATHS, MAX_RELOCK_SECONDS,
    MIN_PROMPT_TIMEOUT, UserConfig, valid_app_id,
};
use shisa_core::desktop::Unsuitable;
use shisa_core::error::{ErrorCode, ShisaError, ShisaResult};
use shisa_core::files::{WriteDurability, write_atomic};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{error, info, warn};

const MAX_CONFIG_SIZE: u64 = 1 << 20;

/// Marked inodes and the path each was reached by.
pub type Marks = HashMap<FileId, PathBuf>;

/// The inode operations a reload needs. [`Gate`] performs the real fanotify
/// work. A reload's decisions are tested with a fake, because a real gate
/// needs `CAP_SYS_ADMIN`.
pub trait Marker {
    fn mark(&self, path: &Path) -> io::Result<FileId>;
    fn unmark(&self, path: &Path, id: FileId) -> io::Result<bool>;
}

impl Marker for Gate {
    fn mark(&self, path: &Path) -> io::Result<FileId> {
        Gate::mark(self, path)
    }

    fn unmark(&self, path: &Path, id: FileId) -> io::Result<bool> {
        Gate::unmark(self, path, id)
    }
}

impl<T: Marker + ?Sized> Marker for std::sync::Arc<T> {
    fn mark(&self, path: &Path) -> io::Result<FileId> {
        (**self).mark(path)
    }

    fn unmark(&self, path: &Path, id: FileId) -> io::Result<bool> {
        (**self).unmark(path, id)
    }
}

/// Config must be root's and not writable by anyone else, or an unprivileged
/// user could change what is protected (docs/subsystems/configuration.md).
fn check_owner(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} must be owned by root and not writable by group or others",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn read_config(path: &Path) -> io::Result<String> {
    read_config_with(path, check_owner)
}

fn read_config_with(
    path: &Path,
    owner: fn(&Path, &fs::Metadata) -> io::Result<()>,
) -> io::Result<String> {
    shisa_core::files::read_small_text(path, MAX_CONFIG_SIZE, |_, meta| owner(path, meta))
}

/// The account name comes from NSS and must not reshape the path it is joined
/// onto. A name that is empty, `.`, `..`, has a slash, or has a NUL is refused.
fn config_file_name(name: &str) -> ShisaResult<String> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(ShisaError::new(
            ErrorCode::UnknownUser,
            format!("invalid account name {name:?}"),
        ));
    }
    Ok(format!("{name}.toml"))
}

/// Read one user's config for a settings change. A missing file means the
/// user has none yet, which is not an error here.
pub fn read_user(dir: &Path, name: &str) -> ShisaResult<UserConfig> {
    let path = dir.join(config_file_name(name)?);
    match read_config(&path) {
        Ok(text) => UserConfig::parse(&text)
            .map_err(|e| ShisaError::new(ErrorCode::IoFailed, format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(UserConfig::default()),
        Err(e) => {
            let code = if e.kind() == io::ErrorKind::InvalidData
                && e.to_string().contains("larger than")
            {
                ErrorCode::FileTooLarge
            } else {
                ErrorCode::IoFailed
            };
            Err(ShisaError::new(code, format!("{}: {e}", path.display())))
        }
    }
}

/// Write one user's config as root: 0600, atomic rename. The policy lists the
/// apps and paths a user protects, which is not for other local accounts.
pub fn write_user(dir: &Path, name: &str, config: &UserConfig) -> io::Result<()> {
    write_user_with(dir, name, config, check_owner)
}

/// `owner` is a parameter so tests can write to a directory the current user
/// owns. Production always passes [`check_owner`].
fn write_user_with(
    dir: &Path,
    name: &str,
    config: &UserConfig,
    owner: fn(&Path, &fs::Metadata) -> io::Result<()>,
) -> io::Result<()> {
    let file = config_file_name(name)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.detail))?;
    fs::create_dir_all(dir)?;
    // This file is written as root. A directory that is not root's, or that
    // another account can write, would let that account choose what gets
    // truncated. Check it before chmod, which would otherwise follow a
    // symlinked directory.
    owner(dir, &fs::metadata(dir)?)?;
    // The directory itself stays root-only. The daemon reads and writes it as
    // root, so no other account needs to list the per-user policy files.
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let text = config
        .to_toml()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    if text.len() as u64 > MAX_CONFIG_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("config larger than {MAX_CONFIG_SIZE} bytes"),
        ));
    }
    let path = dir.join(&file);
    let temp = dir.join(format!(".{file}.new"));
    // The data is synced before the rename. Otherwise a crash shortly after
    // could leave an empty file under the final name, and an empty config
    // parses as "nothing protected".
    write_atomic(&path, &temp, text.as_bytes(), WriteDurability::SyncFile)
}

/// A path the daemon can actually mark: absolute, a regular file after
/// following symlinks, and not a shell or one of Shisa's own programs. A
/// directory, a missing file or the authentication agent itself would leave
/// the app listed as protected while nothing was watched, or lock
/// authentication out.
fn usable_path(path: &Path) -> ShisaResult<()> {
    if !path.is_absolute() {
        return Err(ShisaError::from_code(ErrorCode::PathNotAbsolute));
    }
    if let Some(why) = shisa_core::desktop::unsuitable(path) {
        let code = match why {
            Unsuitable::OwnProgram => ErrorCode::ProtectedOwnProgram,
            Unsuitable::SystemProgram => ErrorCode::ProtectedSystemProgram,
        };
        return Err(ShisaError::new(code, why.message()));
    }
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(()),
        Ok(_) => Err(ShisaError::from_code(ErrorCode::PathNotRegularFile)),
        Err(e) => Err(ShisaError::new(
            ErrorCode::PathUnreadable,
            format!("cannot read: {e}"),
        )),
    }
}

/// Mark the paths of one app and return the paths that are actually in
/// effect with the inodes that carry their marks. Re-marking the same inode
/// is idempotent for the real gate, so this can also recover a previous
/// policy after a configuration read failure.
fn mark_paths(
    marker: &dyn Marker,
    user: &str,
    app: &str,
    paths: &[PathBuf],
    marks: &mut Marks,
    previous: &[FileId],
) -> (Vec<PathBuf>, Vec<FileId>) {
    let mut ids = Vec::new();
    let mut effective = Vec::new();
    for p in paths {
        // A hand-written config can name a shell, a directory or a file that
        // is not there. Marking it would either fail or break the session, so
        // skip it and say why.
        if let Err(why) = usable_path(p) {
            warn!("{user}: {app}: skipping {}: {why}", p.display());
            continue;
        }
        let id = match marker.mark(p) {
            Ok(id) => id,
            Err(e) => {
                warn!("{user}: {app}: cannot mark {}: {e}", p.display());
                let Ok(metadata) = fs::metadata(p) else {
                    continue;
                };
                let id = FileId {
                    dev: metadata.dev(),
                    ino: metadata.ino(),
                };
                if !previous.contains(&id) || !marks.contains_key(&id) {
                    continue;
                }
                id
            }
        };
        marks.insert(id, p.clone());
        if !ids.contains(&id) {
            ids.push(id);
        }
        if !effective.contains(p) {
            effective.push(p.clone());
        }
    }
    if ids.is_empty() {
        warn!("{user}: {app} has no usable path, it covers nothing");
    }
    (effective, ids)
}

/// Keep a user's last good policy when the configuration cannot be read or
/// parsed. Re-mark its paths so a package upgrade that replaced an executable
/// during the failure does not leave the new inode unprotected.
fn remark_user(marker: &dyn Marker, previous: &UserPolicy, marks: &mut Marks) -> UserPolicy {
    let mut user = previous.clone();
    for app in &mut user.apps {
        (app.effective, app.files) =
            mark_paths(marker, &user.name, &app.id, &app.paths, marks, &app.files);
    }
    user
}

fn remark_policy(marker: &dyn Marker, old: &Policy, marks: &mut Marks) -> Policy {
    Policy {
        users: old
            .users
            .iter()
            .map(|(uid, user)| (*uid, remark_user(marker, user, marks)))
            .collect(),
    }
}

/// Refuse values the daemon would not use as written. Checked when the
/// request arrives, so the user is not asked for a password first, and again
/// when the change is applied.
pub fn check_range(change: &Change) -> ShisaResult<()> {
    match change {
        Change::Grace(seconds) if *seconds > MAX_GRACE => Err(ShisaError::new(
            ErrorCode::GraceOutOfRange,
            format!("grace_seconds must be at most {MAX_GRACE}"),
        )),
        Change::PromptTimeout(seconds)
            if !(MIN_PROMPT_TIMEOUT..=MAX_PROMPT_TIMEOUT).contains(seconds) =>
        {
            Err(ShisaError::new(
                ErrorCode::PromptTimeoutOutOfRange,
                format!(
                    "prompt_timeout_seconds must be between {MIN_PROMPT_TIMEOUT} and {MAX_PROMPT_TIMEOUT}"
                ),
            ))
        }
        Change::Relock(seconds) if *seconds > MAX_RELOCK_SECONDS => Err(ShisaError::new(
            ErrorCode::RelockOutOfRange,
            format!("relock_after_unfocus_seconds must be at most {MAX_RELOCK_SECONDS}"),
        )),
        // Cheap checks only: this runs on the bus thread. Whether a path is
        // a markable file is checked on the reload thread, after the
        // authentication.
        Change::Paths(paths) if paths.len() > MAX_PROTECTED_PATHS => Err(ShisaError::new(
            ErrorCode::TooManyProtectedPaths,
            format!("at most {MAX_PROTECTED_PATHS} protected paths"),
        )),
        Change::Paths(paths) if paths.is_empty() => {
            Err(ShisaError::from_code(ErrorCode::EmptyProtectedPaths))
        }
        Change::Paths(paths) if paths.iter().any(|p| !p.is_absolute()) => {
            Err(ShisaError::from_code(ErrorCode::PathNotAbsolute))
        }
        _ => Ok(()),
    }
}

/// Apply an authenticated settings change to one user's config.
pub fn apply(
    config: &mut UserConfig,
    app: &str,
    change: &Change,
    resolve: impl FnOnce(&str) -> ShisaResult<Vec<PathBuf>>,
) -> ShisaResult<()> {
    fn entry<'a>(config: &'a mut UserConfig, app: &str) -> ShisaResult<&'a mut App> {
        config.apps.iter_mut().find(|a| a.id == app).ok_or_else(|| {
            ShisaError::new(
                ErrorCode::AppNotProtected,
                format!("{app} is not protected"),
            )
        })
    }
    check_range(change)?;
    match change {
        Change::Protected(true) => {
            if config.apps.iter().any(|a| a.id == app) {
                return Ok(());
            }
            if !valid_app_id(app) {
                return Err(ShisaError::new(
                    ErrorCode::InvalidAppId,
                    format!("invalid app id {app:?}"),
                ));
            }
            let paths = resolve(app)?;
            if paths.is_empty() {
                return Err(ShisaError::new(
                    ErrorCode::NoUsableProtectedPath,
                    format!("{app} has no usable protected path"),
                ));
            }
            if paths.len() > MAX_PROTECTED_PATHS {
                return Err(ShisaError::new(
                    ErrorCode::TooManyProtectedPaths,
                    format!("{app} has more than {MAX_PROTECTED_PATHS} protected paths"),
                ));
            }
            for path in &paths {
                usable_path(path)?;
            }
            config.apps.push(App {
                id: app.to_string(),
                paths,
                grace_seconds: None,
                grace_until_lock: false,
                autostart: Autostart::Prompt,
                relock_after_unfocus_seconds: 0,
                hide_notifications: false,
                mute_notifications: false,
            });
        }
        Change::Protected(false) => config.apps.retain(|a| a.id != app),
        Change::Grace(seconds) if app.is_empty() => {
            config.global.grace_seconds = *seconds;
            config.global.grace_until_lock = false;
        }
        Change::Grace(seconds) => {
            let entry = entry(config, app)?;
            entry.grace_seconds = Some(*seconds);
            entry.grace_until_lock = false;
        }
        Change::GraceUntilLock(on) if app.is_empty() => config.global.grace_until_lock = *on,
        Change::GraceUntilLock(on) => {
            let entry = entry(config, app)?;
            entry.grace_until_lock = *on;
            if *on {
                entry.grace_seconds = None;
            }
        }
        Change::UnlockAllOnAuth(on) => config.global.unlock_all_on_auth = *on,
        Change::Autostart(on) => {
            entry(config, app)?.autostart = if *on {
                Autostart::Allow
            } else {
                Autostart::Prompt
            }
        }
        Change::Paths(paths) => {
            for path in paths {
                usable_path(path)?;
            }
            entry(config, app)?.paths = paths.clone();
        }
        Change::ClearOnLock(on) => config.global.clear_on_screen_lock = *on,
        Change::ClearClipboardOnLock(on) => config.global.clear_clipboard_on_lock = *on,
        Change::DisableRecentFiles(on) => config.global.disable_recent_files = *on,
        Change::PromptTimeout(seconds) => config.global.prompt_timeout_seconds = *seconds,
        Change::Relock(seconds) => {
            entry(config, app)?.relock_after_unfocus_seconds = *seconds;
        }
        Change::NotificationHiding(mode) => {
            let entry = entry(config, app)?;
            entry.hide_notifications = *mode == NotificationHidingMode::WithWindows;
            entry.mute_notifications = *mode == NotificationHidingMode::Always;
        }
        Change::DisableNotificationHiding => {
            for entry in &mut config.apps {
                entry.hide_notifications = false;
                entry.mute_notifications = false;
            }
        }
    }
    Ok(())
}

/// What one load could not read. The daemon keeps retrying while any of it is
/// set, and reports the part that belongs to the caller, because an account
/// whose own file is fine must not be told its configuration failed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Failures {
    /// The config directory itself could not be read, so no file was.
    pub directory: bool,
    /// Accounts whose file could not be read or parsed, by name.
    pub users: Vec<String>,
}

impl Failures {
    pub fn any(&self) -> bool {
        self.directory || !self.users.is_empty()
    }

    /// Whether this account's configuration was among the failures. A
    /// directory failure leaves every account without a policy, so it counts
    /// for all of them.
    pub fn for_user(&self, name: &str) -> bool {
        self.directory || self.users.iter().any(|failed| failed == name)
    }
}

/// Read every `<username>.toml` in `dir`, mark the protected paths and return
/// the resulting policy. A user whose file cannot be read or parsed keeps the
/// entry from `old`, so a typo during a reload does not switch protection off.
/// [`Failures`] names what could not be read, so the daemon can retry and
/// report it per account.
pub fn load(
    marker: &dyn Marker,
    dir: &Path,
    old: &Policy,
    marks: &mut Marks,
) -> (Policy, Failures) {
    load_with(marker, dir, old, marks, check_owner)
}

/// Open the config directory after the owner check. A directory left by an
/// older package may still be group- or world-readable, so tighten it here as
/// well as on write. A read-only mount must not cost the policy, so a failed
/// chmod is logged and the load continues.
fn read_config_dir(
    dir: &Path,
    owner: fn(&Path, &fs::Metadata) -> io::Result<()>,
) -> io::Result<fs::ReadDir> {
    let meta = fs::metadata(dir)?;
    owner(dir, &meta)?;
    if meta.mode() & 0o077 != 0
        && let Err(e) = fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
    {
        warn!(
            "config directory {}: cannot set mode 0700: {e}",
            dir.display()
        );
    }
    fs::read_dir(dir)
}

/// `owner` is a parameter so tests can read a config the current user owns.
/// Production always passes [`check_owner`].
fn load_with(
    marker: &dyn Marker,
    dir: &Path,
    old: &Policy,
    marks: &mut Marks,
    owner: fn(&Path, &fs::Metadata) -> io::Result<()>,
) -> (Policy, Failures) {
    let mut policy = Policy::default();
    let mut failures = Failures::default();
    let entries = match read_config_dir(dir, owner) {
        Ok(entries) => entries,
        Err(e) => {
            error!("config directory {}: {e}", dir.display());
            return (
                remark_policy(marker, old, marks),
                Failures {
                    directory: true,
                    users: Vec::new(),
                },
            );
        }
    };
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => files.push(entry.path()),
            Err(e) => {
                // Without this entry, a user's file may be skipped and the
                // protection it lists would go away. Treat it like an
                // unreadable directory and wait for the next reload.
                error!("config directory {}: {e}", dir.display());
                return (
                    remark_policy(marker, old, marks),
                    Failures {
                        directory: true,
                        users: Vec::new(),
                    },
                );
            }
        }
    }
    files.sort();
    for path in files {
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let uid = match shisa_core::users::lookup_uid(name) {
            Ok(Some(uid)) => uid,
            result => {
                match result {
                    Err(e) => warn!("{name}: account lookup failed: {e}"),
                    _ => warn!("{name}: account not found"),
                }
                if let Some((uid, previous)) = old.users.iter().find(|(_, user)| user.name == name)
                {
                    warn!("{name}: keeping the previous policy");
                    policy
                        .users
                        .insert(*uid, remark_user(marker, previous, marks));
                }
                failures.users.push(name.to_string());
                continue;
            }
        };
        let parsed = read_config_with(&path, owner)
            .map_err(|e| e.to_string())
            .and_then(|text| UserConfig::parse(&text).map_err(|e| e.to_string()));
        let config = match parsed {
            Ok(config) => config,
            Err(e) => {
                error!("{}: {e}", path.display());
                if let Some(previous) = old.users.get(&uid) {
                    warn!("keeping the previous policy of {name}");
                    policy
                        .users
                        .insert(uid, remark_user(marker, previous, marks));
                }
                failures.users.push(name.to_string());
                continue;
            }
        };
        let to_grace = |grace: shisa_core::config::Grace| match grace {
            shisa_core::config::Grace::Timed(seconds) => Grace::Timed(Duration::from_secs(seconds)),
            shisa_core::config::Grace::UntilLock => Grace::UntilLock,
        };
        let mut apps = Vec::new();
        for app in &config.apps {
            let (effective, files) = mark_paths(marker, name, &app.id, &app.paths, marks, &[]);
            apps.push(AppPolicy {
                id: app.id.clone(),
                grace: to_grace(config.grace(app)),
                autostart: app.autostart == Autostart::Allow,
                relock: Duration::from_secs(
                    app.relock_after_unfocus_seconds.min(MAX_RELOCK_SECONDS),
                ),
                hide_notifications: app.hide_notifications,
                mute_notifications: app.mute_notifications,
                paths: app.paths.clone(),
                effective,
                files,
            });
        }
        info!("{name}: {} protected apps", apps.len());
        let prompt_timeout = Duration::from_secs(config.prompt_timeout_seconds());
        let global_grace = to_grace(config.global_grace());
        policy.users.insert(
            uid,
            UserPolicy {
                name: name.to_string(),
                prompt_timeout,
                global_grace,
                unlock_all_on_auth: config.global.unlock_all_on_auth,
                clear_on_lock: config.global.clear_on_screen_lock,
                clear_clipboard_on_lock: config.global.clear_clipboard_on_lock,
                disable_recent_files: config.global.disable_recent_files,
                apps,
            },
        );
    }
    (policy, failures)
}

/// Every configured path that was marked still leads to its inode. A replaced
/// file, a deleted path or a mark that failed makes this false, and the reload
/// thread places the marks again (docs/subsystems/launch-gate.md).
///
/// A path that was already missing or unusable at the last load does not force
/// a full reload every time. The check still stats it, so a file that appears
/// later is found.
pub fn marks_are_current(policy: &Policy) -> bool {
    for user in policy.users.values() {
        for app in &user.apps {
            let mut found = HashSet::new();
            for path in &app.paths {
                if app.effective.contains(path) {
                    let Ok(metadata) = fs::metadata(path) else {
                        return false;
                    };
                    let id = FileId {
                        dev: metadata.dev(),
                        ino: metadata.ino(),
                    };
                    if !app.files.contains(&id) {
                        return false;
                    }
                    found.insert(id);
                } else if usable_path(path).is_ok() {
                    return false;
                }
            }
            if found.len() != app.files.len() {
                return false;
            }
        }
    }
    true
}

/// Whether the periodic revalidation has to reload. A mark that failed or a
/// path that changed shows up in `marks_are_current`. A configuration that
/// could not be read or parsed keeps its user out of the policy, so the mark
/// check cannot see it, and the failure flag has to keep asking for a load
/// until the file is repaired.
pub fn needs_reload(policy: &Policy, config_failed: bool) -> bool {
    config_failed || !marks_are_current(policy)
}

/// Remove marks from inodes that no policy refers to any more.
pub fn drop_stale_marks(marker: &dyn Marker, marks: &mut Marks, keep: &HashSet<FileId>) {
    marks.retain(|id, path| {
        if keep.contains(id) {
            return true;
        }
        // A replaced or deleted file leaves its old inode out of reach, so
        // this can fail. Events from that inode are allowed because the
        // policy no longer lists it.
        let _ = marker.unmark(path, *id);
        false
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::Change;

    fn sample() -> UserConfig {
        UserConfig::parse("[[apps]]\nid = \"app\"\npaths = [\"/usr/bin/app\"]\n").unwrap()
    }

    fn paths() -> Vec<PathBuf> {
        let dir = std::env::temp_dir().join(format!("shisad-paths-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("app");
        fs::write(&bin, "x").unwrap();
        vec![bin]
    }

    #[test]
    fn protects_and_unprotects() {
        let mut config = UserConfig::default();
        apply(
            &mut config,
            "app",
            &Change::Protected(true),
            |_| Ok(paths()),
        )
        .unwrap();
        assert_eq!(config.apps.len(), 1);
        assert_eq!(config.apps[0].paths, paths());
        // Enabling twice keeps one entry and resolves nothing again.
        apply(
            &mut config,
            "app",
            &Change::Protected(true),
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(config.apps.len(), 1);
        apply(
            &mut config,
            "app",
            &Change::Protected(false),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(config.apps.is_empty());
        // Disabling an app that is not protected is not an error.
        apply(
            &mut config,
            "app",
            &Change::Protected(false),
            |_| unreachable!(),
        )
        .unwrap();
    }

    #[test]
    fn replaced_or_missing_files_make_the_marks_stale() {
        let dir = std::env::temp_dir().join(format!("shisad-stale-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("bin");
        fs::write(&bin, "one").unwrap();
        let id = {
            let meta = fs::metadata(&bin).unwrap();
            FileId {
                dev: meta.dev(),
                ino: meta.ino(),
            }
        };
        let app = AppPolicy {
            id: "app".into(),
            grace: Grace::Timed(Duration::ZERO),
            autostart: false,
            relock: Duration::ZERO,
            hide_notifications: false,
            mute_notifications: false,
            paths: vec![bin.clone()],
            effective: vec![bin.clone()],
            files: vec![id],
        };
        let user = UserPolicy {
            name: "u".into(),
            prompt_timeout: Duration::ZERO,
            global_grace: Grace::Timed(Duration::ZERO),
            unlock_all_on_auth: false,
            clear_on_lock: true,
            clear_clipboard_on_lock: false,
            disable_recent_files: false,
            apps: vec![app.clone()],
        };
        let policy = Policy {
            users: HashMap::from([(1, user)]),
        };
        assert!(marks_are_current(&policy));
        // What a package upgrade does: write a new file, rename it into place.
        fs::write(dir.join("bin.new"), "two").unwrap();
        fs::rename(dir.join("bin.new"), &bin).unwrap();
        assert!(!marks_are_current(&policy));
        // A mark that failed leaves files empty and has to be retried even
        // while the path itself stays the same.
        let mut unmarked = app.clone();
        unmarked.files.clear();
        let mut user = policy.users[&1].clone();
        user.apps = vec![unmarked];
        let policy = Policy {
            users: HashMap::from([(1, user)]),
        };
        assert!(!marks_are_current(&policy));
        fs::remove_file(&bin).unwrap();
        assert!(!marks_are_current(&policy));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_that_was_already_missing_does_not_force_reloads() {
        let dir = std::env::temp_dir().join(format!("shisad-missing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("gone");
        let sub = dir.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let policy = |path: PathBuf, effective: Vec<PathBuf>, files: Vec<FileId>| Policy {
            users: HashMap::from([(
                1,
                UserPolicy {
                    name: "u".into(),
                    prompt_timeout: Duration::ZERO,
                    global_grace: Grace::Timed(Duration::ZERO),
                    unlock_all_on_auth: false,
                    clear_on_lock: true,
                    clear_clipboard_on_lock: false,
                    disable_recent_files: false,
                    apps: vec![AppPolicy {
                        id: "app".into(),
                        grace: Grace::Timed(Duration::ZERO),
                        autostart: false,
                        relock: Duration::ZERO,
                        hide_notifications: false,
                        mute_notifications: false,
                        paths: vec![path],
                        effective,
                        files,
                    }],
                },
            )]),
        };
        // Missing at the last load and still missing: no reload.
        assert!(marks_are_current(&policy(
            missing.clone(),
            Vec::new(),
            Vec::new()
        )));
        // It appears: a usable file that is not marked is found.
        fs::write(&missing, "x").unwrap();
        assert!(!marks_are_current(&policy(
            missing.clone(),
            Vec::new(),
            Vec::new()
        )));
        // A directory that was already unusable is treated the same.
        assert!(marks_are_current(&policy(
            sub.clone(),
            Vec::new(),
            Vec::new()
        )));
        // If the last load had marked this path, a change to a directory
        // needs one reload.
        assert!(!marks_are_current(&policy(
            sub.clone(),
            vec![sub.clone()],
            Vec::new()
        )));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_that_starts_sharing_another_marked_inode_leaves_the_old_mark_stale() {
        let dir = std::env::temp_dir().join(format!("shisad-merged-marks-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let first = dir.join("first");
        let second = dir.join("second");
        fs::write(&first, "first").unwrap();
        fs::write(&second, "second").unwrap();
        let paths = vec![first.clone(), second.clone()];
        let files = paths
            .iter()
            .map(|path| {
                let meta = fs::metadata(path).unwrap();
                FileId {
                    dev: meta.dev(),
                    ino: meta.ino(),
                }
            })
            .collect();
        let policy = Policy {
            users: HashMap::from([(
                1,
                UserPolicy {
                    name: "user".into(),
                    prompt_timeout: Duration::ZERO,
                    global_grace: Grace::Timed(Duration::ZERO),
                    unlock_all_on_auth: false,
                    clear_on_lock: true,
                    clear_clipboard_on_lock: false,
                    disable_recent_files: false,
                    apps: vec![AppPolicy {
                        id: "app".into(),
                        grace: Grace::Timed(Duration::ZERO),
                        autostart: false,
                        relock: Duration::ZERO,
                        hide_notifications: false,
                        mute_notifications: false,
                        effective: paths.clone(),
                        paths,
                        files,
                    }],
                },
            )]),
        };
        assert!(marks_are_current(&policy));
        fs::rename(&first, dir.join("old-first")).unwrap();
        fs::hard_link(&second, &first).unwrap();
        let current = marks_are_current(&policy);
        fs::remove_dir_all(&dir).unwrap();
        assert!(!current);
    }

    #[test]
    fn a_configuration_failure_keeps_asking_for_a_reload() {
        // A user whose file failed to load is missing from the policy, so
        // the mark check has nothing to examine. The failure flag has to
        // keep the periodic reload going until the file parses.
        let policy = Policy::default();
        assert!(!needs_reload(&policy, false));
        assert!(needs_reload(&policy, true));
    }

    #[test]
    fn paths_must_be_markable_files() {
        let dir = std::env::temp_dir().join(format!("shisad-usable-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("file");
        fs::write(&file, "x").unwrap();
        assert!(usable_path(&file).is_ok());
        let link = dir.join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(usable_path(&link).is_ok());
        assert!(usable_path(&dir).is_err());
        assert!(usable_path(&dir.join("missing")).is_err());
        assert!(usable_path(Path::new("relative")).is_err());
        assert!(usable_path(Path::new("/usr/bin/bash")).is_err());
        assert!(usable_path(Path::new("/usr/bin/shisa-settings")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_without_a_usable_path() {
        let mut config = UserConfig::default();
        assert!(
            apply(&mut config, "app", &Change::Protected(true), |_| Ok(
                Vec::new()
            ))
            .is_err()
        );
        assert!(
            apply(&mut config, "app", &Change::Protected(true), |_| Err(
                ShisaError::new(ErrorCode::DesktopNotFound, "boom")
            ))
            .is_err()
        );
        assert!(config.apps.is_empty());
        assert!(
            apply(&mut config, "bad/id", &Change::Protected(true), |_| Ok(
                paths()
            ))
            .is_err()
        );
        let many: Vec<PathBuf> = (0..=MAX_PROTECTED_PATHS)
            .map(|i| PathBuf::from(format!("/usr/bin/app{i}")))
            .collect();
        assert!(apply(&mut config, "many", &Change::Protected(true), |_| Ok(many)).is_err());
    }

    #[test]
    fn options_touch_the_right_fields() {
        let mut config = sample();
        apply(&mut config, "", &Change::Grace(600), |_| unreachable!()).unwrap();
        assert_eq!(config.global.grace_seconds, 600);
        assert!(!config.global.grace_until_lock);
        apply(
            &mut config,
            "",
            &Change::GraceUntilLock(true),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(config.global.grace_until_lock);
        apply(&mut config, "", &Change::Grace(600), |_| unreachable!()).unwrap();
        assert!(!config.global.grace_until_lock);
        apply(
            &mut config,
            "",
            &Change::UnlockAllOnAuth(true),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(config.global.unlock_all_on_auth);
        apply(
            &mut config,
            "app",
            &Change::GraceUntilLock(true),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(config.apps[0].grace_until_lock);
        assert_eq!(config.apps[0].grace_seconds, None);
        apply(&mut config, "app", &Change::Grace(30), |_| unreachable!()).unwrap();
        assert_eq!(config.apps[0].grace_seconds, Some(30));
        assert!(!config.apps[0].grace_until_lock);
        apply(
            &mut config,
            "app",
            &Change::Autostart(true),
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(config.apps[0].autostart, Autostart::Allow);
        apply(&mut config, "app", &Change::Relock(300), |_| unreachable!()).unwrap();
        assert_eq!(config.apps[0].relock_after_unfocus_seconds, 300);
        assert!(check_range(&Change::Relock(MAX_RELOCK_SECONDS)).is_ok());
        assert!(check_range(&Change::Relock(MAX_RELOCK_SECONDS + 1)).is_err());
        apply(
            &mut config,
            "app",
            &Change::NotificationHiding(NotificationHidingMode::WithWindows),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(config.apps[0].hide_notifications);
        assert!(!config.apps[0].mute_notifications);
        apply(
            &mut config,
            "app",
            &Change::NotificationHiding(NotificationHidingMode::Always),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(!config.apps[0].hide_notifications);
        assert!(config.apps[0].mute_notifications);
        apply(
            &mut config,
            "app",
            &Change::NotificationHiding(NotificationHidingMode::Off),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(!config.apps[0].hide_notifications);
        assert!(!config.apps[0].mute_notifications);
        assert!(
            apply(
                &mut config,
                "other",
                &Change::NotificationHiding(NotificationHidingMode::WithWindows),
                |_| unreachable!()
            )
            .is_err()
        );
        let first = paths().pop().unwrap();
        let second = first.with_file_name("launch");
        fs::write(&second, "x").unwrap();
        apply(
            &mut config,
            "app",
            &Change::Paths(vec![first.clone(), second.clone()]),
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(config.apps[0].paths, vec![first, second]);
        apply(
            &mut config,
            "",
            &Change::ClearOnLock(false),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(!config.global.clear_on_screen_lock);
        apply(
            &mut config,
            "",
            &Change::ClearClipboardOnLock(true),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(config.global.clear_clipboard_on_lock);
        apply(
            &mut config,
            "",
            &Change::DisableRecentFiles(true),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(config.global.disable_recent_files);
        apply(
            &mut config,
            "",
            &Change::PromptTimeout(45),
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(config.global.prompt_timeout_seconds, 45);
        // Options for an app that is not protected are refused.
        assert!(apply(&mut config, "other", &Change::Grace(5), |_| unreachable!()).is_err());
        assert!(
            apply(
                &mut config,
                "app",
                &Change::Paths(vec!["relative".into()]),
                |_| unreachable!()
            )
            .is_err()
        );
        // The last path cannot be removed: that is what unprotecting is for.
        assert!(
            apply(
                &mut config,
                "app",
                &Change::Paths(Vec::new()),
                |_| unreachable!()
            )
            .is_err()
        );
        assert_eq!(config.apps[0].paths.len(), 2);
    }

    #[test]
    fn disabling_notification_hiding_for_all_apps_preserves_their_policy() {
        let mut config = sample();
        config.apps[0].hide_notifications = true;
        config.apps[0].mute_notifications = true;
        let mut other = config.apps[0].clone();
        other.id = "other".into();
        other.relock_after_unfocus_seconds = 5;
        other.hide_notifications = false;
        other.mute_notifications = true;
        config.apps.push(other);
        let mut expected = config.clone();
        for entry in &mut expected.apps {
            entry.hide_notifications = false;
            entry.mute_notifications = false;
        }
        apply(
            &mut config,
            "",
            &Change::DisableNotificationHiding,
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(config.to_toml().unwrap(), expected.to_toml().unwrap());
    }

    #[test]
    fn notification_flags_reach_the_policy() {
        let (dir, name, uid) = config_dir("notification-flags");
        let mut files = Vec::new();
        for id in ["windows", "always", "both"] {
            let bin = dir.join(id);
            fs::write(&bin, "x").unwrap();
            files.push(bin);
        }
        fs::write(
            dir.join(format!("{name}.toml")),
            format!(
                "[[apps]]\nid = \"windows\"\npaths = [\"{}\"]\nhide_notifications = true\n\
                 [[apps]]\nid = \"always\"\npaths = [\"{}\"]\nmute_notifications = true\n\
                 [[apps]]\nid = \"both\"\npaths = [\"{}\"]\nhide_notifications = true\nmute_notifications = true\n",
                files[0].display(),
                files[1].display(),
                files[2].display()
            ),
        )
        .unwrap();
        let (policy, failed) = load_with(
            &FakeMarker::new(false),
            &dir,
            &Policy::default(),
            &mut Marks::new(),
            permissive,
        );
        assert!(!failed.any());
        let apps = &policy.users[&uid].apps;
        let find = |id: &str| apps.iter().find(|app| app.id == id).unwrap();
        assert!(find("windows").hide_notifications);
        assert!(!find("windows").mute_notifications);
        assert!(!find("always").hide_notifications);
        assert!(find("always").mute_notifications);
        assert!(find("both").hide_notifications);
        assert!(find("both").mute_notifications);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn out_of_range_values_are_refused() {
        let mut config = sample();
        let before = config.clone();
        for change in [
            Change::Grace(MAX_GRACE + 1),
            Change::Grace(u64::MAX),
            Change::PromptTimeout(0),
            Change::PromptTimeout(MAX_PROMPT_TIMEOUT + 1),
        ] {
            assert!(
                apply(&mut config, "", &change, |_| unreachable!()).is_err(),
                "{change:?}"
            );
        }
        assert!(
            apply(
                &mut config,
                "app",
                &Change::Grace(u64::MAX),
                |_| unreachable!()
            )
            .is_err()
        );
        assert_eq!(config, before);
        let many: Vec<PathBuf> = (0..=MAX_PROTECTED_PATHS)
            .map(|i| PathBuf::from(format!("/usr/bin/app{i}")))
            .collect();
        assert!(check_range(&Change::Paths(many)).is_err());
        apply(
            &mut config,
            "",
            &Change::Grace(MAX_GRACE),
            |_| unreachable!(),
        )
        .unwrap();
        apply(
            &mut config,
            "",
            &Change::PromptTimeout(MIN_PROMPT_TIMEOUT),
            |_| unreachable!(),
        )
        .unwrap();
    }

    #[test]
    fn a_written_config_reads_back() {
        let dir = std::env::temp_dir().join(format!("shisad-write-ok-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        write_user_with(&dir, "u", &sample(), permissive).unwrap();
        let text = fs::read_to_string(dir.join("u.toml")).unwrap();
        assert_eq!(UserConfig::parse(&text).unwrap(), sample());
        assert!(!dir.join(".u.toml.new").exists());
        assert_eq!(
            fs::metadata(dir.join("u.toml")).unwrap().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_oversized_write_preserves_the_readable_policy() {
        let (dir, name, _) = config_dir("oversized-write");
        let original = sample();
        write_user_with(&dir, &name, &original, permissive).unwrap();
        let mut large = original.clone();
        large.apps[0].paths = vec![PathBuf::from(format!(
            "/{}",
            "x".repeat(MAX_CONFIG_SIZE as usize)
        ))];
        let result = write_user_with(&dir, &name, &large, permissive);
        let saved = read_config_with(&dir.join(format!("{name}.toml")), permissive);
        fs::remove_dir_all(dir).unwrap();
        assert!(result.is_err());
        assert_eq!(UserConfig::parse(&saved.unwrap()).unwrap(), original);
    }

    #[test]
    fn a_failed_write_leaves_no_temp_file() {
        let dir = std::env::temp_dir().join(format!("shisad-write-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // A directory where the config file should be makes the rename fail.
        fs::create_dir_all(dir.join("u.toml")).unwrap();
        assert!(write_user_with(&dir, "u", &sample(), permissive).is_err());
        assert!(!dir.join(".u.toml.new").exists(), "temp file left behind");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_name_that_escapes_the_config_directory_is_refused() {
        let root = std::env::temp_dir().join(format!("shisad-name-{}", std::process::id()));
        let dir = root.join("config");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&dir).unwrap();
        for name in ["", ".", "..", "../escape", "a/b", "with\0nul"] {
            assert!(config_file_name(name).is_err(), "{name:?}");
            assert!(read_user(&dir, name).is_err(), "{name:?}");
            assert!(write_user(&dir, name, &sample()).is_err(), "{name:?}");
        }
        assert_eq!(config_file_name("alice").unwrap(), "alice.toml");
        assert!(!root.join("escape.toml").exists());
        assert!(!dir.join("a").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn changes_round_trip_through_the_file_format() {
        let mut config = sample();
        apply(
            &mut config,
            "app",
            &Change::Autostart(true),
            |_| unreachable!(),
        )
        .unwrap();
        let text = config.to_toml().unwrap();
        assert_eq!(UserConfig::parse(&text).unwrap(), config);
    }

    struct FakeMarker {
        fail: bool,
    }

    impl FakeMarker {
        fn new(fail: bool) -> Self {
            Self { fail }
        }
    }

    impl Marker for FakeMarker {
        fn mark(&self, path: &Path) -> io::Result<FileId> {
            if self.fail {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "test marker refuses",
                ));
            }
            let meta = fs::metadata(path)?;
            Ok(FileId {
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }

        fn unmark(&self, _path: &Path, _id: FileId) -> io::Result<bool> {
            Ok(true)
        }
    }

    /// Tests own the config they write, which the production owner check
    /// rejects. Fail-closed tests therefore inject this check and leave the
    /// real one to `a_directory_not_owned_by_root_keeps_the_previous_policy`.
    fn permissive(_: &Path, _: &fs::Metadata) -> io::Result<()> {
        Ok(())
    }

    fn inode(path: &Path) -> FileId {
        let meta = fs::metadata(path).unwrap();
        FileId {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }

    fn config_dir(tag: &str) -> (PathBuf, String, u32) {
        let dir = std::env::temp_dir().join(format!("shisad-load-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let uid = unsafe { libc::getuid() };
        let name = shisa_core::users::name(uid).expect("own user");
        (dir, name, uid)
    }

    fn write_config(dir: &Path, name: &str, bin: &Path) {
        fs::write(
            dir.join(format!("{name}.toml")),
            format!("[[apps]]\nid = \"app\"\npaths = [\"{}\"]\n", bin.display()),
        )
        .unwrap();
    }

    #[test]
    fn a_load_tightens_an_existing_config_directory() {
        let (dir, name, _) = config_dir("tighten");
        let bin = dir.join("bin");
        fs::write(&bin, "x").unwrap();
        write_config(&dir, &name, &bin);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = load_with(
            &FakeMarker::new(false),
            &dir,
            &Policy::default(),
            &mut Marks::new(),
            permissive,
        );
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_config_keeps_the_previous_policy() {
        let (dir, name, uid) = config_dir("broken");
        let bin = dir.join("bin");
        fs::write(&bin, "x").unwrap();
        write_config(&dir, &name, &bin);
        let marker = FakeMarker::new(false);
        let mut marks = Marks::new();
        let (first, first_failed) =
            load_with(&marker, &dir, &Policy::default(), &mut marks, permissive);
        assert!(!first_failed.any());
        let before = &first.users[&uid];
        assert_eq!(before.apps[0].files, vec![inode(&bin)]);

        fs::write(dir.join(format!("{name}.toml")), "this is not toml").unwrap();
        let (second, second_failed) = load_with(&marker, &dir, &first, &mut marks, permissive);
        assert!(second_failed.any());
        assert!(
            second.users.contains_key(&uid),
            "a broken config dropped the previous policy"
        );
        let after = &second.users[&uid];
        assert_eq!(after.apps[0].id, "app");
        assert_eq!(after.apps[0].files, before.apps[0].files);
        assert_eq!(after.apps[0].effective, before.apps[0].effective);
        // The old inode stays marked, which is what keeps the app protected
        // until the config is fixed.
        let keep: HashSet<FileId> = second
            .users
            .values()
            .flat_map(|user| user.apps.iter().flat_map(|app| app.files.iter().copied()))
            .collect();
        drop_stale_marks(&marker, &mut marks, &keep);
        assert!(marks.contains_key(&inode(&bin)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_config_re_marks_a_replaced_path() {
        let (dir, name, uid) = config_dir("broken-replaced");
        let bin = dir.join("bin");
        fs::write(&bin, "one").unwrap();
        write_config(&dir, &name, &bin);
        let marker = FakeMarker::new(false);
        let mut marks = Marks::new();
        let (first, _) = load_with(&marker, &dir, &Policy::default(), &mut marks, permissive);
        let old = inode(&bin);
        assert_eq!(first.users[&uid].apps[0].files, vec![old]);

        // A package upgrade replaces the executable, then the user's config
        // becomes unreadable. The last good policy must mark the new inode.
        fs::write(dir.join("bin.new"), "two").unwrap();
        fs::rename(dir.join("bin.new"), &bin).unwrap();
        fs::write(dir.join(format!("{name}.toml")), "this is not toml").unwrap();
        let (second, failed) = load_with(&marker, &dir, &first, &mut marks, permissive);
        assert!(failed.any());
        let app = &second.users[&uid].apps[0];
        let new = inode(&bin);
        assert_ne!(old, new);
        assert_eq!(app.paths, vec![bin.clone()]);
        assert_eq!(app.effective, vec![bin.clone()]);
        assert_eq!(app.files, vec![new]);
        let keep: HashSet<FileId> = second
            .users
            .values()
            .flat_map(|user| user.apps.iter().flat_map(|app| app.files.iter().copied()))
            .collect();
        drop_stale_marks(&marker, &mut marks, &keep);
        assert!(!marks.contains_key(&old));
        assert!(marks.contains_key(&new));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_remark_keeps_the_existing_mark_for_the_same_inode() {
        let (dir, name, uid) = config_dir("remark-failure");
        let bin = dir.join("bin");
        fs::write(&bin, "one").unwrap();
        write_config(&dir, &name, &bin);
        let mut marks = Marks::new();
        let (first, _) = load_with(
            &FakeMarker::new(false),
            &dir,
            &Policy::default(),
            &mut marks,
            permissive,
        );
        fs::write(dir.join(format!("{name}.toml")), "this is not toml").unwrap();
        let (second, failed) =
            load_with(&FakeMarker::new(true), &dir, &first, &mut marks, permissive);
        assert!(failed.any());
        assert_eq!(second.users[&uid].apps[0].effective, vec![bin.clone()]);
        assert_eq!(second.users[&uid].apps[0].files, vec![inode(&bin)]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_config_keeps_the_previous_policy() {
        let (dir, name, uid) = config_dir("unreadable");
        let bin = dir.join("bin");
        fs::write(&bin, "x").unwrap();
        write_config(&dir, &name, &bin);
        let marker = FakeMarker::new(false);
        let (first, _) = load_with(
            &marker,
            &dir,
            &Policy::default(),
            &mut Marks::new(),
            permissive,
        );

        // A directory where the config file should be cannot be read as a
        // regular file, the same as a file whose permissions deny it.
        let path = dir.join(format!("{name}.toml"));
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let (second, second_failed) =
            load_with(&marker, &dir, &first, &mut Marks::new(), permissive);
        assert!(second_failed.any());
        assert!(
            second.users.contains_key(&uid),
            "an unreadable config dropped the previous policy"
        );
        assert_eq!(second.users[&uid].apps[0].id, "app");
        assert_eq!(
            second.users[&uid].apps[0].files,
            first.users[&uid].apps[0].files
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_config_directory_that_cannot_be_read_keeps_the_previous_policy() {
        let (dir, name, uid) = config_dir("missing-dir");
        let bin = dir.join("bin");
        fs::write(&bin, "x").unwrap();
        write_config(&dir, &name, &bin);
        let marker = FakeMarker::new(false);
        let (first, _) = load_with(
            &marker,
            &dir,
            &Policy::default(),
            &mut Marks::new(),
            permissive,
        );

        let gone = dir.join("gone");
        let (second, second_failed) =
            load_with(&marker, &gone, &first, &mut Marks::new(), permissive);
        assert!(second_failed.any());
        assert!(
            second.users.contains_key(&uid),
            "an unreadable directory dropped the previous policy"
        );
        assert_eq!(second.users[&uid].apps[0].id, "app");
        assert_eq!(
            second.users[&uid].apps[0].files,
            first.users[&uid].apps[0].files
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_directory_not_owned_by_root_keeps_the_previous_policy() {
        // As root every temp directory passes the check, so the test would be
        // vacuous.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let (dir, name, uid) = config_dir("owner");
        let bin = dir.join("bin");
        fs::write(&bin, "x").unwrap();
        write_config(&dir, &name, &bin);
        let marker = FakeMarker::new(false);
        let (first, _) = load_with(
            &marker,
            &dir,
            &Policy::default(),
            &mut Marks::new(),
            permissive,
        );
        // The real check runs here, and a temp directory belongs to the user.
        let (second, second_failed) = load(&marker, &dir, &first, &mut Marks::new());
        assert!(second_failed.any());
        assert!(
            second.users.contains_key(&uid),
            "a config directory owned by the user dropped the previous policy"
        );
        assert_eq!(
            second.users[&uid].apps[0].files,
            first.users[&uid].apps[0].files
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_config_file_not_owned_by_root_is_refused() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let (dir, name, _) = config_dir("file-owner");
        let path = dir.join(format!("{name}.toml"));
        fs::write(&path, "").unwrap();
        let err = read_config_with(&path, check_owner).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_name_that_cannot_be_resolved_keeps_the_previous_policy() {
        let (dir, _, _) = config_dir("unknown-user");
        let name = "shisa-test-missing-user";
        let bin = dir.join("bin");
        fs::write(&bin, "x").unwrap();
        // A missing account still retains the last policy associated with its name.
        fs::write(dir.join(format!("{name}.toml")), "").unwrap();
        let previous = UserPolicy {
            name: name.into(),
            prompt_timeout: Duration::from_secs(60),
            global_grace: Grace::Timed(Duration::from_secs(300)),
            unlock_all_on_auth: false,
            clear_on_lock: true,
            clear_clipboard_on_lock: false,
            disable_recent_files: false,
            apps: vec![AppPolicy {
                id: "app".into(),
                grace: Grace::Timed(Duration::from_secs(300)),
                autostart: false,
                relock: Duration::ZERO,
                hide_notifications: false,
                mute_notifications: false,
                paths: vec![bin.clone()],
                effective: vec![bin.clone()],
                files: vec![inode(&bin)],
            }],
        };
        let uid = 4242;
        let old = Policy {
            users: HashMap::from([(uid, previous)]),
        };
        let marker = FakeMarker::new(false);
        let (policy, failed) = load_with(&marker, &dir, &old, &mut Marks::new(), permissive);
        assert!(failed.any());
        assert!(
            policy.users.contains_key(&uid),
            "an unresolvable account dropped the previous policy"
        );
        assert_eq!(policy.users[&uid].apps[0].id, "app");
        assert_eq!(policy.users[&uid].apps[0].files, vec![inode(&bin)]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_config_file_means_no_configuration() {
        let (dir, name, uid) = config_dir("no-file");
        let bin = dir.join("bin");
        fs::write(&bin, "x").unwrap();
        write_config(&dir, &name, &bin);
        let marker = FakeMarker::new(false);
        let (first, _) = load_with(
            &marker,
            &dir,
            &Policy::default(),
            &mut Marks::new(),
            permissive,
        );
        assert!(first.users.contains_key(&uid));
        fs::remove_file(dir.join(format!("{name}.toml"))).unwrap();
        // Unlike a read or parse error, an absent file is a user who has no
        // configuration, so the previous entry is not kept.
        let (second, second_failed) =
            load_with(&marker, &dir, &first, &mut Marks::new(), permissive);
        assert!(!second_failed.any());
        assert!(!second.users.contains_key(&uid));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_mark_keeps_the_app_listed_but_unmarked() {
        let (dir, name, uid) = config_dir("mark-fail");
        let bin = dir.join("bin");
        fs::write(&bin, "x").unwrap();
        write_config(&dir, &name, &bin);
        let (policy, failed) = load_with(
            &FakeMarker::new(true),
            &dir,
            &Policy::default(),
            &mut Marks::new(),
            permissive,
        );
        // The configuration itself read, so only the mark failure is reported.
        assert!(!failed.any());
        let app = &policy.users[&uid].apps[0];
        // Settings must still show the path, while `effective` says nothing
        // is watched.
        assert_eq!(app.paths, vec![bin]);
        assert!(app.files.is_empty());
        assert!(app.effective.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
