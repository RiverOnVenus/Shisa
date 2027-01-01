//! Desktop `Exec` parsing, command resolution, and shared-runtime detection.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::flatpak::{FlatpakEntry, flatpak_entry, flatpak_id, flatpak_run};
use super::portable::PortableEntries;
use super::scan::{is_hidden, locale_keys, parse_installed_entry};
use super::{Env, Inode, InstalledApp, MAX_SCAN_BYTES};

/// All `Exec` values of the main group and the actions.
pub(super) fn exec_lines(text: &str) -> Vec<String> {
    let mut group = "";
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name;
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
pub(super) fn decode_escapes(value: &str) -> String {
    if !value.contains('\\') {
        return value.to_string();
    }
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

/// `Exec=env VAR=value program ...` starts the program, not env. Drop the
/// `env` word, its options and the assignments, so the program is what gets
/// resolved. Marking /usr/bin/env itself would be useless.
pub(super) fn skip_env(args: &[String]) -> &[String] {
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

pub(super) enum Command {
    File(PathBuf),
    Missing,
    FlatpakEntryMissing(String),
    FlatpakEntryUnconfirmed(String, PathBuf),
    PortableEntryMissing(String),
}

/// Find the executable behind the first argument of an Exec line. A Portable
/// entry names the shared `portable` binary in `Exec`, but the sandbox starts
/// the target from its configuration, so that target is what gets marked.
fn resolve_command_cached(
    all: &[String],
    env: &Env,
    portable: &PortableEntries,
    command_cache: &mut HashMap<String, Option<PathBuf>>,
) -> Command {
    let args = skip_env(all);
    let Some(command) = args.first() else {
        return Command::Missing;
    };
    let file = match command_cache.get(command) {
        Some(Some(path)) => path.clone(),
        Some(None) => return Command::Missing,
        None => {
            let found = find_file(command, env);
            command_cache.insert(command.clone(), found.clone());
            match found {
                Some(path) => path,
                None => return Command::Missing,
            }
        }
    };
    finish_resolve_command(all, args, file, env, portable)
}

pub(super) fn resolve_command(all: &[String], env: &Env, portable: &PortableEntries) -> Command {
    let args = skip_env(all);
    let Some(command) = args.first() else {
        return Command::Missing;
    };
    let Some(file) = find_file(command, env) else {
        return Command::Missing;
    };
    finish_resolve_command(all, args, file, env, portable)
}

fn finish_resolve_command(
    all: &[String],
    args: &[String],
    file: PathBuf,
    env: &Env,
    portable: &PortableEntries,
) -> Command {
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
pub(super) fn portable_conf(all: &[String]) -> Option<String> {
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

pub(super) fn canonical_file(path: &Path) -> Option<PathBuf> {
    let meta = fs::metadata(path).ok()?;
    // A file with no execute bit cannot be run by anyone. A file executable
    // only by its owner or group is still accepted, because the resolver does
    // not carry the target user's uid and groups.
    if !meta.is_file() || meta.mode() & 0o111 == 0 {
        return None;
    }
    fs::canonicalize(path).ok()
}

pub(super) fn file_id(path: &Path) -> io::Result<Inode> {
    let meta = fs::metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

/// Executables that several applications name as their command. Marking one
/// would lock every application using it.
///
/// The first desktop file for an id wins, exactly as in [`super::resolve_in`]
/// and [`super::installed`]: a user copy in `~/.local/share/applications`
/// shadows the system file, and counting both would pass one application off
/// as two.
///
/// A binary is shared when two different applications make it run different
/// things. One application often ships several entries (`codium` and
/// `codium-wayland`) and more `Exec` lines in its actions, and those share
/// the protected path (docs/subsystems/launch-gate.md), so every entry of one
/// id counts as that one application. Electron apps pass different `app.asar`
/// files and a launcher gets different `env` assignments, so those differ.
pub(super) fn shared_commands(
    files: &[(String, PathBuf)],
    env: &Env,
    collect_installed: bool,
) -> (HashSet<Inode>, PortableEntries, Vec<InstalledApp>) {
    let mut targets: HashMap<Inode, HashMap<&str, HashSet<String>>> = HashMap::new();
    let mut packaged_handlers = HashSet::new();
    let mut generated_handlers = Vec::new();
    let mut portable = PortableEntries::default();
    let mut command_cache: HashMap<String, Option<PathBuf>> = HashMap::new();
    let mut inode_cache: HashMap<PathBuf, Inode> = HashMap::new();
    let wanted = collect_installed.then(|| locale_keys(env.locale.as_deref()));
    let mut installed = Vec::new();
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
        if let Some(wanted) = &wanted
            && let Some((name, icon)) = parse_installed_entry(&text, wanted)
        {
            installed.push(InstalledApp {
                name,
                icon,
                id: id.clone(),
            });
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
            let file = match resolve_command_cached(&all, env, &portable, &mut command_cache) {
                Command::File(file) | Command::FlatpakEntryUnconfirmed(_, file) => file,
                Command::Missing
                | Command::FlatpakEntryMissing(_)
                | Command::PortableEntryMissing(_) => continue,
            };
            let inode = match inode_cache.get(&file).copied() {
                Some(id) => Ok(id),
                None => file_id(&file).inspect(|&id| {
                    inode_cache.insert(file.clone(), id);
                }),
            };
            if let Ok(inode) = inode {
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
    if collect_installed {
        installed.sort_by_key(|a| a.name.to_lowercase());
    }
    (shared, portable, installed)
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
