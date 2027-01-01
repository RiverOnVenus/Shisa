//! Safety checks preventing shells, system binaries, and Shisa itself from being marked.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Inode;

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

pub(super) fn program_class(name: &str) -> Option<Unsuitable> {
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
