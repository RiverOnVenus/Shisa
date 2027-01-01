//! The interface language and the user's saved choice.
//!
//! Shisa ships Simplified Chinese and English. The choice is a per-user,
//! user-writable preference, kept apart from the root-owned policy files:
//! changing it must not need polkit authorization. The settings window writes
//! it and every other user-side program reads it, so the tray, the CLI, the
//! restore window and the authentication detail all agree.

use crate::dbus::{
    FaillockInfo, LOCK_CONFIRMED, LOCK_NO_LAYER, LOCK_PARTIAL, WindowLockReport, lock_status,
};
use crate::desktop::{Env, display_names};
use crate::error::ErrorCode;
use crate::files::{WriteDurability, write_atomic};
use serde::Deserialize;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The interface languages Shisa ships with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    ZhCn,
    En,
}

impl Language {
    /// The language for a POSIX locale. Only Chinese locales select Chinese,
    /// so an unset or unknown locale still gets a readable interface.
    fn from_locale(locale: Option<&str>) -> Self {
        let Some(locale) = locale else {
            return Self::En;
        };
        let base = locale.split(['.', '@']).next().unwrap_or(locale);
        let head = base.get(..3);
        if base.eq_ignore_ascii_case("zh")
            || head.is_some_and(|h| h.eq_ignore_ascii_case("zh_") || h.eq_ignore_ascii_case("zh-"))
        {
            Self::ZhCn
        } else {
            Self::En
        }
    }

    /// The tag used by the preference file and the settings frontend.
    pub fn tag(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::En => "en",
        }
    }

    /// Reads a tag from the preference file or the frontend. An unknown value
    /// is rejected instead of replacing a valid choice.
    pub fn from_tag(tag: &str) -> Option<Self> {
        let tag = tag.trim().to_ascii_lowercase();
        if tag == "zh" || tag.starts_with("zh-") || tag.starts_with("zh_") {
            Some(Self::ZhCn)
        } else if tag == "en" || tag.starts_with("en-") || tag.starts_with("en_") {
            Some(Self::En)
        } else {
            None
        }
    }
}

#[derive(Default, Deserialize)]
struct UiConfig {
    language: Option<String>,
}

/// The preference file in an account's XDG config directory.
pub fn config_path(config_home: &Path) -> PathBuf {
    config_home.join("shisa/ui.toml")
}

/// The preference file is tiny. Root reads it for an account on paths that
/// run without a bounded worker, so a special file or an oversized one must
/// not stall or grow the daemon.
const MAX_UI_CONFIG: u64 = 64 * 1024;

/// The saved choice, or `None` when there is none or the file cannot be read
/// or parsed. The caller then falls back to the locale rather than failing.
pub fn saved(config_home: &Path) -> Option<Language> {
    saved_as(config_home, None)
}

/// The saved choice when root reads it for an account. `owner` is the
/// account's uid: the opened file must then belong to it, so a link to a
/// root-only file is not read on the account's behalf.
fn saved_as(config_home: &Path, owner: Option<u32>) -> Option<Language> {
    // A relative directory would name a file under the process's working
    // directory, which is not the account's preference.
    if !config_home.is_absolute() {
        return None;
    }
    let text = read_preference(&config_path(config_home), owner).ok()?;
    let config: UiConfig = toml::from_str(&text).ok()?;
    Language::from_tag(config.language.as_deref()?)
}

/// Read the preference as a small regular file without blocking on a FIFO.
/// shisad calls this while it represents the account, so the same limits as
/// the desktop-file reader apply.
fn read_preference(path: &Path, owner: Option<u32>) -> io::Result<String> {
    let text = crate::files::read_small_text(path, MAX_UI_CONFIG, |_, meta| {
        if let Some(uid) = owner
            && meta.uid() != uid
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "not owned by the account",
            ));
        }
        Ok(())
    })?;
    if text.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "contains a NUL byte",
        ));
    }
    Ok(text)
}

/// The language for an account: its saved choice, else its session locale.
fn for_account(config_home: &Path, locale: Option<&str>) -> Language {
    for_account_as(config_home, locale, None)
}

