mod redact;

use shisa_core::dbus::LaunchRow;
use shisa_core::i18n::Language;
use std::env;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write};
use std::mem::MaybeUninit;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{doctor, shown, text};
use redact::redact_line;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SYSTEM_JOURNAL: &[&str] = &["-u", "shisad.service", "-b", "--no-pager", "-n", "500"];
const USER_JOURNAL: &[&str] = &[
    "--user",
    "-u",
    "shisa-agent.service",
    "-b",
    "--no-pager",
    "-n",
    "500",
];
type PackageQuery = (&'static str, &'static [&'static str]);
const ARCH: PackageQuery = ("pacman", &["-Q", "shisa"]);
const FEDORA: PackageQuery = ("rpm", &["-q", "shisa"]);
const DEBIAN: PackageQuery = ("dpkg-query", &["-W", "shisa"]);

pub(crate) fn run(path: Option<PathBuf>, language: Language) -> i32 {
    let t = |zh, en| text(language, zh, en);
    let path = match path.map_or_else(|| default_path(language), Ok) {
        Ok(path) => path,
        Err(error) => {
            eprintln!(
                "shisa: {} {error}",
                t("无法生成报告文件名：", "cannot name the report:")
            );
            return 1;
        }
    };

    let report = collect(language);
    let user = env::var("USER").or_else(|_| env::var("LOGNAME"));
    let home = env::home_dir();
    let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let mut contents = String::new();
    for line in report.lines() {
        contents.push_str(&redact_line(
            line,
            user.as_deref().unwrap_or_default(),
            home.as_deref().and_then(Path::to_str).unwrap_or_default(),
            host.trim(),
        ));
        contents.push('\n');
    }

    if let Err(error) = write_report(&path, &contents) {
        eprintln!(
            "shisa: {} {}: {error}",
            t("无法写入报告", "cannot write report"),
            path.display()
        );
        return 1;
    }
    println!(
        "{} {}",
        t("报告已写入", "Report written to"),
        path.display()
    );
    0
}

fn default_path(language: Language) -> Result<PathBuf, String> {
    let stamp = output("date", &["+%Y%m%d-%H%M%S"], language)?;
    Ok(PathBuf::from(format!("./shisa-report-{stamp}.txt")))
}

fn write_report(path: &Path, contents: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    file.write_all(contents.as_bytes())
}

fn collect(language: Language) -> String {
    let t = |zh, en| text(language, zh, en);
    let findings = doctor::collect(language);
    let mut lines = vec![
        t(
            "这份文件含日志、用户名、文件路径和最近的应用启动记录。公开前请先检查全文。",
            "This file contains logs, usernames, file paths, and recent app launches. Review it before posting publicly.",
        )
        .into(),
        String::new(),
        t("=== 版本 ===", "=== Versions ===").into(),
        format!("shisa: {VERSION}"),
    ];
    let daemon = findings
        .daemon
        .as_ref()
        .map(|row| row.0.clone())
        .map_err(|error| match error {
            doctor::DaemonError::Absent => t("服务未运行", "service is not running").into(),
            doctor::DaemonError::Other(error) => error.clone(),
        });
    finding(&mut lines, "shisad", daemon, language);

    let os_release = fs::read_to_string("/etc/os-release")
        .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    for (program, args) in package_queries(&os_release) {
        finding(
            &mut lines,
            &format!("{} ({program})", t("包版本", "Package version")),
            output(program, args, language),
            language,
        );
    }

    lines.push(String::new());
    lines.push(t("=== 桌面环境 ===", "=== Desktop environment ===").into());
    for program in ["kwin_wayland", "plasmashell"] {
        finding(
            &mut lines,
            program,
            output(program, &["--version"], language),
            language,
        );
    }
    match env::var("XDG_SESSION_TYPE") {
        Ok(session) if !session.is_empty() => lines.push(format!("XDG_SESSION_TYPE: {session}")),
        _ => finding(
            &mut lines,
            "XDG_SESSION_TYPE",
            Err(t("未设置", "unset").into()),
            language,
        ),
    }

    lines.push(String::new());
    lines.push("=== doctor ===".into());
    lines.extend(doctor::report(&findings, VERSION, language).0);

    lines.push(String::new());
    lines.push("=== shisad.service ===".into());
    match output("journalctl", SYSTEM_JOURNAL, language) {
        Ok(log) => lines.push(log),
        Err(error) => {
            lines.push(format!(
                "{} ({error})",
                t("shisad 日志缺失", "shisad logs missing")
            ));
            eprintln!(
                "{}",
                t(
                    "shisad 日志缺失。请手动运行 sudo journalctl -u shisad.service -b --no-pager -n 500，补充前先检查并脱敏。",
                    "shisad logs missing. Run sudo journalctl -u shisad.service -b --no-pager -n 500 yourself and redact its output before sharing."
                )
            );
        }
    }
    lines.push(String::new());
    lines.push("=== shisa-agent.service ===".into());
    match output("journalctl", USER_JOURNAL, language) {
        Ok(log) => lines.push(log),
        Err(error) => lines.push(format!(
            "{} ({error})",
            t("shisa-agent 日志缺失", "shisa-agent logs missing")
        )),
    }
    lines.push(String::new());
    lines.push(
        t(
            "=== 最近启动记录（本地时间） ===",
            "=== Recent launch decisions (local time) ===",
        )
        .into(),
    );
    lines.extend(launch_lines(
        doctor::connect()
            .and_then(|manager| manager.recent_launches())
            .map(|(rows, _, _, _)| rows)
            .map_err(|error| shown(error, language)),
        language,
    ));
    lines.join("\n")
}

fn launch_lines(result: Result<Vec<LaunchRow>, String>, language: Language) -> Vec<String> {
    let t = |zh, en| text(language, zh, en);
    match result {
        Ok(rows) if rows.is_empty() => {
            vec![
                t(
                    "shisad 本次运行尚无启动记录。",
                    "No launch decisions since shisad started.",
                )
                .into(),
            ]
        }
        Ok(rows) => rows
            .into_iter()
            .map(|(_, timestamp, app, _, outcome, _, _)| {
                let time = local_timestamp(timestamp)
                    .unwrap_or_else(|| t("时间未知", "unknown time").into());
                format!("{time} app={app:?} outcome={outcome}")
            })
            .collect(),
        Err(error) => vec![format!(
            "{} ({error})",
            t(
                "无法读取最近启动记录",
                "Recent launch decisions unavailable"
            )
        )],
    }
}

fn local_timestamp(milliseconds: i64) -> Option<String> {
    if milliseconds == 0 {
        return None;
    }
    let seconds = libc::time_t::try_from(i128::from(milliseconds.div_euclid(1_000))).ok()?;
    let mut time = MaybeUninit::uninit();
    // SAFETY: Both pointers refer to valid storage, and localtime_r
    // initializes time when it returns a non-null pointer.
    let time = unsafe {
        if libc::localtime_r(&seconds, time.as_mut_ptr()).is_null() {
            return None;
        }
        time.assume_init()
    };
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        i64::from(time.tm_year) + 1900,
        time.tm_mon + 1,
        time.tm_mday,
        time.tm_hour,
        time.tm_min,
        time.tm_sec,
        milliseconds.rem_euclid(1_000)
    ))
}

