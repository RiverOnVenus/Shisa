// The settings window against a fake Tauri shell. format.test.js covers the
// pure rules. These mount the real component and check that it renders what
// the daemon answered, filters it, and switches language.

import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { mount, unmount } from "svelte";

const { calls, languageWrites, state } = vi.hoisted(() => ({
  calls: [],
  languageWrites: [],
  state: {
    agentOnline: true,
    daemonOnline: true,
    diagFails: false,
    faillock: {
      known: true,
      locked: false,
      failures: 0,
      deny: 3,
      remainingSeconds: 0,
    },
    faillockFails: false,
    unlockError: null,
    pendingDiagnostics: null,
    agentReads: [],
    listReads: [],
    configReads: [],
    notificationMode: "off",
    recognizedNotifications: false,
    clipboardOnLock: false,
    notificationStatus: null,
    notificationRestoreError: null,
    schemeRead: null,
    listeners: [],
    diagnostics: [
      "0.1.1",
      1,
      0,
      0,
      1,
      1,
      "/etc/shisa/users/test.toml",
      true,
      0,
    ],
  },
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (command, args) => {
    calls.push([command, args]);
    if (
      !state.daemonOnline &&
      [
        "list_installed",
        "list_apps",
        "app_config",
        "notification_settings",
        "resolve_app",
        "global_config",
        "clipboard_on_lock",
        "recent_launches",
        "diagnostics",
        "faillock_status",
      ].includes(command)
    ) {
      throw "app lock is not responding";
    }
    switch (command) {
      case "list_installed":
        return [
          ["org.kde.kate", "Kate", "kate"],
          ["org.kde.dolphin", "Dolphin", "dolphin"],
        ];
      case "list_apps":
        if (state.listReads.length) return state.listReads.shift();
        return [["org.kde.kate", true, ["/usr/bin/kate"], ["/usr/bin/kate"]]];
      case "app_config":
        if (state.configReads.length) return state.configReads.shift();
        return args.appId === "org.kde.dolphin"
          ? [300, false, false, 0]
          : [300, false, true, 0];
      case "notification_settings":
        if (state.notificationMode === null) throw "Unknown method";
        return {
          mode: state.notificationMode,
          recognized: state.recognizedNotifications,
        };
      case "set_notification_mode":
        state.notificationMode = args.mode;
        return null;
      case "notification_status":
        return (
          state.notificationStatus ?? {
            undoPending: state.notificationMode !== "off",
            restorePhase: "none",
          }
        );
      case "undo_file_changes":
        if (state.notificationRestoreError)
          throw state.notificationRestoreError;
        state.notificationMode = "off";
        // The agent drops its saved fields, so the next status read is the
        // post-undo one rather than the snapshot from before the click.
        if (state.notificationStatus) {
          state.notificationStatus = {
            undoPending: false,
            restorePhase: "none",
          };
        }
        return null;
      case "resolve_app":
        return args.appId === "org.kde.dolphin"
          ? [[], []]
          : [["/usr/bin/kate"], []];
      case "global_config":
        return [300, true, 60];
      case "clipboard_on_lock":
        return state.clipboardOnLock;
      case "set_clipboard_on_lock":
        state.clipboardOnLock = args.on;
        return null;
      case "recent_launches":
        return [[], 0, 0, 0];
      case "diagnostics":
        if (state.pendingDiagnostics) return state.pendingDiagnostics;
        if (state.diagFails) throw "daemon unavailable";
        return state.diagnostics;
      case "faillock_status":
        if (state.faillockFails) throw "daemon unavailable";
        return state.faillock;
      case "unlock":
        if (state.unlockError) throw state.unlockError;
        return null;
      case "agent_status":
        if (state.agentReads.length) return state.agentReads.shift();
        return state.agentOnline;
      case "color_scheme":
        return state.schemeRead;
      case "set_ui_language":
        languageWrites.push(args.language);
        return null;
      case "lock":
        return {
          summary: "启动已上锁，已收起 2/2 个受保护窗口",
          waitForInventory: true,
        };
      default:
        return null;
    }
  }),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name, handler) => {
    state.listeners.push({ name, handler });
    return () => {};
  }),
}));

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    setTitle: vi.fn(async () => {}),
    startResizeDragging: vi.fn(),
    minimize: vi.fn(),
    close: vi.fn(),
  }),
}));

import App from "../src/App.svelte";

let app;

