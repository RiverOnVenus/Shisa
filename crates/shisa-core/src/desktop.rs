//! Desktop file lookup and protected path resolution (docs/subsystems/launch-gate.md).
//!
//! The settings UI and `shisa protect` both go through this. Everything here
//! is read-only and works on injected directories, so the tests do not need
//! the real /usr/share.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::i18n::Language;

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

/// Desktop files and Flatpak metadata are small. Anything larger is not one.
const MAX_FILE_SIZE: u64 = 1 << 20;
/// Bounds for one scan, so a user cannot make the daemon walk or read
/// without limit through their own applications directories.
const MAX_ENTRIES: usize = 8192;
const MAX_SCAN_BYTES: usize = 8 << 20;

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
    fn read(&self, path: &Path) -> io::Result<String> {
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

    fn from_dirs(data_home: PathBuf, data_dirs: &str, path: &str, config_home: PathBuf) -> Self {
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
fn system_path(path: &Path) -> bool {
    const ROOTS: &[&str] = &["/usr", "/opt", "/var/lib/flatpak"];
    ROOTS.iter().any(|root| path.starts_with(*root))
}

/// Whether root may read this opened object for `owner_uid`. `resolved` is
/// the path behind the descriptor. The exception for system directories
/// applies to root-owned files. Anything else must belong to the account.
fn may_read_as_owner(owner_uid: u32, meta_uid: u32, resolved: Option<&Path>) -> bool {
    meta_uid == owner_uid || (meta_uid == 0 && resolved.is_some_and(system_path))
}

/// The environment of the user's systemd manager, which carries the session's
/// XDG directories, PATH and locale. Only the process in the account's
/// `user@<uid>.service/init.scope` whose real uid is the account is accepted.
/// The daemon itself has none of them.
fn session_env(uid: u32) -> HashMap<String, String> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return HashMap::new();
    };
    let manager = format!("/user.slice/user-{uid}.slice/user@{uid}.service/init.scope");
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
            .is_none()
        {
            continue;
        }
        let dir = entry.path();
        let Ok(comm) = fs::read_to_string(dir.join("comm")) else {
            continue;
        };
        if comm.trim() != "systemd" {
            continue;
        }
        let Ok(cgroup) = fs::read_to_string(dir.join("cgroup")) else {
            continue;
        };
        let Some(path) = cgroup.lines().find_map(|line| line.strip_prefix("0::")) else {
            continue;
        };
        if path.trim_end() != manager {
            continue;
        }
        let Ok(status) = fs::read_to_string(dir.join("status")) else {
            continue;
        };
        let real_uid = status
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))
            .and_then(|line| line.split_ascii_whitespace().next())
            .and_then(|value| value.parse::<u32>().ok());
        if real_uid != Some(uid) {
            continue;
        }
        let Ok(environ) = fs::read(dir.join("environ")) else {
            continue;
        };
        let mut vars = HashMap::new();
        for pair in environ.split(|b| *b == 0) {
            let Some(eq) = pair.iter().position(|b| *b == b'=') else {
                continue;
            };
            let key = String::from_utf8_lossy(&pair[..eq]).into_owned();
            let value = String::from_utf8_lossy(&pair[eq + 1..]).into_owned();
            vars.insert(key, value);
        }
        return vars;
    }
    HashMap::new()
}

/// One row of the settings application list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub id: String,
    pub name: String,
    /// Icon theme name for the row.
    pub icon: String,
}

/// What the resolution found, ready to be shown in the settings window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub desktop_file: PathBuf,
    pub name: String,
    /// Files to mark, canonical and deduplicated by inode.
    pub paths: Vec<PathBuf>,
    /// Caveats the settings window has to show (docs/subsystems/launch-gate.md).
    pub notes: Vec<Note>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// The binary is used by other applications too, so marking it would lock
    /// them as well. Only the wrapper script is protected.
    SharedRuntime(PathBuf),
    /// The Flatpak entry binary could not be found.
    FlatpakEntryMissing(String),
    /// The Flatpak launcher selects another installation, deployment, branch,
    /// architecture, or command than the default entry the resolver reads.
    FlatpakEntryUnconfirmed(String),
    /// Portable's configuration or the target it names could not be resolved.
    PortableEntryMissing(String),
    /// The command could not be found at all.
    CommandNotFound(String),
}

impl Note {
    /// The caveat in the interface language. shisad formats these for the
    /// caller because the settings window and the CLI show them as text.
    pub fn message(&self, language: Language) -> String {
        match (self, language) {
            (Note::SharedRuntime(p), Language::ZhCn) => format!(
                "{} 被多个应用共用，不标记。直接调用运行时不经过包装脚本，覆盖不到。",
                p.display()
            ),
            (Note::SharedRuntime(p), Language::En) => format!(
                "{} is shared with other applications, so it is not marked. Calling the runtime directly bypasses the wrapper script and is not covered.",
                p.display()
            ),
            (Note::FlatpakEntryMissing(id), Language::ZhCn) => {
                format!("{id} 的入口二进制没找到，覆盖不到。请手工配置实际路径。")
            }
            (Note::FlatpakEntryMissing(id), Language::En) => format!(
                "The entry binary for {id} was not found, so it is not covered. Add the actual path manually."
            ),
            (Note::FlatpakEntryUnconfirmed(id), Language::ZhCn) => format!(
                "{id} 的启动参数选择了非默认的安装、分支或命令，自动标记的入口可能不是实际运行的二进制。请手工配置实际路径。"
            ),
            (Note::FlatpakEntryUnconfirmed(id), Language::En) => format!(
                "The launcher for {id} selects a non-default installation, branch, or command, so the marked entry may not be the binary that runs. Add the actual path manually."
            ),
            (Note::PortableEntryMissing(id), Language::ZhCn) => {
                format!("{id} 的 Portable 配置或目标解析不到，覆盖不到。")
            }
            (Note::PortableEntryMissing(id), Language::En) => format!(
                "The Portable configuration or target for {id} could not be resolved, so it is not covered."
            ),
            (Note::CommandNotFound(c), Language::ZhCn) => {
                format!("找不到命令 {c}，覆盖不到。")
            }
            (Note::CommandNotFound(c), Language::En) => {
                format!("The command {c} was not found, so it is not covered.")
            }
        }
    }
}

#[derive(Debug)]
pub enum Error {
    NotFound,
    Io(io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotFound => f.write_str("desktop file not found"),
            Error::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

/// Every installed application, sorted by name. The first desktop file for an
/// id wins, in data directory order.
pub fn installed(env: &Env) -> Vec<InstalledApp> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut bytes = 0usize;
    for (id, path) in all_desktop_files(env) {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Ok(text) = env.read(&path) else { continue };
        bytes += text.len();
        if bytes > MAX_SCAN_BYTES {
            break;
        }
        if !is_application(&text) {
            continue;
        }
        out.push(InstalledApp {
            name: desktop_name(&text, env.locale.as_deref()),
            icon: desktop_icon(&text),
            id,
        });
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// The name to show for one app, or the id when its desktop file is missing
/// or hidden. Used for the authentication dialog.
pub fn display_name(app_id: &str, env: &Env) -> String {
    for (id, path) in all_desktop_files(env) {
        if id != app_id {
            continue;
        }
        let Ok(text) = env.read(&path) else { break };
        // The first file for an id wins, as in `installed`.
        if is_hidden(&text) {
            break;
        }
        let name = desktop_name(&text, env.locale.as_deref());
        return if name.is_empty() {
            app_id.to_string()
        } else {
            name
        };
    }
    app_id.to_string()
}

/// Window identifiers KWin can report for the given apps, mapped to the app
/// id. KWin reports a Wayland window's own `app_id` (or an X11 window's
/// `WM_CLASS`), which is not always the desktop file id. `StartupWMClass` is
/// the desktop entry's declared mapping for that case. Portable 20.2 on KWin
/// 6.8.3 already reported the full desktop id, so this is a fallback for
/// versions that report a shorter name.
///
/// The first desktop file for an id wins, as in [`installed`]. An identifier
/// that is another installed app's id, or that two apps claim as
/// `StartupWMClass`, is dropped instead of hiding one app's windows under the
/// other's lock, even when only one of them is protected. A scan that stops
/// at the entry or byte budget returns no aliases: a partial table cannot
/// tell which identifiers are ambiguous.
pub fn window_aliases(app_ids: &[String], env: &Env) -> Vec<(String, String)> {
    window_aliases_with(app_ids, env, MAX_ENTRIES)
}

/// The same table with an explicit entry budget. Tests use a small budget to
/// exercise the rule that a partial scan publishes no aliases.
fn window_aliases_with(app_ids: &[String], env: &Env, limit: usize) -> Vec<(String, String)> {
    if app_ids.is_empty() {
        return Vec::new();
    }
    let (files, complete) = all_desktop_files_with(env, limit);
    if !complete {
        return Vec::new();
    }
    let wanted: HashSet<&str> = app_ids.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    let mut desktop_ids: HashSet<String> = HashSet::new();
    let mut claims: HashMap<String, HashSet<String>> = HashMap::new();
    let mut bytes = 0usize;
    for (id, path) in files {
        if !seen.insert(id.clone()) {
            continue;
        }
        // A window can report any desktop id as its class, including one
        // whose file is hidden or unreadable. Collected before the read so a
        // truncated or unreadable entry still blocks an alias.
        desktop_ids.insert(id.clone());
        let Ok(text) = env.read(&path) else { continue };
        bytes += text.len();
        if bytes > MAX_SCAN_BYTES {
            return Vec::new();
        }
        if is_hidden(&text) {
            continue;
        }
        let Some(class) = startup_wm_class(&text) else {
            continue;
        };
        if class.is_empty() || class == id {
            continue;
        }
        claims.entry(class).or_default().insert(id);
    }
    let mut aliases = Vec::new();
    for (class, apps) in claims {
        if apps.len() != 1 || desktop_ids.contains(&class) {
            continue;
        }
        let Some(app) = apps.into_iter().next() else {
            continue;
        };
        if wanted.contains(app.as_str()) {
            aliases.push((class, app));
        }
    }
    aliases.sort();
    aliases
}

/// `StartupWMClass` from the main group.
fn startup_wm_class(text: &str) -> Option<String> {
    let mut group = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name.to_string();
            continue;
        }
        if group != "Desktop Entry" {
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "StartupWMClass"
        {
            return Some(decode_escapes(value.trim()));
        }
    }
    None
}

/// `Icon` from the main group.
fn desktop_icon(text: &str) -> String {
    let mut group = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name.to_string();
            continue;
        }
        if group != "Desktop Entry" {
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "Icon"
        {
            return decode_escapes(value.trim());
        }
    }
    String::new()
}

/// `Type` must be Application, or be absent with an Exec line present.
/// Entries marked NoDisplay or Hidden are not shown in menus, so the settings
/// list leaves them out too.
fn is_application(text: &str) -> bool {
    let mut group = String::new();
    let (mut kind, mut has_exec) = (None::<String>, false);
    let (mut no_display, mut hidden) = (false, false);
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name.to_string();
            continue;
        }
        if group != "Desktop Entry" {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            match key.trim() {
                "Type" => kind = Some(value.trim().to_string()),
                "Exec" => has_exec = true,
                "NoDisplay" => no_display = value.trim() == "true",
                "Hidden" => hidden = value.trim() == "true",
                _ => {}
            }
        }
    }
    kind.as_deref().map_or(has_exec, |k| k == "Application") && has_exec && !no_display && !hidden
}

/// One pass over the desktop files: where each id lives, which binaries
/// are shared runtimes, and the Portable targets the entries select. Building
/// it reads every desktop file and the Portable configs they name, so a
/// caller that resolves several apps in a row keeps it around.
pub struct Index {
    files: Vec<(String, PathBuf)>,
    shared: HashSet<Inode>,
    portable: PortableEntries,
}

impl Index {
    pub fn scan(env: &Env) -> Self {
        let files = all_desktop_files(env);
        let (shared, portable) = shared_commands(&files, env);
        Index {
            files,
            shared,
            portable,
        }
    }
}

/// Portable configs read during one scan, keyed by the value of
/// `PORTABLE_CONF`. `None` means the config or the target it names could not
/// be used. The byte budget keeps a user directory full of Portable entries
/// from making shisad read without bound.
#[derive(Debug, Default)]
struct PortableEntries {
    by_conf: HashMap<String, Option<PathBuf>>,
    bytes: usize,
}

impl PortableEntries {
    fn target(&self, conf: &str) -> Option<PathBuf> {
        self.by_conf.get(conf).cloned().flatten()
    }

    fn ensure(&mut self, conf: &str, env: &Env) {
        if self.by_conf.contains_key(conf) {
            return;
        }
        if self.bytes >= MAX_SCAN_BYTES {
            self.by_conf.insert(conf.to_string(), None);
            return;
        }
        let entry = read_portable_target(conf, env, &mut self.bytes);
        self.by_conf.insert(conf.to_string(), entry);
    }
}

