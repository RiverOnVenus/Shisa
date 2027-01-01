//! Pure formatting, filtering, and reconciliation rules shared by the settings
//! and restore views.

use crate::i18n::{t, t_args};
use crate::state::{
    AppEntry, FaillockStatus, InstalledApp, LaunchEntry, LockRefusalSummary, OutcomeClass,
    SidebarFilter,
};
use shisa_core::dbus::{AppStatus, InstalledAppRow};
use shisa_core::i18n::Language;
use std::collections::{HashMap, HashSet};

const GRACE_PRESETS: &[(u64, &str)] = &[
    (0, "grace.every"),
    (300, "grace.5m"),
    (1800, "grace.30m"),
    (3600, "grace.1h"),
];

const RELOCK_PRESETS: &[(u64, &str)] = &[
    (0, "relock.off"),
    (1, "relock.now"),
    (60, "relock.1m"),
    (300, "relock.5m"),
    (1800, "relock.30m"),
];

pub const ICON_CSS_PX: f32 = 22.0;

pub fn grace_presets(lang: Language) -> Vec<(u64, String)> {
    GRACE_PRESETS
        .iter()
        .map(|&(secs, key)| (secs, t(lang, key)))
        .collect()
}

pub fn relock_presets(lang: Language) -> Vec<(u64, String)> {
    RELOCK_PRESETS
        .iter()
        .map(|&(secs, key)| (secs, t(lang, key)))
        .collect()
}

pub fn is_preset(value: u64) -> bool {
    GRACE_PRESETS.iter().any(|&(secs, _)| secs == value)
}

pub fn is_relock_preset(value: u64) -> bool {
    RELOCK_PRESETS.iter().any(|&(secs, _)| secs == value)
}

fn kind_entry(kind: &str) -> Option<(OutcomeClass, &'static str, &'static str)> {
    Some(match kind {
        "granted" => (OutcomeClass::Ok, "outcome.allow", "outcome.granted"),
        "ticket" => (OutcomeClass::Ok, "outcome.allow", "outcome.ticket"),
        "instance" => (OutcomeClass::Ok, "outcome.allow", "outcome.instance"),
        "autostart" => (OutcomeClass::Ok, "outcome.allow", "outcome.autostart"),
        "selfexec" => (OutcomeClass::Ok, "outcome.allow", "outcome.selfexec"),
        "asked" => (OutcomeClass::Wait, "outcome.wait", "outcome.asked"),
        "timeout" | "cancelled" => (OutcomeClass::Bad, "outcome.refuse", "outcome.timeout"),
        "failed" => (OutcomeClass::Bad, "outcome.refuse", "outcome.failed"),
        "denied" => (OutcomeClass::Bad, "outcome.refuse", "outcome.denied"),
        "revoked" => (OutcomeClass::Bad, "outcome.refuse", "outcome.revoked"),
        _ => return None,
    })
}

pub fn kind_text(kind: &str, lang: Language) -> String {
    match kind_entry(kind) {
        Some((_, word_key, _)) => t(lang, word_key),
        None => kind.to_owned(),
    }
}

pub fn reason_text(kind: &str, lang: Language) -> String {
    match kind_entry(kind) {
        Some((_, _, reason_key)) => t(lang, reason_key),
        None => String::new(),
    }
}

pub fn outcome_class(kind: &str) -> OutcomeClass {
    kind_entry(kind).map_or(OutcomeClass::Wait, |(class, _, _)| class)
}

pub fn seconds(ms: i64) -> u64 {
    if ms <= 0 {
        return 0;
    }
    ((ms as f64) / 1000.0).round().max(0.0) as u64
}

pub fn ago(at: i64, now: i64, lang: Language) -> String {
    let s = seconds(now.saturating_sub(at));
    if s < 5 {
        return t(lang, "ago.justNow");
    }
    if s < 60 {
        let count = s.to_string();
        return t_args(lang, "ago.seconds", &[("count", &count)]);
    }
    let m = ((s as f64) / 60.0).round() as u64;
    if m < 60 {
        let count = m.to_string();
        return t_args(lang, "ago.minutes", &[("count", &count)]);
    }
    let h = ((m as f64) / 60.0).round() as u64;
    let count = h.to_string();
    t_args(lang, "ago.hours", &[("count", &count)])
}

