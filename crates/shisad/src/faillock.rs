//! Active `pam_faillock` lockout detection for the app-lock account (`shisa-lock`).
//!
//! Linux-PAM writes 64-byte native-endian `struct tally` records into
//! `/var/run/faillock/<user>` (or the directory configured in
//! `/etc/security/faillock.conf`). Regular users cannot read the tally file
//! because it is `0660 shisa-lock:root`, so `shisad` reads it directly on its
//! blocking worker pool without spawning external commands.
//!
//! Verified against Linux-PAM 1.7.3 on Arch Linux (`pam 1.7.3-1`).

use crate::diag::ADMIN_USER;
use shisa_core::dbus::FaillockInfo;
use shisa_core::files::{read_small_file, read_small_text};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_CONF_PATH: &str = "/etc/security/faillock.conf";
const DEFAULT_TALLY_DIR: &str = "/var/run/faillock";
const DEFAULT_DENY: u32 = 3;
const DEFAULT_FAIL_INTERVAL: u64 = 900;
const DEFAULT_UNLOCK_TIME: u64 = 600;

/// Size of Linux-PAM `struct tally` (`char source[52]`, `u16 reserved`,
/// `u16 status`, `u64 time`).
const TALLY_RECORD_SIZE: usize = 64;
const TALLY_STATUS_OFFSET: usize = 54;
const TALLY_TIME_OFFSET: usize = 56;
const TALLY_STATUS_VALID: u16 = 0x01;

/// Bound file reads so a misconfigured or special file cannot stall or grow
/// the root daemon. 256 KiB holds 4,096 tally records.
const MAX_CONF_BYTES: u64 = 64 * 1024;
const MAX_TALLY_BYTES: u64 = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaillockConfig {
    pub dir: PathBuf,
    pub deny: u32,
    pub fail_interval: u64,
    /// Seconds until automatic unlock, or `0` when manual reset is required.
    pub unlock_time: u64,
}

impl Default for FaillockConfig {
    fn default() -> Self {
        Self {
            dir: PathBuf::from(DEFAULT_TALLY_DIR),
            deny: DEFAULT_DENY,
            fail_interval: DEFAULT_FAIL_INTERVAL,
            unlock_time: DEFAULT_UNLOCK_TIME,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaillockStatus {
    pub known: bool,
    pub locked: bool,
    pub failures: u32,
    pub deny: u32,
    /// Remaining lockout seconds (`> 0`), `-1` when manual reset is required,
    /// or `0` when unlocked or unknown.
    pub remaining_seconds: i64,
}

impl FaillockStatus {
    pub const fn unknown() -> Self {
        Self {
            known: false,
            locked: false,
            failures: 0,
            deny: 0,
            remaining_seconds: 0,
        }
    }

    pub const fn into_info(self) -> FaillockInfo {
        FaillockInfo {
            known: self.known,
            locked: self.locked,
            failures: self.failures,
            deny: self.deny,
            remaining_seconds: self.remaining_seconds,
        }
    }
}

/// Read the current `pam_faillock` state for `shisa-lock`.
pub fn read_admin_status() -> FaillockStatus {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    read_status_at(Path::new(DEFAULT_CONF_PATH), ADMIN_USER, now)
}

/// Parse `/etc/security/faillock.conf` according to `faillock.conf(5)`.
pub fn parse_config(text: &str) -> FaillockConfig {
    let mut config = FaillockConfig::default();
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "dir" => {
                let path = PathBuf::from(value);
                if path.is_absolute() {
                    config.dir = path;
                }
            }
            "deny" => {
                if let Ok(parsed) = value.parse::<u32>() {
                    config.deny = parsed;
                }
            }
            "fail_interval" => {
                if let Ok(parsed) = value.parse::<u64>() {
                    config.fail_interval = parsed;
                }
            }
            "unlock_time" => {
                if value.eq_ignore_ascii_case("never") {
                    config.unlock_time = 0;
                } else if let Ok(parsed) = value.parse::<u64>() {
                    config.unlock_time = parsed;
                }
            }
            _ => {}
        }
    }
    config
}

/// Read `conf_path` and `<dir>/<user>` at `now_secs`. Missing config falls
/// back to Linux-PAM defaults; a missing tally file means zero failures. Any
/// unreadable or malformed file returns [`FaillockStatus::unknown`] rather
/// than claiming unlocked.
pub fn read_status_at(conf_path: &Path, user: &str, now_secs: u64) -> FaillockStatus {
    let config = match read_small_text(conf_path, MAX_CONF_BYTES, |_, _| Ok(())) {
        Ok(text) => parse_config(&text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => FaillockConfig::default(),
        Err(_) => return FaillockStatus::unknown(),
    };
    let tally_path = config.dir.join(user);
    let bytes = match read_small_file(&tally_path, MAX_TALLY_BYTES, |_, _| Ok(())) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return FaillockStatus {
                known: true,
                locked: false,
                failures: 0,
                deny: config.deny,
                remaining_seconds: 0,
            };
        }
        Err(_) => return FaillockStatus::unknown(),
    };
    evaluate_tally(&bytes, &config, now_secs)
}

