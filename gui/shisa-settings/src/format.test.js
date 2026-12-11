import test from "node:test";
import assert from "node:assert/strict";
import {
  ago,
  detail,
  duration,
  formatFaillockBanner,
  formatFaillockRemaining,
  formatLockRefusals,
  iconPixels,
  isPreset,
  isRelockPreset,
  kindText,
  matches,
  outcomeClass,
  reasonText,
  seconds,
} from "./format.js";
import { createTranslator, languageFromTag } from "./i18n.js";

const zh = createTranslator("zh-CN");
const en = createTranslator("en");

test("ago picks the unit that reads best", () => {
  const now = 10_000_000;
  assert.equal(ago(now, now, zh), "刚刚");
  assert.equal(ago(now - 4_000, now, zh), "刚刚");
  assert.equal(ago(now - 5_000, now, zh), "5 秒前");
  assert.equal(ago(now - 59_000, now, zh), "59 秒前");
  assert.equal(ago(now - 60_000, now, zh), "1 分钟前");
  assert.equal(ago(now - 3_540_000, now, zh), "59 分钟前");
  assert.equal(ago(now - 3_600_000, now, zh), "1 小时前");
  assert.equal(ago(now - 7_200_000, now, zh), "2 小时前");
  // A timestamp in the future is not shown as a negative age.
  assert.equal(ago(now + 60_000, now, zh), "刚刚");

  assert.equal(ago(now, now, en), "just now");
  assert.equal(ago(now - 5_000, now, en), "5s ago");
  assert.equal(ago(now - 60_000, now, en), "1 min ago");
  assert.equal(ago(now - 3_600_000, now, en), "1h ago");
});

test("seconds clamps and rounds", () => {
  assert.equal(seconds(-5), 0);
  assert.equal(seconds(499), 0);
  assert.equal(seconds(500), 1);
  assert.equal(seconds(1_499), 1);
  assert.equal(seconds(1_500), 2);
});

test("duration switches unit at 60 and 48 hours", () => {
  assert.equal(duration(0, zh), "0 秒");
  assert.equal(duration(59_000, zh), "59 秒");
  assert.equal(duration(60_000, zh), "1 分钟");
  assert.equal(duration(3_540_000, zh), "59 分钟");
  assert.equal(duration(3_600_000, zh), "1 小时");
  assert.equal(duration(47 * 3_600_000, zh), "47 小时");
  assert.equal(duration(48 * 3_600_000, zh), "2 天");
  assert.equal(duration(72 * 3_600_000, zh), "3 天");

  assert.equal(duration(0, en), "0s");
  assert.equal(duration(60_000, en), "1 min");
  assert.equal(duration(3_600_000, en), "1h");
  assert.equal(duration(48 * 3_600_000, en), "2d");
});

test("launch outcomes name the decision and its reason", () => {
  assert.equal(kindText("granted", zh), "放行");
  assert.equal(reasonText("granted", zh), "认证通过");
  assert.equal(kindText("asked", zh), "等待");
  assert.equal(kindText("revoked", zh), "拒绝");
  assert.equal(reasonText("revoked", zh), "锁定在先");
  assert.equal(outcomeClass("granted"), "ok");
  assert.equal(outcomeClass("denied"), "bad");
  assert.equal(outcomeClass("revoked"), "bad");
  assert.equal(outcomeClass("asked"), "wait");
  // An outcome a newer daemon sends is shown as it came, not swallowed.
  assert.equal(kindText("future-kind", zh), "future-kind");
  assert.equal(reasonText("future-kind", zh), "");
  assert.equal(outcomeClass("future-kind"), "wait");

  assert.equal(kindText("granted", en), "allow");
  assert.equal(reasonText("granted", en), "authenticated");
  assert.equal(kindText("asked", en), "wait");
});