/// The language for an account when root reads the preference on its behalf.
pub(crate) fn for_account_as(
    config_home: &Path,
    locale: Option<&str>,
    owner: Option<u32>,
) -> Language {
    saved_as(config_home, owner).unwrap_or_else(|| Language::from_locale(locale))
}

/// The config directory for this process, when HOME is known. A relative
/// HOME would name a directory under the working directory, which is not the
/// account's configuration.
fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| home.is_absolute())
                .map(|home| home.join(".config"))
        })
}

/// The language for this process.
pub fn current() -> Language {
    let locale = std::env::var("LC_ALL")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| {
            std::env::var("LC_MESSAGES")
                .ok()
                .filter(|value| !value.is_empty())
        })
        .or_else(|| std::env::var("LANG").ok().filter(|value| !value.is_empty()));
    match config_home() {
        Some(config_home) => for_account(&config_home, locale.as_deref()),
        None => Language::from_locale(locale.as_deref()),
    }
}

/// Save this process's choice by syncing the new file before an atomic rename.
pub fn save(language: Language) -> io::Result<()> {
    let config_home = config_home()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home directory"))?;
    save_to(&config_home, language)
}

/// Save a choice in an explicit config directory. Used by `save` and tests.
fn save_to(config_home: &Path, language: Language) -> io::Result<()> {
    if !config_home.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "config directory is not absolute",
        ));
    }
    let path = config_path(config_home);
    let Some(dir) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no config directory",
        ));
    };
    fs::create_dir_all(dir)?;
    static NEXT_SAVE: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT_SAVE.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!(".ui.toml.new.{}.{sequence}", std::process::id()));
    let text = format!("language = \"{}\"\n", language.tag());
    write_atomic(&path, &temp, text.as_bytes(), WriteDurability::SyncFile)
}