fn valid_tally_time(chunk: &[u8; TALLY_RECORD_SIZE]) -> Option<u64> {
    let status = u16::from_ne_bytes([chunk[TALLY_STATUS_OFFSET], chunk[TALLY_STATUS_OFFSET + 1]]);
    if (status & TALLY_STATUS_VALID) == 0 {
        return None;
    }
    Some(u64::from_ne_bytes([
        chunk[TALLY_TIME_OFFSET],
        chunk[TALLY_TIME_OFFSET + 1],
        chunk[TALLY_TIME_OFFSET + 2],
        chunk[TALLY_TIME_OFFSET + 3],
        chunk[TALLY_TIME_OFFSET + 4],
        chunk[TALLY_TIME_OFFSET + 5],
        chunk[TALLY_TIME_OFFSET + 6],
        chunk[TALLY_TIME_OFFSET + 7],
    ]))
}

/// Evaluate raw `struct tally` bytes against `config` at `now_secs`.
pub fn evaluate_tally(bytes: &[u8], config: &FaillockConfig, now_secs: u64) -> FaillockStatus {
    let (chunks, remainder) = bytes.as_chunks::<TALLY_RECORD_SIZE>();
    if !remainder.is_empty() {
        return FaillockStatus::unknown();
    }
    // Match Linux-PAM's `check_tally`: find the latest valid failure first,
    // then count valid records within `fail_interval` of that latest failure
    // rather than `now_secs`. Otherwise `unlock_time = 0` or an `unlock_time`
    // longer than `fail_interval` would appear unlocked once `fail_interval`
    // elapses even though PAM still rejects authentication.
    let Some(latest_time) = chunks.iter().filter_map(valid_tally_time).max() else {
        return FaillockStatus {
            known: true,
            locked: false,
            failures: 0,
            deny: config.deny,
            remaining_seconds: 0,
        };
    };
    let mut failures: u32 = 0;
    for time in chunks.iter().filter_map(valid_tally_time) {
        if config.fail_interval > 0 && latest_time.saturating_sub(time) > config.fail_interval {
            continue;
        }
        failures = failures.saturating_add(1);
    }
    if config.deny == 0 || failures < config.deny {
        return FaillockStatus {
            known: true,
            locked: false,
            failures,
            deny: config.deny,
            remaining_seconds: 0,
        };
    }
    if config.unlock_time == 0 {
        return FaillockStatus {
            known: true,
            locked: true,
            failures,
            deny: config.deny,
            remaining_seconds: -1,
        };
    }
    let unlock_at = latest_time.saturating_add(config.unlock_time);
    if unlock_at > now_secs {
        let remaining = (unlock_at - now_secs).min(i64::MAX as u64) as i64;
        FaillockStatus {
            known: true,
            locked: true,
            failures,
            deny: config.deny,
            remaining_seconds: remaining,
        }
    } else {
        FaillockStatus {
            known: true,
            locked: false,
            failures,
            deny: config.deny,
            remaining_seconds: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "shisad-faillock-{}-{label}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn record(status: u16, time: u64) -> [u8; TALLY_RECORD_SIZE] {
        let mut buf = [0u8; TALLY_RECORD_SIZE];
        buf[0..8].copy_from_slice(b"polkit-1");
        buf[TALLY_STATUS_OFFSET..TALLY_STATUS_OFFSET + 2].copy_from_slice(&status.to_ne_bytes());
        buf[TALLY_TIME_OFFSET..TALLY_TIME_OFFSET + 8].copy_from_slice(&time.to_ne_bytes());
        buf
    }

    fn records(items: &[(u16, u64)]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(items.len() * TALLY_RECORD_SIZE);
        for &(status, time) in items {
            bytes.extend_from_slice(&record(status, time));
        }
        bytes
    }

    #[test]
    fn parse_config_handles_comments_flags_and_custom_values() {
        let text = "\
# comment
even_deny_root
dir = /run/custom-faillock # inline comment
deny = 5
fail_interval = 1200
unlock_time = never
";
        let cfg = parse_config(text);
        assert_eq!(cfg.dir, PathBuf::from("/run/custom-faillock"));
        assert_eq!(cfg.deny, 5);
        assert_eq!(cfg.fail_interval, 1200);
        assert_eq!(cfg.unlock_time, 0);
    }

    #[test]
    fn parse_config_ignores_relative_dir_and_bad_numbers() {
        let text = "dir = relative/path\ndeny = nope\nunlock_time = -5\n";
        let cfg = parse_config(text);
        assert_eq!(cfg, FaillockConfig::default());
    }

    #[test]
    fn missing_tally_file_is_known_and_unlocked() {
        let dir = temp_dir("missing-tally");
        let conf = dir.join("faillock.conf");
        fs::write(&conf, format!("dir = {}\n", dir.display())).unwrap();
        let status = read_status_at(&conf, "shisa-lock", 10_000);
        assert_eq!(
            status,
            FaillockStatus {
                known: true,
                locked: false,
                failures: 0,
                deny: 3,
                remaining_seconds: 0,
            }
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn three_recent_valid_failures_trigger_timed_lockout() {
        let cfg = FaillockConfig::default();
        let bytes = records(&[
            (TALLY_STATUS_VALID, 1000),
            (TALLY_STATUS_VALID | 0x04, 1020),
            (TALLY_STATUS_VALID, 1050),
        ]);
        let status = evaluate_tally(&bytes, &cfg, 1200);
        assert_eq!(
            status,
            FaillockStatus {
                known: true,
                locked: true,
                failures: 3,
                deny: 3,
                remaining_seconds: 450,
            }
        );
    }

    #[test]
    fn invalid_and_expired_records_do_not_lock() {
        let cfg = FaillockConfig::default();
        let bytes = records(&[
            (0, 1990),                  // invalid status flag
            (TALLY_STATUS_VALID, 1000), // outside 900s fail_interval at t=2000
            (TALLY_STATUS_VALID, 1900),
            (TALLY_STATUS_VALID, 1950),
        ]);
        let status = evaluate_tally(&bytes, &cfg, 2000);
        assert_eq!(
            status,
            FaillockStatus {
                known: true,
                locked: false,
                failures: 2,
                deny: 3,
                remaining_seconds: 0,
            }
        );
    }

    #[test]
    fn lockout_expires_after_unlock_time() {
        let cfg = FaillockConfig::default();
        let bytes = records(&[
            (TALLY_STATUS_VALID, 1000),
            (TALLY_STATUS_VALID, 1010),
            (TALLY_STATUS_VALID, 1020),
        ]);
        // At t=1620, latest(1020) + unlock_time(600) == 1620 -> unlocked.
        let status = evaluate_tally(&bytes, &cfg, 1620);
        assert_eq!(
            status,
            FaillockStatus {
                known: true,
                locked: false,
                failures: 3,
                deny: 3,
                remaining_seconds: 0,
            }
        );
    }

    #[test]
    fn zero_unlock_time_requires_manual_reset() {
        let cfg = FaillockConfig {
            unlock_time: 0,
            ..FaillockConfig::default()
        };
        let bytes = records(&[
            (TALLY_STATUS_VALID, 1000),
            (TALLY_STATUS_VALID, 1010),
            (TALLY_STATUS_VALID, 1020),
        ]);
        // Remains locked even after `fail_interval` (900s) has elapsed since
        // the latest failure.
        let status = evaluate_tally(&bytes, &cfg, 5000);
        assert_eq!(
            status,
            FaillockStatus {
                known: true,
                locked: true,
                failures: 3,
                deny: 3,
                remaining_seconds: -1,
            }
        );
    }

    #[test]
    fn unlock_time_longer_than_fail_interval_stays_locked_until_unlock_time() {
        let cfg = FaillockConfig {
            fail_interval: 300,
            unlock_time: 1200,
            ..FaillockConfig::default()
        };
        let bytes = records(&[
            (TALLY_STATUS_VALID, 1000),
            (TALLY_STATUS_VALID, 1010),
            (TALLY_STATUS_VALID, 1020),
        ]);
        // At t=1800, fail_interval (300s) has passed since 1020, but
        // unlock_time (1200s -> 2220) has not.
        let status = evaluate_tally(&bytes, &cfg, 1800);
        assert_eq!(
            status,
            FaillockStatus {
                known: true,
                locked: true,
                failures: 3,
                deny: 3,
                remaining_seconds: 420,
            }
        );
    }

    #[test]
    fn deny_zero_disables_locking() {
        let cfg = FaillockConfig {
            deny: 0,
            ..FaillockConfig::default()
        };
        let bytes = records(&[
            (TALLY_STATUS_VALID, 1000),
            (TALLY_STATUS_VALID, 1010),
            (TALLY_STATUS_VALID, 1020),
        ]);
        let status = evaluate_tally(&bytes, &cfg, 1050);
        assert!(!status.locked);
        assert!(status.known);
        assert_eq!(status.deny, 0);
    }

    #[test]
    fn truncated_or_non_regular_tally_returns_unknown() {
        let cfg = FaillockConfig::default();
        assert_eq!(
            evaluate_tally(&[0u8; 17], &cfg, 1000),
            FaillockStatus::unknown()
        );

        let dir = temp_dir("non-regular");
        let conf = dir.join("faillock.conf");
        fs::write(&conf, format!("dir = {}\n", dir.display())).unwrap();
        // Put a directory where the tally file should be.
        fs::create_dir(dir.join("shisa-lock")).unwrap();
        assert_eq!(
            read_status_at(&conf, "shisa-lock", 1000),
            FaillockStatus::unknown()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_status_at_reads_written_tally_file() {
        let dir = temp_dir("written");
        let conf = dir.join("faillock.conf");
        fs::write(
            &conf,
            format!("dir = {}\ndeny = 2\nunlock_time = 300\n", dir.display()),
        )
        .unwrap();
        let bytes = records(&[(TALLY_STATUS_VALID, 5000), (TALLY_STATUS_VALID, 5010)]);
        fs::write(dir.join("shisa-lock"), bytes).unwrap();
        let status = read_status_at(&conf, "shisa-lock", 5100);
        assert_eq!(
            status,
            FaillockStatus {
                known: true,
                locked: true,
                failures: 2,
                deny: 2,
                remaining_seconds: 210,
            }
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