beforeEach(() => {
  calls.length = 0;
  languageWrites.length = 0;
  state.agentOnline = true;
  state.daemonOnline = true;
  state.diagFails = false;
  state.faillock = {
    known: true,
    locked: false,
    failures: 0,
    deny: 3,
    remainingSeconds: 0,
  };
  state.faillockFails = false;
  state.unlockError = null;
  state.pendingDiagnostics = null;
  state.agentReads = [];
  state.listReads = [];
  state.configReads = [];
  state.notificationMode = "off";
  state.recognizedNotifications = false;
  state.clipboardOnLock = false;
  state.notificationStatus = null;
  state.notificationRestoreError = null;
  state.schemeRead = null;
  state.listeners = [];
  state.diagnostics = [
    "0.1.1",
    1,
    0,
    0,
    1,
    1,
    "/etc/shisa/users/test.toml",
    true,
    0,
  ];
  document.body.innerHTML = "";
  document.documentElement.lang = "";
  document.documentElement.dataset.theme = "";
  localStorage.clear();
});

afterEach(async () => {
  if (app) await unmount(app);
  app = null;
});

function rowNames() {
  return [...document.querySelectorAll("ul.list .row .name")].map(
    (name) => name.textContent,
  );
}

async function render(language = "en") {
  app = mount(App, { target: document.body, props: { language } });
  await vi.waitFor(() => expect(rowNames().length).toBe(2));
  return app;
}

test("renders the installed apps and the daemon state", async () => {
  await render();
  expect(rowNames()).toEqual(["Kate", "Dolphin"]);
  await vi.waitFor(() =>
    expect(document.querySelector(".side-foot .gw").textContent).toContain(
      "Running normally",
    ),
  );
  // The protected row is selected on mount, so its settings are loaded.
  expect(calls).toContainEqual(["app_config", { appId: "org.kde.kate" }]);
});

test("a global lock shows the shell's summary in the window language", async () => {
  await render("zh-CN");
  const lockButton = () =>
    document.querySelector('button[aria-label="锁定受保护应用"]');
  await vi.waitFor(() => expect(lockButton()?.disabled).toBe(false));
  lockButton().click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(
      "启动已上锁，已收起 2/2 个受保护窗口",
    ),
  );
  expect(calls).toContainEqual(["lock", { appId: "", language: "zh-CN" }]);
});

test("the health line names a missing session agent", async () => {
  state.agentOnline = false;
  await render();
  await vi.waitFor(() =>
    expect(document.querySelector(".side-foot .gw").textContent).toContain(
      "Session agent is not running",
    ),
  );
  expect(document.querySelector(".side-foot .gw.warn")).not.toBeNull();
});

test("the General row draws its own gear instead of asking the icon theme", async () => {
  await render();
  // `preferences-system` lives outside apps/ in several themes, and its
  // colours are the theme's rather than the row's.
  const general = document.querySelector(".side-foot button.row");
  expect(general.querySelector("svg")).not.toBeNull();
  expect(
    calls.some(
      ([command, args]) =>
        command === "icon" && args?.name === "preferences-system",
    ),
  ).toBe(false);
});

test("the search narrows the sidebar", async () => {
  await render();
  const search = document.querySelector('input[aria-label="Search apps"]');
  search.value = "dol";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  await vi.waitFor(() => expect(rowNames()).toEqual(["Dolphin"]));
});

test("the protected filter leaves only protected apps", async () => {
  await render();
  const button = [...document.querySelectorAll(".side-scroll .segs .opt")].find(
    (option) => option.textContent === "Protected",
  );
  button.click();
  await vi.waitFor(() => expect(rowNames()).toEqual(["Kate"]));
});

test("selecting an app loads its settings", async () => {
  await render();
  const dolphin = [...document.querySelectorAll("ul.list .row")].find((row) =>
    row.textContent.includes("Dolphin"),
  );
  dolphin.click();
  await vi.waitFor(() =>
    expect(calls).toContainEqual(["app_config", { appId: "org.kde.dolphin" }]),
  );
  expect(document.querySelector(".crumb b").textContent).toBe("Dolphin");
});