fn finding(
    lines: &mut Vec<String>,
    label: &str,
    value: Result<String, String>,
    language: Language,
) {
    let ok = value.is_ok();
    let value = value
        .unwrap_or_else(|error| format!("{} ({error})", text(language, "无法获取", "unavailable")));
    doctor::line(lines, ok, format!("{label}: {value}"), None, language);
}

fn package_queries(os_release: &str) -> &'static [PackageQuery] {
    let field = |key| {
        os_release
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap_or_default()
            .trim_matches(['"', '\''])
    };
    std::iter::once(field("ID="))
        .chain(field("ID_LIKE=").split_ascii_whitespace())
        .find_map(|id| -> Option<&'static [PackageQuery]> {
            match id {
                "arch" => Some(&[ARCH]),
                "fedora" => Some(&[FEDORA]),
                "debian" => Some(&[DEBIAN]),
                _ => None,
            }
        })
        .unwrap_or(&[ARCH, FEDORA, DEBIAN])
}

fn output(program: &str, args: &[&str], language: Language) -> Result<String, String> {
    let result = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .env("SYSTEMD_COLORS", "0")
        .output()
        .map_err(|error| error.to_string())?;
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    let stdout = stdout.trim_end();
    let stderr = stderr.trim();
    if !result.status.success() {
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(if detail.is_empty() {
            result.status.to_string()
        } else {
            format!("{}: {detail}", result.status)
        });
    }
    if stdout.is_empty() || (program == "journalctl" && stdout == "-- No entries --") {
        return Err(if stderr.is_empty() {
            text(language, "没有记录或输出", "no entries or output").into()
        } else {
            stderr.into()
        });
    }
    Ok(stdout.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_queries_use_distribution_or_try_all_three() {
        assert_eq!(package_queries("ID=cachyos\nID_LIKE=arch\n"), &[ARCH]);
        assert_eq!(
            package_queries("ID=fedora\nID_LIKE=\"fedora\"\n"),
            &[FEDORA]
        );
        assert_eq!(
            package_queries("ID=custom\nID_LIKE=\"linux debian\"\n"),
            &[DEBIAN]
        );
        assert_eq!(package_queries("ID=other\n"), &[ARCH, FEDORA, DEBIAN]);
    }

    #[test]
    fn recent_launches_report_only_time_app_and_outcome_in_order() {
        let row = |timestamp, outcome: &str| {
            (
                999,
                timestamp,
                "org.example.App".into(),
                1000,
                outcome.into(),
                3000,
                4000,
            )
        };
        let rows = vec![
            row(1_123, "granted"),
            row(2_456, "ticket"),
            row(0, "denied"),
        ];
        let lines = launch_lines(Ok(rows), Language::En);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].ends_with(".123 app=\"org.example.App\" outcome=granted"));
        assert!(lines[1].ends_with(".456 app=\"org.example.App\" outcome=ticket"));
        assert_eq!(
            lines[2],
            "unknown time app=\"org.example.App\" outcome=denied"
        );
    }

    #[test]
    fn an_unavailable_launch_history_is_distinct_from_an_empty_one() {
        assert_eq!(
            launch_lines(Ok(Vec::new()), Language::En),
            ["No launch decisions since shisad started."]
        );
        assert_eq!(
            launch_lines(Err("UnknownMethod".into()), Language::ZhCn),
            ["无法读取最近启动记录 (UnknownMethod)"]
        );
    }
}
