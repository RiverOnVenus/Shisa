//! Environment discovery and safe desktop-file reading on behalf of an account.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::i18n::Language;

use super::flatpak::SYSTEM_FLATPAK;

/// Desktop files and Flatpak metadata are small. Anything larger is not one.
const MAX_FILE_SIZE: u64 = 1 << 20;

/// Where desktop files, executables and Flatpak deployments are looked up.
#[derive(Debug, Clone)]
pub struct Env {
    /// XDG data directories, in search order.
    pub data_dirs: Vec<PathBuf>,
    /// Directory list used to resolve a bare command name.
    pub path: Vec<PathBuf>,
    /// Flatpak installation roots, each containing `app/<id>/current/active`.
    pub flatpak_roots: Vec<PathBuf>,
    /// Portable configuration roots, each containing `<id>/config.toml`, in
    /// lookup order. The last one is the system installation, whose `bin`
    /// directory Portable lays over `/usr/bin` for an app that enables
    /// `exec.overlay`.
    pub portable_roots: Vec<PathBuf>,
    /// Set when another process reads on behalf of this account: its uid and
    /// home directory. Files outside the system directories must then belong
    /// to the account.
    pub owner: Option<(u32, PathBuf)>,
    /// The account's XDG config directory, for the interface language.
    pub config_home: PathBuf,
    /// Locale for `Name[locale]` keys and the interface, from `LC_ALL`,
    /// `LC_MESSAGES` or `LANG`.
    pub locale: Option<String>,
}

