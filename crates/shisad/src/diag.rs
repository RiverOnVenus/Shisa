//! Numbers about the running daemon, for the settings window's diagnostics
//! card.
//!
//! The reload thread owns everything interesting here and writes it as it
//! works. The bus only reads. Nothing in this module touches the fanotify
//! loop.

use crate::clock::now_ms;
use crate::load::Failures;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

/// The account that holds the app-lock password. It is created by
/// `data/shisa-lock.sysusers` and named by
/// `data/49-shisa-admin.rules`, so it has to match both.
pub(crate) const ADMIN_USER: &str = "shisa-lock";

/// Where a system without a readable shadow file stands. Reporting "no
/// password" would send a working installation to the terminal.
const UNKNOWN_READY: bool = true;

#[derive(Debug)]
pub struct Diag {
    version: &'static str,
    config_dir: PathBuf,
    started: i64,
    reloaded: AtomicI64,
    failed: AtomicI64,
    config_failed: AtomicI64,
    /// Which account's file the timestamp belongs to, so the bus answers for
    /// the caller rather than for whichever file failed last.
    load_failures: Mutex<Failures>,
}

impl Diag {
    pub fn new(config_dir: PathBuf) -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            config_dir,
            started: now_ms(),
            reloaded: AtomicI64::new(0),
            failed: AtomicI64::new(0),
            config_failed: AtomicI64::new(0),
            load_failures: Mutex::new(Failures::default()),
        }
    }

    /// A load finished, whatever it found.
    pub fn note_reload(&self) {
        self.reloaded.store(now_ms(), Ordering::Relaxed);
    }

    /// The latest load could not mark every configured path.
    pub fn note_failure(&self) {
        self.failed.store(now_ms(), Ordering::Relaxed);
    }

    /// The latest load marked every configured path. Clearing the time makes
    /// the diagnostics card describe the current state instead of staying red
    /// after a transient failure was fixed.
    pub fn clear_failure(&self) {
        self.failed.store(0, Ordering::Relaxed);
    }

    pub fn version(&self) -> &'static str {
        self.version
    }

    pub fn started(&self) -> i64 {
        self.started
    }

    pub fn reloaded(&self) -> i64 {
        self.reloaded.load(Ordering::Relaxed)
    }

    pub fn failed(&self) -> i64 {
        self.failed.load(Ordering::Relaxed)
    }

    /// Record what the latest load could not read or parse. The previous
    /// policy stays in force. The names are kept with the time, because an
    /// account whose own file is fine has nothing to fix.
    pub fn note_load(&self, failures: &Failures) {
        *self.load_failures.lock().unwrap() = Failures {
            directory: failures.directory,
            users: failures.users.clone(),
        };
        if failures.any() {
            self.config_failed.store(now_ms(), Ordering::Relaxed);
        } else {
            self.config_failed.store(0, Ordering::Relaxed);
        }
    }

    /// When the latest load left something unread, or 0. This is the
    /// daemon-wide answer the retry schedule uses. A caller asking about its
    /// own file uses [`Diag::config_failed_for`].
    pub fn config_failed(&self) -> i64 {
        self.config_failed.load(Ordering::Relaxed)
    }

    /// When this account's configuration last failed to load, or 0 when it
    /// did not. A directory failure leaves every account without a policy, so
    /// it is reported to all of them.
    pub fn config_failed_for(&self, name: &str) -> i64 {
        if self.load_failures.lock().unwrap().for_user(name) {
            self.config_failed.load(Ordering::Relaxed)
        } else {
            0
        }
    }

    /// One user's policy file, whether or not it exists yet.
    pub fn config_path(&self, name: &str) -> String {
        self.config_dir
            .join(format!("{name}.toml"))
            .display()
            .to_string()
    }
}

/// Whether the app-lock account has a password. `systemd-sysusers` creates it
/// locked, and until root runs `passwd` every polkit check for the app-lock
/// password fails, so the settings window warns about it from the start.
///
/// The file is read into the daemon's memory, but only whether the account's
/// field is set leaves this function, as a boolean.
pub fn admin_ready() -> bool {
    match std::fs::read_to_string("/etc/shadow") {
        Ok(text) => password_set(&text, ADMIN_USER),
        Err(_) => UNKNOWN_READY,
    }
}

/// Mirrors `passwd -S`: `!`, `!!` and `*` all mean locked or unset.
fn password_set(text: &str, user: &str) -> bool {
    for line in text.lines() {
        let mut fields = line.split(':');
        if fields.next() != Some(user) {
            continue;
        }
        let Some(hash) = fields.next() else {
            return false;
        };
        return !(hash.is_empty() || hash.starts_with('!') || hash == "*");
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hash_means_the_password_is_set() {
        let shadow = format!("root:$y$j9T$abc:19000::::::\n{ADMIN_USER}:$y$j9T$def:19000::::::\n");
        assert!(password_set(&shadow, ADMIN_USER));
    }

    #[test]
    fn locked_and_unset_accounts_are_not_ready() {
        for field in ["!", "!!", "*", ""] {
            let shadow = format!("{ADMIN_USER}:{field}:19000::::::\n");
            assert!(!password_set(&shadow, ADMIN_USER), "{field:?}");
        }
        // Another account's line is skipped, and a missing line is not ready.
        assert!(!password_set("root:$y$j9T$abc:19000::::::\n", ADMIN_USER));
        assert!(!password_set(ADMIN_USER, ADMIN_USER));
    }

    #[test]
    fn the_config_path_is_the_users_own_file() {
        let diag = Diag::new(PathBuf::from("/etc/shisa/users"));
        assert_eq!(diag.config_path("alice"), "/etc/shisa/users/alice.toml");
        assert_eq!(diag.started(), diag.started());
        assert!(diag.started() > 0);
        assert_eq!(diag.reloaded(), 0);
    }

    #[test]
    fn a_config_failure_names_the_account_it_belongs_to() {
        let diag = Diag::new(PathBuf::from("/etc/shisa/users"));
        diag.note_load(&Failures {
            directory: false,
            users: vec!["alice".into()],
        });
        assert!(diag.config_failed_for("alice") > 0);
        // Another account's file must not make this caller look broken.
        assert_eq!(diag.config_failed_for("bob"), 0);
        diag.note_load(&Failures::default());
        assert_eq!(diag.config_failed_for("alice"), 0);
    }

    #[test]
    fn a_directory_failure_is_reported_to_every_account() {
        let diag = Diag::new(PathBuf::from("/etc/shisa/users"));
        diag.note_load(&Failures {
            directory: true,
            users: Vec::new(),
        });
        assert!(diag.config_failed_for("alice") > 0);
        assert!(diag.config_failed_for("bob") > 0);
    }

    #[test]
    fn a_complete_load_clears_the_failure_time() {
        let diag = Diag::new(PathBuf::from("/etc/shisa/users"));
        diag.note_failure();
        assert!(diag.failed() > 0);
        diag.clear_failure();
        assert_eq!(diag.failed(), 0);
    }
}
