//! Interface text for the settings and restore windows.
//!
//! Mirrors the original `i18n.js` dictionaries and formatting rules while
//! sharing [`shisa_core::i18n::Language`] with the daemon, agent, and CLI.

use shisa_core::i18n::Language;

pub const LANGUAGES: &[(Language, &str)] =
    &[(Language::ZhCn, "简体中文"), (Language::En, "English")];

pub fn language_from_tag(tag: &str) -> Language {
    let lower = tag.trim().to_ascii_lowercase();
    if lower.starts_with("zh") {
        Language::ZhCn
    } else {
        Language::En
    }
}

pub fn plural<'a>(language: Language, count: u64, one: &'a str, other: &'a str) -> &'a str {
    if language == Language::En && count == 1 {
        one
    } else {
        other
    }
}

pub fn tr(language: Language, key: &str) -> &'static str {
    let raw = match language {
        Language::ZhCn => lookup_zh(key),
        Language::En => lookup_en(key).or_else(|| lookup_zh(key)),
    };
    raw.unwrap_or("")
}

pub fn t(language: Language, key: &str) -> String {
    let template = match language {
        Language::ZhCn => lookup_zh(key),
        Language::En => lookup_en(key).or_else(|| lookup_zh(key)),
    };
    match template {
        Some(text) => text.to_owned(),
        None => key.to_owned(),
    }
}

pub fn t_args(language: Language, key: &str, args: &[(&str, &str)]) -> String {
    let mut template = t(language, key);
    if template.contains('|')
        && let Some((_, count_str)) = args.iter().find(|(name, _)| *name == "count")
    {
        let forms: Vec<&str> = template.split('|').collect();
        let chosen = if count_str.trim().parse::<i64>().ok() == Some(1) {
            forms.first().copied().unwrap_or("")
        } else {
            forms.last().copied().unwrap_or("")
        };
        template = chosen.to_owned();
    }
    let mut out = String::with_capacity(template.len());
    let mut rest = template.as_str();
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find('}') {
            let name = &after_open[..close];
            if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                if let Some((_, value)) = args.iter().find(|(k, _)| *k == name) {
                    out.push_str(value);
                } else {
                    out.push('{');
                    out.push_str(name);
                    out.push('}');
                }
                rest = &after_open[close + 1..];
                continue;
            }
        }
        out.push('{');
        rest = after_open;
    }
    out.push_str(rest);
    out
}