test("an older read of the same app cannot replace a newer selection", async () => {
  let answer;
  state.configReads.push(
    new Promise((resolve) => {
      answer = resolve;
    }),
  );
  await render();
  const rows = [...document.querySelectorAll("ul.list .row")];
  rows.find((row) => row.textContent.includes("Dolphin")).click();
  await vi.waitFor(() =>
    expect(document.querySelector(".crumb b").textContent).toBe("Dolphin"),
  );
  rows.find((row) => row.textContent.includes("Kate")).click();
  const protectSwitch = () =>
    document.querySelector(
      '[aria-label="Require authentication before launch"]',
    );
  await vi.waitFor(() =>
    expect(protectSwitch()?.getAttribute("aria-checked")).toBe("true"),
  );
  // The first Kate read predates both switches and says unprotected.
  answer([300, false, false, 0]);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(protectSwitch().getAttribute("aria-checked")).toBe("true");
});

test("a colour signal that beats the first read is not overwritten", async () => {
  let answer;
  state.schemeRead = new Promise((resolve) => {
    answer = resolve;
  });
  await render();
  await vi.waitFor(() =>
    expect(state.listeners.some((entry) => entry.name === "color_scheme")).toBe(
      true,
    ),
  );
  const listener = state.listeners.find(
    (entry) => entry.name === "color_scheme",
  );
  listener.handler({ payload: true });
  answer(false);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(document.documentElement.dataset.theme).toBe("dark");
});

test("finishing startup keeps the page the user opened", async () => {
  let finish;
  state.pendingDiagnostics = new Promise((resolve) => {
    finish = resolve;
  });
  await render();
  document.querySelector(".side-foot button.row").click();
  finish(state.diagnostics);
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("Default grace period"),
  );
  expect(calls.filter(([command]) => command === "app_config")).toEqual([]);
});

test("the clipboard cleanup switch follows the daemon and saves its state", async () => {
  await render();
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("Clear clipboard on lock"),
  );
  const control = document.querySelector(
    'button[aria-label="Clear clipboard on lock"]',
  );
  expect(control.getAttribute("aria-checked")).toBe("false");
  control.click();
  await vi.waitFor(() =>
    expect(calls).toContainEqual(["set_clipboard_on_lock", { on: true }]),
  );
  await vi.waitFor(() =>
    expect(control.getAttribute("aria-checked")).toBe("true"),
  );
});

test("a daemon without clipboard cleanup leaves the control out", async () => {
  state.clipboardOnLock = null;
  await render();
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("Default grace period"),
  );
  expect(document.body.textContent).not.toContain("Clear clipboard on lock");
});

test("an older failed ticket poll cannot mark a responsive daemon offline", async () => {
  await render();
  let failFirst;
  state.listReads.push(
    new Promise((_, reject) => {
      failFirst = reject;
    }),
  );
  window.dispatchEvent(new Event("focus"));
  window.dispatchEvent(new Event("focus"));
  await new Promise((resolve) => setTimeout(resolve, 0));
  failFirst("old read failed");
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(document.querySelector(".side-foot .gw").textContent).toContain(
    "Running normally",
  );
});

test("an older failed agent check cannot mark a running agent offline", async () => {
  await render();
  await vi.waitFor(() =>
    expect(document.querySelector(".side-foot .gw").textContent).toContain(
      "Running normally",
    ),
  );
  let failFirst;
  state.agentReads.push(
    new Promise((_, reject) => {
      failFirst = reject;
    }),
  );
  window.dispatchEvent(new Event("focus"));
  window.dispatchEvent(new Event("focus"));
  await new Promise((resolve) => setTimeout(resolve, 0));
  failFirst("old agent check failed");
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(document.querySelector(".side-foot .gw").textContent).toContain(
    "Running normally",
  );
});

test("the settings search is case-insensitive and covers the language card", async () => {
  await render();
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("Default grace period"),
  );
  const cardWith = (text) =>
    [...document.querySelectorAll(".set")].find((card) =>
      card.textContent.includes(text),
    );
  const language = cardWith("Language");
  const grace = cardWith("Default grace period");
  const search = document.querySelector(".top-q");

  search.value = "LANGUAGE";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  await vi.waitFor(() => expect(language.hidden).toBe(false));
  expect(grace.hidden).toBe(true);

  search.value = "zzz";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  await vi.waitFor(() => expect(language.hidden).toBe(true));
  expect(document.querySelector(".set-none").hidden).toBe(false);
});

test("the diagnostics card is folded and the search opens the fold it matches", async () => {
  await render();
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("Default grace period"),
  );
  const card = [...document.querySelectorAll(".set")].find((section) =>
    section.textContent.includes("Diagnostics"),
  );
  const fold = card.querySelector("details");
  expect(fold.querySelector("summary").textContent.trim()).toBe("Diagnostics");
  expect(fold.open).toBe(false);

  const search = document.querySelector(".top-q");
  search.value = "0.1.1";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  await vi.waitFor(() => expect(fold.open).toBe(true));

  search.value = "";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  await vi.waitFor(() => expect(fold.open).toBe(false));
});