/// Read the Portable configuration `conf` selects. `conf` is an app id looked
/// up in `portable_roots` or an absolute path to a config file. This mirrors
/// Portable's precedence.
fn read_portable_config(conf: &str, env: &Env) -> Option<String> {
    let path = Path::new(conf);
    if path.is_absolute() {
        return env.read(path).ok();
    }
    // A relative path is interpreted against Portable's working directory,
    // which the resolver does not know.
    if !single_component(conf) {
        return None;
    }
    for root in &env.portable_roots {
        match env.read(&root.join(conf).join("config.toml")) {
            Ok(text) => return Some(text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            // Portable selects the first config that exists and then fails if
            // it cannot parse it, instead of falling through.
            Err(_) => return None,
        }
    }
    None
}

/// Read the target Portable starts for `conf`.
fn read_portable_target(conf: &str, env: &Env, bytes: &mut usize) -> Option<PathBuf> {
    let text = read_portable_config(conf, env)?;
    *bytes += text.len();
    let id_hint = (!Path::new(conf).is_absolute()).then_some(conf);
    let PortableConfig { metadata, exec } = toml::from_str::<PortableConfig>(&text).ok()?;
    let app_id = metadata
        .as_ref()
        .and_then(|metadata| metadata.app_id.as_deref())
        .or(id_hint)?;
    let exec = exec?;
    let target = exec.target?;
    portable_target_file(&target, app_id, exec.overlay, env)
}

/// The Portable sandbox id whose controller serves `app_id` on the session
/// bus. None when the desktop entry does not invoke Portable or the selected
/// config cannot be read. A renamed desktop entry can select a config with a
/// different `metadata.appID`, so this is not always the desktop id.
pub fn portable_sandbox_id(app_id: &str, env: &Env) -> Option<String> {
    let (_, desktop) = all_desktop_files(env)
        .into_iter()
        .find(|(id, _)| id == app_id)?;
    let text = env.read(&desktop).ok()?;
    if is_hidden(&text) {
        return None;
    }
    let conf = exec_lines(&text)
        .into_iter()
        .find_map(|exec| portable_conf(&split_exec(&exec)))?;
    let config: PortableConfig = toml::from_str(&read_portable_config(&conf, env)?).ok()?;
    let id = config.metadata?.app_id?;
    single_component(&id).then_some(id)
}

fn portable_target_file(target: &str, app_id: &str, overlay: bool, env: &Env) -> Option<PathBuf> {
    if target.is_empty() || target.contains('\0') {
        return None;
    }
    // Marking Portable's own runtime would gate every sandbox and still
    // leave the configured target unmarked.
    let markable = |file: Option<PathBuf>| {
        file.filter(|file| file.file_name().is_none_or(|name| name != "portable"))
    };
    let path = Path::new(target);
    if path.is_absolute() {
        // Portable's /usr/bin is an overlay, and the app-private bin layer
        // sits above the host directory. An absolute target under /usr/bin
        // starts the private file when it exists, just like a bare name.
        if overlay
            && let Ok(rest) = path.strip_prefix("/usr/bin")
            && let Some(private) = portable_private_file(app_id, rest, env)
        {
            return markable(canonical_file(&private));
        }
        return markable(canonical_file(path));
    }
    // A bare name is looked up in the sandbox's PATH. A relative path with a
    // slash is resolved against the sandbox's working directory instead,
    // which the resolver cannot know.
    if target.contains('/') || !single_component(target) {
        return None;
    }
    if overlay && let Some(private) = portable_private_file(app_id, Path::new(target), env) {
        // The entry shadowed here stays in effect even when it cannot be
        // executed, so a usable PATH file must not be marked in its place.
        return markable(canonical_file(&private));
    }
    markable(
        env.path
            .iter()
            .find_map(|directory| canonical_file(&directory.join(target))),
    )
}

/// The app-private entry Portable's /usr/bin overlay puts above the host file.
/// `Some` means the entry exists, even when it cannot be executed.
fn portable_private_file(app_id: &str, relative: &Path, env: &Env) -> Option<PathBuf> {
    if !single_component(app_id) {
        return None;
    }
    let relative = normal_relative(relative)?;
    let private = env
        .portable_roots
        .last()?
        .join(app_id)
        .join("bin")
        .join(relative);
    private.symlink_metadata().ok().map(|_| private)
}

/// A relative path made only of normal components. None for an empty path, a
/// root, a parent directory, or a current-directory component, so a target
/// cannot leave Portable's private bin directory.
fn normal_relative(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => out.push(part),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// One normal path component, which Portable uses as an app id.
fn single_component(value: &str) -> bool {
    !value.is_empty()
        && !value.contains('\0')
        && matches!(
            Path::new(value).components().collect::<Vec<_>>().as_slice(),
            [std::path::Component::Normal(_)]
        )
}

#[derive(serde::Deserialize)]
struct PortableConfig {
    metadata: Option<PortableMetadata>,
    exec: Option<PortableExec>,
}

#[derive(serde::Deserialize)]
struct PortableMetadata {
    #[serde(rename = "appID")]
    app_id: Option<String>,
}

#[derive(serde::Deserialize)]
struct PortableExec {
    target: Option<String>,
    #[serde(default)]
    overlay: bool,
}

/// Resolve every `Exec` line of an installed application.
pub fn resolve(app_id: &str, env: &Env) -> Result<Resolved, Error> {
    resolve_in(&Index::scan(env), app_id, env)
}

/// `Hidden=true` removes an entry, including one of the same id further down
/// the data directory list, so a lookup that finds one stops there.
fn is_hidden(text: &str) -> bool {
    let mut group = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name.to_string();
            continue;
        }
        if group != "Desktop Entry" {
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "Hidden"
            && value.trim() == "true"
        {
            return true;
        }
    }
    false
}

/// [`resolve`] against an index that was built earlier.
pub fn resolve_in(index: &Index, app_id: &str, env: &Env) -> Result<Resolved, Error> {
    let found = index.files.iter().find(|(id, _)| id == app_id);
    let desktop_file = found.map(|(_, path)| path.clone()).ok_or(Error::NotFound)?;
    let text = env.read(&desktop_file)?;
    if is_hidden(&text) {
        return Err(Error::NotFound);
    }
    let shared = &index.shared;
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    let mut notes = Vec::new();
    for exec in exec_lines(&text) {
        let all = split_exec(&exec);
        let args = skip_env(&all);
        let Some(command) = args.first() else {
            continue;
        };
        let file = match resolve_command(&all, env, &index.portable) {
            Command::File(file) => file,
            Command::FlatpakEntryUnconfirmed(id, file) => {
                let note = Note::FlatpakEntryUnconfirmed(id);
                if !notes.contains(&note) {
                    notes.push(note);
                }
                // The default entry stays so the app can still be protected
                // and its paths edited. The note says the launch may use
                // another binary.
                file
            }
            Command::Missing => {
                let note = Note::CommandNotFound(command.clone());
                if !notes.contains(&note) {
                    notes.push(note);
                }
                continue;
            }
            Command::FlatpakEntryMissing(id) => {
                let note = Note::FlatpakEntryMissing(id);
                if !notes.contains(&note) {
                    notes.push(note);
                }
                continue;
            }
            Command::PortableEntryMissing(id) => {
                let note = Note::PortableEntryMissing(id);
                if !notes.contains(&note) {
                    notes.push(note);
                }
                continue;
            }
        };
        let id = file_id(&file)?;
        if shared.contains(&id) {
            let note = Note::SharedRuntime(file);
            if !notes.contains(&note) {
                notes.push(note);
            }
            continue;
        }
        if seen.insert(id) {
            paths.push(file);
        }
    }
    Ok(Resolved {
        desktop_file,
        name: desktop_name(&text, env.locale.as_deref()),
        paths,
        notes,
    })
}

/// `Name` from the main group, preferring a key for the current locale. The
/// spec asks clients to try `Name[lang_COUNTRY]`, then `Name[lang]`, then
/// `Name`.
fn desktop_name(text: &str, locale: Option<&str>) -> String {
    let wanted = locale_keys(locale);
    let mut default = None;
    let mut localized: HashMap<String, String> = HashMap::new();
    let mut group = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name.to_string();
            continue;
        }
        if group != "Desktop Entry" {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "Name" => default = Some(value.trim().to_string()),
            key => {
                if let Some(loc) = key.strip_prefix("Name[").and_then(|k| k.strip_suffix(']')) {
                    localized.insert(loc.to_string(), value.trim().to_string());
                }
            }
        }
    }
    wanted
        .into_iter()
        .find_map(|key| localized.get(&key).cloned())
        .map(|v| decode_escapes(&v))
        .or_else(|| default.map(|v| decode_escapes(&v)))
        .unwrap_or_default()
}

/// Locale keys to try, most specific first. `zh_CN.UTF-8` becomes `zh_CN`,
/// then `zh`.
fn locale_keys(locale: Option<&str>) -> Vec<String> {
    let Some(locale) = locale else {
        return Vec::new();
    };
    let base = locale.split(['.', '@']).next().unwrap_or(locale);
    let mut keys = vec![base.to_string()];
    if let Some(lang) = base.split('_').next()
        && lang != base
    {
        keys.push(lang.to_string());
    }
    keys
}

/// All `Exec` values of the main group and the actions.
fn exec_lines(text: &str) -> Vec<String> {
    let mut group = String::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name.to_string();
            continue;
        }
        if group != "Desktop Entry" && !group.starts_with("Desktop Action ") {
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "Exec"
        {
            out.push(value.trim().to_string());
        }
    }
    out
}

/// The general string escapes of the Desktop Entry spec, which apply to
/// every value before any other rule.
fn decode_escapes(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Field codes are replaced by the launcher, so they are not arguments. `%%`
/// is a literal percent sign.
fn strip_field_codes(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len());
    let mut chars = arg.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('%') => out.push('%'),
            Some('f' | 'F' | 'u' | 'U' | 'i' | 'c' | 'k') => {}
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// Split an Exec line into arguments, per the desktop entry specification:
/// general escapes are decoded first, arguments are separated by whitespace,
/// and double quotes group them. Inside quotes only `\"`, `` \` ``, `\$` and
/// `\\` are escapes. Field codes are dropped.
pub fn split_exec(exec: &str) -> Vec<String> {
    let decoded = decode_escapes(exec);
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut chars = decoded.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => match chars.peek() {
                Some(&next) if matches!(next, '"' | '`' | '$' | '\\') => {
                    chars.next();
                    current.push(next);
                }
                _ => current.push('\\'),
            },
            c if c.is_whitespace() && !quoted => {
                if started {
                    push_arg(&mut args, std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        push_arg(&mut args, current);
    }
    args
}

/// An argument that consisted only of field codes disappears, while a quoted
/// empty argument stays.
fn push_arg(args: &mut Vec<String>, raw: String) {
    let stripped = strip_field_codes(&raw);
    if !stripped.is_empty() || raw.is_empty() {
        args.push(stripped);
    }
}

/// Why a program cannot be a protected path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsuitable {
    /// Shisa's own programs ask for the password, so marking them would lock
    /// authentication out.
    OwnProgram,
    /// A shell, interpreter or system program whose every exec would need a
    /// password, which would affect the whole session.
    SystemProgram,
}

impl Unsuitable {
    /// The English error text. Clients translate it for the Chinese
    /// interface, so the daemon keeps one canonical wording.
    pub fn message(self) -> &'static str {
        match self {
            Self::OwnProgram => {
                "Shisa's own programs cannot be protected, because authentication would be impossible"
            }
            Self::SystemProgram => {
                "protecting a shell, interpreter or system program would affect the whole session"
            }
        }
    }
}

const OWN_PROGRAMS: &[&str] = &["shisa", "shisad", "shisa-agent", "shisa-settings"];
const SYSTEM_PROGRAMS: &[&str] = &[
    "sh",
    "bash",
    "dash",
    "ash",
    "zsh",
    "fish",
    "ksh",
    "csh",
    "tcsh",
    "rbash",
    "busybox",
    "env",
    "sudo",
    "pkexec",
    "su",
    "login",
    "expect",
    "systemd",
    "systemd-executor",
    "systemd-run",
    "dbus-daemon",
    "dbus-broker",
    "dbus-broker-launch",
    "python",
    "perl",
    "ruby",
    "node",
    "nodejs",
    "deno",
    "bun",
    "lua",
    "luajit",
    "php",
    "tclsh",
    "wish",
    "java",
    "flatpak",
    "portable",
    "bwrap",
    "xdg-open",
    "kioclient",
    "kwin_wayland",
    "plasmashell",
    "ld-linux-x86-64.so.2",
    "pkttyagent",
    "polkit-kde-authentication-agent-1",
];
const PROGRAM_DIRS: &[&str] = &[
    "/usr/bin",
    "/usr/sbin",
    "/usr/lib",
    "/usr/lib64",
    "/usr/libexec",
    "/usr/local/bin",
    "/usr/local/sbin",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
];

fn program_class(name: &str) -> Option<Unsuitable> {
    // python3, python3.13 and the like count as their base name.
    let base = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if OWN_PROGRAMS.contains(&name) {
        Some(Unsuitable::OwnProgram)
    } else if SYSTEM_PROGRAMS.contains(&name) || SYSTEM_PROGRAMS.contains(&base) {
        Some(Unsuitable::SystemProgram)
    } else {
        None
    }
}

type Inode = (u64, u64);

/// Known dangerous programs by inode. A hard link with an innocuous name has
/// the same permission and session impact as the program it names.
struct ProgramIndex {
    built: Instant,
    kinds: HashMap<Inode, Unsuitable>,
}

fn scan_programs() -> HashMap<Inode, Unsuitable> {
    let mut found = HashMap::new();
    for directory in PROGRAM_DIRS {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some(kind) = program_class(&name) else {
                continue;
            };
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let inode = (meta.dev(), meta.ino());
            match found.get_mut(&inode) {
                Some(previous) if kind == Unsuitable::OwnProgram => *previous = kind,
                Some(_) => {}
                None => {
                    found.insert(inode, kind);
                }
            }
        }
    }
    found
}

