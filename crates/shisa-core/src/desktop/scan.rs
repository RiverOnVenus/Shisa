//! Desktop directory scanning, metadata stamps, entry field parsing, and window aliases.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::exec::{decode_escapes, shared_commands};
use super::portable::PortableEntries;
use super::{Env, Inode, InstalledApp, MAX_ENTRIES, MAX_SCAN_BYTES};

/// Metadata for the directories and files that feed desktop-file scans. A
/// caller that keeps parsed results can validate this stamp cheaply and
/// rebuild only when the desktop changed or the cache's own age ran out.
#[derive(Clone, Debug)]
pub struct DesktopStamp {
    entries: Vec<(PathBuf, Option<EntryStamp>)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EntryStamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

impl EntryStamp {
    fn of(meta: &fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            mtime: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }
}

fn entry_stamp(path: &Path) -> Option<EntryStamp> {
    fs::metadata(path).ok().map(|meta| EntryStamp::of(&meta))
}

impl DesktopStamp {
    pub fn capture(env: &Env) -> Self {
        let mut paths = Vec::new();
        let mut visited = 0;
        for dir in &env.data_dirs {
            collect_scan_dirs(&dir.join("applications"), 0, &mut paths, &mut visited);
        }
        for dir in &env.portable_roots {
            paths.push(dir.clone());
        }
        for dir in &env.flatpak_roots {
            paths.push(dir.clone());
            paths.push(dir.join("app"));
        }
        paths.extend(env.path.iter().cloned());
        if env.config_home.is_absolute() {
            paths.push(crate::i18n::config_path(&env.config_home));
        }
        paths.sort();
        paths.dedup();
        let entries = paths
            .into_iter()
            .map(|path| {
                let stamp = entry_stamp(&path);
                (path, stamp)
            })
            .collect();
        Self { entries }
    }

    pub fn matches(&self) -> bool {
        self.entries
            .iter()
            .all(|(path, stamp)| entry_stamp(path) == *stamp)
    }
}

fn collect_scan_dirs(dir: &Path, depth: u8, out: &mut Vec<PathBuf>, visited: &mut usize) {
    out.push(dir.to_path_buf());
    if depth >= 3 || *visited >= MAX_ENTRIES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *visited >= MAX_ENTRIES {
            break;
        }
        *visited += 1;
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if is_dir {
            collect_scan_dirs(&entry.path(), depth + 1, out, visited);
        }
    }
}

/// Parsed fields of one desktop file, kept against its metadata so a forced
/// alias rebuild can walk the directory without rereading unchanged files.
#[derive(Clone)]
struct FileFacts {
    bytes: usize,
    hidden: bool,
    startup_wm_class: Option<String>,
}

/// Per-process cache for desktop file facts.
#[derive(Default)]
pub struct FileFactsCache {
    entries: HashMap<PathBuf, (EntryStamp, Option<FileFacts>)>,
}

impl FileFactsCache {
    pub fn window_aliases(&mut self, app_ids: &[String], env: &Env) -> Vec<(String, String)> {
        self.window_aliases_with(app_ids, env, MAX_ENTRIES)
    }

    fn window_aliases_with(
        &mut self,
        app_ids: &[String],
        env: &Env,
        limit: usize,
    ) -> Vec<(String, String)> {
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
            let Some(facts) = self.facts(&path, env) else {
                continue;
            };
            bytes += facts.bytes;
            if bytes > MAX_SCAN_BYTES {
                return Vec::new();
            }
            if facts.hidden {
                continue;
            }
            let Some(class) = facts.startup_wm_class else {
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

    fn facts(&mut self, path: &Path, env: &Env) -> Option<FileFacts> {
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(_) => {
                self.entries.remove(path);
                return None;
            }
        };
        let stamp = EntryStamp::of(&meta);
        if let Some((cached, facts)) = self.entries.get(path)
            && *cached == stamp
        {
            return facts.clone();
        }
        if self.entries.len() >= MAX_ENTRIES * 2 && !self.entries.contains_key(path) {
            self.entries.clear();
        }
        let facts = env.read(path).ok().map(|text| {
            let hidden = is_hidden(&text);
            let startup_wm_class = (!hidden).then(|| startup_wm_class(&text)).flatten();
            FileFacts {
                bytes: text.len(),
                hidden,
                startup_wm_class,
            }
        });
        let unchanged = entry_stamp(path) == Some(stamp);
        if unchanged {
            self.entries
                .insert(path.to_path_buf(), (stamp, facts.clone()));
        } else {
            self.entries.remove(path);
        }
        facts
    }
}

/// Window identifiers KWin can report for the given apps, mapped to the app
/// id. KWin reports a Wayland window's own `app_id` (or an X11 window's
/// `WM_CLASS`), which is not always the desktop file id. `StartupWMClass` is
/// the desktop entry's declared mapping for that case.
///
/// The first desktop file for an id wins, as in [`super::installed`]. An
/// identifier that is another installed app's id, or that two apps claim as
/// `StartupWMClass`, is dropped instead of hiding one app's windows under the
/// other's lock, even when only one of them is protected. A scan that stops
/// at the entry or byte budget returns no aliases: a partial table cannot
/// tell which identifiers are ambiguous.
pub fn window_aliases(app_ids: &[String], env: &Env) -> Vec<(String, String)> {
    FileFactsCache::default().window_aliases(app_ids, env)
}

/// The same table with an explicit entry budget. Tests use a small budget to
/// exercise the rule that a partial scan publishes no aliases.
#[cfg(test)]
pub(super) fn window_aliases_with(
    app_ids: &[String],
    env: &Env,
    limit: usize,
) -> Vec<(String, String)> {
    FileFactsCache::default().window_aliases_with(app_ids, env, limit)
}

pub(super) fn desktop_entry_lines(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines()
        .map(str::trim)
        .skip_while(|line| *line != "[Desktop Entry]")
        .skip(1)
        .take_while(|line| !(line.starts_with('[') && line.ends_with(']')))
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.trim(), v.trim()))
}

