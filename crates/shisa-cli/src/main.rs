//! shisa: command line client.
//!
//! `unlock` asks shisad for a ticket over the system bus. shisad asks polkit,
//! which shows the desktop's authentication dialog or, through the
//! `pkttyagent` this program starts, prompts in the terminal. `protect` and
//! `unprotect` authenticate the same way. `status` and `lock` go through the
//! system bus without authentication. `doctor` only reads
//! (docs/subsystems/configuration.md).

mod doctor;
mod report;

use shisa_core::dbus::{AppStatus, ManagerProxyBlocking, WindowLockReport, service_absent};
use shisa_core::i18n::{self, Language, lock_report_text};
use shisa_core::plasma_notifications;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;
use std::{env, process};

/// The command list, shared by `--help` and the invalid-usage path. An app id
/// is the desktop file name without `.desktop`; saying so here saves a trip to
/// the settings window.
fn help_lines(language: Language) -> Vec<String> {
    match language {
        Language::ZhCn => vec![
            "用法：".into(),
            "  shisa status             查看受保护的应用和认证状态".into(),
            "  shisa doctor             检查服务、密码和配置，并给出修复命令".into(),
            "  shisa report [-o <path>]  收集脱敏后的诊断信息、日志和最近启动记录".into(),
            "  shisa lock [<app-id>]    收回全部或一个应用的认证".into(),
            "  shisa unlock <app-id>    现在认证一个应用，免密时长内启动不再询问".into(),
            "  shisa protect <app-id>   保护一个应用（需要应用锁密码）".into(),
            "  shisa unprotect <app-id> 取消保护".into(),
            "  shisa resolve <app-id>   查看 desktop 文件解析出的启动入口".into(),
            "  shisa folder list        查看文件夹保护状态".into(),
            "  shisa folder protect|lock|unlock|unprotect <路径>  保护、锁定、解锁或取消保护，锁定未登记的文件夹会先保护".into(),
            "".into(),
            "app-id 是 desktop 文件名去掉 .desktop，例如 org.kde.dolphin。".into(),
            "用 shisa status 或设置窗口查看受保护的应用。".into(),
        ],
        Language::En => vec![
            "usage:".into(),
            "  shisa status             show protected apps and authorization".into(),
            "  shisa doctor             check the services, password, and config, with fixes".into(),
            "  shisa report [-o <path>]  collect redacted diagnostics, logs, and recent launch decisions".into(),
            "  shisa lock [<app-id>]    revoke every authorization, or one app's".into(),
            "  shisa unlock <app-id>    authenticate now and skip the prompt inside the grace period".into(),
            "  shisa protect <app-id>   protect an app (asks for the app-lock password)".into(),
            "  shisa unprotect <app-id> stop protecting an app".into(),
            "  shisa resolve <app-id>   show the launch entries a desktop file resolves to".into(),
            "  shisa folder list        show protected folders and their current state".into(),
            "  shisa folder protect|lock|unlock|unprotect <path>  protect, lock, unlock, or unprotect; locking a new folder protects it first".into(),
            "".into(),
            "app-id is the desktop file name without .desktop, for example org.kde.dolphin.".into(),
            "Use shisa status or Shisa Settings to see protected apps.".into(),
        ],
    }
}