/// Localized user-facing text for a structured [`ErrorCode`].
/// `None` means there is no dedicated localized summary and the caller should
/// present the raw diagnostic detail unchanged.
pub fn error_code_text(code: ErrorCode, language: Language) -> Option<&'static str> {
    use ErrorCode::*;
    match language {
        Language::En => match code {
            IoFailed | DbusFailed | WorkerFailed | NoSender | FolderRegistryInvalid => None,
            other => Some(other.default_message()),
        },
        Language::ZhCn => match code {
            ServiceUnavailable => Some("应用锁没有响应，稍后再试。"),
            TooManyRequests => Some("请求太多，稍后再试。"),
            RequestDropped => Some("请求中断了，稍后再试。"),
            TooManySettingsClients => Some("已打开的设置窗口过多，请关闭多余窗口后重试。"),
            AuthRejected => Some("认证没有通过，改动没有生效。"),
            AuthTimedOut => Some("认证超时，改动没有生效。"),
            AuthCancelled => Some("认证取消了，改动没有生效。"),
            AuthStartFailed => Some("无法启动认证，请稍后再试。"),
            TooManyPendingAuth => Some("还有一个认证没有结束，完成或取消后再试。"),
            PolkitUnavailable => Some("认证服务不可用，请稍后再试。"),
            PolkitFailed => Some("认证服务出错了，请稍后再试。"),
            LockedBeforeAuthStart => Some("锁定发生在这个认证开始之前，应用仍然处于锁定状态。"),
            LockedBeforeAuthComplete => Some("锁定发生在这个认证完成之前，应用仍然处于锁定状态。"),
            LockedBeforeChangeApplied => Some("锁定发生在这个改动完成之前，改动没有生效。"),
            SettingsLocked => Some("设置已锁定，关闭并重新打开 Shisa 设置后再试。"),
            InvalidAppId => Some("应用 id 不合法。"),
            AppNotProtected => Some("这个应用已经不在保护列表里，刷新后再试。"),
            UnsupportedOption => Some("不支持这个设置项。"),
            OptionScopeMismatch => Some("这个设置项不适用于当前目标。"),
            GraceOutOfRange => Some("免密时长超过了允许的上限。"),
            PromptTimeoutOutOfRange => Some("认证超时须在 5 到 85 秒之间。"),
            RelockOutOfRange => Some("失焦隐藏时长超过了允许的上限。"),
            TooManyProtectedPaths => Some("受保护路径数量超过了上限。"),
            EmptyProtectedPaths => Some("至少要保留一条保护路径，要放开请取消保护。"),
            PathNotAbsolute => Some("保护路径要写绝对路径。"),
            PathNotRegularFile => Some("这个路径不是普通文件，要指向可执行文件。"),
            PathUnreadable => Some("读不到这个路径，检查文件是否存在。"),
            ProtectedOwnProgram => Some("Shisa 自己的程序不能受保护，否则认证无法进行。"),
            ProtectedSystemProgram => Some("这是 shell、解释器或系统程序，保护它会影响整个会话。"),
            NoUsableProtectedPath => {
                Some("这个应用没有可用的保护路径，检查 desktop 文件或手动添加路径。")
            }
            DesktopNotFound => Some("找不到这个应用的 desktop 文件。"),
            ConfigTooLarge => Some("配置文件超过了大小上限。"),
            FileTooLarge => Some("文件超过了大小上限。"),
            NoHomeDirectory => Some("读不到这个账号的家目录。"),
            UnknownUser => Some("读不到这个账号的资料。"),
            FolderServiceUnavailable => Some("文件夹服务无响应。请检查 shisa-folders 服务。"),
            FolderInvalidPath => Some("文件夹路径无效。"),
            FolderUnknownAction => Some("不支持这个文件夹操作。"),
            FolderAlreadyProtected => Some("文件夹已受保护，或与已有的保护路径重叠。"),
            FolderNotProtected => Some("此文件夹未受保护。"),
            FolderOutsideAllowedRoot => Some("请选择主目录或自有挂载点内的文件夹。"),
            FolderUnsupportedFs => Some("文件夹所在的文件系统暂不受支持。"),
            FolderIdentityChanged => Some("原文件夹已更换，请重新登记。"),
            FolderWrongOwner => Some("目录属于其他用户。"),
            FolderIsMountPoint => Some("此文件夹是挂载点。"),
            FolderNestedMount => Some("路径中包含其他挂载点。"),
            FolderUnrelatedMount => Some("此路径已被其他挂载占用。"),
            FolderTooMany => Some("受保护的文件夹数量已达上限。"),
            FolderCoverStillMounted => {
                Some("文件夹仍被挂载。请恢复原父目录路径或重启后再取消保护。")
            }
            FolderLockFailed => Some("文件夹已登记，锁定失败。请检查文件夹状态。"),
            FolderLockAllFailed => Some("有文件夹未能锁定，请检查文件夹状态。"),
            TooManyPendingWindowActions => Some("窗口操作太多，稍后再试。"),
            OnlyKwinAllowed => Some("只有 KWin 可以恢复隐藏窗口。"),
            WindowCheckDropped | LockResultDropped => Some("请求中断了，稍后再试。"),
            NoSender | WorkerFailed | DbusFailed | IoFailed | FolderRegistryInvalid => None,
        },
    }
}

/// Format a `zbus::Error` for the user by mapping its structured D-Bus error
/// name. Unknown errors pass through unchanged so diagnostic details are never
/// hidden.
pub fn zbus_error_text(error: &zbus::Error, language: Language) -> String {
    let raw = match error {
        zbus::Error::MethodError(_, Some(detail), _) if !detail.is_empty() => detail.clone(),
        other => other.to_string(),
    };
    let Some(code) = ErrorCode::from_zbus(error) else {
        return raw;
    };
    match language {
        Language::ZhCn => error_code_text(code, Language::ZhCn)
            .map(str::to_string)
            .unwrap_or(raw),
        Language::En => match error {
            zbus::Error::MethodError(_, Some(detail), _) if !detail.is_empty() => detail.clone(),
            _ => error_code_text(code, Language::En)
                .map(str::to_string)
                .unwrap_or(raw),
        },
    }
}