test("undo confirms once and can be retried after a failure", async () => {
  state.notificationMode = "with_windows";
  state.notificationStatus = { undoPending: true, restorePhase: "none" };
  await render();
  state.agentOnline = false;
  document.querySelector(".side-foot button.row").click();
  const button = (text) =>
    [...document.querySelectorAll("button")].find(
      (element) => element.textContent.trim() === text,
    );
  const undoChanges = "Undo changes";
  await vi.waitFor(() => expect(button(undoChanges)?.disabled).toBe(false));
  button(undoChanges).click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(`${undoChanges}?`),
  );
  expect(document.body.textContent).toContain(
    "Turns off notification hiding and muting for all apps and restores the notification settings still managed by Shisa.",
  );
  expect(calls.some(([command]) => command === "undo_file_changes")).toBe(
    false,
  );
  button("Cancel").click();
  await vi.waitFor(() => expect(button("Undo")).toBeUndefined());
  button(undoChanges).click();
  await vi.waitFor(() => expect(button("Undo")?.disabled).toBe(false));
  state.notificationRestoreError = "notification settings changed";
  button("Undo").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("Try again later."),
  );
  expect(button("Undo")).toBeUndefined();
  state.notificationRestoreError = null;
  button(undoChanges).click();
  await vi.waitFor(() => expect(button("Undo")?.disabled).toBe(false));
  button("Undo").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(
      "Shisa's changes have been undone.",
    ),
  );
  expect(state.notificationMode).toBe("off");
  expect(calls.filter(([command]) => command === "undo_file_changes")).toEqual([
    ["undo_file_changes", undefined],
    ["undo_file_changes", undefined],
  ]);
});

test("the undo action is disabled when hiding is off and there are no changes", async () => {
  state.notificationStatus = { undoPending: false, restorePhase: "none" };
  await render("zh-CN");
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("没有需要撤销的改动"),
  );
  const button = [...document.querySelectorAll("button")].find(
    (element) => element.textContent.trim() === "撤销改动",
  );
  expect(button.disabled).toBe(true);
  expect(
    document.querySelector('[aria-labelledby="file-changes-title"] code')
      ?.textContent,
  ).toBe("$XDG_CONFIG_HOME/plasmanotifyrc");
});

test("the file row shows the affected app count separately", async () => {
  state.notificationStatus = {
    undoPending: true,
    restorePhase: "none",
    apps: ["org.kde.kate", "org.kde.dolphin", "org.example.notes"],
  };
  await render("zh-CN");
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.querySelector(".change-count")?.textContent).toBe(
      "涉及 3 个应用",
    ),
  );
});

test("Escape closes the undo confirmation without restoring", async () => {
  state.notificationMode = "with_windows";
  state.notificationStatus = { undoPending: true, restorePhase: "none" };
  await render();
  document.querySelector(".side-foot button.row").click();
  const button = (text) =>
    [...document.querySelectorAll("button")].find(
      (element) => element.textContent.trim() === text,
    );
  const undoChanges = "Undo changes";
  await vi.waitFor(() => expect(button(undoChanges)?.disabled).toBe(false));
  button(undoChanges).click();
  await vi.waitFor(() => expect(button("Undo")?.disabled).toBe(false));
  document
    .querySelector("#file-changes-confirm")
    .dispatchEvent(
      new KeyboardEvent("keydown", { bubbles: true, key: "Escape" }),
    );
  await vi.waitFor(() => expect(button("Undo")).toBeUndefined());
  expect(button(undoChanges)?.disabled).toBe(false);
  expect(calls.some(([command]) => command === "undo_file_changes")).toBe(
    false,
  );
});

test("undo can turn off notification hiding before it has written any fields", async () => {
  state.notificationMode = "with_windows";
  await render();
  document.querySelector(".side-foot button.row").click();
  const button = (text) =>
    [...document.querySelectorAll("button")].find(
      (element) => element.textContent.trim() === text,
    );
  const undoChanges = "Undo changes";
  await vi.waitFor(() => expect(button(undoChanges)?.disabled).toBe(false));
  button(undoChanges).click();
  await vi.waitFor(() => expect(button("Undo")?.disabled).toBe(false));
  button("Undo").click();
  await vi.waitFor(() => expect(button(undoChanges)?.disabled).toBe(true));
  expect(state.notificationMode).toBe("off");
});