fn program_kind(inode: Inode) -> Option<Unsuitable> {
    const INDEX_AGE: Duration = Duration::from_secs(30);
    static INODES: OnceLock<Mutex<ProgramIndex>> = OnceLock::new();
    let index = INODES.get_or_init(|| {
        let kinds = scan_programs();
        Mutex::new(ProgramIndex {
            built: Instant::now(),
            kinds,
        })
    });
    let mut index = index.lock().unwrap();
    if index.built.elapsed() >= INDEX_AGE {
        index.kinds = scan_programs();
        index.built = Instant::now();
    }
    index.kinds.get(&inode).copied()
}

/// Programs that must not become a protected path, and why.
pub fn unsuitable(path: &Path) -> Option<Unsuitable> {
    if let Ok(meta) = fs::metadata(path)
        && let Some(kind) = program_kind((meta.dev(), meta.ino()))
    {
        return Some(kind);
    }
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    program_class(real.file_name()?.to_str()?)
}

/// Check the known inodes using the descriptor's identity, and the program
/// name using its resolved path. The path may have been replaced since open.
pub fn unsuitable_opened(path: &Path, dev: u64, ino: u64) -> Option<Unsuitable> {
    program_kind((dev, ino)).or_else(|| program_class(path.file_name()?.to_str()?))
}

/// `Exec=env VAR=value program ...` starts the program, not env. Drop the
/// `env` word, its options and the assignments, so the program is what gets
/// resolved. Marking /usr/bin/env itself would be useless.
fn skip_env(args: &[String]) -> &[String] {
    let is_env = args
        .first()
        .is_some_and(|a| Path::new(a).file_name().is_some_and(|n| n == "env"));
    if !is_env {
        return args;
    }
    let mut i = 1;
    while let Some(arg) = args.get(i) {
        if arg == "--" {
            i += 1;
            break;
        }
        // Options that take their value as the next word.
        if matches!(arg.as_str(), "-u" | "--unset" | "-C" | "--chdir") {
            i += 2;
        } else if arg.starts_with('-') {
            i += 1;
        } else {
            break;
        }
    }
    while args.get(i).is_some_and(|arg| arg.contains('=')) {
        i += 1;
    }
    args.get(i..).unwrap_or(&[])
}

enum Command {
    File(PathBuf),
    Missing,
    FlatpakEntryMissing(String),
    FlatpakEntryUnconfirmed(String, PathBuf),
    PortableEntryMissing(String),
}

/// Find the executable behind the first argument of an Exec line. A Portable
/// entry names the shared `portable` binary in `Exec`, but the sandbox starts
/// the target from its configuration, so that target is what gets marked.
fn resolve_command(all: &[String], env: &Env, portable: &PortableEntries) -> Command {
    let args = skip_env(all);
    let Some(command) = args.first() else {
        return Command::Missing;
    };
    let Some(file) = find_file(command, env) else {
        return Command::Missing;
    };
    // `portable` starts the target named by `PORTABLE_CONF`.
    if file.file_name().is_some_and(|n| n == "portable")
        && let Some(conf) = portable_conf(all)
    {
        return match portable.target(&conf) {
            Some(target) => Command::File(target),
            None => Command::PortableEntryMissing(conf),
        };
    }
    // `flatpak run <id>` names the shared flatpak binary. The application
    // itself is the entry inside its deployment. The `run` subcommand may
    // follow global options such as `--user`.
    let runs_flatpak = flatpak_run(args).is_some();
    if runs_flatpak && file.file_name().is_some_and(|n| n == "flatpak") {
        return match flatpak_entry(args, env) {
            FlatpakEntry::Confirmed(entry) => Command::File(entry),
            FlatpakEntry::Unconfirmed(entry) => {
                Command::FlatpakEntryUnconfirmed(flatpak_id(args).unwrap_or_default(), entry)
            }
            FlatpakEntry::Missing => {
                Command::FlatpakEntryMissing(flatpak_id(args).unwrap_or_default())
            }
        };
    }
    Command::File(file)
}

fn find_file(command: &str, env: &Env) -> Option<PathBuf> {
    if command.contains('/') {
        canonical_file(Path::new(command))
    } else {
        env.path
            .iter()
            .map(|dir| dir.join(command))
            .find_map(|p| canonical_file(&p))
    }
}

/// The Portable sandbox an Exec line selects, from `PORTABLE_CONF` or its
/// legacy name `_portableConfig`. The value is an app id or an absolute
/// config path.
fn portable_conf(all: &[String]) -> Option<String> {
    env_value(all, "PORTABLE_CONF")
        .or_else(|| env_value(all, "_portableConfig"))
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// The last assignment of `key` in the `env` prefix of an Exec line.
fn env_value<'a>(all: &'a [String], key: &str) -> Option<&'a str> {
    let args = skip_env(all);
    let prefix = &all[..all.len().saturating_sub(args.len())];
    prefix
        .iter()
        .filter_map(|arg| arg.split_once('='))
        .filter(|(name, _)| *name == key)
        .map(|(_, value)| value)
        .next_back()
}

/// The position of the `run` subcommand in a `flatpak` command line, after
/// any global options. None when this is not a `flatpak run` invocation.
fn flatpak_run(args: &[String]) -> Option<usize> {
    // Global options that take their value as the next word.
    const VALUED: &[&str] = &["--installation", "--arch"];
    let mut i = 1;
    while let Some(arg) = args.get(i) {
        if arg == "run" {
            return Some(i);
        }
        if arg == "--" {
            i += 1;
        } else if VALUED.contains(&arg.as_str()) {
            i += 2;
        } else if arg.starts_with('-') {
            i += 1;
        } else {
            return None;
        }
    }
    None
}

/// `flatpak` options that take their value as the following word. Skipping
/// them keeps a branch, an architecture, or a command from passing as the
/// application id.
const FLATPAK_VALUED: &[&str] = &[
    "--branch",
    "--arch",
    "--command",
    "--installation",
    "--app-path",
    "--runtime",
    "--runtime-version",
];

/// The system installation that `--system` selects.
const SYSTEM_FLATPAK: &str = "/var/lib/flatpak";

/// Walk the options of a `flatpak run` command line, calling `visit` for each
/// one, and return the application id that ends the options.
fn flatpak_options<'a>(
    args: &'a [String],
    mut visit: impl FnMut(&'a str, Option<&'a str>),
) -> Option<&'a str> {
    let run = flatpak_run(args)?;
    let mut i = 1;
    while let Some(arg) = args.get(i) {
        if i == run {
            i += 1;
            continue;
        }
        if arg == "--" {
            // Before `run` it ends the global options, which `flatpak_run`
            // already walked. After `run` the next word is the app id.
            if i < run {
                i += 1;
                continue;
            }
            return args.get(i + 1).map(String::as_str);
        }
        if let Some((name, value)) = arg.split_once('=')
            && name.starts_with("--")
        {
            visit(name, Some(value));
            i += 1;
        } else if FLATPAK_VALUED.contains(&arg.as_str()) {
            visit(arg.as_str(), args.get(i + 1).map(String::as_str));
            i += 2;
        } else if arg.starts_with('-') {
            visit(arg.as_str(), None);
            i += 1;
        } else {
            return Some(arg.as_str());
        }
    }
    None
}

fn flatpak_id(args: &[String]) -> Option<String> {
    let id = flatpak_options(args, |_, _| {})?;
    valid_flatpak_id(id).then(|| id.to_owned())
}

/// A reverse-DNS application id with at least three elements. Rejecting
/// anything else keeps `.` and `..` from reaching a path.
fn valid_flatpak_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    parts.len() >= 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

/// What a `flatpak run` Exec line selects compared with the deployment that
/// `current/active` and the metadata describe.
#[derive(Default)]
struct FlatpakFlags {
    branch: Option<String>,
    arch: Option<String>,
    command: Option<String>,
    installation: Option<String>,
    app_path: Option<String>,
    user: bool,
    system: bool,
}

fn flatpak_flags(args: &[String]) -> FlatpakFlags {
    let mut flags = FlatpakFlags::default();
    flatpak_options(args, |name, value| match name {
        "--branch" => flags.branch = value.map(str::to_owned),
        "--arch" => flags.arch = value.map(str::to_owned),
        "--command" => flags.command = value.map(str::to_owned),
        "--installation" => flags.installation = value.map(str::to_owned),
        "--app-path" => flags.app_path = value.map(str::to_owned),
        "--user" => flags.user = true,
        "--system" => flags.system = true,
        _ => {}
    });
    flags
}

/// The entry an Exec line names and whether the default deployment is the
/// one that line selects.
enum FlatpakEntry {
    /// `current/active` and the metadata command are what the launcher runs.
    Confirmed(PathBuf),
    /// The entry exists, but the launcher may select another installation,
    /// deployment, branch, architecture, or command.
    Unconfirmed(PathBuf),
    /// No deployment entry was found.
    Missing,
}

fn flatpak_entry(args: &[String], env: &Env) -> FlatpakEntry {
    let Some(id) = flatpak_id(args) else {
        return FlatpakEntry::Missing;
    };
    let flags = flatpak_flags(args);
    // A named installation and an explicit app path select something the
    // default roots and `current/active` do not describe. The first default
    // entry is still returned so an app can be protected and edited by hand.
    let outside = flags.installation.is_some() || flags.app_path.is_some();
    for root in &env.flatpak_roots {
        if !outside {
            // `--user` is the first root the default search tries. `--system`
            // selects only the system installation.
            if flags.system && root != Path::new(SYSTEM_FLATPAK) {
                continue;
            }
            if flags.user && root == Path::new(SYSTEM_FLATPAK) {
                continue;
            }
        }
        let app = root.join("app").join(&id);
        let base = app.join("current/active");
        let Ok(metadata) = env.read(&base.join("metadata")) else {
            continue;
        };
        let Some(command) = metadata_command(&metadata) else {
            continue;
        };
        // The metadata is user-writable. The command names a file inside the
        // deployment, never an absolute or escaping path.
        let command_path = Path::new(&command);
        if command_path.is_absolute()
            || command_path
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            continue;
        }
        let bin_dir = base.join("files/bin");
        let (Ok(real_bin), Ok(real_entry)) = (
            fs::canonicalize(&bin_dir),
            fs::canonicalize(bin_dir.join(command_path)),
        ) else {
            continue;
        };
        if !real_entry.starts_with(&real_bin) || !real_entry.is_file() {
            continue;
        }
        // Not canonicalized on purpose: `current/active` points at the
        // deployed commit, and the canonical path dies with the next update.
        // The mark follows the links, so a reload finds the new binary.
        let entry = bin_dir.join(command_path);
        if outside
            || !flatpak_confirmed(&flags, &app.join("current"), &base.join("files"), &command)
        {
            return FlatpakEntry::Unconfirmed(entry);
        }
        return FlatpakEntry::Confirmed(entry);
    }
    FlatpakEntry::Missing
}

/// Whether `current/active` and the metadata command are what the Exec line
/// selects. A different branch or architecture, or a command that names
/// another file, means the marked entry may not be the one that runs.
fn flatpak_confirmed(flags: &FlatpakFlags, current: &Path, files: &Path, command: &str) -> bool {
    let target = fs::read_link(current).ok();
    if let Some(branch) = &flags.branch {
        let Some(target) = target.as_deref() else {
            return false;
        };
        if target.file_name().and_then(|name| name.to_str()) != Some(branch.as_str()) {
            return false;
        }
    }
    if let Some(arch) = &flags.arch {
        let Some(target) = target.as_deref() else {
            return false;
        };
        if target
            .components()
            .next()
            .and_then(|c| c.as_os_str().to_str())
            != Some(arch.as_str())
        {
            return false;
        }
    }
    if let Some(selected) = &flags.command {
        let Some(selected) = flatpak_command_path(selected, files) else {
            return false;
        };
        let metadata = files.join("bin").join(command);
        let (Ok(selected), Ok(metadata)) = (fs::canonicalize(selected), fs::canonicalize(metadata))
        else {
            return false;
        };
        if selected != metadata {
            return false;
        }
    }
    true
}