fn print_help(language: Language, to_stdout: bool) {
    for line in help_lines(language) {
        if to_stdout {
            println!("{line}");
        } else {
            eprintln!("{line}");
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Unlock(String),
    Status,
    Doctor,
    Report(Option<PathBuf>),
    /// An empty app id locks every app of the caller.
    Lock(String),
    Resolve(String),
    Folder {
        action: String,
        path: String,
        notify: bool,
    },
    Protect {
        app: String,
        on: bool,
    },
}

/// One argument, or `None` when the command took a different number.
fn one_arg(args: &[std::ffi::OsString]) -> Option<String> {
    match args {
        [one] if !one.is_empty() => one.to_str().map(str::to_owned),
        _ => None,
    }
}

/// Parse the command line. `None` means the arguments do not match any
/// command and the caller prints the usage.
fn parse_command(args: &[std::ffi::OsString]) -> Option<Command> {
    let (command, rest) = args.split_first()?;
    Some(match command.to_string_lossy().as_ref() {
        "help" | "--help" | "-h" => Command::Help,
        "unlock" => Command::Unlock(one_arg(rest)?),
        "status" if rest.is_empty() => Command::Status,
        "doctor" if rest.is_empty() => Command::Doctor,
        "report" => match rest {
            [] => Command::Report(None),
            [flag, path] if flag == "-o" && !path.is_empty() => {
                Command::Report(Some(PathBuf::from(path)))
            }
            _ => return None,
        },
        "lock" => match rest {
            [] => Command::Lock(String::new()),
            [_] => Command::Lock(one_arg(rest)?),
            _ => return None,
        },
        "resolve" => Command::Resolve(one_arg(rest)?),
        "folder" => {
            let (action, path, notify) = match rest {
                [action] if action == "list" => {
                    return Some(Command::Folder {
                        action: "list".into(),
                        path: String::new(),
                        notify: false,
                    });
                }
                [flag, action, path] if flag == "--notify" => (action, path, true),
                [action, path] => (action, path, false),
                _ => return None,
            };
            let action = action.to_str()?;
            if path.is_empty() || !matches!(action, "protect" | "unprotect" | "unlock" | "lock") {
                return None;
            }
            Command::Folder {
                action: action.into(),
                path: path.to_str()?.into(),
                notify,
            }
        }
        "protect" => Command::Protect {
            app: one_arg(rest)?,
            on: true,
        },
        "unprotect" => Command::Protect {
            app: one_arg(rest)?,
            on: false,
        },
        _ => return None,
    })
}

fn main() {
    let args: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    let language = i18n::current();
    let code = match parse_command(&args) {
        Some(Command::Help) => {
            print_help(language, true);
            0
        }
        Some(Command::Unlock(app)) => unlock_command(app, language),
        Some(Command::Status) => status(language),
        Some(Command::Doctor) => doctor::run(language),
        Some(Command::Report(path)) => report::run(path, language),
        Some(Command::Lock(app)) => lock(app, language),
        Some(Command::Resolve(app)) => resolve(app, language),
        Some(Command::Folder {
            action,
            path,
            notify,
        }) => folder(&action, &path, notify, language),
        Some(Command::Protect { app, on }) => protect(app, on, language),
        None => {
            print_help(language, false);
            2
        }
    };
    process::exit(code);
}

/// Pick between the two texts for the interface language.
fn text(language: Language, zh: &'static str, en: &'static str) -> &'static str {
    match language {
        Language::ZhCn => zh,
        Language::En => en,
    }
}

/// Format a D-Bus error using its structured error code in the caller's language.
fn shown_zbus(error: &zbus::Error, language: Language) -> String {
    i18n::zbus_error_text(error, language)
}

fn manager(language: Language) -> Result<ManagerProxyBlocking<'static>, String> {
    let conn = zbus::blocking::Connection::system().map_err(|e| match language {
        Language::ZhCn => format!("连不上系统总线：{e}"),
        Language::En => format!("cannot reach the system bus: {e}"),
    })?;
    ManagerProxyBlocking::new(&conn).map_err(|e| match language {
        Language::ZhCn => format!("连不上 shisad：{e}"),
        Language::En => format!("cannot reach shisad: {e}"),
    })
}

/// `pkttyagent` registers an authentication agent for this process, so polkit
/// can prompt in the terminal when no desktop agent is there. Killed on drop.
struct PtyAgent(Option<process::Child>);

impl PtyAgent {
    fn start() -> Self {
        // Without a controlling terminal pkttyagent cannot prompt and prints
        // an error. Leave the check to the desktop agent in that case.
        let tty = unsafe {
            libc::open(
                c"/dev/tty".as_ptr(),
                libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOCTTY,
            )
        };
        if tty < 0 {
            return PtyAgent(None);
        }
        unsafe { libc::close(tty) };
        // The absolute path keeps a user-writable directory earlier in PATH
        // from supplying the authentication helper. Arch, Fedora, and Debian
        // install polkit's helper at this path.
        use std::io::Read;
        use std::os::fd::AsRawFd;
        use std::os::unix::{net::UnixStream, process::CommandExt};

        let Ok((mut ready, notify)) = UnixStream::pair() else {
            return PtyAgent(None);
        };
        if ready
            .set_read_timeout(Some(Duration::from_secs(5)))
            .is_err()
        {
            return PtyAgent(None);
        }
        let fd = notify.as_raw_fd();
        let mut command = process::Command::new(shisa_core::commands::resolve_or_default(
            shisa_core::commands::Tool::Pkttyagent,
        ));
        command
            .arg("--process")
            .arg(process::id().to_string())
            .arg("--notify-fd")
            .arg(fd.to_string());
        // SAFETY: fcntl is async-signal-safe and notify owns fd through spawn.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().ok();
        drop(notify);
        // pkttyagent closes the descriptor after registering or on exit.
        if child.is_some() {
            let _ = ready.read(&mut [0]);
        }
        PtyAgent(child)
    }
}