pub fn duration(ms: i64, lang: Language) -> String {
    let s = seconds(ms);
    if s < 60 {
        let count = s.to_string();
        return t_args(lang, "duration.seconds", &[("count", &count)]);
    }
    let m = ((s as f64) / 60.0).round() as u64;
    if m < 60 {
        let count = m.to_string();
        return t_args(lang, "duration.minutes", &[("count", &count)]);
    }
    let h = ((m as f64) / 60.0).round() as u64;
    if h < 48 {
        let count = h.to_string();
        t_args(lang, "duration.hours", &[("count", &count)])
    } else {
        let d = ((h as f64) / 24.0).round() as u64;
        let count = d.to_string();
        t_args(lang, "duration.days", &[("count", &count)])
    }
}

pub fn detail(row: &LaunchEntry, now: i64, lang: Language) -> String {
    let mut parts = vec![format!("pid {}", row.pid)];
    if row.kind == "asked" {
        let count = seconds(now.saturating_sub(row.at)).to_string();
        parts.push(t_args(lang, "detail.waiting", &[("count", &count)]));
    } else if row.resolved_at > 0
        && row.at > 0
        && matches!(
            row.kind.as_str(),
            "granted" | "denied" | "timeout" | "cancelled" | "failed"
        )
    {
        let count = seconds(row.resolved_at.saturating_sub(row.at)).to_string();
        parts.push(t_args(lang, "detail.authenticated", &[("count", &count)]));
    }
    parts.join(" · ")
}

pub fn matches(app: &AppEntry, query: &str, filter: SidebarFilter) -> bool {
    let needle = query.trim().to_lowercase();
    if !needle.is_empty()
        && !app.name.to_lowercase().contains(&needle)
        && !app.id.to_lowercase().contains(&needle)
    {
        return false;
    }
    match filter {
        SidebarFilter::All => true,
        SidebarFilter::Protected => app.protected,
        SidebarFilter::Unlocked => app.protected && app.unlocked,
    }
}

pub fn icon_pixels(scale_factor: f32) -> u32 {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    (ICON_CSS_PX * scale).ceil() as u32
}

pub fn format_lock_refusals(
    refusals: Option<&LockRefusalSummary>,
    apps: Option<&HashMap<String, InstalledApp>>,
    lang: Language,
) -> String {
    let Some(refusals) = refusals else {
        return String::new();
    };
    if refusals.count == 0 {
        return String::new();
    }
    let count_str = refusals.count.to_string();
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for id in &refusals.apps {
        let resolved = apps
            .and_then(|map| map.get(id))
            .map(|app| app.name.as_str())
            .filter(|name| !name.is_empty())
            .unwrap_or(id.as_str());
        if !resolved.is_empty() && seen.insert(resolved.to_owned()) {
            names.push(resolved.to_owned());
        }
    }
    if names.is_empty() {
        return t_args(lang, "restore.refusals.noApps", &[("count", &count_str)]);
    }
    let sep = match lang {
        Language::ZhCn => "、",
        Language::En => ", ",
    };
    let shown = names[..names.len().min(3)].join(sep);
    let remaining = names.len().saturating_sub(3);
    let app_list = if remaining > 0 {
        let rem_str = remaining.to_string();
        t_args(
            lang,
            "restore.refusals.more",
            &[("apps", &shown), ("count", &rem_str)],
        )
    } else {
        shown
    };
    t_args(
        lang,
        "restore.refusals",
        &[("count", &count_str), ("apps", &app_list)],
    )
}

pub fn format_faillock_remaining(remaining_seconds: i64, lang: Language) -> String {
    if remaining_seconds < 0 {
        return t(lang, "faillock.remaining.manual");
    }
    if remaining_seconds >= 60 {
        let minutes = ((remaining_seconds as f64) / 60.0).ceil() as i64;
        let count = minutes.to_string();
        return t_args(lang, "faillock.remaining.minutes", &[("count", &count)]);
    }
    let secs = remaining_seconds.max(1);
    let count = secs.to_string();
    t_args(lang, "faillock.remaining.seconds", &[("count", &count)])
}