/// The file a `flatpak run --command` value starts in the deployment. A
/// sandbox path under `/app` maps to the deployment's `files` directory, and
/// a bare name is looked up in `files/bin`, the first directory in the
/// sandbox PATH.
fn flatpak_command_path(command: &str, files: &Path) -> Option<PathBuf> {
    if let Some(rest) = command.strip_prefix("/app/") {
        let rest = Path::new(rest);
        if rest.is_absolute()
            || rest
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return None;
        }
        return Some(files.join(rest));
    }
    if command.starts_with('/') || command.contains('/') {
        return None;
    }
    Some(files.join("bin").join(command))
}

/// The entry command from the `[Application]` group of a Flatpak metadata
/// file. Flatpak writes the keys in lower case.
fn metadata_command(text: &str) -> Option<String> {
    let mut group = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name.to_string();
            continue;
        }
        if group != "Application" {
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("command")
            && let Some(word) = split_exec(value.trim()).first()
        {
            return Some(word.clone());
        }
    }
    None
}

fn canonical_file(path: &Path) -> Option<PathBuf> {
    let meta = fs::metadata(path).ok()?;
    // A file with no execute bit cannot be run by anyone. A file executable
    // only by its owner or group is still accepted, because the resolver does
    // not carry the target user's uid and groups.
    if !meta.is_file() || meta.mode() & 0o111 == 0 {
        return None;
    }
    fs::canonicalize(path).ok()
}

fn file_id(path: &Path) -> io::Result<(u64, u64)> {
    let meta = fs::metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

/// Executables that several applications name as their command. Marking one
/// would lock every application using it.
///
/// The first desktop file for an id wins, exactly as in [`resolve_in`] and
/// [`installed`]: a user copy in `~/.local/share/applications` shadows the
/// system file, and counting both would pass one application off as two.
///
/// A binary is shared when two different applications make it run different
/// things. One application often ships several entries (`codium` and
/// `codium-wayland`) and more `Exec` lines in its actions, and those share
/// the protected path (docs/subsystems/launch-gate.md), so every entry of one id counts as that
/// one application. Electron apps pass different `app.asar` files and a
/// launcher gets different `env` assignments, so those differ.
fn shared_commands(files: &[(String, PathBuf)], env: &Env) -> (HashSet<Inode>, PortableEntries) {
    let mut targets: HashMap<Inode, HashMap<&str, HashSet<String>>> = HashMap::new();
    let mut packaged_handlers = HashSet::new();
    let mut generated_handlers = Vec::new();
    let mut portable = PortableEntries::default();
    let mut seen = HashSet::new();
    let mut bytes = 0usize;
    for (id, path) in files {
        if !seen.insert(id.as_str()) {
            continue;
        }
        let Ok(text) = env.read(path) else { continue };
        bytes += text.len();
        if bytes > MAX_SCAN_BYTES {
            break;
        }
        if is_hidden(&text) {
            continue;
        }
        let execs = exec_lines(&text);
        let handler = desktop_url_handler(id, &text, execs.len());
        for exec in execs {
            let all = split_exec(&exec);
            let args = skip_env(&all);
            let Some(command) = args.first() else {
                continue;
            };
            // Resolve the Portable config once for the whole scan. A command
            // that reaches `portable` through a symlink has a different
            // Exec word, so collect from the assignment rather than the
            // command name.
            if let Some(conf) = portable_conf(&all) {
                portable.ensure(&conf, env);
            }
            let file = match resolve_command(&all, env, &portable) {
                Command::File(file) | Command::FlatpakEntryUnconfirmed(_, file) => file,
                Command::Missing
                | Command::FlatpakEntryMissing(_)
                | Command::PortableEntryMissing(_) => continue,
            };
            if let Ok(inode) = file_id(&file) {
                if let Some((name, main_exec, generated)) = &handler
                    && *main_exec == exec
                {
                    let key = (inode, name.to_string(), command.clone());
                    if *generated {
                        generated_handlers.push((key, id.as_str()));
                    } else {
                        packaged_handlers.insert(key);
                    }
                }
                targets
                    .entry(inode)
                    .or_default()
                    .entry(id.as_str())
                    .or_default()
                    .insert(target_of(&all, args));
            }
        }
    }
    // An alias can appear before its packaged entry in the XDG search order.
    // Exclude it only after we have seen both sides of the match.
    for (key, id) in generated_handlers {
        if packaged_handlers.contains(&key)
            && let Some(apps) = targets.get_mut(&key.0)
        {
            apps.remove(id);
        }
    }
    let shared = targets
        .into_iter()
        .filter(|(_, apps)| {
            let mut sets = apps.values();
            let Some(first) = sets.next() else {
                return false;
            };
            apps.len() > 1 && sets.any(|set| set != first)
        })
        .map(|(inode, _)| inode)
        .collect();
    (shared, portable)
}

/// GIO can generate a hidden `userapp-` desktop entry when a packaged URL
/// handler wraps its command with `DESKTOPINTEGRATION=1`. That variable
/// disables self-installation of desktop files in Telegram-derived clients.
/// The generated entry opens URLs in the same executable. Require the
/// matching URL command shape so other environment settings and actions still
/// participate in shared-runtime detection.
fn desktop_url_handler<'a>(
    id: &str,
    text: &'a str,
    exec_count: usize,
) -> Option<(&'a str, &'a str, bool)> {
    let generated = id.starts_with("userapp-");
    if (generated && exec_count != 1) || (!generated && !text.contains("DESKTOPINTEGRATION=1")) {
        return None;
    }

    let (mut name, mut exec, mut kind, mut no_display, mut mime) = ("", "", "", false, "");
    for (key, value) in text
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "[Desktop Entry]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
    {
        let value = value.trim();
        match key.trim() {
            "Name" => name = value,
            "Exec" => exec = value,
            "Type" => kind = value,
            "NoDisplay" => no_display = value == "true",
            "MimeType" => mime = value,
            _ => {}
        }
    }
    let (command, field) = exec.rsplit_once(char::is_whitespace)?;
    if kind != "Application"
        || name.is_empty()
        || !matches!(field, "%u" | "%U")
        || command.contains('%')
    {
        return None;
    }
    let args = split_exec(command);
    if generated {
        let (file_name, suffix) = id.strip_prefix("userapp-")?.rsplit_once('-')?;
        if !no_display
            || !mime.is_empty()
            || file_name != name
            || suffix.len() != 6
            || !suffix.bytes().all(|c| c.is_ascii_alphanumeric())
            || !matches!(args.as_slice(), [_, separator] if separator == "--")
        {
            return None;
        }
    } else if no_display
        || !mime
            .split(';')
            .any(|mime| mime.starts_with("x-scheme-handler/"))
        || !matches!(args.as_slice(), [env, assignment, _, separator]
            if matches!(env.as_str(), "env" | "/usr/bin/env")
                && assignment == "DESKTOPINTEGRATION=1" && separator == "--")
    {
        return None;
    }
    Some((name, exec, generated))
}

/// What an Exec line makes its command run: the `env` assignments in front of
/// it and the first argument that is neither an option nor a field code.
/// Empty for a plain `program --flags %U`.
fn target_of(all: &[String], args: &[String]) -> String {
    let assignments = &all[..all.len() - args.len()];
    let mut parts: Vec<&str> = assignments
        .iter()
        .filter(|a| a.contains('='))
        .map(String::as_str)
        .collect();
    let positional = args
        .iter()
        .skip(1)
        .find(|a| !a.starts_with('-') && !a.starts_with('%'));
    parts.extend(positional.map(String::as_str));
    parts.join(" ")
}

/// Walk one applications directory, counting every entry against the scan
/// budget. The budget is on entries visited, not on the `.desktop` files that
/// make it into `out`: a directory full of unrelated files must not make the
/// root-side scan walk it without bound. Returns whether the directory was
/// scanned completely.
fn walk_desktop_files(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<(String, PathBuf)>,
    depth: u8,
    visited: &mut usize,
    limit: usize,
) -> bool {
    if *visited >= limit {
        return false;
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // A data directory without an applications subtree is empty, not a
        // truncated scan. Env includes optional Flatpak export directories
        // that need not exist.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return true,
        Err(_) => return false,
    };
    let mut complete = true;
    for entry in entries.flatten() {
        if *visited >= limit {
            return false;
        }
        *visited += 1;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        // Do not follow a symlinked directory out of the applications
        // directory. A symlinked desktop file itself is still read.
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if is_dir {
            if depth < 3 {
                if !walk_desktop_files(
                    &path,
                    &format!("{prefix}{name}-"),
                    out,
                    depth + 1,
                    visited,
                    limit,
                ) {
                    complete = false;
                }
            } else {
                // The depth limit skipped this subtree, so the scan was
                // partial even with entry budget left.
                complete = false;
            }
        } else if let Some(id) = name.strip_suffix(".desktop") {
            out.push((format!("{prefix}{id}"), path));
        }
    }
    complete
}

fn all_desktop_files(env: &Env) -> Vec<(String, PathBuf)> {
    all_desktop_files_with(env, MAX_ENTRIES).0
}

