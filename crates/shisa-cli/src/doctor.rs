//! `shisa doctor`: the settings window's health checks for a terminal.
//!
//! Every check is a read. The daemon's `Diagnostics` covers the service, its
//! version, the app-lock password, and the last configuration and mark
//! failures. The session bus says whether the agent owns its window name and
//! returns structured module health checks from `PrivacyHealthChecks`.

use shisa_core::commands::{self, Tool};
use shisa_core::dbus::{
    DaemonDiagnostics, FaillockInfo, ManagerProxyBlocking, WINDOW_BUS_NAME, WINDOW_INTERFACE,
    WINDOW_PATH, service_absent,
};
use shisa_core::i18n::{FAILLOCK_RESET_CMD, Language, faillock_remaining_text};
use shisa_core::privacy::{HEALTH_NOTE, HEALTH_OK, HEALTH_PROBLEM, HEALTH_WARN, HealthCheckItem};
use std::time::Duration;

use crate::{shown_zbus, text};

/// What the checks found. `daemon` is the `Diagnostics` reply, or the
/// error text. `faillock` is `None` when the daemon is unreachable.
/// `agent` is `None` when the session bus could not be asked.
pub(crate) struct Findings {
    pub daemon: Result<DaemonDiagnostics, DaemonError>,
    pub faillock: Option<FaillockInfo>,
    pub agent: Option<bool>,
    pub privacy_checks: Vec<HealthCheckItem>,
}

pub(crate) enum DaemonError {
    /// shisad does not own its name on the system bus.
    Absent,
    /// Any other failure, already in the caller's language.
    Other(String),
}

pub(crate) fn run(language: Language) -> i32 {
    let (lines, healthy) = report(&collect(language), env!("CARGO_PKG_VERSION"), language);
    for line in lines {
        println!("{line}");
    }
    if healthy { 0 } else { 1 }
}

pub(crate) fn collect(language: Language) -> Findings {
    let (daemon, faillock) = read_daemon(language);
    let (agent, privacy_checks) = read_session_agent();
    Findings {
        daemon,
        faillock,
        agent,
        privacy_checks,
    }
}

/// How long one check may wait. A hung shisad or session bus must not hold a
/// command that exists to say what is wrong.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn connect() -> zbus::Result<ManagerProxyBlocking<'static>> {
    let conn = zbus::blocking::connection::Builder::system()?
        .method_timeout(READ_TIMEOUT)
        .build()?;
    ManagerProxyBlocking::new(&conn)
}

fn read_daemon(
    language: Language,
) -> (Result<DaemonDiagnostics, DaemonError>, Option<FaillockInfo>) {
    let manager = match connect() {
        Ok(manager) => manager,
        Err(e) => return (Err(DaemonError::Other(shown_zbus(&e, language))), None),
    };
    let diag = manager.diagnostics().map_err(|e| {
        if service_absent(&e) {
            DaemonError::Absent
        } else {
            DaemonError::Other(shown_zbus(&e, language))
        }
    });
    let faillock = if diag.is_ok() {
        manager.faillock_status().ok()
    } else {
        None
    };
    (diag, faillock)
}

fn offline_editor_check(available: bool) -> HealthCheckItem {
    if available {
        HealthCheckItem {
            module_id: "notifications".to_owned(),
            check_id: "kwriteconfig6".to_owned(),
            severity: HEALTH_OK,
            summary_en: "kwriteconfig6 is available for notification hiding".to_owned(),
            summary_zh: "kwriteconfig6 可用于通知隐藏".to_owned(),
            fix_en: String::new(),
            fix_zh: String::new(),
        }
    } else {
        HealthCheckItem {
            module_id: "notifications".to_owned(),
            check_id: "kwriteconfig6".to_owned(),
            severity: HEALTH_NOTE,
            summary_en: "kwriteconfig6 is missing, so notification hiding is unavailable. Locking is unaffected".to_owned(),
            summary_zh: "没有 kwriteconfig6，通知隐藏不可用，锁定不受影响".to_owned(),
            fix_en: "Install kconfig (Arch), kf6-kconfig (Fedora), or libkf6config-bin (Debian)".to_owned(),
            fix_zh: "安装 kconfig（Arch）、kf6-kconfig（Fedora）或 libkf6config-bin（Debian）".to_owned(),
        }
    }
}