pub fn format_faillock_retry(remaining_seconds: i64, lang: Language) -> String {
    if remaining_seconds < 0 {
        return t(lang, "faillock.retry.manual");
    }
    if remaining_seconds >= 60 {
        let minutes = ((remaining_seconds as f64) / 60.0).ceil() as i64;
        let count = minutes.to_string();
        return t_args(lang, "faillock.retry.minutes", &[("count", &count)]);
    }
    let secs = remaining_seconds.max(1);
    let count = secs.to_string();
    t_args(lang, "faillock.retry.seconds", &[("count", &count)])
}

pub fn format_faillock_banner(
    faillock: Option<&FaillockStatus>,
    admin_user: &str,
    lang: Language,
) -> String {
    let Some(faillock) = faillock else {
        return String::new();
    };
    if !faillock.known || !faillock.locked {
        return String::new();
    }
    let remaining = format_faillock_remaining(faillock.remaining_seconds, lang);
    let cmd = format!("sudo faillock --user {admin_user} --reset");
    if faillock.failures > 0 && faillock.deny > 0 {
        let failures = faillock.failures.to_string();
        let deny = faillock.deny.to_string();
        return t_args(
            lang,
            "faillock.banner.counts",
            &[
                ("failures", &failures),
                ("deny", &deny),
                ("remaining", &remaining),
                ("cmd", &cmd),
            ],
        );
    }
    t_args(
        lang,
        "faillock.banner.generic",
        &[("remaining", &remaining), ("cmd", &cmd)],
    )
}

/// Reconciles `rows` with the daemon's `list_apps` reply in place.
/// Returns any protected rows not present in `rows`, which signals that a full
/// list reload is needed to include desktop-less protected apps.
pub fn apply_protection(rows: &mut [AppEntry], protected_list: &[AppStatus]) -> Vec<AppStatus> {
    let mut by_id: HashMap<&str, &AppStatus> = HashMap::with_capacity(protected_list.len());
    for entry in protected_list {
        by_id.insert(entry.id.as_str(), entry);
    }
    for row in rows.iter_mut() {
        if let Some(entry) = by_id.remove(row.id.as_str()) {
            row.protected = true;
            row.unlocked = entry.unlocked;
            row.paths = entry.configured_paths.clone();
            row.effective = entry.effective_paths.clone();
        } else {
            row.protected = false;
            row.unlocked = false;
            row.paths.clear();
            row.effective.clear();
        }
    }
    protected_list
        .iter()
        .filter(|entry| by_id.contains_key(entry.id.as_str()))
        .cloned()
        .collect()
}

