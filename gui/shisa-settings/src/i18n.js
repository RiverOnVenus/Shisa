// Interface text for the settings and restore windows.
//
// The dictionaries are plain data so `npm test` can cover the rules in
// format.js without a browser. `createTranslator` returns a `t(key, params)`
// function. A template may contain `{name}` placeholders, and a value with a
// `|` offers singular and plural forms chosen by the `count` parameter.

export const languages = [
  ["zh-CN", "简体中文"],
  ["en", "English"],
];

const zh = {
  "app.title": "Shisa 设置",
  "restore.title": "恢复窗口",

  "common.seconds": "秒",
  "common.add": "添加",
  "common.remove": "移除",
  "common.close": "关闭",
  "common.helpFor": "关于{label}的说明",

  "filters.all": "全部",
  "filters.protected": "受保护",
  "filters.unlocked": "已认证",
  "sidebar.search": "搜索应用",
  "sidebar.group": "应用",
  "sidebar.empty.match": "没有匹配的应用",
  "sidebar.empty.none": "没有可显示的应用",
  "sidebar.empty.clear": "清除筛选",
  "sidebar.general": "通用",
  "daemon.online": "应用锁在运行",
  "daemon.offline": "应用锁没有响应",
  "agent.online": "会话代理在运行",
  "agent.offline": "会话代理没有运行",
  "agent.hint.on": "托盘和窗口隐藏由 shisa-agent 提供，窗口隐藏需要 KWin。",
  "agent.hint.off":
    "shisa-agent 没有运行，托盘和窗口隐藏都不可用。运行 systemctl --user start shisa-agent.service。",
  "health.ok": "运行正常",
  "health.daemonOff": "应用锁无响应",
  "health.agentOff": "会话代理未运行",
  "health.bothOff": "应用锁和会话代理都未运行",
  "health.password": "应用锁密码未设置",
  "health.faillock": "应用锁账号已被锁定",
  "health.version": "shisad 版本不一致",
  "health.hint.password": "设置应用锁密码：sudo passwd shisa-lock",
  "health.hint.faillock":
    "应用锁账号已被 pam_faillock 锁定，运行 sudo faillock --user shisa-lock --reset 解除。",
  "health.hint.version":
    "shisad 与设置程序版本不一致，重启 shisad 和 shisa-agent 后再打开设置。",
  "dot.unlocked": "已认证，有效期内启动和恢复不再询问",
  "dot.locked": "需认证，启动和恢复需要应用锁密码",

  "crumb.settings": "设置",
  "crumb.apps": "应用",
  "crumb.general": "通用",
  "crumb.activity": "最近启动",
  "top.search": "查找设置",
  "top.lockAll": "锁定受保护应用",
  "top.lockAllNone": "没有受保护的应用",
  "top.lockAllHint": "锁定所有受保护的应用。设置窗口会关闭，以结束本次授权。",
  "top.minimize": "最小化",
  "top.close": "关闭",

  "busy.auth": "等待认证…",
  "busy.lock": "正在上锁…",

  "password.name": "还没设置应用锁密码",
  "password.sub":
    "受保护的应用要输入应用锁密码，这个密码还没设，现在所有认证都会失败。请管理员在终端运行",
  "password.after": "，完成后点「重新检查」。",
  "password.recheck": "重新检查",
  "password.ready": "应用锁密码已设置。",
  "password.missing": "应用锁密码仍未设置。",
  "faillock.name": "应用锁账号已被 pam_faillock 锁定",
  "faillock.sub.counts":
    "连续 {failures}/{deny} 次认证失败、取消或超时触发了系统锁定（{remaining}）。锁定期间即使输入正确密码也会失败。在终端运行",
  "faillock.sub.generic":
    "认证失败、取消或超时触发了系统锁定（{remaining}）。锁定期间即使输入正确密码也会失败。在终端运行",
  "faillock.after": " 可立即解除，完成后点「重新检查」。",
  "faillock.recheck": "重新检查",
  "faillock.cleared": "pam_faillock 锁定已解除。",
  "faillock.stillLocked": "应用锁账号仍处于 pam_faillock 锁定状态。",
  "faillock.unknown": "无法确认 pam_faillock 状态，请稍后重试。",
  "faillock.remaining.manual": "需手动解除",
  "faillock.remaining.minutes": "约 {count} 分钟后自动解除",
  "faillock.remaining.seconds": "约 {count} 秒后自动解除",
  "faillock.banner.counts":
    "应用锁账号 shisa-lock 已被 pam_faillock 锁定（{failures}/{deny} 次失败，{remaining}），即使密码正确也会失败。运行 {cmd} 解除。",
  "faillock.banner.generic":
    "应用锁账号 shisa-lock 已被 pam_faillock 锁定（{remaining}），即使密码正确也会失败。运行 {cmd} 解除。",
  "version.name": "shisad 与设置程序设计版本不一致",
  "version.sub":
    "shisad {daemon}，设置程序 {app}。升级后请运行 sudo systemctl restart shisad.service，并运行 systemctl --user restart shisa-agent.service。",

  "general.grace.name": "默认免密时长",
  "general.clear.name": "锁屏时收回认证",
  "general.clear.note": "开启后，锁屏也会隐藏受保护窗口。",
  "general.clipboard.name": "锁定时清理剪贴板",
  "general.clipboard.note":
    "点「锁定受保护应用」时清空当前剪贴板和 Klipper 历史，避免借用者直接粘贴。仅在 Plasma 的 Klipper 运行时生效。",
  "general.timeout.name": "认证超时",
  "general.timeout.note":
    "超时会拒绝启动。Arch 默认连续 3 次认证失败（可含取消与超时）会暂停应用锁约 10 分钟，不影响登录。使用 pam_faillock 时可运行",
  "general.timeout.after": "。",
  "general.timeout.unit": "秒 · 5 到 85",
  "general.custom": "自定义",
  "general.language.name": "语言",
  "fileChanges.title": "文件改动",
  "fileChanges.help": "撤销会关闭相关功能，并恢复仍由 Shisa 管理的设置。",
  "fileChanges.notifications.name": "隐藏通知",
  "fileChanges.notifications.count": "涉及 {count} 个应用",
  "fileChanges.notifications.effects":
    "关闭所有应用的通知隐藏和静音，并恢复仍由 Shisa 管理的通知设置。",
  "fileChanges.action": "撤销改动",
  "fileChanges.empty": "没有需要撤销的改动。",
  "fileChanges.conflict": "上次撤销中断后文件又发生了变化。当前文件已保留。",
  "fileChanges.restored": "已撤销 Shisa 的改动。",
  "fileChanges.error": "未能完成撤销。请稍后重试。",
  "fileChanges.confirmTitle": "撤销改动？",
  "fileChanges.cancel": "取消",
  "fileChanges.confirm": "确认撤销",

  "diag.view": "查看最近启动",
  "diag.title": "诊断",
  "diag.uptime": "已运行 {duration}，最近一次重新加载{reloaded}。",
  "diag.reloaded.at": "在 {ago}",
  "diag.reloaded.never": "还没发生",
  "diag.apps.name": "受保护的应用",
  "diag.apps.sub": "{apps} 个应用，{marked} 条路径已加上监视标记。",
  "diag.last.failed": "有路径没标记上，{ago}",
  "diag.configFailed.sub":
    "上一次配置没有读出或解析（{ago}），仍在用旧的保护策略。",
  "diag.config": "配置文件",
  "diag.faillock.name": "pam_faillock 状态",
  "diag.faillock.locked":
    "已锁定（{remaining}），运行 sudo faillock --user shisa-lock --reset 解除。",
  "diag.unavailable": "当前守护进程不提供诊断信息，装上新版 shisad 后可用。",
  "settings.empty.match": "没有匹配的设置",
  "settings.empty.clear": "清除搜索",
  "settings.loading": "正在读取设置…",

  "activity.title": "最近启动",
  "activity.all": "全部",
  "activity.denied": "只看拒绝",
  "activity.summary":
    "本次运行 {requests} 次启动，{allowed} 次放行，{denied} 次拒绝。记录只保存在 shisad 的内存里，重启后清空。",
  "activity.note.old": "当前守护进程不提供活动记录，装上新版 shisad 后可用。",
  "activity.note.offline": "应用锁没有响应，等它恢复后这一页会自动更新。",
  "activity.empty.none":
    "还没有启动记录。打开一个受保护的应用，它的裁决会出现在这里。",
  "activity.empty.denied": "没有拒绝的记录。",
  "activity.open": "打开这个应用的页面",

  "app.state.unlocked": "已认证",
  "app.state.locked": "需认证",
  "app.lockNow": "收回认证",
  "app.unlockNow": "现在认证",
  "app.failure": "最近一次启动失败",
  "app.protect.name": "启动时要求认证",
  "app.protect.nopath": "没有可拦截的启动入口，无法开启保护。",
  "app.inactive.count": "{count} 条保护路径未生效，启动拦截不完整。",
  "app.grace.name": "免密时长",
  "app.relock.name": "失焦后隐藏",
  "app.relock.help": "窗口失焦后隐藏，应用认证仍然保留。",
  "app.relock.warn": "免密时长内可直接恢复。借出前请先锁定受保护应用。",
  "app.relock.note": "可从恢复面板或应用自己的托盘图标恢复窗口。",
  "app.relock.authOnly": "免密时长为「每次认证」时，恢复窗口需要重新认证。",
  "app.notifications.name": "隐藏通知",
  "app.notifications.mode.off": "不隐藏",
  "app.notifications.mode.withWindows": "随窗口",
  "app.notifications.mode.always": "始终",
  "app.notifications.recognized": "Plasma 已识别",
  "app.notifications.unconfirmed": "尚未确认可匹配，通知可能无法隐藏",
  "app.notifications.help": "控制 Plasma 匹配到此应用的通知弹窗、通知历史和任务栏角标。",
  "app.notifications.note.withWindows":
    "只在窗口被隐藏时隐藏，窗口恢复后通知会重新出现。",
  "app.notifications.note.always":
    "窗口可见时也隐藏，通知不会弹出、不会进入历史，也不显示角标。",
  "app.notifications.warn": "勿扰模式下，新通知仍会进入通知历史。",
  "app.advanced": "高级设置与保护范围",
  "app.customRelock": "自定义失焦时长",
  "app.autostart.name": "自启动",
  "app.autostart.sub": "放行后，登录 30 秒内的自启动免认证。",
  "app.autostart.warn":
    "单元名同账号可以伪造，只在你信任自己登录后的前 30 秒时使用。",
  "app.autostart.prompt": "要求认证",
  "app.autostart.allow": "放行",
  "app.path.inactive":
    "未生效，当前没有被监视。检查文件是否存在，或者它是不是 shell、解释器。",
  "app.path.keep":
    "至少保留一条保护路径。要放开这个应用，请关掉上面的保护开关。",
  "app.path.none": "还没有路径。",
  "app.path.placeholder": "/usr/bin/程序 或 /opt/游戏/启动器",
  "app.coverage.name": "保护范围",
  "app.paths.name": "启动入口",
  "app.paths.noneEffective": "当前没有路径在生效。",
  "app.windows.note":
    "锁定受保护应用时会隐藏窗口并收回认证。同账号的程序可以绕过窗口隐藏。",
  "app.coverage.empty": "没有从 desktop 文件解析到可保护的入口。",
  "app.none": "选择左侧的应用",
  "app.addPath.absolute": "保护路径要写绝对路径，例如 /usr/bin/程序。",

  "toast.locked": "{app} 的认证已收回",
  "toast.authorized": "{app} 已认证",

  "restore.windows": "{count} 个窗口",
  "restore.ticketed": "点击恢复，不需要密码 · {count} 个窗口",
  "restore.auth": "点击恢复，需要应用锁密码 · {count} 个窗口",
  "restore.loading": "正在查找窗口…",
  "restore.empty": "没有隐藏的窗口",
  "restore.empty.sub": "这里只列出受保护的应用。窗口在锁屏或失焦隐藏后出现。",
  "restore.empty.none": "还没有受保护的应用。",
  "restore.agentMissing": "会话代理没有运行",
  "restore.agentMissing.sub":
    "托盘和窗口隐藏都不可用。在终端运行 systemctl --user start shisa-agent.service，然后重试。",
  "restore.retry": "重试",
  "restore.openSettings": "打开设置",
  "restore.settings": "设置",
  "restore.lockAll": "立即锁定",
  "restore.lockAllHint": "只锁定受保护的应用，未受保护的应用不受影响。",
  "restore.restored": "已恢复，窗口马上回来。",
  "restore.waiting": "正在恢复…",
  "restore.refusals": "上次锁定后有 {count} 次被拒绝的访问：{apps}",
  "restore.refusals.noApps": "上次锁定后有 {count} 次被拒绝的访问",
  "restore.refusals.more": "{apps} 等 {count} 个应用",
  "restore.error.read": "无法读取隐藏窗口。",
  "restore.error.restore": "无法恢复窗口，请重试。",
  "restore.error.lock": "无法上锁，请重试。",
  "restore.error.settings": "无法打开设置。",

  "grace.every": "每次认证",
  "grace.5m": "5 分钟",
  "grace.30m": "30 分钟",
  "grace.1h": "1 小时",
  "relock.off": "关闭",
  "relock.now": "立即",
  "relock.1m": "1 分钟",
  "relock.5m": "5 分钟",
  "relock.30m": "30 分钟",

  "outcome.granted": "认证通过",
  "outcome.ticket": "已认证",
  "outcome.instance": "已在运行",
  "outcome.autostart": "自启动",
  "outcome.selfexec": "子进程",
  "outcome.asked": "认证中",
  "outcome.timeout": "超时",
  "outcome.failed": "出错",
  "outcome.denied": "未通过",
  "outcome.revoked": "锁定在先",
  "outcome.allow": "放行",
  "outcome.wait": "等待",
  "outcome.refuse": "拒绝",

  "ago.justNow": "刚刚",
  "ago.seconds": "{count} 秒前",
  "ago.minutes": "{count} 分钟前",
  "ago.hours": "{count} 小时前",
  "duration.seconds": "{count} 秒",
  "duration.minutes": "{count} 分钟",
  "duration.hours": "{count} 小时",
  "duration.days": "{count} 天",
  "detail.waiting": "已等 {count} 秒",
  "detail.authenticated": "认证用时 {count} 秒",
};

