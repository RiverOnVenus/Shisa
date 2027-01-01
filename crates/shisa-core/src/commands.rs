//! Trusted external command resolution shared by `shisa-core`, `shisa-agent`,
//! and `shisa-cli`.
//!
//! Resolves desktop and system tools only from fixed system directories rather
//! than trusting arbitrary user-writable `PATH` prefixes, skips non-executable
//! entries (BP-24), and supports explicit test overrides via
//! [`CommandResolver`].

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// System-owned binary directories searched in order across Arch, Fedora,
/// Debian, NixOS, and immutable distributions.
pub const TRUSTED_SYSTEM_DIRS: &[&str] = &[
    "/usr/bin",
    "/bin",
    "/usr/local/bin",
    "/run/current-system/sw/bin",
];

/// External binaries invoked by Shisa's user-side components.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tool {
    KWriteConfig6,
    GSettings,
    Systemctl,
    Timeout,
    Stdbuf,
    PwDump,
    PwCli,
    Pactl,
    SystemdRun,
    ShisaSettings,
    Pkttyagent,
}

impl Tool {
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::KWriteConfig6 => "kwriteconfig6",
            Self::GSettings => "gsettings",
            Self::Systemctl => "systemctl",
            Self::Timeout => "timeout",
            Self::Stdbuf => "stdbuf",
            Self::PwDump => "pw-dump",
            Self::PwCli => "pw-cli",
            Self::Pactl => "pactl",
            Self::SystemdRun => "systemd-run",
            Self::ShisaSettings => "shisa-settings",
            Self::Pkttyagent => "pkttyagent",
        }
    }

    pub const fn env_override(self) -> Option<&'static str> {
        match self {
            Self::ShisaSettings => Some("SHISA_SETTINGS_BIN"),
            _ => None,
        }
    }

    pub const fn default_path(self) -> &'static str {
        match self {
            Self::KWriteConfig6 => "/usr/bin/kwriteconfig6",
            Self::GSettings => "/usr/bin/gsettings",
            Self::Systemctl => "/usr/bin/systemctl",
            Self::Timeout => "/usr/bin/timeout",
            Self::Stdbuf => "/usr/bin/stdbuf",
            Self::PwDump => "/usr/bin/pw-dump",
            Self::PwCli => "/usr/bin/pw-cli",
            Self::Pactl => "/usr/bin/pactl",
            Self::SystemdRun => "/usr/bin/systemd-run",
            Self::ShisaSettings => "/usr/bin/shisa-settings",
            Self::Pkttyagent => "/usr/bin/pkttyagent",
        }
    }
}

/// Resolves external desktop and system tools from trusted directories with
/// optional per-tool overrides for isolated tests.
#[derive(Clone, Debug)]
pub struct CommandResolver {
    search_dirs: Vec<PathBuf>,
    overrides: BTreeMap<Tool, PathBuf>,
}

impl Default for CommandResolver {
    fn default() -> Self {
        Self::system()
    }
}

impl CommandResolver {
    pub fn system() -> Self {
        Self {
            search_dirs: TRUSTED_SYSTEM_DIRS.iter().map(PathBuf::from).collect(),
            overrides: BTreeMap::new(),
        }
    }

    pub fn with_dirs(dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            search_dirs: dirs.into_iter().collect(),
            overrides: BTreeMap::new(),
        }
    }

    pub fn with_override(mut self, tool: Tool, path: PathBuf) -> Self {
        self.overrides.insert(tool, path);
        self
    }

    /// Resolve `tool` to an executable regular file in an explicit override,
    /// an allowed environment override (such as `SHISA_SETTINGS_BIN`), or
    /// the configured trusted system directories.
    pub fn resolve(&self, tool: Tool) -> Option<PathBuf> {
        if let Some(path) = self.overrides.get(&tool) {
            return is_executable_file(path).then(|| path.clone());
        }
        if let Some(var) = tool.env_override()
            && let Some(override_path) = env::var_os(var).filter(|value| !value.is_empty())
        {
            return Some(PathBuf::from(override_path));
        }
        for dir in &self.search_dirs {
            let candidate = dir.join(tool.binary_name());
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// Resolve `tool`, falling back to its canonical system path so spawn
    /// errors still report a concrete executable path when missing.
    pub fn resolve_or_default(&self, tool: Tool) -> PathBuf {
        self.resolve(tool)
            .unwrap_or_else(|| PathBuf::from(tool.default_path()))
    }

    pub fn is_available(&self, tool: Tool) -> bool {
        self.resolve(tool).is_some()
    }
}

/// Resolve `tool` using [`CommandResolver::system`].
pub fn resolve(tool: Tool) -> Option<PathBuf> {
    CommandResolver::system().resolve(tool)
}

/// Resolve `tool` using [`CommandResolver::system`], falling back to its
/// canonical default path if absent.
pub fn resolve_or_default(tool: Tool) -> PathBuf {
    CommandResolver::system().resolve_or_default(tool)
}

/// Check whether `tool` resolves to an executable file in trusted system
/// directories.
pub fn is_available(tool: Tool) -> bool {
    CommandResolver::system().is_available(tool)
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::Permissions;

    #[test]
    fn resolver_skips_non_executable_files_and_picks_first_executable_match() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();

        // Non-executable file in an earlier directory must not shadow a real binary (BP-24).
        let non_exec = first.join("kwriteconfig6");
        fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&non_exec, Permissions::from_mode(0o644)).unwrap();

        let exec = second.join("kwriteconfig6");
        fs::write(&exec, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&exec, Permissions::from_mode(0o755)).unwrap();

        // Directory with the same name must not match.
        fs::create_dir(first.join("gsettings")).unwrap();

        let resolver = CommandResolver::with_dirs([first, second]);
        assert_eq!(resolver.resolve(Tool::KWriteConfig6), Some(exec));
        assert!(resolver.is_available(Tool::KWriteConfig6));
        assert_eq!(resolver.resolve(Tool::GSettings), None);
        assert_eq!(
            resolver.resolve_or_default(Tool::GSettings),
            PathBuf::from("/usr/bin/gsettings")
        );
    }

    #[test]
    fn resolver_supports_explicit_test_overrides() {
        let root = tempfile::tempdir().unwrap();
        let custom = root.path().join("fake-pw-dump");
        fs::write(&custom, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&custom, Permissions::from_mode(0o755)).unwrap();

        let resolver = CommandResolver::with_dirs(Vec::<PathBuf>::new())
            .with_override(Tool::PwDump, custom.clone());
        assert_eq!(resolver.resolve(Tool::PwDump), Some(custom));
        assert!(resolver.is_available(Tool::PwDump));

        // A non-executable override is rejected too.
        let non_exec = root.path().join("non-exec-pactl");
        fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&non_exec, Permissions::from_mode(0o644)).unwrap();
        let resolver = resolver.with_override(Tool::Pactl, non_exec);
        assert_eq!(resolver.resolve(Tool::Pactl), None);
    }
}