impl Drop for PtyAgent {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn status(language: Language) -> i32 {
    let manager = match manager(language) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("shisa: {e}");
            return 1;
        }
    };
    match manager.list_apps() {
        Ok(apps) => {
            // A configuration file that failed to parse leaves the daemon with
            // no policy for this account, which reads exactly like an account
            // that never configured one. Ask the daemon before claiming that
            // (docs/subsystems/configuration.md).
            let config_failed = apps.is_empty()
                && match manager.diagnostics() {
                    Ok(diag) => diag.config_failed_ms != 0,
                    Err(e) => {
                        eprintln!("shisa: {}", shown_zbus(&e, language));
                        return 1;
                    }
                };
            let recognized = if apps.is_empty() {
                BTreeSet::new()
            } else {
                plasma_notifications::recognized_apps()
            };
            for line in status_lines(&apps, config_failed, &recognized, language) {
                println!("{line}");
            }
            0
        }
        Err(e) => {
            eprintln!("shisa: {}", shown_zbus(&e, language));
            1
        }
    }
}

/// Lines `shisa status` prints. A path without a mark says so, because
/// settings would otherwise show protection that does not hold. `config_failed`
/// separates an account that configured nothing from a configuration file the
/// daemon could not read: the second one used to print the same "no protected
/// apps" hint and left the user looking for a setting that was never lost.
fn status_lines(
    apps: &[AppStatus],
    config_failed: bool,
    recognized: &BTreeSet<String>,
    language: Language,
) -> Vec<String> {
    if apps.is_empty() {
        return if config_failed {
            vec![
                text(
                    language,
                    "shisad 读不了配置文件，受保护的应用没有生效",
                    "shisad could not read a configuration file, so no app is protected",
                )
                .into(),
                text(
                    language,
                    "用 sudo journalctl -u shisad 查看具体原因，或在设置窗口的「诊断」里查看。",
                    "Run sudo journalctl -u shisad for the reason, or see Diagnostics in Shisa Settings.",
                )
                .into(),
            ]
        } else {
            vec![
                text(
                    language,
                    "这个用户没有受保护的应用",
                    "no protected apps for this user",
                )
                .into(),
                text(
                    language,
                    "用 shisa protect <app-id> 或设置窗口添加保护。",
                    "Use shisa protect <app-id> or Shisa Settings to add protection.",
                )
                .into(),
            ]
        };
    }
    let mut lines = Vec::new();
    for app in apps {
        let id = &app.id;
        let state = match (app.unlocked, language) {
            (true, Language::ZhCn) => "已认证",
            (false, Language::ZhCn) => "需认证",
            (true, Language::En) => "authorized",
            (false, Language::En) => "locked",
        };
        // `{:<10}` keeps the two English states in one column. The Chinese
        // labels are not padded, because padding them by characters would
        // misalign the id.
        lines.push(match language {
            Language::ZhCn => format!("{state} {id}"),
            Language::En => format!("{state:<10} {id}"),
        });
        for path in &app.configured_paths {
            if app.effective_paths.contains(path) {
                lines.push(format!("       {path}"));
            } else {
                lines.push(format!(
                    "       {path}  ({})",
                    text(language, "未生效", "inactive")
                ));
            }
        }
        let matching = if recognized.contains(id) {
            text(language, "Plasma 已识别", "Recognized by Plasma")
        } else {
            text(
                language,
                "尚未确认可匹配，通知可能无法隐藏",
                "Matching unconfirmed. Notifications may remain visible.",
            )
        };
        let label = text(language, "通知匹配", "Notification matching");
        lines.push(format!("       {label}  {matching}"));
    }
    lines
}

/// How much of a just-saved protection is actually in effect. A path that
/// could not be marked stays in the config and is listed as inactive, so the
/// command must report that instead of a success the user cannot rely on.
#[derive(Debug, PartialEq, Eq)]
enum Effect {
    /// Every configured path is marked.
    Full,
    /// At least one path is marked, these are not.
    Partial(Vec<String>),
    /// No configured path is marked.
    Unmarked(Vec<String>),
    /// The daemon answered the change but does not list the app.
    Missing,
}

