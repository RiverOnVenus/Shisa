//! Desktop file lookup and protected path resolution (docs/subsystems/launch-gate.md).
//!
//! The settings UI and `shisa protect` both go through this. Everything here
//! is read-only and works on injected directories, so the tests do not need
//! the real /usr/share.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;

use crate::i18n::Language;

mod env;
mod exec;
mod flatpak;
mod portable;
mod scan;
mod unsuitable;

pub use env::Env;
pub use exec::split_exec;
pub use portable::portable_sandbox_id;
pub use scan::{DesktopStamp, FileFactsCache, Index, window_aliases};
pub use unsuitable::{Unsuitable, unsuitable, unsuitable_opened};

#[cfg(test)]
use env::{may_read_as_owner, session_env, session_env_cgroup, session_env_proc, system_path};
#[cfg(test)]
use flatpak::flatpak_id;
#[cfg(test)]
use scan::{all_desktop_files_with, walk_desktop_files, window_aliases_with};
#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::os::unix::fs::MetadataExt;
#[cfg(test)]
use std::path::Path;
#[cfg(test)]
use unsuitable::program_class;

use exec::{Command, exec_lines, file_id, resolve_command, skip_env};
use portable::{normal_relative, single_component};
use scan::{all_desktop_files, desktop_name, is_hidden, locale_keys, parse_installed_entry};

/// Bounds for one scan, so a user cannot make the daemon walk or read
/// without limit through their own applications directories.
const MAX_ENTRIES: usize = 8192;
const MAX_SCAN_BYTES: usize = 8 << 20;

type Inode = (u64, u64);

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
    let wanted = locale_keys(env.locale.as_deref());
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
        let Some((name, icon)) = parse_installed_entry(&text, &wanted) else {
            continue;
        };
        out.push(InstalledApp { name, icon, id });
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

/// The names of several apps in one pass over the desktop files. Each app
/// keeps the first desktop file found for it, as [`display_name`] does.
pub fn display_names(app_ids: &[String], env: &Env) -> Vec<String> {
    let wanted: HashSet<&str> = app_ids.iter().map(String::as_str).collect();
    let mut names: HashMap<&str, String> = HashMap::new();
    for (id, path) in all_desktop_files(env) {
        let Some(key) = wanted.get(id.as_str()).copied() else {
            continue;
        };
        if names.contains_key(key) {
            continue;
        }
        let name = match env.read(&path) {
            Ok(text) if !is_hidden(&text) => {
                let name = desktop_name(&text, env.locale.as_deref());
                if name.is_empty() { id } else { name }
            }
            _ => id,
        };
        names.insert(key, name);
    }
    app_ids
        .iter()
        .map(|id| {
            names
                .get(id.as_str())
                .cloned()
                .unwrap_or_else(|| id.clone())
        })
        .collect()
}

/// Resolve every `Exec` line of an installed application.
pub fn resolve(app_id: &str, env: &Env) -> Result<Resolved, Error> {
    resolve_in(&Index::scan(env), app_id, env)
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

#[cfg(test)]
mod tests;