/// The desktop files found within `limit` directory entries, and whether every
/// directory was scanned completely. A truncated scan can miss a desktop id or
/// a competing claim, so callers that need an unambiguous view must not use a
/// partial result.
fn all_desktop_files_with(env: &Env, limit: usize) -> (Vec<(String, PathBuf)>, bool) {
    let mut out = Vec::new();
    let mut visited = 0;
    let mut complete = true;
    let dirs = env.data_dirs.len();
    for (index, dir) in env.data_dirs.iter().enumerate() {
        let left = limit.saturating_sub(visited);
        if left == 0 {
            complete = false;
            break;
        }
        // Divide what is left by the directories still to scan, so one
        // directory full of unrelated files cannot hide the applications in
        // the directories after it.
        let share = (left / (dirs - index)).max(1);
        let stop = visited + share.min(left);
        if !walk_desktop_files(
            &dir.join("applications"),
            "",
            &mut out,
            0,
            &mut visited,
            stop,
        ) {
            complete = false;
        }
    }
    (out, complete)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Fixture {
        dir: PathBuf,
        env: Env,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn fixture(name: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("shisa-desktop-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let data = dir.join("share");
        let bin = dir.join("bin");
        fs::create_dir_all(data.join("applications")).unwrap();
        fs::create_dir_all(&bin).unwrap();
        // Built directly rather than through from_dirs: that adds the host's
        // Flatpak exports, and their apps would leak into these assertions.
        let env = Env {
            data_dirs: vec![data],
            path: vec![bin],
            flatpak_roots: vec![dir.join("home/.local/share/flatpak")],
            portable_roots: vec![
                dir.join("home/.config/portable/info"),
                dir.join("portable-info"),
            ],
            owner: None,
            config_home: dir.join("home/.config"),
            locale: None,
        };
        Fixture { dir, env }
    }

    fn app(fx: &Fixture, id: &str, body: &str) {
        let path = fx.env.data_dirs[0]
            .join("applications")
            .join(format!("{id}.desktop"));
        fs::write(path, body).unwrap();
    }

    fn binary(fx: &Fixture, name: &str) -> PathBuf {
        let path = fx.dir.join(name);
        fs::write(&path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn executable_at(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// `root` indexes `Env::portable_roots`: 0 is the account's config, 1 is
    /// the system installation.
    fn portable_config(fx: &Fixture, root: usize, id: &str, body: &str) {
        let dir = fx.env.portable_roots[root].join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.toml"), body).unwrap();
    }

    fn portable_body(id: &str, target: &Path, overlay: bool) -> String {
        format!(
            "[metadata]\nappID = \"{id}\"\n[exec]\ntarget = \"{}\"\noverlay = {overlay}\n",
            target.display()
        )
    }

    #[test]
    fn absolute_and_path_commands() {
        let fx = fixture("basic");
        let abs = binary(&fx, "abs-bin");
        let rel = binary(&fx, "rel-bin");
        fs::rename(&rel, fx.env.path[0].join("rel-bin")).unwrap();
        app(
            &fx,
            "test.one",
            &format!(
                "[Desktop Entry]\nName=One\nExec={} %U\n[Desktop Action new]\nName=New\nExec={} --new\n",
                abs.display(),
                "rel-bin"
            ),
        );
        let resolved = resolve("test.one", &fx.env).unwrap();
        assert_eq!(resolved.name, "One");
        assert_eq!(resolved.paths.len(), 2);
        assert!(resolved.paths.contains(&fs::canonicalize(&abs).unwrap()));
        assert!(
            resolved
                .paths
                .contains(&fx.env.path[0].canonicalize().unwrap().join("rel-bin"))
        );
        assert!(resolved.notes.is_empty());
    }

    #[test]
    fn path_lookup_skips_a_non_executable_file() {
        let mut fx = fixture("path-executable");
        let shadow = fx.env.path[0].join("editor");
        fs::write(&shadow, "").unwrap();
        fs::set_permissions(&shadow, fs::Permissions::from_mode(0o644)).unwrap();
        let editor = binary(&fx, "editor");
        fx.env.path.push(fx.dir.clone());
        app(&fx, "editor", "[Desktop Entry]\nExec=editor\n");
        assert_eq!(
            resolve("editor", &fx.env).unwrap().paths,
            vec![fs::canonicalize(editor).unwrap()]
        );
    }

    #[test]
    fn quoted_first_word_and_escapes() {
        assert_eq!(
            split_exec(r#""/opt/my app/run" --flag "a b""#),
            vec!["/opt/my app/run", "--flag", "a b"]
        );
        // Field codes are not arguments, `%%` is a literal percent.
        assert_eq!(split_exec(r#"/usr/bin/x %F"#), vec!["/usr/bin/x"]);
        assert_eq!(
            split_exec(r#"/usr/bin/x 100%% %u"#),
            vec!["/usr/bin/x", "100%"]
        );
        // General escapes apply before quoting, so a path with a space has to
        // be quoted; unquoted, the decoded space separates two arguments.
        assert_eq!(split_exec(r#""/opt/my\sapp/run""#), vec!["/opt/my app/run"]);
        assert_eq!(
            split_exec(r#"/opt/my\sapp/run"#),
            vec!["/opt/my", "app/run"]
        );
        assert_eq!(split_exec(r#"/opt/a\\b"#), vec!["/opt/a\\b"]);
        // Inside quotes only the four escapes are special.
        assert_eq!(split_exec(r#"/x "a\"b" "c\d""#), vec!["/x", "a\"b", "c\\d"]);
    }

    #[test]
    fn env_prefix_is_skipped() {
        let fx = fixture("env");
        let one = binary(&fx, "one-bin");
        let two = binary(&fx, "two-bin");
        app(
            &fx,
            "plain",
            &format!(
                "[Desktop Entry]\nName=X\nExec=env A=1 B=two {} --flag %u\n",
                one.display()
            ),
        );
        app(
            &fx,
            "options",
            &format!(
                "[Desktop Entry]\nName=X\nExec=/usr/bin/env -u OLD -i -- A=1 {}\n",
                two.display()
            ),
        );
        assert_eq!(
            resolve("plain", &fx.env).unwrap().paths,
            vec![fs::canonicalize(&one).unwrap()]
        );
        assert_eq!(
            resolve("options", &fx.env).unwrap().paths,
            vec![fs::canonicalize(&two).unwrap()]
        );
        // Not env: untouched. Only env: nothing left to resolve.
        assert_eq!(skip_env(&split_exec("environment A=1")).len(), 2);
        assert!(skip_env(&split_exec("env A=1")).is_empty());
    }

    #[test]
    fn files_read_for_an_account_must_be_its_own() {
        let fx = fixture("owner");
        let home = fx.dir.join("share");
        let file = home.join("applications/mine.desktop");
        fs::write(&file, "[Desktop Entry]\nName=Mine\n").unwrap();
        // Root can read every file, so the positive case would pass even
        // without the ownership check. The Fedora and Debian package jobs run
        // as root inside their build containers, so give the file to a
        // non-root account there and exercise the same check. A rootless
        // container may not allow that chown, so skip only when it fails.
        let me = if unsafe { libc::geteuid() } == 0 {
            // Avoid 65534: that is the kernel's overflow uid, so a host file
            // owned by an unmapped uid could masquerade as this account.
            let account = 424_242;
            if let Err(error) = std::os::unix::fs::chown(&file, Some(account), Some(account)) {
                eprintln!(
                    "skip files_read_for_an_account_must_be_its_own: cannot chown to uid {account}: {error}"
                );
                return;
            }
            account
        } else {
            unsafe { libc::getuid() }
        };
        let mut env = fx.env.clone();
        env.owner = Some((me, home.clone()));
        assert!(env.read(&file).unwrap().contains("Mine"));
        // A link to a file of someone else is refused, whatever its mode.
        let link = home.join("applications/link.desktop");
        std::os::unix::fs::symlink("/etc/passwd", &link).unwrap();
        assert_eq!(
            env.read(&link).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        // The same file under another account's name is refused too.
        env.owner = Some((me + 1, home.clone()));
        assert!(env.read(&file).is_err());
        // The account's own file stays readable outside its home, but a link
        // to another account's file is refused. Directories and FIFOs are
        // never read.
        env.owner = Some((me, fx.dir.join("elsewhere")));
        assert!(env.read(&file).is_ok());
        assert!(env.read(&link).is_err());
        assert!(env.read(&home).is_err());
        let fifo = home.join("applications/pipe.desktop");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        assert!(env.read(&fifo).is_err());
    }

    #[test]
    fn an_opened_file_is_trusted_by_its_own_path() {
        // A system file stays readable for any account.
        assert!(may_read_as_owner(
            1000,
            0,
            Some(Path::new("/usr/share/applications/x.desktop"))
        ));
        assert!(!may_read_as_owner(
            1000,
            1001,
            Some(Path::new("/opt/shared/x.desktop"))
        ));
        // Outside the system roots the opened object has to belong to the
        // account. A system directory holding a link elsewhere is judged by
        // where the descriptor actually leads.
        assert!(!may_read_as_owner(
            1000,
            1001,
            Some(Path::new("/home/other/x.desktop"))
        ));
        assert!(may_read_as_owner(
            1000,
            1000,
            Some(Path::new("/home/u/x.desktop"))
        ));
        // Without a resolved path, only the account's own file is safe.
        assert!(!may_read_as_owner(1000, 1001, None));
        assert!(may_read_as_owner(1000, 1000, None));
    }

    #[test]
    fn system_roots_are_read_on_behalf_of_an_account() {
        assert!(system_path(Path::new("/usr/share/applications/x.desktop")));
        assert!(system_path(Path::new("/opt/app/x.desktop")));
        assert!(system_path(Path::new("/var/lib/flatpak/app/x.desktop")));
        assert!(!system_path(Path::new("/run/user/1000/x.desktop")));
        assert!(!system_path(Path::new("/home/u/.local/share/x.desktop")));
    }

    #[test]
    fn the_manager_environment_comes_from_the_account_manager() {
        let uid = unsafe { libc::getuid() };
        let vars = session_env(uid);
        if vars.is_empty() {
            return;
        }
        assert!(vars.contains_key("XDG_RUNTIME_DIR") || vars.contains_key("PATH"));
    }

    #[test]
    fn shells_and_own_programs_are_unsuitable() {
        assert!(unsuitable(Path::new("/usr/bin/bash")).is_some());
        assert!(unsuitable(Path::new("/usr/bin/python3.13")).is_some());
        assert!(unsuitable(Path::new("/usr/bin/pkttyagent")).is_some());
        // Other shells and runtimes would lock the session just the same.
        assert!(unsuitable(Path::new("/usr/bin/tcsh")).is_some());
        assert!(unsuitable(Path::new("/usr/bin/busybox")).is_some());
        assert!(unsuitable(Path::new("/usr/bin/lua")).is_some());
        // The shared Portable runtime would gate every sandbox.
        assert_eq!(program_class("portable"), Some(Unsuitable::SystemProgram));
        assert!(unsuitable(Path::new("/usr/bin/kwrite")).is_none());
        assert!(unsuitable(Path::new("/opt/firefox-nightly/firefox")).is_none());
    }

    #[test]
    fn a_renamed_hard_link_to_a_shell_is_unsuitable() {
        let dir = std::env::temp_dir().join(format!("shisa-hard-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let link = dir.join("innocent-editor");
        if let Err(error) = fs::hard_link("/usr/bin/bash", &link) {
            // Protected hard links refuse a link to a system program the
            // account does not own, so some test systems cannot exercise the
            // inode path. Print a skip instead of failing a different check.
            eprintln!("skip hard link: {error}");
            let _ = fs::remove_dir_all(dir);
            return;
        }
        assert_eq!(unsuitable(&link), Some(Unsuitable::SystemProgram));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_opened_system_inode_is_checked_independently_of_its_path() {
        let metadata = fs::metadata("/usr/bin/bash").unwrap();
        assert_eq!(
            unsuitable_opened(Path::new("/unused/editor"), metadata.dev(), metadata.ino()),
            Some(Unsuitable::SystemProgram)
        );
    }

    #[test]
    fn several_entries_of_one_app_share_the_path() {
        let fx = fixture("entries");
        let bin = binary(&fx, "editor");
        app(
            &fx,
            "editor",
            &format!("[Desktop Entry]\nName=X\nExec={} %F\n", bin.display()),
        );
        app(
            &fx,
            "editor-wayland",
            &format!(
                "[Desktop Entry]\nName=X\nExec={} --ozone-platform=wayland %F\n",
                bin.display()
            ),
        );
        for id in ["editor", "editor-wayland"] {
            let resolved = resolve(id, &fx.env).unwrap();
            assert_eq!(
                resolved.paths,
                vec![fs::canonicalize(&bin).unwrap()],
                "{id}"
            );
            assert!(resolved.notes.is_empty());
        }
        // A launcher told apart only by its environment is still shared.
        let launcher = binary(&fx, "launcher");
        for id in ["one", "two"] {
            app(
                &fx,
                id,
                &format!(
                    "[Desktop Entry]\nName=X\nExec=env CONF={id} {} -- %u\n",
                    launcher.display()
                ),
            );
        }
        assert!(resolve("one", &fx.env).unwrap().paths.is_empty());
    }

    #[test]
    fn a_user_entry_shadows_the_system_copy_of_the_same_app() {
        let fx = fixture("shadow");
        let bin = binary(&fx, "tool-bin");
        let user = fx.dir.join("user");
        fs::create_dir_all(user.join("applications")).unwrap();
        // The user copy comes first in XDG_DATA_DIRS and is the one a launch
        // goes through. The system file of the same id must not turn this one
        // application into two that share the binary.
        fs::write(
            user.join("applications/tool.desktop"),
            format!("[Desktop Entry]\nName=Tool\nExec={} run\n", bin.display()),
        )
        .unwrap();
        app(
            &fx,
            "tool",
            &format!("[Desktop Entry]\nName=Tool\nExec={} app\n", bin.display()),
        );
        let mut env = fx.env.clone();
        env.data_dirs = vec![user, fx.env.data_dirs[0].clone()];
        let resolved = resolve("tool", &env).unwrap();
        assert_eq!(resolved.paths, vec![fs::canonicalize(&bin).unwrap()]);
        assert!(resolved.notes.is_empty());
    }

    #[test]
    fn gio_url_handlers_share_the_packaged_apps_path() {
        let fx = fixture("gio-url-handlers");
        let bin = fx.env.path[0].join("Chat");
        executable_at(&bin);
        app(
            &fx,
            "org.example.Chat",
            "[Desktop Entry]\nType=Application\nName=Chat Client\nExec=env DESKTOPINTEGRATION=1 Chat -- %U\nMimeType=x-scheme-handler/chat;x-scheme-handler/room;\n[Desktop Action quit]\nExec=Chat -quit\n",
        );
        for id in ["userapp-Chat Client-ABC123", "userapp-Chat Client-DEF456"] {
            app(
                &fx,
                id,
                "[Desktop Entry]\nEncoding=UTF-8\nVersion=1.0\nType=Application\nNoDisplay=true\nExec=Chat -- %u\nName=Chat Client\n",
            );
        }
        let resolved = resolve("org.example.Chat", &fx.env).unwrap();
        assert_eq!(resolved.paths, vec![bin]);
        assert!(resolved.notes.is_empty());

        app(
            &fx,
            "org.example.Other",
            "[Desktop Entry]\nType=Application\nNoDisplay=true\nName=Other\nExec=env PROFILE=other Chat -- %u\n",
        );
        let resolved = resolve("org.example.Chat", &fx.env).unwrap();
        assert!(resolved.paths.is_empty());
        assert!(matches!(&resolved.notes[..], [Note::SharedRuntime(_)]));
    }

    #[test]
    fn gio_url_handler_exemption_requires_matching_entries() {
        let fx = fixture("gio-url-handler-mismatch");
        executable_at(&fx.env.path[0].join("Chat"));
        fs::hard_link(fx.env.path[0].join("Chat"), fx.env.path[0].join("Other")).unwrap();
        let packaged = "[Desktop Entry]\nType=Application\nName=Chat Client\nExec=env DESKTOPINTEGRATION=1 Chat -- %U\nMimeType=x-scheme-handler/chat;\n";
        let handler = "[Desktop Entry]\nType=Application\nName=Chat Client\nNoDisplay=true\nExec=Chat -- %u\n";
        let handler_id = "userapp-Chat Client-ABC123";
        for (id, packaged, handler) in [
            (
                "org.example.Handler",
                packaged.to_owned(),
                handler.to_owned(),
            ),
            (
                "userapp-Chat Client-ABC12",
                packaged.to_owned(),
                handler.to_owned(),
            ),
            (
                "userapp-Chat Client-ABC12_",
                packaged.to_owned(),
                handler.to_owned(),
            ),
            (
                handler_id,
                packaged.to_owned(),
                handler.replace("Type=Application", "Type=Link"),
            ),
            (
                handler_id,
                packaged.to_owned(),
                handler.replace("true", "false"),
            ),
            (
                handler_id,
                packaged.to_owned(),
                handler.replace("Chat Client", "Other"),
            ),
            (
                handler_id,
                packaged.to_owned(),
                handler.replace("Chat --", "Chat --profile other --"),
            ),
            (handler_id, packaged.to_owned(), handler.replace("%u", "%f")),
            (
                handler_id,
                packaged.to_owned(),
                handler.replace("Chat --", "Other --"),
            ),
            (
                handler_id,
                packaged.to_owned(),
                format!("{handler}MimeType=x-scheme-handler/other;\n"),
            ),
            (
                handler_id,
                packaged.to_owned(),
                format!("{handler}[Desktop Action other]\nExec=Chat other\n"),
            ),
            (
                handler_id,
                packaged.replace("DESKTOPINTEGRATION=1", "PROFILE=chat"),
                handler.to_owned(),
            ),
            (
                handler_id,
                packaged.replace("x-scheme-handler/chat", "text/plain"),
                handler.to_owned(),
            ),
        ] {
            app(&fx, "org.example.Chat", &packaged);
            app(&fx, id, &handler);
            let resolved = resolve("org.example.Chat", &fx.env).unwrap();
            assert!(resolved.paths.is_empty(), "{id}\n{packaged}\n{handler}");
            assert!(matches!(&resolved.notes[..], [Note::SharedRuntime(_)]));
            fs::remove_file(fx.env.data_dirs[0].join(format!("applications/{id}.desktop")))
                .unwrap();
        }
    }

    #[test]
    fn actions_of_one_app_do_not_make_its_binary_shared() {
        let fx = fixture("actions");
        let bin = binary(&fx, "multi-bin");
        app(
            &fx,
            "multi",
            &format!(
                "[Desktop Entry]\nName=Multi\nExec={} %U\n[Desktop Action open]\nName=Open\nExec={} open\n[Desktop Action new]\nName=New\nExec={} new-window\n",
                bin.display(),
                bin.display(),
                bin.display()
            ),
        );
        let resolved = resolve("multi", &fx.env).unwrap();
        assert_eq!(resolved.paths, vec![fs::canonicalize(&bin).unwrap()]);
        assert!(resolved.notes.is_empty());
    }

    #[test]
    fn shared_runtime_is_not_marked() {
        let fx = fixture("shared");
        let electron = binary(&fx, "electron");
        for id in ["app.one", "app.two"] {
            app(
                &fx,
                id,
                &format!(
                    "[Desktop Entry]\nName=X\nExec={} /opt/{id}/app.asar\n",
                    electron.display()
                ),
            );
        }
        let resolved = resolve("app.one", &fx.env).unwrap();
        assert!(resolved.paths.is_empty());
        assert_eq!(
            resolved.notes,
            vec![Note::SharedRuntime(fs::canonicalize(&electron).unwrap())]
        );
        // A different binary in another app still resolves.
        let own = binary(&fx, "own-bin");
        app(
            &fx,
            "app.three",
            &format!("[Desktop Entry]\nName=X\nExec={}\n", own.display()),
        );
        assert_eq!(resolve("app.three", &fx.env).unwrap().paths.len(), 1);
    }

    #[test]
    fn hard_links_to_a_shared_runtime_are_not_marked() {
        let fx = fixture("shared-hard-links");
        let runtime = binary(&fx, "runtime");
        let alias = runtime.with_file_name("runtime-alias");
        fs::hard_link(&runtime, &alias).unwrap();
        for (id, path) in [("app.one", &runtime), ("app.two", &alias)] {
            app(
                &fx,
                id,
                &format!(
                    "[Desktop Entry]\nName=X\nExec={} /opt/{id}/app.asar\n",
                    path.display()
                ),
            );
        }
        for (id, path) in [("app.one", runtime), ("app.two", alias)] {
            let resolved = resolve(id, &fx.env).unwrap();
            assert!(resolved.paths.is_empty());
            assert_eq!(
                resolved.notes,
                vec![Note::SharedRuntime(fs::canonicalize(path).unwrap())]
            );
        }
    }

    #[test]
    fn a_portable_entry_marks_the_configured_target() {
        let fx = fixture("portable-absolute");
        let portable = binary(&fx, "portable");
        let target = binary(&fx, "example-target");
        portable_config(
            &fx,
            1,
            "com.example.app",
            &portable_body("com.example.app", &target, false),
        );
        app(
            &fx,
            "com.example.app",
            &format!(
                "[Desktop Entry]\nName=Example\nExec=env PORTABLE_CONF=com.example.app {} -- %u\n",
                portable.display()
            ),
        );
        let resolved = resolve("com.example.app", &fx.env).unwrap();
        assert_eq!(resolved.paths, vec![fs::canonicalize(&target).unwrap()]);
        assert!(resolved.notes.is_empty());
    }

    #[test]
    fn a_renamed_portable_entry_reports_the_config_sandbox_id() {
        let fx = fixture("portable-renamed");
        let portable = binary(&fx, "portable");
        let target = binary(&fx, "renamed-target");
        portable_config(
            &fx,
            1,
            "renamed.entry",
            &portable_body("com.example.sandbox", &target, false),
        );
        app(
            &fx,
            "renamed.entry",
            &format!(
                "[Desktop Entry]\nName=Renamed\nExec=env PORTABLE_CONF=renamed.entry {}\n",
                portable.display()
            ),
        );
        assert_eq!(
            portable_sandbox_id("renamed.entry", &fx.env),
            Some("com.example.sandbox".into())
        );
        app(&fx, "plain", "[Desktop Entry]\nName=Plain\nExec=plain\n");
        assert_eq!(portable_sandbox_id("plain", &fx.env), None);
    }

    #[test]
    fn an_absolute_portable_config_reports_its_sandbox_id() {
        let fx = fixture("portable-absolute-config");
        let portable = binary(&fx, "portable");
        let target = binary(&fx, "custom-target");
        let config = fx.dir.join("custom.toml");
        fs::write(&config, portable_body("com.example.custom", &target, false)).unwrap();
        app(
            &fx,
            "custom.entry",
            &format!(
                "[Desktop Entry]\nName=Custom\nExec=env PORTABLE_CONF={} {}\n",
                config.display(),
                portable.display()
            ),
        );
        assert_eq!(
            portable_sandbox_id("custom.entry", &fx.env),
            Some("com.example.custom".into())
        );
    }

    #[test]
    fn a_portable_bare_target_prefers_the_app_bin_layer() {
        let fx = fixture("portable-overlay");
        let portable = binary(&fx, "portable");
        let overlay = fx.env.portable_roots[1].join("com.example.app/bin/run-app");
        executable_at(&overlay);
        // The same name in PATH must lose to the layer Portable puts on top.
        executable_at(&fx.env.path[0].join("run-app"));
        portable_config(
            &fx,
            1,
            "com.example.app",
            "[metadata]\nappID = \"com.example.app\"\n[exec]\ntarget = \"run-app\"\noverlay = true\n",
        );
        app(
            &fx,
            "com.example.app",
            &format!(
                "[Desktop Entry]\nName=Example\nExec=env PORTABLE_CONF=com.example.app {}\n",
                portable.display()
            ),
        );
        assert_eq!(
            resolve("com.example.app", &fx.env).unwrap().paths,
            vec![fs::canonicalize(&overlay).unwrap()]
        );
    }

    #[test]
    fn a_portable_private_entry_shadows_path_even_without_an_exec_bit() {
        let fx = fixture("portable-shadowed");
        let portable = binary(&fx, "portable");
        let private = fx.env.portable_roots[1].join("com.example.app/bin/run-app");
        fs::create_dir_all(private.parent().unwrap()).unwrap();
        fs::write(&private, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o644)).unwrap();
        executable_at(&fx.env.path[0].join("run-app"));
        portable_config(
            &fx,
            1,
            "com.example.app",
            "[metadata]\nappID = \"com.example.app\"\n[exec]\ntarget = \"run-app\"\noverlay = true\n",
        );
        app(
            &fx,
            "com.example.app",
            &format!(
                "[Desktop Entry]\nName=Example\nExec=env PORTABLE_CONF=com.example.app {}\n",
                portable.display()
            ),
        );
        let resolved = resolve("com.example.app", &fx.env).unwrap();
        assert!(resolved.paths.is_empty());
        assert_eq!(
            resolved.notes,
            vec![Note::PortableEntryMissing("com.example.app".into())]
        );
    }

    #[test]
    fn an_absolute_target_under_usr_bin_uses_the_portable_overlay() {
        let fx = fixture("portable-absolute-overlay");
        let portable = binary(&fx, "portable");
        let private = fx.env.portable_roots[1].join("com.example.app/bin/run-app");
        executable_at(&private);
        portable_config(
            &fx,
            1,
            "com.example.app",
            &portable_body("com.example.app", Path::new("/usr/bin/run-app"), true),
        );
        app(
            &fx,
            "com.example.app",
            &format!(
                "[Desktop Entry]\nName=Example\nExec=env PORTABLE_CONF=com.example.app {}\n",
                portable.display()
            ),
        );
        assert_eq!(
            resolve("com.example.app", &fx.env).unwrap().paths,
            vec![fs::canonicalize(&private).unwrap()]
        );
    }

    #[test]
    fn a_portable_bare_target_without_overlay_uses_path() {
        let fx = fixture("portable-path");
        let portable = binary(&fx, "portable");
        let target = fx.env.path[0].join("run-app");
        executable_at(&target);
        portable_config(
            &fx,
            1,
            "com.example.app",
            "[metadata]\nappID = \"com.example.app\"\n[exec]\ntarget = \"run-app\"\noverlay = false\n",
        );
        app(
            &fx,
            "com.example.app",
            &format!(
                "[Desktop Entry]\nName=Example\nExec=env PORTABLE_CONF=com.example.app {}\n",
                portable.display()
            ),
        );
        assert_eq!(
            resolve("com.example.app", &fx.env).unwrap().paths,
            vec![fs::canonicalize(&target).unwrap()]
        );
    }

    #[test]
    fn a_portable_app_id_cannot_leave_the_info_directory() {
        let fx = fixture("portable-traversal");
        let portable = binary(&fx, "portable");
        let outside = fx.dir.join("escape/bin/run-app");
        executable_at(&outside);
        portable_config(
            &fx,
            1,
            "com.example.app",
            "[metadata]\nappID = \"../escape\"\n[exec]\ntarget = \"run-app\"\noverlay = true\n",
        );
        app(
            &fx,
            "com.example.app",
            &format!(
                "[Desktop Entry]\nName=Example\nExec=env PORTABLE_CONF=com.example.app {}\n",
                portable.display()
            ),
        );
        let resolved = resolve("com.example.app", &fx.env).unwrap();
        assert!(resolved.paths.is_empty());
        assert_eq!(
            resolved.notes,
            vec![Note::PortableEntryMissing("com.example.app".into())]
        );
    }

    #[test]
    fn a_portable_target_that_is_the_runtime_is_not_marked() {
        let fx = fixture("portable-runtime");
        let portable = binary(&fx, "portable");
        portable_config(
            &fx,
            1,
            "com.example.app",
            &portable_body("com.example.app", &portable, false),
        );
        app(
            &fx,
            "com.example.app",
            &format!(
                "[Desktop Entry]\nName=Example\nExec=env PORTABLE_CONF=com.example.app {}\n",
                portable.display()
            ),
        );
        let resolved = resolve("com.example.app", &fx.env).unwrap();
        assert!(resolved.paths.is_empty());
        assert_eq!(
            resolved.notes,
            vec![Note::PortableEntryMissing("com.example.app".into())]
        );
    }

    #[test]
    fn a_portable_user_config_shadows_the_system_config() {
        let fx = fixture("portable-shadow");
        let portable = binary(&fx, "portable");
        let user_target = binary(&fx, "user-target");
        let system_target = binary(&fx, "system-target");
        portable_config(
            &fx,
            0,
            "com.example.app",
            &portable_body("com.example.app", &user_target, false),
        );
        portable_config(
            &fx,
            1,
            "com.example.app",
            &portable_body("com.example.app", &system_target, false),
        );
        app(
            &fx,
            "com.example.app",
            &format!(
                "[Desktop Entry]\nName=Example\nExec=env PORTABLE_CONF=com.example.app {}\n",
                portable.display()
            ),
        );
        assert_eq!(
            resolve("com.example.app", &fx.env).unwrap().paths,
            vec![fs::canonicalize(&user_target).unwrap()]
        );
    }

    #[test]
    fn a_broken_portable_user_config_does_not_fall_back_to_system() {
        let fx = fixture("portable-broken");
        let portable = binary(&fx, "portable");
        let system_target = binary(&fx, "system-target");
        portable_config(&fx, 0, "com.example.app", "[metadata\nappID =");
        portable_config(
            &fx,
            1,
            "com.example.app",
            &portable_body("com.example.app", &system_target, false),
        );
        app(
            &fx,
            "com.example.app",
            &format!(
                "[Desktop Entry]\nName=Example\nExec=env PORTABLE_CONF=com.example.app {}\n",
                portable.display()
            ),
        );
        let resolved = resolve("com.example.app", &fx.env).unwrap();
        assert!(resolved.paths.is_empty());
        assert_eq!(
            resolved.notes,
            vec![Note::PortableEntryMissing("com.example.app".into())]
        );
    }

    #[test]
    fn a_missing_portable_target_is_a_note() {
        let fx = fixture("portable-missing");
        let portable = binary(&fx, "portable");
        app(
            &fx,
            "com.example.app",
            &format!(
                "[Desktop Entry]\nName=Example\nExec=env PORTABLE_CONF=com.example.app {}\n",
                portable.display()
            ),
        );
        let resolved = resolve("com.example.app", &fx.env).unwrap();
        assert!(resolved.paths.is_empty());
        assert_eq!(
            resolved.notes,
            vec![Note::PortableEntryMissing("com.example.app".into())]
        );
    }

    #[test]
    fn portable_entries_do_not_share_the_runtime_binary() {
        let fx = fixture("portable-shared");
        let portable = binary(&fx, "portable");
        for id in ["app.one", "app.two"] {
            let target = binary(&fx, &format!("{id}-target"));
            portable_config(&fx, 1, id, &portable_body(id, &target, false));
            app(
                &fx,
                id,
                &format!(
                    "[Desktop Entry]\nName=X\nExec=env PORTABLE_CONF={id} {}\n",
                    portable.display()
                ),
            );
        }
        for id in ["app.one", "app.two"] {
            let resolved = resolve(id, &fx.env).unwrap();
            assert_eq!(resolved.paths.len(), 1, "{id}");
            assert!(
                !resolved
                    .notes
                    .iter()
                    .any(|note| matches!(note, Note::SharedRuntime(_))),
                "{id}: {:?}",
                resolved.notes
            );
        }
    }

    #[test]
    fn window_aliases_follow_startup_wm_class() {
        let fx = fixture("aliases");
        app(
            &fx,
            "com.tencent.wechat",
            "[Desktop Entry]\nName=WeChat\nExec=wechat\nStartupWMClass=wechat\n",
        );
        assert_eq!(
            window_aliases(&["com.tencent.wechat".into()], &fx.env),
            vec![("wechat".into(), "com.tencent.wechat".into())]
        );
        // The same class on two apps is ambiguous and must not attribute a
        // window to either one.
        app(
            &fx,
            "com.example.other",
            "[Desktop Entry]\nName=Other\nExec=other\nStartupWMClass=wechat\n",
        );
        assert!(
            window_aliases(
                &["com.tencent.wechat".into(), "com.example.other".into()],
                &fx.env
            )
            .is_empty()
        );
        // An unprotected app's claim is ambiguous too, so hiding the
        // protected app must not take over that class.
        assert!(window_aliases(&["com.tencent.wechat".into()], &fx.env).is_empty());
    }

    #[test]
    fn a_class_equal_to_another_apps_id_is_not_an_alias() {
        let fx = fixture("alias-other-id");
        app(
            &fx,
            "com.example.one",
            "[Desktop Entry]\nName=One\nExec=one\nStartupWMClass=com.example.two\n",
        );
        app(
            &fx,
            "com.example.two",
            "[Desktop Entry]\nName=Two\nExec=two\n",
        );
        // App two's windows report its own id as the class. Mapping that id
        // to app one would conceal them under app one's lock.
        assert!(window_aliases(&["com.example.one".into()], &fx.env).is_empty());
    }

    #[test]
    fn a_startup_wm_class_equal_to_the_id_is_not_an_alias() {
        let fx = fixture("alias-self");
        app(
            &fx,
            "org.kde.kate",
            "[Desktop Entry]\nName=Kate\nExec=kate\nStartupWMClass=org.kde.kate\n",
        );
        assert!(window_aliases(&["org.kde.kate".into()], &fx.env).is_empty());
    }

    #[test]
    fn duplicate_inode_is_listed_once() {
        let fx = fixture("dedup");
        let bin = binary(&fx, "dup-bin");
        app(
            &fx,
            "dup.one",
            &format!(
                "[Desktop Entry]\nName=A\nExec={}\nExec={}\n",
                bin.display(),
                bin.display()
            ),
        );
        assert_eq!(resolve("dup.one", &fx.env).unwrap().paths.len(), 1);
    }

    #[test]
    fn subdirectory_ids() {
        let fx = fixture("subdir");
        let bin = binary(&fx, "k-bin");
        let dir = fx.env.data_dirs[0].join("applications/kde4");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("kapp.desktop"),
            format!("[Desktop Entry]\nName=K\nExec={}\n", bin.display()),
        )
        .unwrap();
        assert_eq!(resolve("kde4-kapp", &fx.env).unwrap().name, "K");
    }

    #[test]
    fn symlinked_directories_are_not_walked() {
        let fx = fixture("symlink-dir");
        let bin = binary(&fx, "linked-bin");
        let outside = fx.dir.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(
            outside.join("hidden.desktop"),
            format!("[Desktop Entry]\nName=Hidden\nExec={}\n", bin.display()),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, fx.env.data_dirs[0].join("applications/linkdir"))
            .unwrap();
        // The subdirectory id would be linkdir-hidden if the link were
        // followed. A user-controlled symlink must not steer the root scan.
        assert!(matches!(
            resolve("linkdir-hidden", &fx.env),
            Err(Error::NotFound)
        ));
        // A symlinked desktop file itself is still read.
        let file = outside.join("linked.desktop");
        fs::write(
            &file,
            format!("[Desktop Entry]\nName=Linked\nExec={}\n", bin.display()),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            &file,
            fx.env.data_dirs[0].join("applications/visible.desktop"),
        )
        .unwrap();
        let installed = installed(&fx.env);
        assert!(
            installed
                .iter()
                .any(|a| a.id == "visible" && a.name == "Linked"),
            "{installed:?}"
        );
        assert!(!installed.iter().any(|a| a.id == "linkdir-hidden"));
    }

    #[test]
    fn the_scan_budget_counts_directory_entries_not_desktop_files() {
        let fx = fixture("scan-budget");
        let dir = fx.dir.join("many");
        fs::create_dir_all(&dir).unwrap();
        for i in 0..10 {
            fs::write(dir.join(format!("file-{i}")), "").unwrap();
        }
        let mut out = Vec::new();
        let mut visited = 0;
        let complete = walk_desktop_files(&dir, "", &mut out, 0, &mut visited, 4);
        assert!(!complete);
        assert_eq!(visited, 4);
        assert!(out.is_empty());

        // The production budget reaches the desktop file, an empty one does
        // not. The visited count above is what keeps a tree of unrelated files
        // from being walked without bound.
        let bin = binary(&fx, "budget-bin");
        app(
            &fx,
            "budget.test",
            &format!("[Desktop Entry]\nName=Budget\nExec={}\n", bin.display()),
        );
        let (empty, complete) = all_desktop_files_with(&fx.env, 0);
        assert!(empty.is_empty());
        assert!(!complete);
        let (files, complete) = all_desktop_files_with(&fx.env, MAX_ENTRIES);
        assert!(complete);
        assert!(files.iter().any(|(id, _)| id == "budget.test"));
    }

    #[test]
    fn one_data_directory_cannot_consume_the_whole_scan_budget() {
        let fx = fixture("scan-share");
        let first = fx.env.data_dirs[0].join("applications");
        for i in 0..10 {
            fs::write(first.join(format!("junk-{i}")), "").unwrap();
        }
        let second = fx.dir.join("second-share");
        fs::create_dir_all(second.join("applications")).unwrap();
        let bin = binary(&fx, "share-bin");
        fs::write(
            second.join("applications/share.test.desktop"),
            format!("[Desktop Entry]\nName=Share\nExec={}\n", bin.display()),
        )
        .unwrap();
        let mut env = fx.env.clone();
        env.data_dirs.push(second);
        let (files, complete) = all_desktop_files_with(&env, 4);
        assert!(
            files.iter().any(|(id, _)| id == "share.test"),
            "a directory full of unrelated files used the whole scan budget"
        );
        assert!(
            !complete,
            "a truncated directory must mark the scan incomplete"
        );
    }

    #[test]
    fn a_missing_applications_directory_is_complete() {
        let fx = fixture("missing-applications");
        let missing = fx.dir.join("not-installed");
        let mut out = Vec::new();
        let mut visited = 0;
        assert!(
            walk_desktop_files(&missing, "", &mut out, 0, &mut visited, 16),
            "a missing applications directory must count as empty, not truncated"
        );
        assert!(out.is_empty());
    }

    #[test]
    fn a_subtree_beyond_the_scan_depth_marks_the_scan_incomplete() {
        let fx = fixture("scan-depth");
        let apps = fx.env.data_dirs[0].join("applications");
        let deep = apps.join("d0/d1/d2/d3");
        fs::create_dir_all(&deep).unwrap();
        fs::write(
            deep.join("deep.desktop"),
            "[Desktop Entry]\nName=Deep\nExec=deep\n",
        )
        .unwrap();
        fs::write(
            apps.join("d0/d1/d2/visible.desktop"),
            "[Desktop Entry]\nName=Visible\nExec=visible\n",
        )
        .unwrap();
        let (files, complete) = all_desktop_files_with(&fx.env, MAX_ENTRIES);
        assert!(!complete, "a skipped subtree must mark the scan incomplete");
        assert!(files.iter().any(|(id, _)| id == "d0-d1-d2-visible"));
        assert!(!files.iter().any(|(id, _)| id.contains("deep")));
    }

    /// The real deployment layout: `current -> <arch>/<branch>` and
    /// `<arch>/<branch>/active -> <commit>`. The resolver keeps the
    /// `current/active` path so a reload follows the links.
    fn flatpak_deployment(fx: &Fixture, id: &str, command: &str) -> PathBuf {
        let app = fx.dir.join("home/.local/share/flatpak/app").join(id);
        let branch = app.join("x86_64/stable");
        let commit = branch.join("commit");
        fs::create_dir_all(commit.join("files/bin")).unwrap();
        fs::write(
            commit.join("metadata"),
            format!("[Application]\nname={id}\ncommand={command}\n"),
        )
        .unwrap();
        symlink("commit", branch.join("active")).unwrap();
        symlink("x86_64/stable", app.join("current")).unwrap();
        let base = app.join("current/active");
        executable_at(&base.join(format!("files/bin/{command}")));
        base
    }

    #[test]
    fn flatpak_deployment_entry() {
        let fx = fixture("flatpak");
        let base = flatpak_deployment(&fx, "org.example.App", "example");
        // Name `flatpak` through the fixture PATH: an absolute /usr/bin path
        // would make the test depend on the host's Flatpak installation.
        binary(&fx, "flatpak");
        fs::rename(fx.dir.join("flatpak"), fx.env.path[0].join("flatpak")).unwrap();
        let mut env = fx.env.clone();
        env.flatpak_roots = vec![fx.dir.join("home/.local/share/flatpak")];
        app(
            &fx,
            "org.example.App",
            "[Desktop Entry]\nName=Example\nExec=flatpak run --branch=stable --arch=x86_64 org.example.App\n",
        );
        let resolved = resolve("org.example.App", &env).unwrap();
        // The path keeps `current/active`, so it survives an update.
        assert_eq!(resolved.paths, vec![base.join("files/bin/example")]);
        assert!(resolved.notes.is_empty());
        // Global options before `run` still name the deployment entry.
        app(
            &fx,
            "org.example.App",
            "[Desktop Entry]\nName=Example\nExec=flatpak --user run --branch=stable org.example.App\n",
        );
        assert_eq!(
            resolve("org.example.App", &env).unwrap().paths,
            vec![base.join("files/bin/example")]
        );
        // The generated `--command=/app/bin/<name>` form names the same file.
        app(
            &fx,
            "org.example.App",
            "[Desktop Entry]\nName=Example\nExec=flatpak run --branch=stable --arch=x86_64 --command=/app/bin/example org.example.App\n",
        );
        let resolved = resolve("org.example.App", &env).unwrap();
        assert_eq!(resolved.paths, vec![base.join("files/bin/example")]);
        assert!(resolved.notes.is_empty());
        // A bare command is looked up in the deployment's bin.
        app(
            &fx,
            "org.example.App",
            "[Desktop Entry]\nName=Example\nExec=flatpak run --command=example org.example.App\n",
        );
        assert_eq!(
            resolve("org.example.App", &env).unwrap().paths,
            vec![base.join("files/bin/example")]
        );
        // A metadata command that leaves the deployment is refused.
        fs::write(
            base.join("metadata"),
            "[Application]\ncommand=/usr/bin/sh\n",
        )
        .unwrap();
        assert!(resolve("org.example.App", &env).unwrap().paths.is_empty());
    }

    #[test]
    fn flatpak_user_deployments_follow_the_xdg_data_home() {
        let fx = fixture("flatpak-xdg-data-home");
        let id = "org.example.App";
        flatpak_deployment(&fx, id, "example");
        let data_home = fx.dir.join("custom-data");
        fs::create_dir(&data_home).unwrap();
        fs::rename(
            fx.dir.join("home/.local/share/flatpak"),
            data_home.join("flatpak"),
        )
        .unwrap();
        binary(&fx, "flatpak");
        fs::rename(fx.dir.join("flatpak"), fx.env.path[0].join("flatpak")).unwrap();
        let exports = data_home.join("flatpak/exports/share/applications");
        fs::create_dir_all(&exports).unwrap();
        fs::write(
            exports.join(format!("{id}.desktop")),
            format!("[Desktop Entry]\nName=Example\nExec=flatpak run --user {id}\n"),
        )
        .unwrap();
        let env = Env::from_dirs(
            data_home.clone(),
            "",
            fx.env.path[0].to_str().unwrap(),
            fx.env.config_home.clone(),
        );
        let resolved = resolve(id, &env).unwrap();
        assert_eq!(
            resolved.paths,
            vec![data_home.join(format!("flatpak/app/{id}/current/active/files/bin/example"))]
        );
        assert!(resolved.notes.is_empty());
    }

    #[test]
    fn flatpak_nondefault_selection_is_flagged() {
        let fx = fixture("flatpak-nondefault");
        let base = flatpak_deployment(&fx, "org.example.App", "example");
        binary(&fx, "flatpak");
        fs::rename(fx.dir.join("flatpak"), fx.env.path[0].join("flatpak")).unwrap();
        let mut env = fx.env.clone();
        env.flatpak_roots = vec![fx.dir.join("home/.local/share/flatpak")];
        let note = Note::FlatpakEntryUnconfirmed("org.example.App".into());
        for exec in [
            "flatpak run --branch=beta org.example.App",
            "flatpak run --arch=aarch64 org.example.App",
            "flatpak run --command=/app/bin/other org.example.App",
            "flatpak run --installation=test org.example.App",
            "flatpak run --app-path=/tmp/deploy org.example.App",
        ] {
            app(
                &fx,
                "org.example.App",
                &format!("[Desktop Entry]\nName=Example\nExec={exec}\n"),
            );
            let resolved = resolve("org.example.App", &env).unwrap();
            // The default entry stays so the app can be protected and its
            // paths edited. The note says the launch may use another binary.
            assert_eq!(
                resolved.paths,
                vec![base.join("files/bin/example")],
                "{exec}"
            );
            assert_eq!(resolved.notes, vec![note.clone()], "{exec}");
        }
    }

    #[test]
    fn flatpak_system_selection_skips_the_user_root() {
        let fx = fixture("flatpak-system");
        flatpak_deployment(&fx, "org.example.App", "example");
        binary(&fx, "flatpak");
        fs::rename(fx.dir.join("flatpak"), fx.env.path[0].join("flatpak")).unwrap();
        let mut env = fx.env.clone();
        env.flatpak_roots = vec![fx.dir.join("home/.local/share/flatpak")];
        app(
            &fx,
            "org.example.App",
            "[Desktop Entry]\nName=Example\nExec=flatpak --system run org.example.App\n",
        );
        let resolved = resolve("org.example.App", &env).unwrap();
        assert!(resolved.paths.is_empty());
        assert_eq!(
            resolved.notes,
            vec![Note::FlatpakEntryMissing("org.example.App".into())]
        );
    }

    #[test]
    fn flatpak_id_skips_option_values() {
        let args = |s: &str| split_exec(s);
        assert_eq!(
            flatpak_id(&args(
                "/usr/bin/flatpak run --branch 1.0 --arch x86_64 org.example.App"
            )),
            Some("org.example.App".into())
        );
        assert_eq!(
            flatpak_id(&args("/usr/bin/flatpak run org.example.App")),
            Some("org.example.App".into())
        );
        // Global options before the subcommand are skipped too.
        assert_eq!(
            flatpak_id(&args("/usr/bin/flatpak --user run org.example.App")),
            Some("org.example.App".into())
        );
        assert_eq!(
            flatpak_id(&args(
                "/usr/bin/flatpak --installation test --arch x86_64 run --branch stable org.example.App"
            )),
            Some("org.example.App".into())
        );
        assert_eq!(
            flatpak_id(&args("/usr/bin/flatpak -- run org.example.App")),
            Some("org.example.App".into())
        );
        // Not a run invocation: there is no application id to find.
        assert_eq!(
            flatpak_id(&args("/usr/bin/flatpak --user install org.example.App")),
            None
        );
        // Not a reverse-DNS id with three elements, and nothing that can walk
        // a path.
        assert_eq!(flatpak_id(&args("/usr/bin/flatpak run ../etc")), None);
        assert_eq!(flatpak_id(&args("/usr/bin/flatpak run a.b")), None);
    }

    #[test]
    fn lists_installed_apps() {
        let fx = fixture("installed");
        let bin = binary(&fx, "i-bin");
        app(
            &fx,
            "list.two",
            &format!(
                "[Desktop Entry]\nType=Application\nName=Two\nIcon=two\nExec={}\n",
                bin.display()
            ),
        );
        app(
            &fx,
            "list.one",
            &format!(
                "[Desktop Entry]\nType=Application\nName=One\nExec={}\n",
                bin.display()
            ),
        );
        app(
            &fx,
            "list.link",
            "[Desktop Entry]\nType=Link\nName=Site\nURL=https://example.org\n",
        );
        app(
            &fx,
            "list.hidden",
            &format!(
                "[Desktop Entry]\nType=Application\nNoDisplay=true\nName=Hidden\nExec={}\n",
                bin.display()
            ),
        );
        // Hidden=true removes the entry, unlike NoDisplay, which only keeps it
        // out of menus.
        app(
            &fx,
            "list.gone",
            &format!(
                "[Desktop Entry]\nType=Application\nHidden=true\nName=Gone\nExec={}\n",
                bin.display()
            ),
        );
        let ids: Vec<_> = installed(&fx.env)
            .into_iter()
            .map(|a| (a.id, a.name, a.icon))
            .collect();
        assert_eq!(
            ids,
            vec![
                ("list.one".to_string(), "One".to_string(), String::new()),
                ("list.two".to_string(), "Two".to_string(), "two".to_string()),
            ]
        );
        assert!(matches!(
            resolve("list.gone", &fx.env),
            Err(Error::NotFound)
        ));
    }

    #[test]
    fn display_name_falls_back_to_the_id() {
        let fx = fixture("display-name");
        let bin = binary(&fx, "n-bin");
        app(
            &fx,
            "name.one",
            &format!(
                "[Desktop Entry]\nType=Application\nName=One\\sApp\nExec={}\n",
                bin.display()
            ),
        );
        assert_eq!(display_name("name.one", &fx.env), "One App");
        assert_eq!(display_name("name.none", &fx.env), "name.none");
        app(
            &fx,
            "name.hidden",
            &format!(
                "[Desktop Entry]\nType=Application\nHidden=true\nName=H\nExec={}\n",
                bin.display()
            ),
        );
        assert_eq!(display_name("name.hidden", &fx.env), "name.hidden");
    }

    #[test]
    fn own_user_environment_has_usr_share() {
        let uid = unsafe { libc::getuid() };
        let env = Env::for_user(uid).unwrap();
        let home = crate::users::home(uid).unwrap();
        assert!(
            env.data_dirs
                .iter()
                .any(|d| d == &home.join(".local/share"))
        );
        assert!(env.data_dirs.iter().any(|d| d == Path::new("/usr/share")));
    }

    #[test]
    fn localized_names() {
        let fx = fixture("locale");
        let bin = binary(&fx, "l-bin");
        app(
            &fx,
            "loc.one",
            &format!(
                "[Desktop Entry]\nType=Application\nName=Default\nName[zh_CN]=中文\nName[zh]=简中\nExec={}\n",
                bin.display()
            ),
        );
        let mut env = fx.env.clone();
        env.locale = Some("zh_CN.UTF-8".into());
        assert_eq!(display_name("loc.one", &env), "中文");
        env.locale = Some("zh_TW.UTF-8".into());
        assert_eq!(display_name("loc.one", &env), "简中");
        env.locale = Some("de_DE.UTF-8".into());
        assert_eq!(display_name("loc.one", &env), "Default");
        env.locale = None;
        assert_eq!(display_name("loc.one", &env), "Default");
    }

    #[test]
    fn missing_app_and_missing_command() {
        let fx = fixture("missing");
        assert!(matches!(resolve("nope", &fx.env), Err(Error::NotFound)));
        app(
            &fx,
            "bad.one",
            "[Desktop Entry]\nName=B\nExec=does-not-exist --x\n",
        );
        let resolved = resolve("bad.one", &fx.env).unwrap();
        assert!(resolved.paths.is_empty());
        assert_eq!(
            resolved.notes,
            vec![Note::CommandNotFound("does-not-exist".into())]
        );
    }

    #[test]
    fn ignored_groups_and_comments() {
        let fx = fixture("groups");
        let bin = binary(&fx, "grp-bin");
        app(
            &fx,
            "grp.one",
            &format!(
                "# comment\n[Desktop Entry]\nName=N\nNoDisplay=true\n[Extra]\nExec={}\n",
                bin.display()
            ),
        );
        assert!(resolve("grp.one", &fx.env).unwrap().paths.is_empty());
    }

    mod properties {
        use super::*;
        use proptest::prelude::*;
        use std::sync::atomic::{AtomicU64, Ordering};

        fn property_fixture() -> Fixture {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            fixture(&format!("prop-{}", NEXT.fetch_add(1, Ordering::Relaxed)))
        }

        fn desktop_entry(class: Option<&str>) -> String {
            let class = class.map_or_else(String::new, |class| format!("StartupWMClass={class}\n"));
            format!("[Desktop Entry]\nName=App\nExec=app\n{class}")
        }

        proptest! {
            /// A window class must map to exactly one app, that app must be
            /// one the caller asked about, and no class may be another
            /// installed app's id. A partial scan must publish nothing.
            #[test]
            fn every_alias_names_one_unambiguous_claimant(
                entries in prop::collection::btree_map(
                    0usize..6,
                    prop::option::of((0usize..6, any::<bool>())),
                    0..6,
                ),
                wanted in prop::collection::vec(0usize..6, 0..=6),
            ) {
                let fx = property_fixture();
                let ids: Vec<String> = entries.keys().map(|index| format!("app{index}")).collect();
                let mut claims: std::collections::HashMap<String, Vec<String>> =
                    std::collections::HashMap::new();
                for (index, class) in &entries {
                    let id = format!("app{index}");
                    let class = class.map(|(number, is_app_id)| {
                        if is_app_id {
                            format!("app{number}")
                        } else {
                            format!("class{number}")
                        }
                    });
                    app(&fx, &id, &desktop_entry(class.as_deref()));
                    if let Some(class) = class
                        && class != id
                    {
                        claims.entry(class).or_default().push(id);
                    }
                }
                let wanted: Vec<String> = wanted
                    .iter()
                    .filter(|index| entries.contains_key(*index))
                    .map(|index| format!("app{index}"))
                    .collect();
                let mut expected: Vec<(String, String)> = claims
                    .into_iter()
                    .filter(|(class, claimants)| {
                        claimants.len() == 1
                            && !ids.contains(class)
                            && wanted.contains(&claimants[0])
                    })
                    .map(|(class, claimants)| (class, claimants[0].clone()))
                    .collect();
                expected.sort();
                prop_assert_eq!(window_aliases_with(&wanted, &fx.env, MAX_ENTRIES), expected);
            }
        }

        /// The alias cache is only safe because a partial table is discarded.
        /// A scan that read the alias but exhausted the budget before
        /// finishing must discard the partial table.
        #[test]
        fn a_partial_scan_publishes_no_aliases() {
            let fx = property_fixture();
            app(
                &fx,
                "app0",
                "[Desktop Entry]\nName=App\nExec=app\nStartupWMClass=app0-class\n",
            );
            let second = fx.dir.join("second-share");
            std::fs::create_dir_all(second.join("applications")).unwrap();
            for name in ["junk-1", "junk-2"] {
                std::fs::write(second.join("applications").join(name), "").unwrap();
            }
            let mut env = fx.env.clone();
            env.data_dirs.push(second);
            let wanted = vec!["app0".to_string()];
            assert_eq!(
                window_aliases_with(&wanted, &fx.env, MAX_ENTRIES),
                vec![("app0-class".into(), "app0".into())]
            );
            // The first directory produced the alias, then the second one
            // exhausted the two-entry budget. Without the completeness guard
            // this partial table would publish that alias.
            assert!(
                window_aliases_with(&wanted, &env, 2).is_empty(),
                "a scan that read the alias but stopped early must not publish it"
            );
        }
    }
}
