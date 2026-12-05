//! `flatpak run` command-line parsing and deployment entry lookup.
//!
//! A `flatpak run` Exec line names the shared `flatpak` binary, but the
//! application that starts is the entry inside its deployment. These helpers
//! find that entry and tell whether the default deployment is the one the
//! line selects (docs/subsystems/launch-gate.md).

use std::fs;
use std::path::{Path, PathBuf};

use super::{Env, split_exec};

/// The position of the `run` subcommand in a `flatpak` command line, after
/// any global options. None when this is not a `flatpak run` invocation.
pub(super) fn flatpak_run(args: &[String]) -> Option<usize> {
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
pub(super) const SYSTEM_FLATPAK: &str = "/var/lib/flatpak";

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

pub(super) fn flatpak_id(args: &[String]) -> Option<String> {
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
pub(super) enum FlatpakEntry {
    /// `current/active` and the metadata command are what the launcher runs.
    Confirmed(PathBuf),
    /// The entry exists, but the launcher may select another installation,
    /// deployment, branch, architecture, or command.
    Unconfirmed(PathBuf),
    /// No deployment entry was found.
    Missing,
}

pub(super) fn flatpak_entry(args: &[String], env: &Env) -> FlatpakEntry {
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