test("preset checks match the picker values", () => {
  assert.ok(isPreset(0));
  assert.ok(isPreset(300));
  assert.ok(isPreset(3600));
  assert.ok(!isPreset(42));
  assert.ok(isRelockPreset(1));
  assert.ok(isRelockPreset(1800));
  assert.ok(!isRelockPreset(2));
});

test("detail names the number behind a decision", () => {
  const now = 10_000_000;
  assert.equal(
    detail({ pid: 7, kind: "asked", at: now - 5_000 }, now, zh),
    "pid 7 · 已等 5 秒",
  );
  assert.equal(
    detail({ pid: 7, kind: "granted", at: 1_000, resolved_at: 4_000 }, now, zh),
    "pid 7 · 认证用时 3 秒",
  );
  // A zero answer time means the box was never answered.
  assert.equal(
    detail({ pid: 7, kind: "denied", at: 1_000, resolved_at: 0 }, now, zh),
    "pid 7",
  );
  // A decision taken without a box has no answering time.
  assert.equal(
    detail({ pid: 7, kind: "ticket", at: 1_000, resolved_at: 4_000 }, now, zh),
    "pid 7",
  );

  assert.equal(
    detail({ pid: 7, kind: "asked", at: now - 5_000 }, now, en),
    "pid 7 · waited 5s",
  );
  assert.equal(
    detail({ pid: 7, kind: "granted", at: 1_000, resolved_at: 4_000 }, now, en),
    "pid 7 · answered in 3s",
  );
});

test("matches searches the name and the id, then the filter", () => {
  const app = {
    id: "org.kde.kwrite",
    name: "Kate",
    protected: true,
    unlocked: true,
  };
  assert.ok(matches(app, "", "all"));
  assert.ok(matches(app, "  kate ", "all"));
  assert.ok(matches(app, "KWRITE", "all"));
  assert.ok(!matches(app, "firefox", "all"));
  assert.ok(matches(app, "", "protected"));
  assert.ok(matches(app, "", "unlocked"));

  const locked = { id: "a", name: "A", protected: true, unlocked: false };
  assert.ok(!matches(locked, "", "unlocked"));

  const free = { id: "b", name: "B", protected: false, unlocked: false };
  assert.ok(!matches(free, "", "protected"));
  assert.ok(!matches(free, "", "unlocked"));
});

test("translations fill parameters and choose the plural form", () => {
  assert.equal(zh("restore.windows", { count: 1 }), "1 个窗口");
  assert.equal(zh("restore.windows", { count: 3 }), "3 个窗口");
  assert.equal(en("restore.windows", { count: 1 }), "1 window");
  assert.equal(en("restore.windows", { count: 3 }), "3 windows");
  assert.equal(
    en("fileChanges.notifications.count", { count: 1 }),
    "Affects 1 app",
  );
  assert.equal(
    en("fileChanges.notifications.count", { count: 3 }),
    "Affects 3 apps",
  );
  assert.equal(
    en("diag.uptime", { duration: "5 min", reloaded: "2 min ago" }),
    "Running for 5 min, last reload 2 min ago.",
  );
  // A missing key is visible instead of silently empty.
  assert.equal(zh("no.such.key"), "no.such.key");
});

test("an icon is requested at the pixels the display draws it", () => {
  // The rows draw at 22 CSS pixels, and a scaled desktop needs more raster
  // than that. A 1.25x display asks for 28 so the shell does not hand back a
  // 16px PNG to stretch.
  assert.equal(iconPixels(1), 22);
  assert.equal(iconPixels(1.25), 28);
  assert.equal(iconPixels(2), 44);
  // An unreadable ratio falls back to the CSS size instead of zero.
  assert.equal(iconPixels(undefined), 22);
});

test("language tags outside Chinese are English", () => {
  assert.equal(languageFromTag("zh-CN"), "zh-CN");
  assert.equal(languageFromTag("zh_TW"), "zh-CN");
  assert.equal(languageFromTag("en"), "en");
  assert.equal(languageFromTag("de-DE"), "en");
  assert.equal(languageFromTag(undefined), "en");
});