/// Format the window result for the CLI, tray and settings windows.
/// Risky outcomes lead with what remained visible or unconfirmed rather than
/// starting with a reassurance.
pub fn lock_report_text(report: &WindowLockReport, language: Language) -> String {
    let matched = report.matched;
    let hidden = report.hidden;
    let missed = &report.missed;
    match (lock_status(report), language) {
        (LOCK_NO_LAYER, Language::ZhCn) => "此桌面无法隐藏窗口。已收回免密权限。".into(),
        (LOCK_NO_LAYER, Language::En) => {
            "This desktop cannot hide windows. Revoked saved authorization.".into()
        }
        (LOCK_CONFIRMED, Language::ZhCn) if matched == 0 => {
            "已锁定。当前桌面未找到受保护的窗口。".into()
        }
        (LOCK_CONFIRMED, Language::En) if matched == 0 => {
            "Locked. No protected windows found on this desktop.".into()
        }
        (LOCK_CONFIRMED, Language::ZhCn) => format!("已锁定。已隐藏 {hidden} 个窗口。"),
        (LOCK_CONFIRMED, Language::En) => {
            let noun = if hidden == 1 { "window" } else { "windows" };
            format!("Locked. Hid {hidden} {noun}.")
        }
        (LOCK_PARTIAL, Language::ZhCn) => {
            let names = missed_names(missed, language, &Env::current());
            format!("{names} 的窗口仍可见。已隐藏 {hidden}/{matched} 个窗口。已收回免密权限。")
        }
        (LOCK_PARTIAL, Language::En) => {
            let names = missed_names(missed, language, &Env::current());
            let noun = if matched == 1 { "window" } else { "windows" };
            format!(
                "Windows still visible: {names}. Hid {hidden} of {matched} {noun}. Revoked saved authorization."
            )
        }
        (_, Language::ZhCn) => "无法确认窗口是否已隐藏。交出电脑前请检查桌面。".into(),
        (_, Language::En) => {
            "Could not confirm whether windows were hidden. Check your desktop before lending this computer."
                .into()
        }
    }
}

fn missed_names(missed: &[(String, u32)], language: Language, env: &Env) -> String {
    let ids: Vec<String> = missed.iter().map(|(app, _)| app.clone()).collect();
    let mut names = display_names(&ids, env);
    names.sort();
    names.dedup();
    let (shown, remaining) = names.split_at(names.len().min(3));
    let mut text = shown.join(match language {
        Language::ZhCn => "、",
        Language::En => ", ",
    });
    if !remaining.is_empty() {
        let count = remaining.len();
        text.push_str(&match language {
            Language::ZhCn => format!(" 等 {count} 个应用"),
            Language::En => format!(" and {count} more"),
        });
    }
    text
}

/// Format the refused launches since the last global lock for the tray
/// tooltip. Returns `None` when no refusal occurred. Names are deduplicated in
/// order of appearance, showing up to three followed by the remaining count.
pub fn lock_refusals_text(count: u64, app_names: &[String], language: Language) -> Option<String> {
    if count == 0 {
        return None;
    }
    let mut unique = Vec::new();
    for name in app_names {
        if !name.is_empty() && !unique.contains(name) {
            unique.push(name.clone());
        }
    }
    if unique.is_empty() {
        return Some(match language {
            Language::ZhCn => format!("上次锁定后有 {count} 次被拒绝的访问"),
            Language::En if count == 1 => "1 refused attempt since last lock".into(),
            Language::En => format!("{count} refused attempts since last lock"),
        });
    }
    let (shown, remaining) = unique.split_at(unique.len().min(3));
    let mut list = shown.join(match language {
        Language::ZhCn => "、",
        Language::En => ", ",
    });
    if !remaining.is_empty() {
        let more = remaining.len();
        list.push_str(&match language {
            Language::ZhCn => format!(" 等 {more} 个应用"),
            Language::En => format!(" and {more} more"),
        });
    }
    Some(match language {
        Language::ZhCn => format!("上次锁定后有 {count} 次被拒绝的访问：{list}"),
        Language::En if count == 1 => format!("1 refused attempt since last lock: {list}"),
        Language::En => format!("{count} refused attempts since last lock: {list}"),
    })
}