/// Whether the session agent owns its window name, plus structured module
/// health checks when reachable. Falls back to the local `kwriteconfig6` check
/// when the agent is absent or predates `PrivacyHealthChecks`.
fn read_session_agent() -> (Option<bool>, Vec<HealthCheckItem>) {
    let fallback = || {
        vec![offline_editor_check(commands::is_available(
            Tool::KWriteConfig6,
        ))]
    };
    let Ok(conn) = zbus::blocking::connection::Builder::session()
        .and_then(|builder| builder.method_timeout(READ_TIMEOUT).build())
    else {
        return (None, fallback());
    };
    let agent = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "NameHasOwner",
            &(WINDOW_BUS_NAME,),
        )
        .ok()
        .and_then(|reply| reply.body().deserialize::<bool>().ok());
    if agent != Some(true) {
        return (agent, fallback());
    }
    let checks = conn
        .call_method(
            Some(WINDOW_BUS_NAME),
            WINDOW_PATH,
            Some(WINDOW_INTERFACE),
            "PrivacyHealthChecks",
            &(),
        )
        .ok()
        .and_then(|reply| reply.body().deserialize::<Vec<HealthCheckItem>>().ok())
        .filter(|items| !items.is_empty())
        .unwrap_or_else(fallback);
    (Some(true), checks)
}

/// One check's line: a status word, what was found, and a fix when there is
/// one. The fixes are the same commands the settings window suggests.
pub(crate) fn line(
    lines: &mut Vec<String>,
    ok: bool,
    what: String,
    fix: Option<&str>,
    language: Language,
) {
    let status = match (ok, language) {
        (true, Language::ZhCn) => "正常",
        (false, Language::ZhCn) => "问题",
        (true, Language::En) => "ok",
        (false, Language::En) => "problem",
    };
    lines.push(match language {
        Language::ZhCn => format!("[{status}] {what}"),
        Language::En => format!("[{status:<7}] {what}"),
    });
    if let Some(fix) = fix {
        lines.push(format!("          {fix}"));
    }
}

fn note_line(lines: &mut Vec<String>, what: &str, fix: Option<&str>, language: Language) {
    lines.push(match language {
        Language::ZhCn => format!("[提示] {what}"),
        Language::En => format!("[note   ] {what}"),
    });
    if let Some(fix) = fix {
        lines.push(format!("          {fix}"));
    }
}