pub fn merge_apps(installed: Vec<InstalledAppRow>, protected: &[AppStatus]) -> Vec<AppEntry> {
    let mut rows: Vec<AppEntry> = installed
        .into_iter()
        .map(|app| AppEntry {
            name: if app.name.is_empty() {
                app.id.clone()
            } else {
                app.name
            },
            id: app.id,
            icon: app.icon,
            protected: false,
            unlocked: false,
            paths: Vec::new(),
            effective: Vec::new(),
        })
        .collect();
    let missing = apply_protection(&mut rows, protected);
    for app in missing {
        rows.push(AppEntry {
            name: app.id.clone(),
            id: app.id,
            icon: String::new(),
            protected: true,
            unlocked: app.unlocked,
            paths: app.configured_paths,
            effective: app.effective_paths,
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::language_from_tag;
    use crate::state::OutcomeClass;

    #[test]
    fn ago_picks_the_unit_that_reads_best() {
        let now = 1_700_000_000_000i64;
        assert_eq!(ago(now, now, Language::ZhCn), "刚刚");
        assert_eq!(ago(now - 4_000, now, Language::En), "just now");
        assert_eq!(ago(now - 12_000, now, Language::ZhCn), "12 秒前");
        assert_eq!(ago(now - 12_000, now, Language::En), "12s ago");
        assert_eq!(ago(now - 5 * 60_000, now, Language::ZhCn), "5 分钟前");
        assert_eq!(ago(now - 5 * 60_000, now, Language::En), "5 min ago");
        assert_eq!(ago(now - 3 * 3_600_000, now, Language::ZhCn), "3 小时前");
        assert_eq!(ago(now - 3 * 3_600_000, now, Language::En), "3h ago");
    }

    #[test]
    fn seconds_clamps_and_rounds() {
        assert_eq!(seconds(-500), 0);
        assert_eq!(seconds(0), 0);
        assert_eq!(seconds(1499), 1);
        assert_eq!(seconds(1500), 2);
    }

    #[test]
    fn duration_switches_unit_at_60_and_48_hours() {
        assert_eq!(duration(30_000, Language::En), "30s");
        assert_eq!(duration(120_000, Language::En), "2 min");
        assert_eq!(duration(3 * 3_600_000, Language::En), "3h");
        assert_eq!(duration(47 * 3_600_000, Language::En), "47h");
        assert_eq!(duration(48 * 3_600_000, Language::En), "2d");
        assert_eq!(duration(48 * 3_600_000, Language::ZhCn), "2 天");
    }

    #[test]
    fn launch_outcomes_name_the_decision_and_its_reason() {
        assert_eq!(outcome_class("granted"), OutcomeClass::Ok);
        assert_eq!(outcome_class("asked"), OutcomeClass::Wait);
        assert_eq!(outcome_class("denied"), OutcomeClass::Bad);
        assert_eq!(outcome_class("cancelled"), OutcomeClass::Bad);
        assert_eq!(kind_text("ticket", Language::En), "allow");
        assert_eq!(reason_text("ticket", Language::En), "authorized");
        assert_eq!(reason_text("cancelled", Language::ZhCn), "超时");
    }

    #[test]
    fn preset_checks_match_the_picker_values() {
        assert!(is_preset(0));
        assert!(is_preset(300));
        assert!(is_preset(1800));
        assert!(is_preset(3600));
        assert!(!is_preset(600));
        assert!(is_relock_preset(0));
        assert!(is_relock_preset(1));
        assert!(is_relock_preset(60));
        assert!(is_relock_preset(300));
        assert!(is_relock_preset(1800));
        assert!(!is_relock_preset(120));
    }

    #[test]
    fn detail_names_the_number_behind_a_decision() {
        let now = 10_000i64;
        let asked = LaunchEntry {
            id: 1,
            at: 7_000,
            app: "app".into(),
            pid: 42,
            kind: "asked".into(),
            until: 0,
            resolved_at: 0,
        };
        assert_eq!(detail(&asked, now, Language::En), "pid 42 · waited 3s");
        let granted = LaunchEntry {
            kind: "granted".into(),
            resolved_at: 9_000,
            ..asked.clone()
        };
        assert_eq!(
            detail(&granted, now, Language::En),
            "pid 42 · answered in 2s"
        );
        let ticket = LaunchEntry {
            kind: "ticket".into(),
            resolved_at: 9_000,
            ..asked
        };
        assert_eq!(detail(&ticket, now, Language::En), "pid 42");
    }

    #[test]
    fn matches_searches_the_name_and_the_id_then_the_filter() {
        let app = AppEntry {
            id: "org.kde.kwrite".into(),
            name: "KWrite".into(),
            icon: String::new(),
            protected: true,
            unlocked: false,
            paths: Vec::new(),
            effective: Vec::new(),
        };
        assert!(matches(&app, "kwr", SidebarFilter::All));
        assert!(matches(&app, "org.kde", SidebarFilter::Protected));
        assert!(!matches(&app, "org.kde", SidebarFilter::Unlocked));
        assert!(!matches(&app, "firefox", SidebarFilter::All));
    }

    #[test]
    fn translations_fill_parameters_and_choose_the_plural_form() {
        assert_eq!(
            t_args(Language::En, "restore.windows", &[("count", "1")]),
            "1 window"
        );
        assert_eq!(
            t_args(Language::En, "restore.windows", &[("count", "3")]),
            "3 windows"
        );
        assert_eq!(
            t_args(Language::ZhCn, "restore.windows", &[("count", "3")]),
            "3 个窗口"
        );
        assert_eq!(language_from_tag("zh-CN"), Language::ZhCn);
        assert_eq!(language_from_tag("fr-FR"), Language::En);
    }

    #[test]
    fn icon_is_requested_at_the_pixels_the_display_draws_it() {
        assert_eq!(icon_pixels(1.0), 22);
        assert_eq!(icon_pixels(1.25), 28);
        assert_eq!(icon_pixels(2.0), 44);
        assert_eq!(icon_pixels(0.0), 22);
    }

    #[test]
    fn format_lock_refusals_handles_both_languages_and_caps_at_three() {
        let mut apps = HashMap::new();
        apps.insert(
            "a".into(),
            InstalledApp {
                name: "Alpha".into(),
                icon: String::new(),
            },
        );
        apps.insert(
            "b".into(),
            InstalledApp {
                name: "Beta".into(),
                icon: String::new(),
            },
        );
        apps.insert(
            "c".into(),
            InstalledApp {
                name: "Gamma".into(),
                icon: String::new(),
            },
        );
        apps.insert(
            "d".into(),
            InstalledApp {
                name: "Delta".into(),
                icon: String::new(),
            },
        );
        let summary = LockRefusalSummary {
            generation: 1,
            count: 5,
            apps: vec!["a".into(), "b".into(), "a".into(), "c".into(), "d".into()],
        };
        assert_eq!(
            format_lock_refusals(Some(&summary), Some(&apps), Language::En),
            "5 refused attempts since last lock: Alpha, Beta, Gamma and 1 more"
        );
        assert_eq!(
            format_lock_refusals(Some(&summary), Some(&apps), Language::ZhCn),
            "上次锁定后有 5 次被拒绝的访问：Alpha、Beta、Gamma 等 1 个应用"
        );
    }

    #[test]
    fn format_faillock_helpers_cover_timed_manual_and_unknown_states() {
        assert_eq!(
            format_faillock_remaining(-1, Language::En),
            "until manually reset"
        );
        assert_eq!(
            format_faillock_remaining(61, Language::En),
            "about 2 minutes remaining"
        );
        assert_eq!(
            format_faillock_remaining(15, Language::ZhCn),
            "约 15 秒后自动解除"
        );
        let unknown = FaillockStatus {
            known: false,
            locked: true,
            failures: 3,
            deny: 3,
            remaining_seconds: 120,
        };
        assert_eq!(
            format_faillock_banner(Some(&unknown), "shisa-lock", Language::En),
            ""
        );
        let locked = FaillockStatus {
            known: true,
            ..unknown
        };
        assert!(
            format_faillock_banner(Some(&locked), "shisa-lock", Language::En)
                .contains("sudo faillock --user shisa-lock --reset")
        );
    }

    #[test]
    fn merge_apps_and_apply_protection_keep_desktop_less_protected_apps() {
        let installed = vec![InstalledAppRow {
            id: "org.kde.kwrite".into(),
            name: "KWrite".into(),
            icon: "kwrite".into(),
        }];
        let protected = vec![
            AppStatus {
                id: "org.kde.kwrite".into(),
                unlocked: true,
                configured_paths: vec!["/usr/bin/kwrite".into()],
                effective_paths: vec!["/usr/bin/kwrite".into()],
            },
            AppStatus {
                id: "custom.app".into(),
                unlocked: false,
                configured_paths: vec!["/opt/custom".into()],
                effective_paths: vec!["/opt/custom".into()],
            },
        ];
        let mut rows = merge_apps(installed, &protected);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].protected && rows[0].unlocked);
        assert_eq!(rows[1].id, "custom.app");
        assert!(rows[1].protected && !rows[1].unlocked);

        let missing = apply_protection(
            &mut rows,
            &[AppStatus {
                id: "another.app".into(),
                unlocked: false,
                configured_paths: vec!["/opt/another".into()],
                effective_paths: vec![],
            }],
        );
        assert!(!rows[0].protected);
        assert!(!rows[1].protected);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].id, "another.app");
    }
}