test.each([
  ["zh-CN", "文件改动", "隐藏通知", "撤销改动"],
  ["en", "File changes", "Notification hiding", "Undo changes"],
])(
  "file changes list the feature and path inline in %s",
  async (locale, title, feature, action) => {
    const configPath = "/home/test/custom config/plasmanotifyrc";
    state.notificationStatus = {
      undoPending: true,
      restorePhase: "none",
      configPath,
    };
    await render(locale);
    document.querySelector(".side-foot button.row").click();
    await vi.waitFor(() => {
      const section = document.querySelector(
        '[aria-labelledby="file-changes-title"]',
      );
      const row = section?.querySelector("li");
      expect(section?.querySelector("h2")?.textContent).toBe(title);
      expect(row?.querySelector("code")?.textContent).toBe(configPath);
      expect(row.textContent).toContain(feature);
      expect(
        section.querySelector("header button.action")?.textContent.trim(),
      ).toBe(action);
    });
  },
);

test("file changes help explains undo even when there are no changes", async () => {
  await render("zh-CN");
  document.querySelector(".side-foot button.row").click();
  const help = await vi.waitFor(() => {
    const popup = document.getElementById("help-file-changes");
    expect(popup?.hidden).toBe(true);
    return popup;
  });
  const trigger = document.querySelector('[aria-controls="help-file-changes"]');
  trigger.click();
  await vi.waitFor(() => expect(help.hidden).toBe(false));
  expect(help.textContent).toContain("撤销会关闭相关功能");
  trigger.dispatchEvent(
    new KeyboardEvent("keydown", { bubbles: true, key: "Escape" }),
  );
  await vi.waitFor(() => expect(help.hidden).toBe(true));
  expect(calls.some(([command]) => command === "undo_file_changes")).toBe(
    false,
  );
});

test("a marking failure shows without opening the diagnostics fold", async () => {
  // The tuple is version, started, reloaded, failed, apps, marked, config,
  // password readiness and the configuration failure time.
  state.diagnostics = [
    "0.1.1",
    1,
    0,
    5,
    1,
    1,
    "/etc/shisa/users/test.toml",
    true,
    0,
  ];
  await render();
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(
      "Some paths could not be marked",
    ),
  );
  const card = [...document.querySelectorAll(".set")].find((section) =>
    section.textContent.includes("Diagnostics"),
  );
  const fold = card.querySelector("details");
  expect(fold.open).toBe(false);
  expect(fold.querySelector("summary").textContent).toContain(
    "Some paths could not be marked",
  );
});

test("choosing a language saves it and retitles the window", async () => {
  await render();
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("Default grace period"),
  );
  const chinese = [...document.querySelectorAll(".segs.two .opt")].find(
    (option) => option.textContent === "简体中文",
  );
  chinese.click();
  await vi.waitFor(() => {
    expect(languageWrites).toEqual(["zh-CN"]);
    expect(document.title).toBe("Shisa 设置");
  });
  expect(document.documentElement.lang).toBe("zh-CN");
});

test("the header offers only the action that applies", async () => {
  await render();
  const state = await vi.waitFor(() => {
    const node = document.querySelector(".state");
    expect(node).not.toBeNull();
    return node;
  });
  const actions = state.parentElement;
  expect(state.textContent).toBe("Authorized");
  expect(actions.textContent).toContain("Revoke");
  expect(actions.textContent).not.toContain("Authenticate now");
  actions.querySelector("button").click();
  await vi.waitFor(() =>
    expect(document.querySelector(".banner.ok")?.textContent).toContain(
      "Revoked authorization for Kate",
    ),
  );
});

test("a missing app-lock password is a health warning with a recheck", async () => {
  state.diagnostics = [
    "0.1.1",
    1,
    0,
    0,
    1,
    1,
    "/etc/shisa/users/test.toml",
    false,
    0,
  ];
  await render();
  await vi.waitFor(() =>
    expect(document.querySelector(".side-foot .gw").textContent).toContain(
      "App-lock password is not set",
    ),
  );
  expect(document.querySelector(".side-foot .gw.warn")).not.toBeNull();
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(
      "The app-lock password is not set",
    ),
  );
  const card = [...document.querySelectorAll(".set.notice")].find((section) =>
    section.textContent.includes("The app-lock password is not set"),
  );
  state.diagnostics = [
    "0.1.1",
    1,
    0,
    0,
    1,
    1,
    "/etc/shisa/users/test.toml",
    true,
    0,
  ];
  [...card.querySelectorAll("button")]
    .find((button) => button.textContent === "Check again")
    .click();
  await vi.waitFor(() => {
    expect(document.querySelector(".banner.ok")?.textContent).toContain(
      "The app-lock password is set.",
    );
    expect(document.body.textContent).not.toContain(
      "The app-lock password is not set",
    );
  });
});