/// The lines to print and whether every check passed. Optional desktop
/// capabilities reported as `HEALTH_NOTE` / `HEALTH_WARN` are informational
/// and do not mark the setup unhealthy; `HEALTH_PROBLEM` items do.
pub(crate) fn report(
    findings: &Findings,
    cli_version: &str,
    language: Language,
) -> (Vec<String>, bool) {
    let mut lines = Vec::new();
    let mut healthy = true;
    let t = |zh, en| text(language, zh, en);
    match &findings.daemon {
        Ok(diag) => {
            let version = &diag.version;
            let apps = diag.apps;
            let marked = diag.marked;
            let config = &diag.config_path;
            let what = match language {
                Language::ZhCn => {
                    format!("shisad {version} 正在运行，{apps} 个受保护应用，{marked} 个路径已生效")
                }
                Language::En => format!(
                    "shisad {version} is running, {apps} protected apps, {marked} paths in effect"
                ),
            };
            line(&mut lines, true, what, None, language);
            if version != cli_version {
                healthy = false;
                let what = match language {
                    Language::ZhCn => format!("shisad {version} 与命令行 {cli_version} 版本不一致"),
                    Language::En => {
                        format!("shisad {version} differs from this CLI, {cli_version}")
                    }
                };
                let fix = t(
                    "升级后请运行 sudo systemctl restart shisad.service 和 systemctl --user restart shisa-agent.service",
                    "After an upgrade, run sudo systemctl restart shisad.service and systemctl --user restart shisa-agent.service",
                );
                line(&mut lines, false, what, Some(fix), language);
            }
            if diag.admin_ready {
                line(
                    &mut lines,
                    true,
                    t("应用锁密码已设置", "the app-lock password is set").into(),
                    None,
                    language,
                );
            } else {
                healthy = false;
                let what = t(
                    "应用锁密码未设置，认证都会失败",
                    "the app-lock password is not set, so every authentication fails",
                );
                line(
                    &mut lines,
                    false,
                    what.into(),
                    Some("sudo passwd shisa-lock"),
                    language,
                );
            }
            if let Some(FaillockInfo {
                known: true,
                locked: true,
                failures,
                deny,
                remaining_seconds,
            }) = findings.faillock
            {
                healthy = false;
                let remaining = faillock_remaining_text(remaining_seconds, language);
                let what = match language {
                    Language::ZhCn if failures > 0 && deny > 0 => format!(
                        "应用锁账号 shisa-lock 已被 pam_faillock 锁定（{failures}/{deny} 次失败，{remaining}），此时正确密码也会被拒绝"
                    ),
                    Language::ZhCn => format!(
                        "应用锁账号 shisa-lock 已被 pam_faillock 锁定（{remaining}），此时正确密码也会被拒绝"
                    ),
                    Language::En if failures > 0 && deny > 0 => format!(
                        "the app-lock account shisa-lock is locked by pam_faillock ({failures}/{deny} failures, {remaining}), so even the correct password will fail"
                    ),
                    Language::En => format!(
                        "the app-lock account shisa-lock is locked by pam_faillock ({remaining}), so even the correct password will fail"
                    ),
                };
                line(&mut lines, false, what, Some(FAILLOCK_RESET_CMD), language);
            }
            if diag.config_failed_ms != 0 {
                healthy = false;
                let what = match language {
                    Language::ZhCn => format!("shisad 读不了配置文件 {config}，沿用上次可用的策略"),
                    Language::En => {
                        format!("shisad could not read {config} and kept the last good policy")
                    }
                };
                line(
                    &mut lines,
                    false,
                    what,
                    Some("sudo journalctl -u shisad"),
                    language,
                );
            }
            if diag.failed_ms != 0 {
                healthy = false;
                let what = t(
                    "上次重载有路径没能标记，见 shisa status 中的未生效路径",
                    "the last reload could not mark every path, see the inactive paths in shisa status",
                );
                line(
                    &mut lines,
                    false,
                    what.into(),
                    Some("sudo journalctl -u shisad"),
                    language,
                );
            }
        }
        Err(error) => {
            healthy = false;
            let what = match (error, language) {
                (DaemonError::Absent, _) => {
                    t("shisad 没有运行", "shisad is not running").to_string()
                }
                (DaemonError::Other(e), Language::ZhCn) => format!("shisad 没有回应：{e}"),
                (DaemonError::Other(e), Language::En) => format!("shisad did not answer: {e}"),
            };
            let fix = "sudo systemctl status shisad.service";
            line(&mut lines, false, what, Some(fix), language);
        }
    }
    match findings.agent {
        Some(true) => line(
            &mut lines,
            true,
            t("shisa-agent 正在运行", "shisa-agent is running").into(),
            None,
            language,
        ),
        Some(false) => {
            healthy = false;
            let what = t(
                "shisa-agent 没有运行，托盘和窗口隐藏都不可用",
                "shisa-agent is not running, so the tray and window hiding are unavailable",
            );
            line(
                &mut lines,
                false,
                what.into(),
                Some("systemctl --user start shisa-agent.service"),
                language,
            );
        }
        None => {
            healthy = false;
            let what = t(
                "无法连接会话总线，查不了 shisa-agent，请在桌面会话中运行",
                "cannot reach the session bus to check shisa-agent, run this in the desktop session",
            );
            line(&mut lines, false, what.into(), None, language);
        }
    }
    for check in &findings.privacy_checks {
        let summary = match language {
            Language::ZhCn if !check.summary_zh.is_empty() => check.summary_zh.as_str(),
            _ => check.summary_en.as_str(),
        };
        let fix = match language {
            Language::ZhCn if !check.fix_zh.is_empty() => Some(check.fix_zh.as_str()),
            Language::En if !check.fix_en.is_empty() => Some(check.fix_en.as_str()),
            _ => None,
        };
        match check.severity {
            HEALTH_OK => line(&mut lines, true, summary.to_owned(), fix, language),
            HEALTH_PROBLEM => {
                healthy = false;
                line(&mut lines, false, summary.to_owned(), fix, language);
            }
            HEALTH_NOTE | HEALTH_WARN => note_line(&mut lines, summary, fix, language),
            _ => note_line(&mut lines, summary, fix, language),
        }
    }
    (lines, healthy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy_daemon() -> DaemonDiagnostics {
        DaemonDiagnostics {
            version: "1.0.0".into(),
            started_ms: 1,
            reloaded_ms: 1,
            failed_ms: 0,
            apps: 2,
            marked: 3,
            config_path: "/etc/shisa/users/me.toml".to_owned(),
            admin_ready: true,
            config_failed_ms: 0,
        }
    }

    fn findings(daemon: Result<DaemonDiagnostics, DaemonError>, agent: Option<bool>) -> Findings {
        Findings {
            daemon,
            faillock: Some(FaillockInfo {
                known: true,
                locked: false,
                failures: 0,
                deny: 3,
                remaining_seconds: 0,
            }),
            agent,
            privacy_checks: vec![offline_editor_check(true)],
        }
    }

    fn problems(lines: &[String]) -> Vec<&str> {
        lines
            .iter()
            .filter(|line| line.starts_with("[problem"))
            .map(String::as_str)
            .collect()
    }

    #[test]
    fn a_healthy_setup_reports_no_problem() {
        let (lines, healthy) = report(
            &findings(Ok(healthy_daemon()), Some(true)),
            "1.0.0",
            Language::En,
        );
        assert!(healthy, "{lines:#?}");
        assert!(problems(&lines).is_empty(), "{lines:#?}");
    }

    #[test]
    fn each_problem_is_named_with_its_fix() {
        let mut daemon = healthy_daemon();
        daemon.version = "0.9.0".into();
        daemon.failed_ms = 5;
        daemon.admin_ready = false;
        daemon.config_failed_ms = 7;
        let (lines, healthy) = report(&findings(Ok(daemon), Some(false)), "1.0.0", Language::En);
        assert!(!healthy);
        assert_eq!(problems(&lines).len(), 5, "{lines:#?}");
        let all = lines.join("\n");
        for fix in [
            "sudo systemctl restart shisad.service",
            "sudo passwd shisa-lock",
            "sudo journalctl -u shisad",
            "systemctl --user start shisa-agent.service",
            "/etc/shisa/users/me.toml",
        ] {
            assert!(all.contains(fix), "missing {fix}: {all}");
        }
    }

    #[test]
    fn an_unknown_check_is_not_reported_as_healthy() {
        let absent = report(
            &findings(Err(DaemonError::Absent), Some(true)),
            "1.0.0",
            Language::En,
        );
        assert!(!absent.1);
        assert!(
            absent
                .0
                .join("\n")
                .contains("sudo systemctl status shisad.service")
        );
        let silent = report(&findings(Ok(healthy_daemon()), None), "1.0.0", Language::En);
        assert!(
            !silent.1,
            "a session bus that did not answer proves nothing about the agent"
        );
    }

    #[test]
    fn a_missing_notification_editor_is_a_note_not_a_failure() {
        let mut found = findings(Ok(healthy_daemon()), Some(true));
        found.privacy_checks = vec![offline_editor_check(false)];
        for language in [Language::En, Language::ZhCn] {
            let (lines, healthy) = report(&found, "1.0.0", language);
            assert!(healthy, "{lines:#?}");
            assert!(lines.join("\n").contains("libkf6config-bin"), "{lines:#?}");
        }
    }

    #[test]
    fn structured_privacy_problem_marks_doctor_unhealthy() {
        let mut found = findings(Ok(healthy_daemon()), Some(true));
        found.privacy_checks.push(HealthCheckItem {
            module_id: "notifications".into(),
            check_id: "journal".into(),
            severity: HEALTH_PROBLEM,
            summary_en: "notification backup error".into(),
            summary_zh: "通知备份异常".into(),
            fix_en: "inspect backup".into(),
            fix_zh: "检查备份".into(),
        });
        let (lines, healthy) = report(&found, "1.0.0", Language::En);
        assert!(!healthy);
        assert_eq!(problems(&lines).len(), 1);
        assert!(lines.join("\n").contains("inspect backup"));
    }

    #[test]
    fn a_faillock_lockout_is_reported_as_a_problem_with_reset_command() {
        let mut timed = findings(Ok(healthy_daemon()), Some(true));
        timed.faillock = Some(FaillockInfo {
            known: true,
            locked: true,
            failures: 3,
            deny: 3,
            remaining_seconds: 420,
        });
        for language in [Language::En, Language::ZhCn] {
            let (lines, healthy) = report(&timed, "1.0.0", language);
            assert!(!healthy, "{lines:#?}");
            let all = lines.join("\n");
            assert!(all.contains("pam_faillock"), "{all}");
            assert!(all.contains(FAILLOCK_RESET_CMD), "{all}");
        }

        let mut permanent = findings(Ok(healthy_daemon()), Some(true));
        permanent.faillock = Some(FaillockInfo {
            known: true,
            locked: true,
            failures: 3,
            deny: 3,
            remaining_seconds: -1,
        });
        let (lines, healthy) = report(&permanent, "1.0.0", Language::ZhCn);
        assert!(!healthy, "{lines:#?}");
        assert!(lines.join("\n").contains("需手动解除"), "{lines:#?}");

        let mut unknown = findings(Ok(healthy_daemon()), Some(true));
        unknown.faillock = Some(FaillockInfo::default());
        assert!(report(&unknown, "1.0.0", Language::En).1);

        let mut old_daemon = findings(Ok(healthy_daemon()), Some(true));
        old_daemon.faillock = None;
        assert!(report(&old_daemon, "1.0.0", Language::En).1);
    }
}