fn effect_from_rows(apps: &[AppStatus], app: &str) -> Effect {
    let Some(entry) = apps.iter().find(|row| row.id == app) else {
        return Effect::Missing;
    };
    let missing: Vec<String> = entry
        .configured_paths
        .iter()
        .filter(|path| !entry.effective_paths.contains(path))
        .cloned()
        .collect();
    if entry.effective_paths.is_empty() {
        Effect::Unmarked(missing)
    } else if missing.is_empty() {
        Effect::Full
    } else {
        Effect::Partial(missing)
    }
}

fn app_effect(manager: &ManagerProxyBlocking<'_>, app: &str) -> Result<Effect, String> {
    Ok(effect_from_rows(
        &manager.list_apps().map_err(|e| e.to_string())?,
        app,
    ))
}

/// Protect or unprotect an app. shisad authenticates the change through
/// polkit before it writes it (docs/subsystems/configuration.md).
fn protect(app: String, on: bool, language: Language) -> i32 {
    let _agent = PtyAgent::start();
    let manager = match manager(language) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("shisa: {e}");
            return 1;
        }
    };
    let success = match (on, language) {
        (true, Language::ZhCn) => format!("{app} 已设为受保护"),
        (false, Language::ZhCn) => format!("{app} 已取消保护"),
        (true, Language::En) => format!("{app} is now protected"),
        (false, Language::En) => format!("{app} is no longer protected"),
    };
    match manager.set_protected(&app, on) {
        Ok(()) => {
            if !on {
                println!("{success}");
                return 0;
            }
            // The config is written before the daemon reports success. The
            // caller has to know whether the paths it names are marked.
            match app_effect(&manager, &app) {
                Ok(Effect::Full) => {
                    println!("{success}");
                    0
                }
                Ok(Effect::Partial(missing)) => {
                    println!("{success}");
                    eprintln!(
                        "{}",
                        text(
                            language,
                            "以下路径没有生效，其余路径已受保护：",
                            "These paths are not in effect, the rest are protected:"
                        )
                    );
                    for path in missing {
                        eprintln!("  {path}");
                    }
                    0
                }
                Ok(Effect::Unmarked(missing)) => {
                    eprintln!(
                        "{}",
                        match language {
                            Language::ZhCn => format!("{app} 已保存为受保护，但没有任何路径生效。"),
                            Language::En =>
                                format!("{app} was saved as protected, but no path is in effect."),
                        }
                    );
                    for path in missing {
                        eprintln!("  {path}");
                    }
                    eprintln!(
                        "{}",
                        text(
                            language,
                            "检查路径是否存在并且是普通文件，或用 shisa resolve 查看可用的启动路径。",
                            "Check that the paths exist and are regular files, or use shisa resolve to see the launch entries."
                        )
                    );
                    1
                }
                Ok(Effect::Missing) => {
                    eprintln!(
                        "{}",
                        text(
                            language,
                            "改动已保存，但 shisad 没有列出这个应用。",
                            "The change was saved, but shisad does not list the app."
                        )
                    );
                    1
                }
                Err(e) => {
                    println!("{success}");
                    eprintln!(
                        "{}",
                        text(
                            language,
                            "改动已保存，但无法确认保护路径是否生效：",
                            "The change was saved, but the protected paths could not be checked:"
                        )
                    );
                    eprintln!("shisa: {e}");
                    1
                }
            }
        }
        Err(e) => {
            eprintln!("shisa: {}", shown_zbus(&e, language));
            if !print_faillock_hint(&manager, language) {
                eprintln!(
                    "{}",
                    text(
                        language,
                        "认证没有完成。图形会话里会弹出系统的认证框，终端里由 pkttyagent 提示。",
                        "Authentication did not complete. A desktop session shows the system prompt, and a terminal gets it from pkttyagent.",
                    )
                );
            }
            1
        }
    }
}

/// Show the protected paths of an installed application (docs/subsystems/launch-gate.md). The
/// daemon resolves them with the user's session environment, the same one
/// protection uses. The local scan is only a fallback when the daemon is not
/// available.
fn resolve(app: String, language: Language) -> i32 {
    let env = shisa_core::desktop::Env::current();
    if let Ok(manager) = manager(language) {
        match manager.resolve_app(&app) {
            Ok(resolved) => {
                let name = shisa_core::desktop::display_name(&app, &env);
                if name == app {
                    println!("{app}");
                } else {
                    println!("{app}  {name}");
                }
                for path in &resolved.paths {
                    println!("  {path}");
                }
                for note in &resolved.caveats {
                    println!("  {} {note}", text(language, "注意：", "note:"));
                }
                return 0;
            }
            // No daemon on the bus: the local scan is the best answer left.
            Err(e) if service_absent(&e) => {}
            Err(e) => {
                eprintln!("shisa: {app}: {}", shown_zbus(&e, language));
                return 1;
            }
        }
    }
    match shisa_core::desktop::resolve(&app, &env) {
        Ok(found) => {
            println!("{}  {}", app, found.name);
            println!("  {}", found.desktop_file.display());
            for path in &found.paths {
                println!("  {}", path.display());
            }
            for note in &found.notes {
                println!(
                    "  {} {}",
                    text(language, "注意：", "note:"),
                    note.message(language)
                );
            }
            0
        }
        Err(e) => {
            eprintln!("shisa: {app}: {e}");
            1
        }
    }
}