impl Env {
    pub fn current() -> Self {
        // The XDG defaults hang off the home directory. A relative or empty
        // HOME would make every lookup resolve against the process's working
        // directory, so it counts as unset, like the other XDG variables
        // below.
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_default();
        // The XDG spec says an empty value means unset, and a relative data
        // directory is invalid and ignored.
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"));
        let data_dirs = std::env::var_os("XDG_DATA_DIRS")
            .filter(|v| !v.is_empty())
            .and_then(|v| v.into_string().ok())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        let path = std::env::var_os("PATH")
            .and_then(|v| v.into_string().ok())
            .unwrap_or_default();
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let locale = std::env::var("LC_ALL")
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var("LC_MESSAGES").ok().filter(|v| !v.is_empty()))
            .or_else(|| std::env::var("LANG").ok().filter(|v| !v.is_empty()));
        let mut env = Env::from_dirs(data_home, &data_dirs, &path, config_home);
        env.locale = locale;
        env
    }

    /// The environment of an account, for work shisad does on its behalf.
    /// The session's XDG directories, PATH and locale come from the user's
    /// systemd manager, which is where Plasma puts them. Without that, the
    /// standard directories are used.
    pub fn for_user(uid: u32) -> Option<Self> {
        let home = crate::users::home(uid)?;
        let vars = session_env(uid);
        let data_home = vars
            .get("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"));
        let data_dirs = vars
            .get("XDG_DATA_DIRS")
            .filter(|v| !v.is_empty())
            .map(String::as_str)
            .unwrap_or("/usr/local/share:/usr/share");
        let path = vars
            .get("PATH")
            .filter(|v| !v.is_empty())
            .map(String::as_str)
            .unwrap_or("/usr/local/bin:/usr/bin:/bin");
        let config_home = vars
            .get("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let mut env = Env::from_dirs(data_home, data_dirs, path, config_home);
        env.locale = vars
            .get("LC_ALL")
            .filter(|v| !v.is_empty())
            .or_else(|| vars.get("LC_MESSAGES").filter(|v| !v.is_empty()))
            .or_else(|| vars.get("LANG").filter(|v| !v.is_empty()))
            .cloned();
        env.owner = Some((uid, home));
        Some(env)
    }

    /// The interface language for the account this environment belongs to.
    pub fn language(&self) -> Language {
        crate::i18n::for_account_as(
            &self.config_home,
            self.locale.as_deref(),
            self.owner.as_ref().map(|(uid, _)| *uid),
        )
    }

    /// Read a desktop file or Flatpak metadata file as text.
    ///
    /// shisad calls this as root for files the account controls, so it only
    /// accepts a regular file of limited size, opened without blocking (a
    /// FIFO in the applications directory must not stall the caller). A file
    /// outside the system directories has to be owned by the account: a link
    /// there may point anywhere, and root must not read on the account's
    /// behalf what the account could not read itself.
    pub(super) fn read(&self, path: &Path) -> io::Result<String> {
        let text = crate::files::read_small_text(path, MAX_FILE_SIZE, |file, meta| {
            if let Some((uid, _home)) = &self.owner {
                // The raw path says little: a link in a system directory can
                // point anywhere, and a link anywhere can point into one. The
                // descriptor is what root will read, so judge the path of the
                // opened object. If that path cannot be read, fall back to the
                // owner check instead of trusting the raw path.
                let resolved = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok();
                if !may_read_as_owner(*uid, meta.uid(), resolved.as_deref()) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "not owned by the account",
                    ));
                }
            }
            Ok(())
        })?;
        // A NUL cannot travel in a D-Bus string, and a file with one is not a
        // desktop file the daemon should trust.
        if text.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "contains a NUL byte",
            ));
        }
        Ok(text)
    }

    pub(super) fn from_dirs(
        data_home: PathBuf,
        data_dirs: &str,
        path: &str,
        config_home: PathBuf,
    ) -> Self {
        // A relative value resolves against the process's working directory.
        // It is dropped here the same way a relative XDG_DATA_DIRS entry is.
        let mut dirs = Vec::new();
        let mut flatpak_roots = Vec::new();
        if data_home.is_absolute() {
            flatpak_roots.push(data_home.join("flatpak"));
            dirs.push(data_home);
        }
        flatpak_roots.push(PathBuf::from(SYSTEM_FLATPAK));
        for dir in data_dirs
            .split(':')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            // Relative entries are invalid per the XDG spec.
            .filter(|p| p.is_absolute())
        {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        // Flatpak puts the desktop files of installed apps into exports/share.
        // A session's XDG_DATA_DIRS usually lists these already; the duplicate
        // is dropped.
        for root in &flatpak_roots {
            let dir = root.join("exports/share");
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        // Portable checks the user configuration before the system one, and
        // the last root stays the system installation that the private `bin`
        // layer is read from. A relative config directory contributes no
        // user root.
        let portable_roots = if config_home.is_absolute() {
            vec![
                config_home.join("portable/info"),
                PathBuf::from("/usr/lib/portable/info"),
            ]
        } else {
            vec![PathBuf::from("/usr/lib/portable/info")]
        };
        Env {
            data_dirs: dirs,
            path: path
                .split(':')
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .collect(),
            flatpak_roots,
            portable_roots,
            owner: None,
            config_home,
            locale: None,
        }
    }
}

/// System desktop and Flatpak directories are root's. A file read on an
/// account's behalf may come from them. Any other path must belong to the
/// account, so a user-controlled directory cannot make root read another
/// account's file.
pub(super) fn system_path(path: &Path) -> bool {
    const ROOTS: &[&str] = &["/usr", "/opt", "/var/lib/flatpak"];
    ROOTS.iter().any(|root| path.starts_with(*root))
}

/// Whether root may read this opened object for `owner_uid`. `resolved` is
/// the path behind the descriptor. The exception for system directories
/// applies to root-owned files. Anything else must belong to the account.
pub(super) fn may_read_as_owner(owner_uid: u32, meta_uid: u32, resolved: Option<&Path>) -> bool {
    meta_uid == owner_uid || (meta_uid == 0 && resolved.is_some_and(system_path))
}

/// The environment of the user's systemd manager, which carries the session's
/// XDG directories, PATH and locale. Only the process in the account's
/// `user@<uid>.service/init.scope` whose real uid is the account is accepted.
/// The daemon itself has none of them.
pub(super) fn session_env(uid: u32) -> HashMap<String, String> {
    session_env_cgroup(uid)
        .or_else(|| session_env_proc(uid))
        .unwrap_or_default()
}

/// The manager PID from the account's cgroup, which avoids reading every
/// `/proc/<pid>` entry. The process still has to pass the same checks as the
/// scan.
pub(super) fn session_env_cgroup(uid: u32) -> Option<HashMap<String, String>> {
    let path = format!(
        "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/init.scope/cgroup.procs"
    );
    let text = fs::read_to_string(path).ok()?;
    for pid in text
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
    {
        if let Some(vars) = manager_env(uid, &Path::new("/proc").join(pid.to_string())) {
            return Some(vars);
        }
    }
    None
}

pub(super) fn session_env_proc(uid: u32) -> Option<HashMap<String, String>> {
    let entries = fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
            .is_none()
        {
            continue;
        }
        if let Some(vars) = manager_env(uid, &entry.path()) {
            return Some(vars);
        }
    }
    None
}

fn manager_env(uid: u32, dir: &Path) -> Option<HashMap<String, String>> {
    let comm = fs::read_to_string(dir.join("comm")).ok()?;
    if comm.trim() != "systemd" {
        return None;
    }
    let manager = format!("/user.slice/user-{uid}.slice/user@{uid}.service/init.scope");
    let cgroup = fs::read_to_string(dir.join("cgroup")).ok()?;
    let path = cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    if path.trim_end() != manager {
        return None;
    }
    let status = fs::read_to_string(dir.join("status")).ok()?;
    let real_uid = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|line| line.split_ascii_whitespace().next())
        .and_then(|value| value.parse::<u32>().ok());
    if real_uid != Some(uid) {
        return None;
    }
    let environ = fs::read(dir.join("environ")).ok()?;
    Some(parse_environ(&environ))
}

pub(super) fn parse_environ(environ: &[u8]) -> HashMap<String, String> {
    let mut vars = HashMap::new();
    for pair in environ.split(|b| *b == 0) {
        let Some(eq) = pair.iter().position(|b| *b == b'=') else {
            continue;
        };
        let key = String::from_utf8_lossy(&pair[..eq]).into_owned();
        let value = String::from_utf8_lossy(&pair[eq + 1..]).into_owned();
        vars.insert(key, value);
    }
    vars
}