const en = {
  "app.title": "Shisa Settings",
  "restore.title": "Restore windows",

  "common.seconds": "seconds",
  "common.add": "Add",
  "common.remove": "Remove",
  "common.close": "Close",
  "common.helpFor": "More information about {label}",

  "filters.all": "All",
  "filters.protected": "Protected",
  "filters.unlocked": "Authorized",
  "sidebar.search": "Search apps",
  "sidebar.group": "Apps",
  "sidebar.empty.match": "No matching apps",
  "sidebar.empty.none": "No apps to show",
  "sidebar.empty.clear": "Clear filters",
  "sidebar.general": "General",
  "daemon.online": "App lock is running",
  "daemon.offline": "App lock is not responding",
  "agent.online": "Session agent is running",
  "agent.offline": "Session agent is not running",
  "agent.hint.on":
    "shisa-agent provides the tray and window hiding, which needs KWin.",
  "agent.hint.off":
    "shisa-agent is not running, so the tray and window hiding are unavailable. Run systemctl --user start shisa-agent.service.",
  "health.ok": "Running normally",
  "health.daemonOff": "App lock is not responding",
  "health.agentOff": "Session agent is not running",
  "health.bothOff": "Both services are down",
  "health.password": "App-lock password is not set",
  "health.faillock": "App-lock account is locked",
  "health.version": "shisad version differs",
  "health.hint.password":
    "Set the app-lock password: translate passwd shisa-lock",
  "health.hint.faillock":
    "The app-lock account is locked by pam_faillock. Run sudo faillock --user shisa-lock --reset to clear it.",
  "health.hint.version":
    "shisad and the settings app differ. Restart shisad and shisa-agent, then reopen settings.",
  "dot.unlocked": "Authorized. Launches and restores do not ask while valid.",
  "dot.locked": "Authentication required for launches and restores.",

  "crumb.settings": "Settings",
  "crumb.apps": "Apps",
  "crumb.general": "General",
  "crumb.activity": "Recent launches",
  "top.search": "Search settings",
  "top.lockAll": "Lock protected apps",
  "top.lockAllNone": "No protected apps",
  "top.lockAllHint":
    "Locks every protected app. This window closes to end the current authorization.",
  "top.minimize": "Minimize",
  "top.close": "Close",

  "busy.auth": "Waiting for authentication…",
  "busy.lock": "Locking…",

  "password.name": "The app-lock password is not set",
  "password.sub":
    "Protected apps ask for the app-lock password, which has not been set, so every authentication will fail. Ask an administrator to run",
  "password.after": " in a terminal, then choose Check again.",
  "password.recheck": "Check again",
  "password.ready": "The app-lock password is set.",
  "password.missing": "The app-lock password is still not set.",
  "faillock.name": "The app-lock account is locked by pam_faillock",
  "faillock.sub.counts":
    "Locked after {failures}/{deny} authentication failures, cancellations, or timeouts ({remaining}). Even the correct password will fail until it clears. Run",
  "faillock.sub.generic":
    "Locked after repeated authentication failures, cancellations, or timeouts ({remaining}). Even the correct password will fail until it clears. Run",
  "faillock.after": " in a terminal to clear it now, then choose Check again.",
  "faillock.recheck": "Check again",
  "faillock.cleared": "The pam_faillock lockout has cleared.",
  "faillock.stillLocked": "The app-lock account is still locked by pam_faillock.",
  "faillock.unknown": "Could not verify pam_faillock status. Try again later.",
  "faillock.remaining.manual": "until manually reset",
  "faillock.remaining.minutes":
    "about {count} minute remaining|about {count} minutes remaining",
  "faillock.remaining.seconds":
    "about {count} second remaining|about {count} seconds remaining",
  "faillock.banner.counts":
    "shisa-lock is locked by pam_faillock ({failures}/{deny} failures, {remaining}), so even the correct password will fail. Run {cmd} to clear it.",
  "faillock.banner.generic":
    "shisa-lock is locked by pam_faillock ({remaining}), so even the correct password will fail. Run {cmd} to clear it.",
  "version.name": "shisad and the settings app have different versions",
  "version.sub":
    "shisad {daemon}, settings {app}. After an upgrade, run sudo systemctl restart shisad.service and systemctl --user restart shisa-agent.service.",

  "general.grace.name": "Default grace period",
  "general.clear.name": "Revoke authorization on screen lock",
  "general.clear.note":
    "Screen lock also hides protected windows when enabled.",
  "general.clipboard.name": "Clear clipboard on lock",
  "general.clipboard.note":
    "Lock protected apps clears the current clipboard and Klipper history, so whoever borrows the desktop cannot paste them. Applies when Plasma's Klipper is running.",
  "general.timeout.name": "Authentication timeout",
  "general.timeout.note":
    "A timeout refuses the launch. On Arch, the default is a 10-minute app-lock pause after three failures, which can include cancellations and timeouts. Login is unaffected. With pam_faillock, clear the pause by running",
  "general.timeout.after": ".",
  "general.timeout.unit": "seconds · 5 to 85",
  "general.custom": "Custom",
  "general.language.name": "Language",
  "fileChanges.title": "File changes",
  "fileChanges.help":
    "Undo turns off the affected features and restores settings still managed by Shisa.",
  "fileChanges.notifications.name": "Notification hiding",
  "fileChanges.notifications.count": "Affects {count} app|Affects {count} apps",
  "fileChanges.notifications.effects":
    "Turns off notification hiding and muting for all apps and restores the notification settings still managed by Shisa.",
  "fileChanges.action": "Undo changes",
  "fileChanges.empty": "There are no changes to undo.",
  "fileChanges.conflict":
    "The file changed after an interrupted restore. The current file was kept.",
  "fileChanges.restored": "Shisa's changes have been undone.",
  "fileChanges.error": "Could not finish undoing the changes. Try again later.",
  "fileChanges.confirmTitle": "Undo changes?",
  "fileChanges.cancel": "Cancel",
  "fileChanges.confirm": "Undo",

  "diag.view": "View recent launches",
  "diag.title": "Diagnostics",
  "diag.uptime": "Running for {duration}, last reload {reloaded}.",
  "diag.reloaded.at": "{ago}",
  "diag.reloaded.never": "has not happened",
  "diag.apps.name": "Protected apps",
  "diag.apps.sub":
    "{apps} {appWord}, {marked} {pathWord} marked for monitoring.",
  "diag.last.failed": "Some paths could not be marked, {ago}",
  "diag.configFailed.sub":
    "The last configuration could not be read or parsed, {ago}. The previous policy is still in effect.",
  "diag.config": "Configuration file",
  "diag.faillock.name": "pam_faillock status",
  "diag.faillock.locked":
    "Locked ({remaining}). Clear with: sudo faillock --user shisa-lock --reset",
  "diag.unavailable":
    "This daemon does not provide diagnostics. Install a newer shisad to see them.",
  "settings.empty.match": "No matching settings",
  "settings.empty.clear": "Clear search",
  "settings.loading": "Reading settings…",

  "activity.title": "Recent launches",
  "activity.all": "All",
  "activity.denied": "Refusals only",
  "activity.summary":
    "This run: {requests} {launchWord}, {allowed} allowed, {denied} refused. Records live only in shisad's memory and are cleared by a restart.",
  "activity.note.old":
    "This daemon does not provide launch records. Install a newer shisad to see them.",
  "activity.note.offline":
    "The app lock is not responding. This page updates automatically when it returns.",
  "activity.empty.none":
    "No launches yet. Open a protected app and its decision appears here.",
  "activity.empty.denied": "No refusals.",
  "activity.open": "Open this app's page",

  "app.state.unlocked": "Authorized",
  "app.state.locked": "Authentication required",
  "app.lockNow": "Revoke",
  "app.unlockNow": "Authenticate now",
  "app.failure": "Last launch failed",
  "app.protect.name": "Require authentication before launch",
  "app.protect.nopath":
    "No launch entry can be gated, so protection cannot be turned on.",
  "app.inactive.count":
    "{count} protected path does not take effect, so launch gating is incomplete.|{count} protected paths do not take effect, so launch gating is incomplete.",
  "app.grace.name": "Grace period",
  "app.relock.name": "Hide when focus is lost",
  "app.relock.help":
    "Hides the window when it loses focus and keeps the app authorization.",
  "app.relock.warn":
    "Restore without a password during the grace period. Lock protected apps before lending your desktop.",
  "app.relock.note":
    "Restore from the restore panel or the app’s own tray icon.",
  "app.relock.authOnly":
    "With an Every time grace period, restoring the window asks for authentication.",
  "app.notifications.name": "Notification hiding",
  "app.notifications.mode.off": "Off",
  "app.notifications.mode.withWindows": "With windows",
  "app.notifications.mode.always": "Always",
  "app.notifications.recognized": "Recognized by Plasma",
  "app.notifications.unconfirmed": "Matching unconfirmed. Notifications may remain visible.",
  "app.notifications.help":
    "Controls popups, history entries and taskbar badges for notifications Plasma matches to this app.",
  "app.notifications.note.withWindows":
    "Hidden only while the windows are hidden. They reappear when the windows are restored.",
  "app.notifications.note.always":
    "Hidden even while the windows are visible. No popup, no history entry and no badge.",
  "app.notifications.warn":
    "Notifications that arrive during Do Not Disturb still appear in the history.",
  "app.advanced": "Advanced settings and coverage",
  "app.customRelock": "Custom focus-loss delay",
  "app.autostart.name": "Autostart",
  "app.autostart.sub":
    "A launch from the autostart unit within 30 seconds of login is allowed without a prompt.",
  "app.autostart.warn":
    "The unit name can be forged by the same account. Use this only if you trust the first 30 seconds after your login.",
  "app.autostart.prompt": "Ask for authentication",
  "app.autostart.allow": "Allow",
  "app.path.inactive":
    "Inactive and not monitored. Check that the file exists and is not a shell or interpreter.",
  "app.path.keep":
    "Keep at least one protected path. To release this app, turn off protection above.",
  "app.path.none": "No paths yet.",
  "app.path.placeholder": "/usr/bin/program or /opt/game/launcher",
  "app.coverage.name": "Protection coverage",
  "app.paths.name": "Launch paths",
  "app.paths.noneEffective": "No path is in effect right now.",
  "app.windows.note":
    "Lock protected apps hides windows and revokes authorization. Programs under the same account can bypass window hiding.",
  "app.coverage.empty":
    "No protectable entry was resolved from the desktop file.",
  "app.none": "Select an app on the left",
  "app.addPath.absolute":
    "Protected paths must be absolute, for example /usr/bin/program.",

  "toast.locked": "Revoked authorization for {app}",
  "toast.authorized": "{app} is authorized",

  "restore.windows": "{count} window|{count} windows",
  "restore.ticketed":
    "Click to restore without a password · {count} window|Click to restore without a password · {count} windows",
  "restore.auth":
    "Click to restore, asks for the app-lock password · {count} window|Click to restore, asks for the app-lock password · {count} windows",
  "restore.loading": "Looking for windows…",
  "restore.empty": "No hidden windows",
  "restore.empty.sub":
    "Only protected apps appear here. Their windows show up after a lock or a focus-loss hide.",
  "restore.empty.none": "No apps are protected yet.",
  "restore.agentMissing": "The session agent is not running",
  "restore.agentMissing.sub":
    "The tray and window hiding are unavailable. Run systemctl --user start shisa-agent.service in a terminal, then retry.",
  "restore.retry": "Retry",
  "restore.openSettings": "Open settings",
  "restore.settings": "Settings",
  "restore.lockAll": "Lock now",
  "restore.lockAllHint":
    "Only protected apps are locked. Unprotected apps are unaffected.",
  "restore.restored": "Restored. The window is coming back.",
  "restore.waiting": "Restoring…",
  "restore.refusals":
    "{count} refused attempt since last lock: {apps}|{count} refused attempts since last lock: {apps}",
  "restore.refusals.noApps":
    "{count} refused attempt since last lock|{count} refused attempts since last lock",
  "restore.refusals.more": "{apps} and {count} more",
  "restore.error.read": "Could not read hidden windows.",
  "restore.error.restore": "Could not restore the window. Try again.",
  "restore.error.lock": "Could not lock. Try again.",
  "restore.error.settings": "Could not open settings.",

  "grace.every": "Every time",
  "grace.5m": "5 minutes",
  "grace.30m": "30 minutes",
  "grace.1h": "1 hour",
  "relock.off": "Off",
  "relock.now": "Immediately",
  "relock.1m": "1 minute",
  "relock.5m": "5 minutes",
  "relock.30m": "30 minutes",

  "outcome.granted": "authenticated",
  "outcome.ticket": "authorized",
  "outcome.instance": "already running",
  "outcome.autostart": "autostart",
  "outcome.selfexec": "child process",
  "outcome.asked": "authenticating",
  "outcome.timeout": "timed out",
  "outcome.failed": "failed",
  "outcome.denied": "not authorized",
  "outcome.revoked": "locked first",
  "outcome.allow": "allow",
  "outcome.wait": "wait",
  "outcome.refuse": "deny",

  "ago.justNow": "just now",
  "ago.seconds": "{count}s ago",
  "ago.minutes": "{count} min ago",
  "ago.hours": "{count}h ago",
  "duration.seconds": "{count}s",
  "duration.minutes": "{count} min",
  "duration.hours": "{count}h",
  "duration.days": "{count}d",
  "detail.waiting": "waited {count}s",
  "detail.authenticated": "answered in {count}s",
};

export const messages = { "zh-CN": zh, en };

// Tags the frontend receives from the shell. Anything else is English.
export function languageFromTag(tag) {
  return String(tag ?? "")
    .toLowerCase()
    .startsWith("zh")
    ? "zh-CN"
    : "en";
}

export function createTranslator(language) {
  const dict = messages[language] ?? messages.en;
  return (key, values = {}) => {
    let template = dict[key] ?? messages["zh-CN"][key] ?? key;
    if (template.includes("|") && "count" in values) {
      const forms = template.split("|");
      template =
        Number(values.count) === 1 ? forms[0] : forms[forms.length - 1];
    }
    return template.replace(/\{(\w+)\}/g, (_, name) =>
      name in values ? String(values[name]) : `{${name}}`,
    );
  };
}

// The word for a count, for the few sentences that name two counts.
export function plural(language, count, one, other) {
  return language === "en" && Number(count) === 1 ? one : other;
}