fn folder_action(action: &str, registered: bool) -> &str {
    if action == "lock" && !registered {
        "protect"
    } else {
        action
    }
}

fn folder(action: &str, path: &str, notify: bool, language: Language) -> i32 {
    let result = (|| -> Result<(), String> {
        let manager = manager(language)?;
        if action == "list" {
            let rows = manager
                .list_folders()
                .map_err(|error| shown_zbus(&error, language))?;
            if rows.is_empty() {
                println!(
                    "{}",
                    text(language, "没有受保护的文件夹", "No protected folders")
                );
            }
            for row in rows {
                let label = match row.state.as_str() {
                    "locked" => text(language, "已锁定", "locked"),
                    "unlocked" => text(language, "已解锁", "unlocked"),
                    _ => text(language, "不可用", "unavailable"),
                };
                println!("{label}\t{}", row.path);
            }
            return Ok(());
        }
        let path = std::path::absolute(path).map_err(|error| error.to_string())?;
        let path = path
            .to_str()
            .ok_or("invalid folder path")?
            .trim_end_matches('/');
        let rows = manager
            .list_folders()
            .map_err(|error| shown_zbus(&error, language))?;
        let registered = rows.iter().any(|entry| entry.path == path);
        let action = folder_action(action, registered);
        let _agent = (!notify && action != "lock").then(PtyAgent::start);
        manager
            .folder(action, path)
            .map_err(|error| shown_zbus(&error, language))?;
        let message = match action {
            "protect" | "lock" => text(
                language,
                "文件夹已锁定。已打开的文件仍可读取，部分已运行的沙盒应用仍可访问文件。",
                "Folder locked. Open files remain readable. Some running sandboxed apps may retain access.",
            ),
            "unlock" => text(language, "文件夹已解锁", "Folder unlocked"),
            _ => text(language, "已取消文件夹保护", "Folder protection removed"),
        };
        println!("{message}");
        if notify {
            let _ = shisa_core::dbus::notify(message, 3000, "shisa");
        }
        Ok(())
    })();
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("shisa: {error}");
            if notify {
                let message = text(
                    language,
                    "文件夹操作未完成。请在 Shisa 设置的通用页面检查状态。",
                    "Folder action incomplete. Check General in Shisa Settings.",
                );
                let _ = shisa_core::dbus::notify(message, 6000, "shisa");
            }
            1
        }
    }
}

fn lock(app: String, language: Language) -> i32 {
    let manager = match manager(language) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("shisa: {e}");
            return 1;
        }
    };
    match manager.lock(&app) {
        Ok(()) => {
            if app.is_empty() {
                println!(
                    "{}",
                    text(language, "已收回全部认证", "all authorizations revoked")
                );
                if env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() {
                    match verify_lock_report() {
                        Ok(report) => println!("{}", lock_report_text(&report, language)),
                        Err(e) => {
                            eprintln!(
                                "{}: {e}",
                                text(language, "窗口状态未确认", "window state not confirmed")
                            );
                        }
                    }
                }
            } else {
                println!(
                    "{}",
                    match language {
                        Language::ZhCn => format!("{app} 的认证已收回"),
                        Language::En => format!("authorization for {app} revoked"),
                    }
                );
            }
            0
        }
        Err(e) => {
            eprintln!("shisa: {}", shown_zbus(&e, language));
            1
        }
    }
}

fn verify_lock_report() -> zbus::Result<WindowLockReport> {
    use shisa_core::dbus::{WINDOW_BUS_NAME, WINDOW_INTERFACE, WINDOW_PATH};
    let conn = zbus::blocking::connection::Builder::session()?
        .method_timeout(Duration::from_secs(5))
        .build()?;
    let proxy = zbus::blocking::Proxy::new(&conn, WINDOW_BUS_NAME, WINDOW_PATH, WINDOW_INTERFACE)?;
    proxy.call("VerifyLockReport", &())
}