fn lookup_zh(key: &str) -> Option<&'static str> {
    Some(match key {
        "app.title" => "Shisa 设置",
        "restore.title" => "恢复窗口",

        "common.seconds" => "秒",
        "common.add" => "添加",
        "common.remove" => "移除",
        "common.close" => "关闭",
        "common.retry" => "重试",
        "common.helpFor" => "关于{label}的说明",

        "filters.all" => "全部",
        "filters.protected" => "受保护",
        "filters.unlocked" => "已认证",
        "sidebar.search" => "搜索应用",
        "sidebar.apps" => "应用",
        "sidebar.empty.match" => "没有匹配的应用",
        "sidebar.empty.none" => "没有可显示的应用",
        "sidebar.empty.protected" => "还没有受保护的应用",
        "sidebar.empty.choose" => "选择应用",
        "sidebar.empty.clear" => "清除筛选",
        "sidebar.general" => "通用",
        "sidebar.extensions" => "扩展",
        "daemon.online" => "应用锁在运行",
        "daemon.offline" => "应用锁没有响应",
        "agent.online" => "会话代理在运行",
        "agent.offline" => "会话代理没有运行",
        "agent.hint.on" => "托盘和窗口隐藏由 shisa-agent 提供，窗口隐藏需要 KWin。",
        "agent.hint.off" => {
            "shisa-agent 没有运行，托盘和窗口隐藏都不可用。运行 systemctl --user start shisa-agent.service。"
        }
        "health.ok" => "运行正常",
        "health.daemonOff" => "应用锁无响应",
        "health.agentOff" => "会话代理未运行",
        "health.bothOff" => "应用锁和会话代理都未运行",
        "health.password" => "应用锁密码未设置",
        "health.faillock" => "应用锁已暂时锁定",
        "health.version" => "shisad 版本不一致",
        "health.folders" => "无法读取文件夹状态",
        "health.folderUnavailable" => "部分受保护文件夹不可用",
        "health.hint.password" => "设置应用锁密码：sudo passwd shisa-lock",
        "health.hint.faillock" => {
            "应用锁账号已被 pam_faillock 锁定，运行 sudo faillock --user shisa-lock --reset 解除。"
        }
        "health.hint.version" => {
            "shisad 与设置程序版本不一致，重启 shisad 和 shisa-agent 后再打开设置。"
        }
        "dot.unlocked" => "已认证，有效期内启动和恢复不再询问",
        "dot.locked" => "需认证，启动和恢复需要应用锁密码",

        "crumb.settings" => "设置",
        "crumb.apps" => "应用",
        "crumb.general" => "通用",
        "crumb.extensions" => "扩展",
        "crumb.activity" => "最近启动",
        "top.search" => "查找设置",
        "top.lockAll" => "全部锁定",
        "top.lockAllNone" => "没有受保护的应用或文件夹",
        "top.lockAllHint" => "锁定受保护的应用和文件夹。设置窗口会关闭，以结束本次授权。",
        "folder.title" => "文件夹保护",
        "folder.note" => {
            "仅限制原路径访问，文件未加密。已打开的文件和缓存预览仍可能可见，部分沙盒应用仍可访问。"
        }
        "folder.add" => "添加并锁定…",
        "folder.loading" => "正在读取文件夹状态",
        "folder.retryRead" => "重试",
        "folder.lock" => "锁定",
        "folder.unlock" => "解锁",
        "folder.locked" => "已锁定",
        "folder.unlocked" => "已解锁",
        "folder.unavailable" => "路径不可用或目录已更换",
        "folder.retry" => "重试锁定",
        "folder.remove" => "取消保护",
        "folder.selectError" => "无法读取所选文件夹。",
        "folder.readError" => "无法读取文件夹状态，请检查文件夹服务和 shisad 版本。",
        "recent.title" => "停用最近文件记录",
        "recent.note" => "停止记录最近打开的文件和位置，已有记录保留。",
        "top.minimize" => "最小化",
        "top.close" => "关闭",

        "busy.saving" => "正在保存…",
        "busy.auth" => "正在认证…",
        "busy.lock" => "正在锁定…",

        "password.name" => "还没设置应用锁密码",
        "password.sub" => "未设置前所有认证都会失败。在终端运行",
        "password.after" => "，完成后点击「重新检查」。",
        "password.recheck" => "重新检查",
        "password.ready" => "应用锁密码已设置。",
        "password.missing" => "应用锁密码仍未设置。",
        "faillock.name" => "应用锁已暂时锁定",
        "faillock.retry.manual" => "需要管理员手动解除。锁定期间输入正确密码也会失败。",
        "faillock.retry.minutes" => "约 {count} 分钟后可重试。锁定期间输入正确密码也会失败。",
        "faillock.retry.seconds" => "约 {count} 秒后可重试。锁定期间输入正确密码也会失败。",
        "faillock.details.show" => "查看修复命令",
        "faillock.details.hide" => "收起修复命令",
        "faillock.details.counts" => {
            "账号 {user} 连续 {failures}/{deny} 次认证失败（含取消或超时），已触发 pam_faillock 锁定。运行以下命令可立即解除，完成后点击「重新检查」："
        }
        "faillock.details.generic" => {
            "账号 {user} 多次认证失败（含取消或超时），已触发 pam_faillock 锁定。运行以下命令可立即解除，完成后点击「重新检查」："
        }
        "faillock.recheck" => "重新检查",
        "faillock.cleared" => "应用锁暂时锁定已解除。",
        "faillock.stillLocked" => "应用锁仍处于暂时锁定状态。",
        "faillock.unknown" => "无法确认应用锁锁定状态，请稍后重试。",
        "faillock.remaining.manual" => "需手动解除",
        "faillock.remaining.minutes" => "约 {count} 分钟后自动解除",
        "faillock.remaining.seconds" => "约 {count} 秒后自动解除",
        "faillock.banner.counts" => {
            "应用锁已暂时锁定（{failures}/{deny} 次失败，{remaining}）。锁定期间输入正确密码也会失败。如需立即解除，请运行 {cmd}。"
        }
        "faillock.banner.generic" => {
            "应用锁已暂时锁定（{remaining}）。锁定期间输入正确密码也会失败。如需立即解除，请运行 {cmd}。"
        }
        "version.name" => "shisad 与设置程序版本不一致",
        "version.sub" => {
            "shisad {daemon}，设置程序 {app}。升级后请运行 sudo systemctl restart shisad.service，并运行 systemctl --user restart shisa-agent.service。"
        }

        "general.grace.name" => "默认免密时长",
        "general.unlockAll.name" => "认证一次解锁全部应用",
        "general.unlockAll.note" => {
            "通过任一受保护应用的认证后，同时为其余非「每次认证」的受保护应用授予免密凭证。已隐藏窗口保持隐藏，不包含受保护文件夹。"
        }
        "general.section.auth" => "认证策略",
        "extensions.section.privacy" => "隐私清理",
        "general.clear.name" => "锁屏时收回认证",
        "general.clear.note" => "同时隐藏受保护窗口并锁定已登记的文件夹。",
        "general.clipboard.name" => "锁定时清理剪贴板",
        "general.clipboard.note" => {
            "全局锁定时清空剪贴板与 Klipper 历史（需运行 Plasma Klipper）。"
        }
        "general.timeout.name" => "认证超时",
        "general.timeout.note" => {
            "超时会阻止启动，并计为一次失败。多次失败会暂时锁定应用锁，不影响系统登录。"
        }
        "general.timeout.unit" => "秒 · 5 到 85",
        "general.custom" => "自定义",
        "general.language.name" => "语言",
        "fileChanges.title" => "文件改动",
        "fileChanges.summary.apps" => "{count} 个应用",
        "fileChanges.summary.settings" => "{count} 处设置",
        "fileChanges.notifications.name" => "隐藏通知",
        "fileChanges.notifications.count" => "涉及 {count} 个应用",
        "fileChanges.recent.name" => "最近文件记录",
        "fileChanges.recent.count" => "涉及 {count} 处设置",
        "fileChanges.recent.none" => "无待撤销改动",
        "fileChanges.recent.gsettings" => {
            "GSettings org.gnome.desktop.privacy remember-recent-files"
        }
        "fileChanges.effects" => {
            "关闭所有应用的通知隐藏，取消停用最近文件记录，并恢复仍由 Shisa 管理的配置字段。"
        }
        "fileChanges.action" => "撤销改动",
        "fileChanges.restored" => "已撤销 Shisa 的改动。",
        "fileChanges.error" => "未能完成撤销。请稍后重试。",
        "fileChanges.confirmTitle" => "撤销改动？",
        "fileChanges.cancel" => "取消",
        "fileChanges.confirm" => "确认撤销",

        "diag.view" => "查看最近启动",
        "diag.title" => "诊断",
        "diag.uptime" => "已运行 {duration}，最近一次重新加载{reloaded}。",
        "diag.reloaded.at" => "在 {ago}",
        "diag.reloaded.never" => "还没发生",
        "diag.apps.name" => "受保护的应用",
        "diag.apps.sub" => "{apps} 个应用，{marked} 条路径已加上监视标记。",
        "diag.last.failed" => "有路径没标记上，{ago}",
        "diag.configFailed.sub" => "上一次配置没有读出或解析（{ago}），仍在用旧的保护策略。",
        "diag.config" => "配置文件",
        "diag.faillock.name" => "pam_faillock 状态",
        "diag.faillock.locked" => "已锁定（{remaining}）",
        "diag.unavailable" => "当前 shisad 版本不提供诊断信息，升级后可用。",
        "settings.empty.match" => "没有匹配的设置",
        "settings.empty.clear" => "清除搜索",
        "settings.loading" => "正在读取设置…",

        "activity.all" => "全部",
        "activity.denied" => "只看拒绝",
        "activity.summary" => {
            "本次运行 {requests} 次启动（{allowed} 放行，{denied} 拒绝），重启后清空。"
        }
        "activity.note.old" => "当前 shisad 版本不提供启动记录，升级后可用。",
        "activity.note.offline" => "应用锁没有响应，等它恢复后这一页会自动更新。",
        "activity.empty.none" => "暂无启动记录，打开受保护应用后将显示在此。",
        "activity.empty.denied" => "没有拒绝的记录。",
        "activity.open" => "打开这个应用的页面",

        "app.state.unlocked" => "已认证",
        "app.state.locked" => "需认证",
        "app.lockNow" => "收回认证",
        "app.unlockNow" => "现在认证",
        "app.failure" => "最近一次启动失败",
        "app.protect.name" => "启动时要求认证",
        "app.section.policy" => "保护策略",
        "app.protect.nopath" => "没有可拦截的启动入口，无法开启保护。",
        "app.inactive.count" => "{count} 条保护路径未生效，启动拦截不完整。",
        "app.grace.name" => "免密时长",
        "app.relock.name" => "失焦后隐藏",
        "app.relock.help" => "窗口隐藏后，免密期内仍可直接恢复。",
        "app.relock.warn" => "借出设备前请先锁定受保护应用。",
        "app.relock.authOnly" => "窗口隐藏后，由于当前为「每次认证」，恢复时仍需输入密码。",
        "app.notifications.name" => "隐藏通知",
        "app.notifications.mode.off" => "不隐藏",
        "app.notifications.mode.withWindows" => "随窗口",
        "app.notifications.mode.always" => "始终",
        "app.notifications.unconfirmed" => "尚未确认可匹配，通知可能无法隐藏",
        "app.notifications.help" => "隐藏 Plasma 匹配到此应用的通知弹窗、通知历史和任务栏角标。",
        "app.notifications.note.withWindows" => "仅在窗口隐藏期间生效，恢复后重新显示。",
        "app.notifications.note.always" => "窗口可见时也持续隐藏。",
        "app.notifications.warn" => "勿扰模式下，新通知仍会进入通知历史。",
        "app.advanced" => "高级设置与保护范围",
        "app.id.name" => "应用 ID",
        "app.customRelock" => "自定义失焦时长",
        "app.autostart.name" => "自启动",
        "app.autostart.warn" => "同账号进程可伪造单元名，仅在信任该时段时开启。",
        "app.autostart.prompt" => "要求认证",
        "app.autostart.allow" => "登录后 30 秒内免密",
        "onboarding.noProtected.title" => "还没有受保护的应用",
        "onboarding.noProtected.sub" => "从左侧选择应用并开启「启动时要求认证」。",
        "onboarding.noProtected.action" => "选择应用",
        "app.path.inactive" => {
            "未生效，当前没有被监视。检查文件是否存在，或者它是不是 shell、解释器。"
        }
        "app.path.keep" => "至少保留一条保护路径。要放开这个应用，请关掉上面的保护开关。",
        "app.path.none" => "还没有路径。",
        "app.path.placeholder" => "/usr/bin/程序 或 /opt/游戏/启动器",
        "app.coverage.name" => "保护范围",
        "app.paths.name" => "启动入口",
        "app.paths.noneEffective" => "当前没有路径在生效。",
        "app.coverage.empty" => "没有从 desktop 文件解析到可保护的入口。",
        "app.none" => "选择左侧的应用",
        "app.addPath.absolute" => "保护路径要写绝对路径，例如 /usr/bin/程序。",

        "toast.locked" => "{app} 的认证已收回",
        "toast.authorized" => "{app} 已认证",

        "restore.windows" => "{count} 个窗口",
        "restore.ticketed" => "免密 · {count} 个窗口",
        "restore.auth" => "需密码 · {count} 个窗口",
        "restore.loading" => "正在查找窗口…",
        "restore.empty" => "没有隐藏的窗口",
        "restore.empty.sub" => "锁屏或失焦隐藏的受保护窗口会显示在此。",
        "restore.empty.none" => "还没有受保护的应用。",
        "restore.agentMissing" => "会话代理没有运行",
        "restore.agentMissing.sub" => {
            "托盘和窗口隐藏都不可用。在终端运行 systemctl --user start shisa-agent.service，然后重试。"
        }
        "restore.retry" => "重试",
        "restore.openSettings" => "打开设置",
        "restore.settings" => "设置",
        "restore.lockAll" => "全部锁定",
        "restore.restored" => "已恢复",
        "restore.waiting" => "正在恢复…",
        "restore.refusals" => "上次锁定后有 {count} 次被拒绝的访问：{apps}",
        "restore.refusals.noApps" => "上次锁定后有 {count} 次被拒绝的访问",
        "restore.refusals.more" => "{apps} 等 {count} 个应用",
        "restore.error.read" => "无法读取隐藏窗口。",
        "restore.error.restore" => "无法恢复窗口，请重试。",
        "restore.error.lock" => "无法锁定，请重试。",
        "restore.error.settings" => "无法打开设置。",

        "grace.every" => "每次认证",
        "grace.5m" => "5 分钟",
        "grace.30m" => "30 分钟",
        "grace.1h" => "1 小时",
        "grace.untilLock" => "直到锁定",
        "relock.off" => "关闭",
        "relock.now" => "立即",
        "relock.1m" => "1 分钟",
        "relock.5m" => "5 分钟",
        "relock.30m" => "30 分钟",

        "outcome.granted" => "认证通过",
        "outcome.ticket" => "已认证",
        "outcome.instance" => "已在运行",
        "outcome.autostart" => "自启动",
        "outcome.selfexec" => "子进程",
        "outcome.asked" => "认证中",
        "outcome.timeout" => "超时",
        "outcome.failed" => "出错",
        "outcome.denied" => "未通过",
        "outcome.revoked" => "锁定在先",
        "outcome.allow" => "放行",
        "outcome.wait" => "等待",
        "outcome.refuse" => "拒绝",

        "ago.justNow" => "刚刚",
        "ago.seconds" => "{count} 秒前",
        "ago.minutes" => "{count} 分钟前",
        "ago.hours" => "{count} 小时前",
        "duration.seconds" => "{count} 秒",
        "duration.minutes" => "{count} 分钟",
        "duration.hours" => "{count} 小时",
        "duration.days" => "{count} 天",
        "detail.waiting" => "已等 {count} 秒",
        "detail.authenticated" => "认证用时 {count} 秒",
        _ => return None,
    })
}