test("an app with no launch entry cannot be protected", async () => {
  await render();
  const dolphin = [...document.querySelectorAll("ul.list .row")].find((row) =>
    row.textContent.includes("Dolphin"),
  );
  dolphin.click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("No launch entry can be gated"),
  );
  const card = [...document.querySelectorAll(".set")].find((section) =>
    section.textContent.includes("Require authentication before launch"),
  );
  expect(card.querySelector(".lib-switch").disabled).toBe(true);
  expect(card.textContent).toContain("No launch entry can be gated");
});

test("the notification control selects Off, With windows, or Always", async () => {
  await render();
  const buttons = () => [
    ...document.querySelectorAll(".notification-pref .segs button"),
  ];
  const button = (label) =>
    buttons().find((entry) => entry.textContent.trim() === label);
  const pressed = (label) => button(label)?.getAttribute("aria-pressed");
  const helpButton = () =>
    document.querySelector('button[aria-controls="help-notifications"]');
  await vi.waitFor(() =>
    expect(buttons().map((entry) => entry.textContent.trim())).toEqual([
      "Off",
      "With windows",
      "Always",
    ]),
  );
  expect(pressed("Off")).toBe("true");
  expect(helpButton()).toBeNull();
  expect(document.querySelector(".notification-pref .sub").textContent).toContain(
    "Matching unconfirmed. Notifications may remain visible.",
  );
  expect(document.body.textContent).not.toContain("during Do Not Disturb");

  state.recognizedNotifications = true;
  button("With windows").click();
  await vi.waitFor(() =>
    expect(calls).toContainEqual([
      "set_notification_mode",
      { appId: "org.kde.kate", mode: "with_windows" },
    ]),
  );
  await vi.waitFor(() => expect(pressed("With windows")).toBe("true"));
  await vi.waitFor(() => expect(helpButton()).not.toBeNull());
  expect(document.querySelector(".notification-pref .sub").textContent).toContain(
    "Recognized by Plasma",
  );
  expect(document.body.textContent).toContain(
    "Hidden only while the windows are hidden",
  );

  button("Always").click();
  await vi.waitFor(() =>
    expect(calls).toContainEqual([
      "set_notification_mode",
      { appId: "org.kde.kate", mode: "always" },
    ]),
  );
  await vi.waitFor(() => expect(pressed("Always")).toBe("true"));
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(
      "Hidden even while the windows are visible",
    ),
  );

  button("Off").click();
  await vi.waitFor(() =>
    expect(calls).toContainEqual([
      "set_notification_mode",
      { appId: "org.kde.kate", mode: "off" },
    ]),
  );
  await vi.waitFor(() => expect(pressed("Off")).toBe("true"));
  await vi.waitFor(() => expect(helpButton()).toBeNull());
});

test("an older daemon without the option shows no notification control", async () => {
  state.notificationMode = null;
  await render();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("Hide when focus is lost"),
  );
  expect(document.body.textContent).not.toContain("Notification hiding");
});

test("app help symbols appear only for enabled features", async () => {
  await render();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("Hide when focus is lost"),
  );
  expect(
    document.querySelector('button[aria-controls="help-relock"]'),
  ).toBeNull();
  expect(
    document.querySelector('button[aria-controls="help-notifications"]'),
  ).toBeNull();
});

test("the app fold shows each path once and keeps incomplete coverage visible", async () => {
  state.listReads.push([
    [
      "org.kde.kate",
      true,
      ["/usr/bin/kate", "/missing/kate"],
      ["/usr/bin/kate"],
    ],
  ]);
  state.configReads.push([300, false, true, 60]);
  await render();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(
      "Advanced settings and coverage",
    ),
  );
  const fold = document.querySelector("details.advanced");
  expect(fold.open).toBe(false);
  expect(document.querySelector(".app-head").textContent).toContain(
    "launch gating is incomplete",
  );
  const relock = [...document.querySelectorAll(".prefrow")].find((row) =>
    row.textContent.includes("Hide when focus is lost"),
  );
  const relockHelp = relock.querySelector(
    'button[aria-controls="help-relock"]',
  );
  const relockPopup = document.getElementById("help-relock");
  expect(relockHelp).not.toBeNull();
  expect(relockPopup.hidden).toBe(true);
  expect(relockPopup.textContent).toContain("Restore without a password");
  relockHelp.click();
  await vi.waitFor(() => expect(relockPopup.hidden).toBe(false));
  expect(document.body.textContent.match(/\/usr\/bin\/kate/g)).toHaveLength(1);
  fold.querySelector("summary").click();
  expect(fold.open).toBe(true);
  expect(fold.querySelector(".sub.bad").textContent).toContain("Inactive");
  expect(fold.querySelector('input[placeholder^="/usr/bin/"]')).not.toBeNull();
});