fn unlock_command(app: String, language: Language) -> i32 {
    unlock_dbus(&app, language)
}

fn unlock_dbus(app: &str, language: Language) -> i32 {
    let _agent = PtyAgent::start();
    let manager = match manager(language) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("shisa: {e}");
            return 1;
        }
    };
    match manager.unlock(app) {
        Ok(()) => {
            println!(
                "{}",
                match language {
                    Language::ZhCn => format!("{app} 已认证。"),
                    Language::En => format!("{app} authorized."),
                }
            );
            0
        }
        Err(e) => {
            eprintln!("shisa: {}", shown_zbus(&e, language));
            print_faillock_hint(&manager, language);
            1
        }
    }
}

/// Check whether `shisa-lock` is locked by `pam_faillock` after an
/// authentication failure and print the reset command when it is.
fn print_faillock_hint(manager: &ManagerProxyBlocking<'_>, language: Language) -> bool {
    let Ok(row) = manager.faillock_status() else {
        return false;
    };
    let Some(message) = i18n::faillock_lockout_text(row, language) else {
        return false;
    };
    eprintln!("{message}");
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn invalid_ids_do_not_select_an_app_or_global_lock() {
        for command in ["lock", "unlock", "protect", "unprotect", "resolve"] {
            assert_eq!(parse_command(&args(&[command, ""])), None);
            assert_eq!(
                parse_command(&[command.into(), OsString::from_vec(vec![0xff])]),
                None
            );
        }
    }

    proptest! {
        /// A non-UTF-8 argument used to reach the daemon through a lossy
        /// string. No command may accept one in an app position.
        #[test]
        fn no_invalid_byte_sequence_is_read_as_an_app_id(
            tail in prop::collection::vec(any::<u8>(), 0..8),
        ) {
            let mut bytes = vec![0xff];
            bytes.extend(tail);
            let bad = OsString::from_vec(bytes);
            for command in ["lock", "unlock", "protect", "unprotect", "resolve"] {
                prop_assert_eq!(parse_command(&[OsString::from(command), bad.clone()]), None);
            }
            prop_assert_eq!(parse_command(&[bad]), None);
        }

        /// Only `shisa lock` with no argument may carry an empty app id. Any
        /// other accepted command names a non-empty app.
        #[test]
        fn an_accepted_app_id_is_never_empty(
            items in prop::collection::vec("[a-z]{0,6}", 0..4),
        ) {
            let items: Vec<OsString> = items.into_iter().map(OsString::from).collect();
            if let Some(command) = parse_command(&items) {
                match command {
                    Command::Lock(app) if app.is_empty() => {
                        prop_assert_eq!(items, vec![OsString::from("lock")]);
                    }
                    Command::Unlock(app)
                    | Command::Resolve(app)
                    | Command::Lock(app)
                    | Command::Protect { app, .. } => {
                        prop_assert!(!app.is_empty());
                    }
                    Command::Help | Command::Status | Command::Doctor | Command::Report(_) | Command::Folder { .. } => {}
                }
            }
        }
    }

    #[test]
    fn locking_an_unregistered_folder_protects_it_first() {
        assert_eq!(folder_action("lock", false), "protect");
        assert_eq!(folder_action("lock", true), "lock");
        assert_eq!(folder_action("protect", true), "protect");
        assert_eq!(folder_action("unlock", false), "unlock");
        assert_eq!(folder_action("unprotect", true), "unprotect");
    }

    #[test]
    fn folder_commands_keep_the_path_as_one_argument() {
        for action in ["protect", "lock", "unlock", "unprotect"] {
            assert_eq!(
                parse_command(&args(&["folder", action, "/one two"])),
                Some(Command::Folder {
                    action: action.into(),
                    path: "/one two".into(),
                    notify: false
                })
            );
            assert_eq!(parse_command(&args(&["folder", action, ""])), None);
            assert_eq!(parse_command(&args(&["folder", action])), None);
        }
        assert_eq!(parse_command(&args(&["folder", "list", "/one"])), None);
        assert_eq!(parse_command(&args(&["folder", "lock-all"])), None);
        assert_eq!(
            parse_command(&args(&["folder", "list"])),
            Some(Command::Folder {
                action: "list".into(),
                path: String::new(),
                notify: false
            })
        );
    }

    #[test]
    fn each_command_takes_its_own_arity() {
        assert_eq!(
            parse_command(&args(&["unlock", "app"])),
            Some(Command::Unlock("app".into()))
        );
        assert_eq!(parse_command(&args(&["unlock"])), None);
        assert_eq!(parse_command(&args(&["unlock", "a", "b"])), None);

        assert_eq!(parse_command(&args(&["status"])), Some(Command::Status));
        assert_eq!(parse_command(&args(&["status", "x"])), None);
        assert_eq!(parse_command(&args(&["doctor"])), Some(Command::Doctor));
        assert_eq!(parse_command(&args(&["doctor", "x"])), None);

        assert_eq!(
            parse_command(&args(&["lock"])),
            Some(Command::Lock(String::new()))
        );
        assert_eq!(
            parse_command(&args(&["lock", "app"])),
            Some(Command::Lock("app".into()))
        );
        assert_eq!(parse_command(&args(&["lock", "a", "b"])), None);

        assert_eq!(
            parse_command(&args(&["resolve", "app"])),
            Some(Command::Resolve("app".into()))
        );
        assert_eq!(parse_command(&args(&["resolve"])), None);

        assert_eq!(
            parse_command(&args(&["protect", "app"])),
            Some(Command::Protect {
                app: "app".into(),
                on: true
            })
        );
        assert_eq!(
            parse_command(&args(&["unprotect", "app"])),
            Some(Command::Protect {
                app: "app".into(),
                on: false
            })
        );
        assert_eq!(parse_command(&args(&["unprotect"])), None);

        assert_eq!(parse_command(&args(&["--help"])), Some(Command::Help));
        assert_eq!(parse_command(&args(&["-h"])), Some(Command::Help));
        assert_eq!(parse_command(&args(&["help"])), Some(Command::Help));

        assert_eq!(parse_command(&args(&[])), None);
        assert_eq!(parse_command(&args(&["nonsense"])), None);
    }

    #[test]
    fn report_accepts_only_an_optional_output_path() {
        assert_eq!(
            parse_command(&args(&["report"])),
            Some(Command::Report(None))
        );
        assert_eq!(
            parse_command(&args(&["report", "-o", "my report.txt"])),
            Some(Command::Report(Some("my report.txt".into())))
        );
        let path = OsString::from_vec(vec![0xff]);
        assert_eq!(
            parse_command(&["report".into(), "-o".into(), path.clone()]),
            Some(Command::Report(Some(path.into())))
        );
        assert_eq!(parse_command(&args(&["report", "-o"])), None);
        assert_eq!(parse_command(&args(&["report", "-o", ""])), None);
        assert_eq!(parse_command(&args(&["report", "report.txt"])), None);
        assert_eq!(
            parse_command(&args(&["report", "-o", "report.txt", "extra"])),
            None
        );
    }

    #[test]
    fn status_marks_paths_without_a_mark() {
        let apps = vec![
            AppStatus {
                id: "app".into(),
                unlocked: false,
                configured_paths: vec!["/usr/bin/app".into(), "/opt/missing".into()],
                effective_paths: vec!["/usr/bin/app".into()],
            },
            AppStatus {
                id: "other".into(),
                unlocked: true,
                configured_paths: vec!["/usr/bin/other".into()],
                effective_paths: vec!["/usr/bin/other".into()],
            },
        ];
        let recognized = BTreeSet::from(["app".into()]);
        assert_eq!(
            status_lines(&apps, false, &recognized, Language::En),
            vec![
                "locked     app",
                "       /usr/bin/app",
                "       /opt/missing  (inactive)",
                "       Notification matching  Recognized by Plasma",
                "authorized other",
                "       /usr/bin/other",
                "       Notification matching  Matching unconfirmed. Notifications may remain visible.",
            ]
        );
        assert_eq!(
            status_lines(&apps, false, &recognized, Language::ZhCn),
            vec![
                "需认证 app",
                "       /usr/bin/app",
                "       /opt/missing  (未生效)",
                "       通知匹配  Plasma 已识别",
                "已认证 other",
                "       /usr/bin/other",
                "       通知匹配  尚未确认可匹配，通知可能无法隐藏",
            ]
        );
        assert_eq!(
            status_lines(&[], false, &BTreeSet::new(), Language::En),
            vec![
                "no protected apps for this user",
                "Use shisa protect <app-id> or Shisa Settings to add protection.",
            ]
        );
        assert_eq!(
            status_lines(&[], false, &BTreeSet::new(), Language::ZhCn),
            vec![
                "这个用户没有受保护的应用",
                "用 shisa protect <app-id> 或设置窗口添加保护。",
            ]
        );
    }

    #[test]
    fn status_separates_an_unreadable_config_from_an_empty_one() {
        // The daemon reports no app for both an account that configured
        // nothing and one whose file failed to parse. The second must not
        // suggest adding protection: the apps are already in that file.
        assert_eq!(
            status_lines(&[], true, &BTreeSet::new(), Language::En),
            vec![
                "shisad could not read a configuration file, so no app is protected",
                "Run sudo journalctl -u shisad for the reason, or see Diagnostics in Shisa Settings.",
            ]
        );
        assert_eq!(
            status_lines(&[], true, &BTreeSet::new(), Language::ZhCn),
            vec![
                "shisad 读不了配置文件，受保护的应用没有生效",
                "用 sudo journalctl -u shisad 查看具体原因，或在设置窗口的「诊断」里查看。",
            ]
        );
    }

    #[test]
    fn a_saved_protection_reports_paths_that_did_not_take_effect() {
        let rows = vec![
            AppStatus {
                id: "full".into(),
                unlocked: false,
                configured_paths: vec!["/usr/bin/app".into()],
                effective_paths: vec!["/usr/bin/app".into()],
            },
            AppStatus {
                id: "partial".into(),
                unlocked: false,
                configured_paths: vec!["/usr/bin/app".into(), "/opt/missing".into()],
                effective_paths: vec!["/usr/bin/app".into()],
            },
            AppStatus {
                id: "none".into(),
                unlocked: false,
                configured_paths: vec!["/opt/missing".into()],
                effective_paths: vec![],
            },
        ];
        assert_eq!(effect_from_rows(&rows, "full"), Effect::Full);
        assert_eq!(
            effect_from_rows(&rows, "partial"),
            Effect::Partial(vec!["/opt/missing".into()])
        );
        assert_eq!(
            effect_from_rows(&rows, "none"),
            Effect::Unmarked(vec!["/opt/missing".into()])
        );
        assert_eq!(effect_from_rows(&rows, "missing"), Effect::Missing);
    }

    #[test]
    fn a_lock_report_names_the_window_result() {
        use shisa_core::dbus::{LOCK_CONFIRMED, LOCK_NO_LAYER, LOCK_PARTIAL, LOCK_UNCONFIRMED};

        let report =
            |status: u8, matched: u64, hidden: u64, missed: Vec<(&str, u32)>| -> WindowLockReport {
                WindowLockReport {
                    status,
                    generation: 1,
                    matched,
                    hidden,
                    missed: missed
                        .into_iter()
                        .map(|(app, count)| (app.to_string(), count))
                        .collect(),
                }
            };
        assert_eq!(
            lock_report_text(&report(LOCK_CONFIRMED, 2, 2, vec![]), Language::ZhCn),
            "已锁定。已隐藏 2 个窗口。"
        );
        assert_eq!(
            lock_report_text(&report(LOCK_CONFIRMED, 1, 1, vec![]), Language::En),
            "Locked. Hid 1 window."
        );
        assert_eq!(
            lock_report_text(&report(LOCK_CONFIRMED, 0, 0, vec![]), Language::En),
            "Locked. No protected windows found on this desktop."
        );
        let partial = report(LOCK_PARTIAL, 3, 2, vec![("shisa.test.missing", 1)]);
        assert_eq!(
            lock_report_text(&partial, Language::ZhCn),
            "shisa.test.missing 的窗口仍可见。已隐藏 2/3 个窗口。已收回免密权限。"
        );
        assert_eq!(
            lock_report_text(&report(LOCK_UNCONFIRMED, 0, 0, vec![]), Language::En),
            "Could not confirm whether windows were hidden. Check your desktop before lending this computer."
        );
        assert_eq!(
            lock_report_text(&report(LOCK_NO_LAYER, 0, 0, vec![]), Language::ZhCn),
            "此桌面无法隐藏窗口。已收回免密权限。"
        );
        assert_eq!(
            lock_report_text(&report(99, 0, 0, vec![]), Language::ZhCn),
            "无法确认窗口是否已隐藏。交出电脑前请检查桌面。"
        );
        assert_eq!(
            lock_report_text(&report(LOCK_PARTIAL, 2, 1, vec![]), Language::ZhCn),
            "无法确认窗口是否已隐藏。交出电脑前请检查桌面。"
        );
        assert_eq!(
            lock_report_text(&report(LOCK_CONFIRMED, 2, 1, vec![]), Language::ZhCn),
            "无法确认窗口是否已隐藏。交出电脑前请检查桌面。"
        );
    }
}