fn lookup_en(key: &str) -> Option<&'static str> {
    Some(match key {
        "app.title" => "Shisa Settings",
        "restore.title" => "Restore windows",

        "common.seconds" => "seconds",
        "common.add" => "Add",
        "common.remove" => "Remove",
        "common.close" => "Close",
        "common.retry" => "Retry",
        "common.helpFor" => "More information about {label}",

        "filters.all" => "All",
        "filters.protected" => "Protected",
        "filters.unlocked" => "Authorized",
        "sidebar.search" => "Search apps",
        "sidebar.apps" => "Apps",
        "sidebar.empty.match" => "No matching apps",
        "sidebar.empty.none" => "No apps to show",
        "sidebar.empty.protected" => "No protected apps yet",
        "sidebar.empty.choose" => "Choose apps",
        "sidebar.empty.clear" => "Clear filters",
        "sidebar.general" => "General",
        "sidebar.extensions" => "Extensions",
        "daemon.online" => "App lock is running",
        "daemon.offline" => "App lock is not responding",
        "agent.online" => "Session agent is running",
        "agent.offline" => "Session agent is not running",
        "agent.hint.on" => "shisa-agent provides the tray and window hiding, which needs KWin.",
        "agent.hint.off" => {
            "shisa-agent is not running, so the tray and window hiding are unavailable. Run systemctl --user start shisa-agent.service."
        }
        "health.ok" => "Running normally",
        "health.daemonOff" => "App lock is not responding",
        "health.agentOff" => "Session agent is not running",
        "health.bothOff" => "Both services are down",
        "health.password" => "App-lock password is not set",
        "health.faillock" => "App lock is temporarily locked",
        "health.version" => "shisad version differs",
        "health.folders" => "Folder status unavailable",
        "health.folderUnavailable" => "Some protected folders are unavailable",
        "health.hint.password" => "Set the app-lock password: sudo passwd shisa-lock",
        "health.hint.faillock" => {
            "The app-lock account is locked by pam_faillock. Run sudo faillock --user shisa-lock --reset to clear it."
        }
        "health.hint.version" => {
            "shisad and the settings app differ. Restart shisad and shisa-agent, then reopen settings."
        }
        "dot.unlocked" => "Authorized. Launches and restores do not ask while valid.",
        "dot.locked" => "Authentication required for launches and restores.",

        "crumb.settings" => "Settings",
        "crumb.apps" => "Apps",
        "crumb.general" => "General",
        "crumb.extensions" => "Extensions",
        "crumb.activity" => "Recent launches",
        "top.search" => "Search settings",
        "top.lockAll" => "Lock all",
        "top.lockAllNone" => "No protected apps or folders",
        "top.lockAllHint" => {
            "Locks protected apps and folders. This window closes to end the current authorization."
        }
        "folder.title" => "Folder protection",
        "folder.note" => {
            "Locks access to the original path without encryption. Open files and cached previews may remain visible, and some sandboxed apps may still have access."
        }
        "folder.add" => "Add and lock…",
        "folder.loading" => "Reading folder status",
        "folder.retryRead" => "Retry",
        "folder.lock" => "Lock",
        "folder.unlock" => "Unlock",
        "folder.locked" => "Locked",
        "folder.unlocked" => "Unlocked",
        "folder.unavailable" => "Path unavailable or folder replaced",
        "folder.retry" => "Retry lock",
        "folder.remove" => "Unprotect",
        "folder.selectError" => "Could not read the selected folder.",
        "folder.readError" => {
            "Could not read folder status. Check the folder service and shisad version."
        }
        "recent.title" => "Disable recent files",
        "recent.note" => {
            "Stop recording recently opened files and locations. Existing records stay."
        }
        "top.minimize" => "Minimize",
        "top.close" => "Close",

        "busy.saving" => "Saving…",
        "busy.auth" => "Authenticating…",
        "busy.lock" => "Locking…",

        "password.name" => "The app-lock password is not set",
        "password.sub" => "All authentications fail until set. Run",
        "password.after" => " in a terminal, then choose Check again.",
        "password.recheck" => "Check again",
        "password.ready" => "The app-lock password is set.",
        "password.missing" => "The app-lock password is still not set.",
        "faillock.name" => "App lock is temporarily locked",
        "faillock.retry.manual" => {
            "An administrator must reset it manually. Even the correct password fails until cleared."
        }
        "faillock.retry.minutes" => {
            "Try again in about {count} minute. Even the correct password fails until cleared.|Try again in about {count} minutes. Even the correct password fails until cleared."
        }
        "faillock.retry.seconds" => {
            "Try again in about {count} second. Even the correct password fails until cleared.|Try again in about {count} seconds. Even the correct password fails until cleared."
        }
        "faillock.details.show" => "Repair details",
        "faillock.details.hide" => "Hide details",
        "faillock.details.counts" => {
            "Account {user} hit {failures}/{deny} failures, cancellations, or timeouts under pam_faillock. Run this command to clear it now, then choose Check again:"
        }
        "faillock.details.generic" => {
            "Account {user} hit repeated failures, cancellations, or timeouts under pam_faillock. Run this command to clear it now, then choose Check again:"
        }
        "faillock.recheck" => "Check again",
        "faillock.cleared" => "The temporary app-lock lockout has cleared.",
        "faillock.stillLocked" => "App lock is still temporarily locked.",
        "faillock.unknown" => "Could not verify lockout status. Try again later.",
        "faillock.remaining.manual" => "until manually reset",
        "faillock.remaining.minutes" => {
            "about {count} minute remaining|about {count} minutes remaining"
        }
        "faillock.remaining.seconds" => {
            "about {count} second remaining|about {count} seconds remaining"
        }
        "faillock.banner.counts" => {
            "App lock is temporarily locked ({failures}/{deny} failures, {remaining}). Even the correct password will fail. Run {cmd} to clear it now."
        }
        "faillock.banner.generic" => {
            "App lock is temporarily locked ({remaining}). Even the correct password will fail. Run {cmd} to clear it now."
        }
        "version.name" => "shisad and the settings app have different versions",
        "version.sub" => {
            "shisad {daemon}, settings {app}. After an upgrade, run sudo systemctl restart shisad.service and systemctl --user restart shisa-agent.service."
        }

        "general.grace.name" => "Default grace period",
        "general.unlockAll.name" => "Unlock all apps on authentication",
        "general.unlockAll.note" => {
            "Authenticating one protected app also grants tickets for other protected apps not set to Every time. Hidden windows stay concealed, and protected folders remain separate."
        }
        "general.section.auth" => "Authentication",
        "extensions.section.privacy" => "Privacy",
        "general.clear.name" => "Revoke authorization on screen lock",
        "general.clear.note" => "Also hide protected windows and lock registered folders.",
        "general.clipboard.name" => "Clear clipboard on lock",
        "general.clipboard.note" => {
            "Clears the clipboard and Klipper history on global lock. Requires Plasma's Klipper."
        }
        "general.timeout.name" => "Authentication timeout",
        "general.timeout.note" => {
            "A timeout blocks the launch and counts as a failure. Repeated failures temporarily lock the app lock without affecting system login."
        }
        "general.timeout.unit" => "seconds · 5 to 85",
        "general.custom" => "Custom",
        "general.language.name" => "Language",
        "fileChanges.title" => "File changes",
        "fileChanges.summary.apps" => "{count} app|{count} apps",
        "fileChanges.summary.settings" => "{count} setting|{count} settings",
        "fileChanges.notifications.name" => "Notification hiding",
        "fileChanges.notifications.count" => "Affects {count} app|Affects {count} apps",
        "fileChanges.recent.name" => "Recent files",
        "fileChanges.recent.count" => "Affects {count} setting|Affects {count} settings",
        "fileChanges.recent.none" => "No pending changes",
        "fileChanges.recent.gsettings" => {
            "GSettings org.gnome.desktop.privacy remember-recent-files"
        }
        "fileChanges.effects" => {
            "Turns off notification hiding, re-enables recent files and locations, and restores configuration fields still managed by Shisa."
        }
        "fileChanges.action" => "Undo changes",
        "fileChanges.restored" => "Shisa's changes have been undone.",
        "fileChanges.error" => "Could not finish undoing the changes. Try again later.",
        "fileChanges.confirmTitle" => "Undo changes?",
        "fileChanges.cancel" => "Cancel",
        "fileChanges.confirm" => "Undo",

        "diag.view" => "View recent launches",
        "diag.title" => "Diagnostics",
        "diag.uptime" => "Running for {duration}, last reload {reloaded}.",
        "diag.reloaded.at" => "{ago}",
        "diag.reloaded.never" => "has not happened",
        "diag.apps.name" => "Protected apps",
        "diag.apps.sub" => "{apps} {appWord}, {marked} {pathWord} marked for monitoring.",
        "diag.last.failed" => "Some paths could not be marked, {ago}",
        "diag.configFailed.sub" => {
            "The last configuration could not be read or parsed, {ago}. The previous policy is still in effect."
        }
        "diag.config" => "Configuration file",
        "diag.faillock.name" => "pam_faillock status",
        "diag.faillock.locked" => "Locked ({remaining})",
        "diag.unavailable" => {
            "This shisad version does not provide diagnostics. Upgrade to view them."
        }
        "settings.empty.match" => "No matching settings",
        "settings.empty.clear" => "Clear search",
        "settings.loading" => "Reading settings…",

        "activity.all" => "All",
        "activity.denied" => "Refusals only",
        "activity.summary" => {
            "This run: {requests} {launchWord} ({allowed} allowed, {denied} refused). Cleared on restart."
        }
        "activity.note.old" => {
            "This shisad version does not provide launch records. Upgrade to view them."
        }
        "activity.note.offline" => {
            "The app lock is not responding. This page updates automatically when it returns."
        }
        "activity.empty.none" => "No launches yet. Open a protected app to see its decision here.",
        "activity.empty.denied" => "No refusals.",
        "activity.open" => "Open this app's page",

        "app.state.unlocked" => "Authorized",
        "app.state.locked" => "Auth required",
        "app.lockNow" => "Revoke",
        "app.unlockNow" => "Authenticate now",
        "app.failure" => "Last launch failed",
        "app.protect.name" => "Require authentication before launch",
        "app.section.policy" => "Protection policy",
        "app.protect.nopath" => "No launch entry can be gated, so protection cannot be turned on.",
        "app.inactive.count" => {
            "{count} protected path does not take effect, so launch gating is incomplete.|{count} protected paths do not take effect, so launch gating is incomplete."
        }
        "app.grace.name" => "Grace period",
        "app.relock.name" => "Hide when focus is lost",
        "app.relock.help" => {
            "Once hidden, windows can still be restored without authentication during the grace period."
        }
        "app.relock.warn" => "Lock protected apps before lending your desktop.",
        "app.relock.authOnly" => {
            "Once hidden, restoring still asks for authentication because Grace period is set to Every time."
        }
        "app.notifications.name" => "Notification hiding",
        "app.notifications.mode.off" => "Off",
        "app.notifications.mode.withWindows" => "With windows",
        "app.notifications.mode.always" => "Always",
        "app.notifications.unconfirmed" => {
            "Matching unconfirmed. Notifications may remain visible."
        }
        "app.notifications.help" => {
            "Hides Plasma popups, history entries, and taskbar badges matched to this app."
        }
        "app.notifications.note.withWindows" => "Applies only while the windows are hidden.",
        "app.notifications.note.always" => "Applies even while the windows are visible.",
        "app.notifications.warn" => {
            "Notifications arriving during Do Not Disturb still appear in history."
        }
        "app.advanced" => "Advanced settings and coverage",
        "app.id.name" => "App ID",
        "app.customRelock" => "Custom focus-loss delay",
        "app.autostart.name" => "Autostart",
        "app.autostart.warn" => {
            "Same-account processes can forge the unit name. Enable only if you trust that window."
        }
        "app.autostart.prompt" => "Require auth",
        "app.autostart.allow" => "Skip for 30s after login",
        "onboarding.noProtected.title" => "No protected apps yet",
        "onboarding.noProtected.sub" => {
            "Select an app on the left and turn on Require authentication before launch."
        }
        "onboarding.noProtected.action" => "Choose apps",
        "app.path.inactive" => {
            "Inactive and not monitored. Check that the file exists and is not a shell or interpreter."
        }
        "app.path.keep" => {
            "Keep at least one protected path. To release this app, turn off protection above."
        }
        "app.path.none" => "No paths yet.",
        "app.path.placeholder" => "/usr/bin/program or /opt/game/launcher",
        "app.coverage.name" => "Protection coverage",
        "app.paths.name" => "Launch paths",
        "app.paths.noneEffective" => "No path is in effect right now.",
        "app.coverage.empty" => "No protectable entry was resolved from the desktop file.",
        "app.none" => "Select an app on the left",
        "app.addPath.absolute" => "Protected paths must be absolute, for example /usr/bin/program.",

        "toast.locked" => "Revoked authorization for {app}",
        "toast.authorized" => "{app} is authorized",

        "restore.windows" => "{count} window|{count} windows",
        "restore.ticketed" => "No password · {count} window|No password · {count} windows",
        "restore.auth" => "Password required · {count} window|Password required · {count} windows",
        "restore.loading" => "Looking for windows…",
        "restore.empty" => "No hidden windows",
        "restore.empty.sub" => "Protected windows hidden on lock or focus loss appear here.",
        "restore.empty.none" => "No apps are protected yet.",
        "restore.agentMissing" => "The session agent is not running",
        "restore.agentMissing.sub" => {
            "The tray and window hiding are unavailable. Run systemctl --user start shisa-agent.service in a terminal, then retry."
        }
        "restore.retry" => "Retry",
        "restore.openSettings" => "Open settings",
        "restore.settings" => "Settings",
        "restore.lockAll" => "Lock all",
        "restore.restored" => "Restored.",
        "restore.waiting" => "Restoring…",
        "restore.refusals" => {
            "{count} refused attempt since last lock: {apps}|{count} refused attempts since last lock: {apps}"
        }
        "restore.refusals.noApps" => {
            "{count} refused attempt since last lock|{count} refused attempts since last lock"
        }
        "restore.refusals.more" => "{apps} and {count} more",
        "restore.error.read" => "Could not read hidden windows.",
        "restore.error.restore" => "Could not restore the window. Try again.",
        "restore.error.lock" => "Could not lock. Try again.",
        "restore.error.settings" => "Could not open settings.",

        "grace.every" => "Every time",
        "grace.5m" => "5 minutes",
        "grace.30m" => "30 minutes",
        "grace.1h" => "1 hour",
        "grace.untilLock" => "Until lock",
        "relock.off" => "Off",
        "relock.now" => "Immediately",
        "relock.1m" => "1 minute",
        "relock.5m" => "5 minutes",
        "relock.30m" => "30 minutes",

        "outcome.granted" => "authenticated",
        "outcome.ticket" => "authorized",
        "outcome.instance" => "already running",
        "outcome.autostart" => "autostart",
        "outcome.selfexec" => "child process",
        "outcome.asked" => "authenticating",
        "outcome.timeout" => "timed out",
        "outcome.failed" => "failed",
        "outcome.denied" => "not authorized",
        "outcome.revoked" => "locked first",
        "outcome.allow" => "allow",
        "outcome.wait" => "wait",
        "outcome.refuse" => "deny",

        "ago.justNow" => "just now",
        "ago.seconds" => "{count}s ago",
        "ago.minutes" => "{count} min ago",
        "ago.hours" => "{count}h ago",
        "duration.seconds" => "{count}s",
        "duration.minutes" => "{count} min",
        "duration.hours" => "{count}h",
        "duration.days" => "{count}d",
        "detail.waiting" => "waited {count}s",
        "detail.authenticated" => "answered in {count}s",
        _ => return None,
    })
}