test("formatLockRefusals formats both languages, resolves names, and caps at three", () => {
  const apps = new Map([
    ["com.tencent.WeChat", { name: "WeChat" }],
    ["org.telegram.desktop", { name: "Telegram" }],
    ["org.signal.Signal", { name: "Signal" }],
    ["org.mozilla.Thunderbird", { name: "Thunderbird" }],
  ]);
  assert.equal(formatLockRefusals(null, apps, "zh-CN", zh), "");
  assert.equal(
    formatLockRefusals({ generation: 1, count: 0, apps: [] }, apps, "en", en),
    "",
  );
  assert.equal(
    formatLockRefusals(
      {
        generation: 1,
        count: 2,
        apps: ["com.tencent.WeChat", "org.telegram.desktop"],
      },
      apps,
      "zh-CN",
      zh,
    ),
    "上次锁定后有 2 次被拒绝的访问：WeChat、Telegram",
  );
  assert.equal(
    formatLockRefusals(
      {
        generation: 1,
        count: 1,
        apps: ["com.tencent.WeChat"],
      },
      apps,
      "en",
      en,
    ),
    "1 refused attempt since last lock: WeChat",
  );
  assert.equal(
    formatLockRefusals(
      {
        generation: 1,
        count: 5,
        apps: [
          "com.tencent.WeChat",
          "org.telegram.desktop",
          "org.signal.Signal",
          "org.mozilla.Thunderbird",
        ],
      },
      apps,
      "zh-CN",
      zh,
    ),
    "上次锁定后有 5 次被拒绝的访问：WeChat、Telegram、Signal 等 1 个应用",
  );
  assert.equal(
    formatLockRefusals(
      {
        generation: 1,
        count: 5,
        apps: [
          "com.tencent.WeChat",
          "org.telegram.desktop",
          "org.signal.Signal",
          "org.mozilla.Thunderbird",
        ],
      },
      apps,
      "en",
      en,
    ),
    "5 refused attempts since last lock: WeChat, Telegram, Signal and 1 more",
  );
  // Unknown app ids fall back to their id, and an empty list omits the colon.
  assert.equal(
    formatLockRefusals(
      { generation: 1, count: 2, apps: ["custom.app"] },
      apps,
      "en",
      en,
    ),
    "2 refused attempts since last lock: custom.app",
  );
  assert.equal(
    formatLockRefusals({ generation: 1, count: 2, apps: [] }, apps, "zh-CN", zh),
    "上次锁定后有 2 次被拒绝的访问",
  );
});

test("formatFaillockRemaining and formatFaillockBanner cover timed, manual, and unknown states", () => {
  assert.equal(formatFaillockRemaining(-1, zh), "需手动解除");
  assert.equal(formatFaillockRemaining(-1, en), "until manually reset");
  assert.equal(formatFaillockRemaining(125, zh), "约 3 分钟后自动解除");
  assert.equal(formatFaillockRemaining(60, en), "about 1 minute remaining");
  assert.equal(formatFaillockRemaining(45, en), "about 45 seconds remaining");

  assert.equal(formatFaillockBanner(null, "shisa-lock", en), "");
  assert.equal(
    formatFaillockBanner({ known: false, locked: true, failures: 3, deny: 3, remainingSeconds: 300 }, "shisa-lock", en),
    "",
  );
  assert.equal(
    formatFaillockBanner({ known: true, locked: false, failures: 2, deny: 3, remainingSeconds: 0 }, "shisa-lock", zh),
    "",
  );
  const banner = formatFaillockBanner(
    { known: true, locked: true, failures: 3, deny: 3, remainingSeconds: 420 },
    "shisa-lock",
    en,
  );
  assert.ok(banner.includes("3/3"));
  assert.ok(banner.includes("7 minutes"));
  assert.ok(banner.includes("sudo faillock --user shisa-lock --reset"));
});