test("settings search opens the timeout rules when their contents match", async () => {
  await render();
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("Default grace period"),
  );
  const help = document.getElementById("help-timeout");
  expect(help.hidden).toBe(true);
  const search = document.querySelector(".top-q");
  search.value = "pam_faillock";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  await vi.waitFor(() => expect(help.hidden).toBe(false));
  search.value = "";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  await vi.waitFor(() => expect(help.hidden).toBe(true));
});

test("timeout rules open on hover or click and dismiss outside or with Escape", async () => {
  await render();
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.getElementById("help-timeout")).not.toBeNull(),
  );
  const help = document.getElementById("help-timeout");
  const trigger = document.querySelector('[aria-controls="help-timeout"]');
  const wrapper = trigger.parentElement;
  const hover = () =>
    wrapper.dispatchEvent(
      new PointerEvent("pointerenter", { pointerType: "mouse" }),
    );
  const leave = () =>
    wrapper.dispatchEvent(
      new PointerEvent("pointerleave", { pointerType: "mouse" }),
    );
  const outside = document.getElementById("timeout-label");

  hover();
  await vi.waitFor(() => expect(help.hidden).toBe(false));
  leave();
  await vi.waitFor(() => expect(help.hidden).toBe(true));

  hover();
  trigger.click();
  leave();
  await vi.waitFor(() =>
    expect(trigger.getAttribute("aria-expanded")).toBe("true"),
  );
  expect(document.querySelectorAll(".hint-pop:not([hidden])")).toHaveLength(1);
  outside.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
  await vi.waitFor(() => expect(help.hidden).toBe(true));

  trigger.click();
  await vi.waitFor(() => expect(help.hidden).toBe(false));
  trigger.dispatchEvent(
    new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
  );
  await vi.waitFor(() => expect(help.hidden).toBe(true));
});

test("app help symbols show one popup and close on an outside click", async () => {
  state.notificationMode = "with_windows";
  state.configReads.push([300, false, true, 60]);
  await render();
  const relock = await vi.waitFor(() => {
    const node = document.querySelector('button[aria-controls="help-relock"]');
    expect(node).not.toBeNull();
    return node;
  });
  const notifications = document.querySelector(
    'button[aria-controls="help-notifications"]',
  );
  const relockPopup = document.getElementById("help-relock");
  const notificationPopup = document.getElementById("help-notifications");
  expect(relockPopup.hidden).toBe(true);
  expect(notificationPopup.hidden).toBe(true);
  relock.click();
  await vi.waitFor(() => expect(relockPopup.hidden).toBe(false));
  expect(notificationPopup.hidden).toBe(true);
  notifications.click();
  await vi.waitFor(() => expect(notificationPopup.hidden).toBe(false));
  expect(relockPopup.hidden).toBe(true);
  document
    .querySelector(".app-head")
    .dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
  await vi.waitFor(() => {
    expect(relockPopup.hidden).toBe(true);
    expect(notificationPopup.hidden).toBe(true);
  });
});

test("arrow keys move through the app list's single tab stop", async () => {
  await render();
  const rows = [...document.querySelectorAll("ul.list .row")];
  rows[0].focus();
  rows[0].dispatchEvent(
    new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }),
  );
  expect(document.activeElement).toBe(rows[1]);
  await vi.waitFor(() => {
    expect(rows[0].tabIndex).toBe(-1);
    expect(rows[1].tabIndex).toBe(0);
  });
});

test("the last app is selected when the window reopens", async () => {
  localStorage.setItem("shisa.settings.lastApp", "org.kde.dolphin");
  await render();
  await vi.waitFor(() =>
    expect(calls).toContainEqual(["app_config", { appId: "org.kde.dolphin" }]),
  );
});