pub(super) fn parse_installed_entry(text: &str, wanted: &[String]) -> Option<(String, String)> {
    let mut kind: Option<&str> = None;
    let mut has_exec = false;
    let mut no_display = false;
    let mut hidden = false;
    let mut icon = "";
    let mut default_name: Option<&str> = None;
    let mut best_name: Option<(usize, &str)> = None;

    for (key, value) in desktop_entry_lines(text) {
        match key {
            "Type" => kind = Some(value),
            "Exec" => has_exec = true,
            "NoDisplay" => no_display = value == "true",
            "Hidden" => hidden = value == "true",
            "Icon" => icon = value,
            "Name" => default_name = Some(value),
            other => {
                if let Some(loc) = other
                    .strip_prefix("Name[")
                    .and_then(|k| k.strip_suffix(']'))
                    && let Some(rank) = wanted.iter().position(|w| w == loc)
                    && best_name.is_none_or(|(best, _)| rank < best)
                {
                    best_name = Some((rank, value));
                }
            }
        }
    }

    if !(kind.map_or(has_exec, |k| k == "Application") && has_exec && !no_display && !hidden) {
        return None;
    }
    let name = best_name
        .map(|(_, v)| v)
        .or(default_name)
        .map(decode_escapes)
        .unwrap_or_default();
    Some((name, decode_escapes(icon)))
}

/// `StartupWMClass` from the main group.
fn startup_wm_class(text: &str) -> Option<String> {
    for (key, value) in desktop_entry_lines(text) {
        if key == "StartupWMClass" {
            return Some(decode_escapes(value));
        }
    }
    None
}

/// `Hidden=true` removes an entry, including one of the same id further down
/// the data directory list, so a lookup that finds one stops there.
pub(super) fn is_hidden(text: &str) -> bool {
    desktop_entry_lines(text).any(|(key, value)| key == "Hidden" && value == "true")
}

/// `Name` from the main group, preferring a key for the current locale. The
/// spec asks clients to try `Name[lang_COUNTRY]`, then `Name[lang]`, then
/// `Name`.
pub(super) fn desktop_name(text: &str, locale: Option<&str>) -> String {
    let wanted = locale_keys(locale);
    let mut default = None;
    let mut best: Option<(usize, &str)> = None;
    for (key, value) in desktop_entry_lines(text) {
        match key {
            "Name" => default = Some(value),
            other => {
                if let Some(loc) = other
                    .strip_prefix("Name[")
                    .and_then(|k| k.strip_suffix(']'))
                    && let Some(rank) = wanted.iter().position(|w| w == loc)
                    && best.is_none_or(|(best_rank, _)| rank < best_rank)
                {
                    best = Some((rank, value));
                }
            }
        }
    }
    best.map(|(_, v)| v)
        .or(default)
        .map(decode_escapes)
        .unwrap_or_default()
}

/// Locale keys to try, most specific first. `zh_CN.UTF-8` becomes `zh_CN`,
/// then `zh`.
pub(super) fn locale_keys(locale: Option<&str>) -> Vec<String> {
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

/// One pass over the desktop files: where each id lives, which binaries
/// are shared runtimes, and the Portable targets the entries select. Building
/// it reads every desktop file and the Portable configs they name, so a
/// caller that resolves several apps in a row keeps it around.
pub struct Index {
    pub(super) files: Vec<(String, PathBuf)>,
    pub(super) shared: HashSet<Inode>,
    pub(super) portable: PortableEntries,
}

impl Index {
    pub fn scan(env: &Env) -> Self {
        let files = all_desktop_files(env);
        let (shared, portable, _) = shared_commands(&files, env, false);
        Index {
            files,
            shared,
            portable,
        }
    }

    pub fn scan_with_installed(env: &Env) -> (Self, Vec<InstalledApp>) {
        let files = all_desktop_files(env);
        let (shared, portable, installed) = shared_commands(&files, env, true);
        (
            Index {
                files,
                shared,
                portable,
            },
            installed,
        )
    }
}

/// Walk one applications directory, counting every entry against the scan
/// budget. The budget is on entries visited, not on the `.desktop` files that
/// make it into `out`: a directory full of unrelated files must not make the
/// root-side scan walk it without bound. Returns whether the directory was
/// scanned completely.
pub(super) fn walk_desktop_files(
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

pub(super) fn all_desktop_files(env: &Env) -> Vec<(String, PathBuf)> {
    all_desktop_files_with(env, MAX_ENTRIES).0
}

/// The desktop files found within `limit` directory entries, and whether every
/// directory was scanned completely. A truncated scan can miss a desktop id or
/// a competing claim, so callers that need an unambiguous view must not use a
/// partial result.
pub(super) fn all_desktop_files_with(env: &Env, limit: usize) -> (Vec<(String, PathBuf)>, bool) {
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