/// The command that clears a `pam_faillock` lockout on the app-lock account.
pub const FAILLOCK_RESET_CMD: &str = "sudo faillock --user shisa-lock --reset";

/// Format the remaining `pam_faillock` lockout duration. Negative values mean
/// `unlock_time = 0` / `never`, so the lockout stays until an administrator
/// resets it manually.
pub fn faillock_remaining_text(remaining_seconds: i64, language: Language) -> String {
    if remaining_seconds < 0 {
        return match language {
            Language::ZhCn => "需手动解除".into(),
            Language::En => "until manually reset".into(),
        };
    }
    if remaining_seconds >= 60 {
        let minutes = (remaining_seconds + 59) / 60;
        return match language {
            Language::ZhCn => format!("约 {minutes} 分钟后自动解除"),
            Language::En if minutes == 1 => "about 1 minute remaining".into(),
            Language::En => format!("about {minutes} minutes remaining"),
        };
    }
    let seconds = remaining_seconds.max(1);
    match language {
        Language::ZhCn => format!("约 {seconds} 秒后自动解除"),
        Language::En if seconds == 1 => "about 1 second remaining".into(),
        Language::En => format!("about {seconds} seconds remaining"),
    }
}

/// Format an active `pam_faillock` lockout notice for CLI output and desktop
/// notifications. Returns `None` when the status is unknown or not locked.
pub fn faillock_lockout_text(info: FaillockInfo, language: Language) -> Option<String> {
    if !info.known || !info.locked {
        return None;
    }
    let remaining = faillock_remaining_text(info.remaining_seconds, language);
    let failures = info.failures;
    let deny = info.deny;
    Some(match language {
        Language::ZhCn if failures > 0 && deny > 0 => format!(
            "应用锁账号 shisa-lock 已被 pam_faillock 锁定（{failures}/{deny} 次失败，{remaining}）。即使输入正确密码也会失败。运行 {FAILLOCK_RESET_CMD} 可立即解除。"
        ),
        Language::ZhCn => format!(
            "应用锁账号 shisa-lock 已被 pam_faillock 锁定（{remaining}）。即使输入正确密码也会失败。运行 {FAILLOCK_RESET_CMD} 可立即解除。"
        ),
        Language::En if failures > 0 && deny > 0 => format!(
            "The app-lock account shisa-lock is locked by pam_faillock ({failures}/{deny} failures, {remaining}). Even the correct password will fail. Run {FAILLOCK_RESET_CMD} to clear it now."
        ),
        Language::En => format!(
            "The app-lock account shisa-lock is locked by pam_faillock ({remaining}). Even the correct password will fail. Run {FAILLOCK_RESET_CMD} to clear it now."
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ShisaError;

    #[test]
    fn missed_window_names_are_sorted_deduplicated_and_limited() {
        let env = Env {
            data_dirs: Vec::new(),
            path: Vec::new(),
            flatpak_roots: Vec::new(),
            portable_roots: Vec::new(),
            owner: None,
            config_home: PathBuf::new(),
            locale: None,
        };
        let missed = ["D", "C", "B", "A", "D"].map(|name| (name.to_string(), 1));
        assert_eq!(
            missed_names(&missed, Language::En, &env),
            "A, B, C and 1 more"
        );
        assert_eq!(
            missed_names(&missed, Language::ZhCn, &env),
            "A、B、C 等 1 个应用"
        );
    }

    #[test]
    fn lock_refusal_summary_formats_both_languages_and_caps_names() {
        assert_eq!(
            lock_refusals_text(0, &["WeChat".into()], Language::ZhCn),
            None
        );
        assert_eq!(lock_refusals_text(0, &[], Language::En), None);

        let two = vec!["WeChat".into(), "Telegram".into(), "WeChat".into()];
        assert_eq!(
            lock_refusals_text(2, &two, Language::ZhCn).as_deref(),
            Some("上次锁定后有 2 次被拒绝的访问：WeChat、Telegram")
        );
        assert_eq!(
            lock_refusals_text(2, &two, Language::En).as_deref(),
            Some("2 refused attempts since last lock: WeChat, Telegram")
        );
        assert_eq!(
            lock_refusals_text(1, &["WeChat".into()], Language::En).as_deref(),
            Some("1 refused attempt since last lock: WeChat")
        );

        let four: Vec<String> = ["WeChat", "Telegram", "Signal", "Mail"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(
            lock_refusals_text(5, &four, Language::ZhCn).as_deref(),
            Some("上次锁定后有 5 次被拒绝的访问：WeChat、Telegram、Signal 等 1 个应用")
        );
        assert_eq!(
            lock_refusals_text(5, &four, Language::En).as_deref(),
            Some("5 refused attempts since last lock: WeChat, Telegram, Signal and 1 more")
        );

        assert_eq!(
            lock_refusals_text(1, &[], Language::ZhCn).as_deref(),
            Some("上次锁定后有 1 次被拒绝的访问")
        );
        assert_eq!(
            lock_refusals_text(1, &[], Language::En).as_deref(),
            Some("1 refused attempt since last lock")
        );
        assert_eq!(
            lock_refusals_text(3, &[String::new()], Language::En).as_deref(),
            Some("3 refused attempts since last lock")
        );
    }

    #[test]
    fn locales_and_tags_map_to_the_two_languages() {
        assert_eq!(Language::from_locale(Some("zh_CN.UTF-8")), Language::ZhCn);
        assert_eq!(Language::from_locale(Some("zh_TW.UTF-8")), Language::ZhCn);
        assert_eq!(Language::from_locale(Some("zh")), Language::ZhCn);
        assert_eq!(Language::from_locale(Some("en_US.UTF-8")), Language::En);
        assert_eq!(Language::from_locale(Some("de_DE.UTF-8")), Language::En);
        // An unset locale is English, not a guess at the user's language.
        assert_eq!(Language::from_locale(None), Language::En);

        assert_eq!(Language::from_tag("zh-CN"), Some(Language::ZhCn));
        assert_eq!(Language::from_tag("zh_TW"), Some(Language::ZhCn));
        assert_eq!(Language::from_tag(" en "), Some(Language::En));
        assert_eq!(Language::from_tag("en-US"), Some(Language::En));
        assert_eq!(Language::from_tag("fr"), None);
        assert_eq!(Language::ZhCn.tag(), "zh-CN");
        assert_eq!(Language::En.tag(), "en");
    }

    #[test]
    fn a_saved_choice_beats_the_locale_and_bad_files_fall_back() {
        let dir = std::env::temp_dir().join(format!("shisa-i18n-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        // No file yet: the locale decides.
        assert_eq!(for_account(&dir, Some("zh_CN.UTF-8")), Language::ZhCn);
        assert_eq!(for_account(&dir, Some("en_US.UTF-8")), Language::En);

        save_to(&dir, Language::En).unwrap();
        assert_eq!(saved(&dir), Some(Language::En));
        assert_eq!(for_account(&dir, Some("zh_CN.UTF-8")), Language::En);

        save_to(&dir, Language::ZhCn).unwrap();
        assert_eq!(saved(&dir), Some(Language::ZhCn));

        // A malformed or unknown file is unset, not a reason to fail.
        fs::write(config_path(&dir), "language = \"nonsense\"\n").unwrap();
        assert_eq!(saved(&dir), None);
        assert_eq!(for_account(&dir, Some("en_US.UTF-8")), Language::En);
        fs::write(config_path(&dir), "not toml [").unwrap();
        assert_eq!(saved(&dir), None);
        assert_eq!(for_account(&dir, Some("zh_CN.UTF-8")), Language::ZhCn);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_preference_rename_cleans_up_and_can_be_retried() {
        let dir = std::env::temp_dir().join(format!("shisa-i18n-rename-{}", std::process::id()));
        let path = config_path(&dir);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("marker"), "untouched").unwrap();

        assert!(save_to(&dir, Language::En).is_err());
        assert_eq!(
            fs::read_to_string(path.join("marker")).unwrap(),
            "untouched"
        );
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

        fs::remove_dir_all(&path).unwrap();
        let sibling = dir.join("sibling");
        fs::write(&sibling, "untouched").unwrap();
        std::os::unix::fs::symlink(&sibling, path.with_file_name(".ui.toml.new")).unwrap();
        save_to(&dir, Language::En).unwrap();
        assert_eq!(saved(&dir), Some(Language::En));
        assert_eq!(fs::read_to_string(sibling).unwrap(), "untouched");
        assert_eq!(fs::symlink_metadata(path).unwrap().mode() & 0o777, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_special_or_oversized_preference_falls_back_to_the_locale() {
        use std::os::unix::ffi::OsStrExt;

        let dir = std::env::temp_dir().join(format!("shisa-i18n-limits-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = config_path(&dir);
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        // A plain read of a FIFO with no writer would never return.
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: mkfifo only reads the NUL-terminated path and creates a
        // node at it.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(saved(&dir), None);
        fs::remove_file(&path).unwrap();

        // A file above the cap is refused instead of being read whole.
        let mut big = String::from("language = \"en\"\n");
        big.push_str(&"#".repeat(MAX_UI_CONFIG as usize));
        fs::write(&path, big).unwrap();
        assert_eq!(saved(&dir), None);
        fs::remove_file(&path).unwrap();

        fs::create_dir(&path).unwrap();
        assert_eq!(saved(&dir), None);
        fs::remove_dir(&path).unwrap();

        // Root only reads a file that belongs to the account it represents.
        fs::write(&path, "language = \"en\"\n").unwrap();
        let me = unsafe { libc::getuid() };
        assert_eq!(saved_as(&dir, Some(me)), Some(Language::En));
        assert_eq!(saved_as(&dir, Some(me + 1)), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn structured_errors_map_without_substring_matching() {
        let call = zbus::Message::method_call("/Test", "Call")
            .unwrap()
            .build(&())
            .unwrap();
        let as_zbus = |err: ShisaError| {
            let reply = zbus::DBusError::create_reply(&err, &call.header()).unwrap();
            zbus::Error::from(reply)
        };
        assert_eq!(
            zbus_error_text(
                &as_zbus(ShisaError::from_code(ErrorCode::AuthRejected)),
                Language::ZhCn
            ),
            "认证没有通过，改动没有生效。"
        );
        assert_eq!(
            zbus_error_text(
                &as_zbus(ShisaError::from_code(ErrorCode::PolkitUnavailable)),
                Language::ZhCn
            ),
            "认证服务不可用，请稍后再试。"
        );
        assert_eq!(
            zbus_error_text(
                &as_zbus(ShisaError::from_code(ErrorCode::PolkitFailed)),
                Language::ZhCn
            ),
            "认证服务出错了，请稍后再试。"
        );
        assert_eq!(
            zbus_error_text(
                &as_zbus(ShisaError::from_code(ErrorCode::AuthStartFailed)),
                Language::ZhCn
            ),
            "无法启动认证，请稍后再试。"
        );
        assert_eq!(
            zbus_error_text(
                &as_zbus(ShisaError::from_code(
                    ErrorCode::TooManyPendingWindowActions
                )),
                Language::ZhCn
            ),
            "窗口操作太多，稍后再试。"
        );
        assert_eq!(
            zbus_error_text(
                &as_zbus(ShisaError::new(
                    ErrorCode::AuthRejected,
                    "authentication was rejected"
                )),
                Language::En
            ),
            "authentication was rejected"
        );
        let unknown = zbus::Message::error(&call.header(), "org.example.Error.Custom")
            .unwrap()
            .build(&"something new happened")
            .unwrap();
        assert_eq!(
            zbus_error_text(&zbus::Error::from(unknown), Language::ZhCn),
            "something new happened"
        );
    }

    #[test]
    fn faillock_lockout_text_reports_timed_and_manual_lockouts_only_when_known_and_locked() {
        assert_eq!(
            faillock_lockout_text(
                FaillockInfo {
                    known: false,
                    locked: true,
                    failures: 3,
                    deny: 3,
                    remaining_seconds: 300,
                },
                Language::En,
            ),
            None
        );
        assert_eq!(
            faillock_lockout_text(
                FaillockInfo {
                    known: true,
                    locked: false,
                    failures: 2,
                    deny: 3,
                    remaining_seconds: 0,
                },
                Language::ZhCn,
            ),
            None
        );
        let zh = faillock_lockout_text(
            FaillockInfo {
                known: true,
                locked: true,
                failures: 3,
                deny: 3,
                remaining_seconds: 125,
            },
            Language::ZhCn,
        )
        .unwrap();
        assert!(zh.contains("3/3"));
        assert!(zh.contains("约 3 分钟"));
        assert!(zh.contains(FAILLOCK_RESET_CMD));

        let en = faillock_lockout_text(
            FaillockInfo {
                known: true,
                locked: true,
                failures: 3,
                deny: 3,
                remaining_seconds: -1,
            },
            Language::En,
        )
        .unwrap();
        assert!(en.contains("3/3"));
        assert!(en.contains("until manually reset"));
        assert!(en.contains(FAILLOCK_RESET_CMD));

        assert_eq!(
            faillock_remaining_text(45, Language::ZhCn),
            "约 45 秒后自动解除"
        );
        assert_eq!(
            faillock_remaining_text(1, Language::En),
            "about 1 second remaining"
        );
    }

    #[test]
    fn lock_report_text_leads_with_risk_on_incomplete_outcomes() {
        use crate::dbus::{LOCK_CONFIRMED, LOCK_NO_LAYER, LOCK_PARTIAL, LOCK_UNCONFIRMED};

        let partial = WindowLockReport {
            status: LOCK_PARTIAL,
            generation: 1,
            matched: 3,
            hidden: 2,
            missed: vec![("shisa.test.missing".to_string(), 1)],
        };
        let zh_partial = lock_report_text(&partial, Language::ZhCn);
        assert!(zh_partial.starts_with("shisa.test.missing 的窗口仍可见。"));
        assert!(zh_partial.contains("已隐藏 2/3 个窗口"));
        assert!(zh_partial.contains("已收回免密权限"));

        let en_partial = lock_report_text(&partial, Language::En);
        assert!(en_partial.starts_with("Windows still visible: shisa.test.missing."));
        assert!(en_partial.contains("Hid 2 of 3 windows."));
        assert!(en_partial.contains("Revoked saved authorization."));

        let unconfirmed = WindowLockReport {
            status: LOCK_UNCONFIRMED,
            generation: 1,
            matched: 0,
            hidden: 0,
            missed: Vec::new(),
        };
        assert_eq!(
            lock_report_text(&unconfirmed, Language::ZhCn),
            "无法确认窗口是否已隐藏。交出电脑前请检查桌面。"
        );
        assert_eq!(
            lock_report_text(&unconfirmed, Language::En),
            "Could not confirm whether windows were hidden. Check your desktop before lending this computer."
        );

        let no_layer = WindowLockReport {
            status: LOCK_NO_LAYER,
            generation: 0,
            matched: 0,
            hidden: 0,
            missed: Vec::new(),
        };
        assert_eq!(
            lock_report_text(&no_layer, Language::ZhCn),
            "此桌面无法隐藏窗口。已收回免密权限。"
        );
        assert_eq!(
            lock_report_text(&no_layer, Language::En),
            "This desktop cannot hide windows. Revoked saved authorization."
        );

        let confirmed = WindowLockReport {
            status: LOCK_CONFIRMED,
            generation: 1,
            matched: 1,
            hidden: 1,
            missed: Vec::new(),
        };
        assert_eq!(
            lock_report_text(&confirmed, Language::ZhCn),
            "已锁定。已隐藏 1 个窗口。"
        );
        assert_eq!(
            lock_report_text(&confirmed, Language::En),
            "Locked. Hid 1 window."
        );
    }
}