test("both services down is a red health state", async () => {
  state.agentOnline = false;
  state.daemonOnline = false;
  app = mount(App, { target: document.body, props: { language: "en" } });
  await vi.waitFor(() =>
    expect(document.querySelector(".side-foot .gw").textContent).toContain(
      "Both services are down",
    ),
  );
  expect(document.querySelector(".side-foot .gw.bad")).not.toBeNull();
});

test("a failed password recheck keeps the warning", async () => {
  state.diagnostics = [
    "0.1.1",
    1,
    0,
    0,
    1,
    1,
    "/etc/shisa/users/test.toml",
    false,
    0,
  ];
  await render();
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(
      "The app-lock password is not set",
    ),
  );
  const card = [...document.querySelectorAll(".set.notice")].find((section) =>
    section.textContent.includes("The app-lock password is not set"),
  );
  state.diagFails = true;
  [...card.querySelectorAll("button")]
    .find((button) => button.textContent === "Check again")
    .click();
  await vi.waitFor(() =>
    expect(document.querySelector(".banner")?.textContent).toContain(
      "daemon unavailable",
    ),
  );
  expect(document.body.textContent).toContain(
    "The app-lock password is not set",
  );
  expect(document.querySelector(".side-foot .gw.warn")).not.toBeNull();
});

test("a pam_faillock lockout warns in health, general notice, diagnostics, and clears on recheck", async () => {
  state.faillock = {
    known: true,
    locked: true,
    failures: 3,
    deny: 3,
    remainingSeconds: 420,
  };
  await render();
  await vi.waitFor(() =>
    expect(document.querySelector(".side-foot .gw.warn")?.textContent).toContain(
      "App-lock account is locked",
    ),
  );
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(
      "The app-lock account is locked by pam_faillock",
    ),
  );
  const card = [...document.querySelectorAll(".set.notice")].find((section) =>
    section.textContent.includes("pam_faillock"),
  );
  expect(card.textContent).toContain("sudo faillock --user shisa-lock --reset");
  expect(card.textContent).toContain("7 minutes");

  state.faillock = {
    known: true,
    locked: false,
    failures: 0,
    deny: 3,
    remainingSeconds: 0,
  };
  [...card.querySelectorAll("button")]
    .find((button) => button.textContent === "Check again")
    .click();
  await vi.waitFor(() =>
    expect(document.body.textContent).not.toContain(
      "The app-lock account is locked by pam_faillock",
    ),
  );
  expect(document.querySelector(".side-foot .gw.ok")).not.toBeNull();
});

test("an authentication failure surfaces the pam_faillock reset command in the banner", async () => {
  state.listReads.push([
    ["org.kde.kate", false, ["/usr/bin/kate"], ["/usr/bin/kate"]],
  ]);
  await render("zh-CN");
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("现在认证"),
  );
  state.unlockError = "认证没有通过，改动没有生效。";
  state.faillock = {
    known: true,
    locked: true,
    failures: 3,
    deny: 3,
    remainingSeconds: 300,
  };
  const unlockBtn = [...document.querySelectorAll("button")].find(
    (b) => b.textContent.trim() === "现在认证",
  );
  unlockBtn.click();
  await vi.waitFor(() =>
    expect(document.querySelector(".banner")?.textContent).toContain(
      "sudo faillock --user shisa-lock --reset",
    ),
  );
  expect(document.querySelector(".banner").textContent).toContain("约 5 分钟");
});

test("an unknown faillock recheck keeps the warning instead of confirming clearance", async () => {
  state.faillock = {
    known: true,
    locked: true,
    failures: 3,
    deny: 3,
    remainingSeconds: 420,
  };
  await render();
  document.querySelector(".side-foot button.row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(
      "The app-lock account is locked by pam_faillock",
    ),
  );
  const card = [...document.querySelectorAll(".set.notice")].find((section) =>
    section.textContent.includes("pam_faillock"),
  );
  state.faillock = {
    known: false,
    locked: false,
    failures: 0,
    deny: 0,
    remainingSeconds: 0,
  };
  [...card.querySelectorAll("button")]
    .find((button) => button.textContent === "Check again")
    .click();
  await vi.waitFor(() =>
    expect(document.querySelector(".banner")?.textContent).toContain(
      "Could not verify pam_faillock status",
    ),
  );
  expect(document.body.textContent).toContain(
    "The app-lock account is locked by pam_faillock",
  );
  expect(document.querySelector(".side-foot .gw.warn")).not.toBeNull();
});
