// The restore panel against a fake Tauri shell. It shows the app id only when
// two hidden apps share a display name, because the name alone would not tell
// the rows apart.

import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { mount, unmount } from "svelte";

const { state, close } = vi.hoisted(() => ({
  state: {
    installed: [],
    hidden: {},
    refusals: null,
    faillock: null,
    restoreError: null,
    restoreLeavesHidden: false,
    schemeRead: null,
    listeners: [],
  },
  close: vi.fn(async () => {}),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (command, args) => {
    switch (command) {
      case "lock":
        return {
          summary: "Lock applied. No protected window matched on this desktop",
          waitForInventory: false,
        };
      case "hidden_apps":
        return { ...state.hidden };
      case "restore_hidden":
        if (state.restoreError) throw state.restoreError;
        if (!state.restoreLeavesHidden) delete state.hidden[args.appId];
        return null;
      case "list_installed":
        return state.installed;
      case "list_apps":
        return state.installed.map(([id]) => [id, false, [], []]);
      case "refusals_since_lock":
        return state.refusals;
      case "faillock_status":
        return state.faillock;
      case "agent_status":
        return true;
      case "color_scheme":
        return state.schemeRead;
      case "icon":
        return "";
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
    close,
    startDragging: vi.fn(),
  }),
}));

import { invoke } from "@tauri-apps/api/core";
import Restore from "../src/Restore.svelte";

let app;

beforeEach(() => {
  document.body.innerHTML = "";
  document.documentElement.lang = "";
  document.documentElement.dataset.theme = "";
  state.schemeRead = null;
  state.refusals = null;
  state.faillock = null;
  state.restoreError = null;
  state.restoreLeavesHidden = false;
  state.listeners = [];
  close.mockClear();
});

afterEach(async () => {
  if (app) await unmount(app);
  app = null;
});

function rows() {
  return [...document.querySelectorAll(".row")].map((row) => ({
    name: row.querySelector(".name")?.textContent,
    id: row.querySelector(".id")?.textContent,
  }));
}

async function render(language = "en") {
  app = mount(Restore, { target: document.body, props: { language } });
  await vi.waitFor(() =>
    expect(rows().length).toBe(Object.keys(state.hidden).length),
  );
}

test("a colour signal that beats the first read is not overwritten", async () => {
  let answer;
  state.schemeRead = new Promise((resolve) => {
    answer = resolve;
  });
  await render();
  await vi.waitFor(() => expect(state.listeners.length).toBeGreaterThan(0));
  const listener = state.listeners.find(
    (entry) => entry.name === "color_scheme",
  );
  listener.handler({ payload: true });
  answer(false);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(document.documentElement.dataset.theme).toBe("dark");
});

test("two apps with one display name show their ids", async () => {
  state.installed = [
    ["org.example.editor", "Text Editor", ""],
    ["org.example.notes", "Text Editor", ""],
  ];
  state.hidden = { "org.example.editor": 1, "org.example.notes": 2 };
  await render();
  expect(rows()).toEqual([
    { name: "Text Editor", id: "org.example.editor" },
    { name: "Text Editor", id: "org.example.notes" },
  ]);
});

test("a unique display name needs no id", async () => {
  state.installed = [
    ["org.example.editor", "Text Editor", ""],
    ["org.example.notes", "Notes", ""],
  ];
  state.hidden = { "org.example.editor": 1, "org.example.notes": 2 };
  await render();
  expect(rows()).toEqual([
    { name: "Notes", id: undefined },
    { name: "Text Editor", id: undefined },
  ]);
});

test("a focus refresh and a restore share the outstanding installed-app scan", async () => {
  state.installed = [["org.example.editor", "Text Editor", ""]];
  state.hidden = { "org.example.editor": 1 };
  await render();
  vi.useFakeTimers();
  try {
    vi.setSystemTime(Date.now() + 31_000);
    const original = invoke.getMockImplementation();
    let finish;
    const pending = new Promise((resolve) => { finish = resolve; });
    invoke.mockImplementation((cmd, args) =>
      cmd === "list_installed" ? pending : original(cmd, args),
    );
    try {
      invoke.mockClear();
      window.dispatchEvent(new Event("focus"));
      document.querySelector(".row").click();
      await vi.advanceTimersByTimeAsync(0);
      expect(invoke.mock.calls.filter(([cmd]) => cmd === "list_apps")).toHaveLength(2);
      expect(invoke.mock.calls.filter(([cmd]) => cmd === "list_installed")).toHaveLength(1);
    } finally {
      invoke.mockImplementation(original);
      finish(state.installed);
      await vi.advanceTimersByTimeAsync(0);
    }
    expect(document.body.textContent).toContain("Restored.");
  } finally {
    vi.useRealTimers();
  }
});

test("restoring the last window confirms before the panel closes", async () => {
  state.installed = [["org.example.editor", "Text Editor", ""]];
  state.hidden = { "org.example.editor": 1 };
  await render();
  document.querySelector(".row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("Restored."),
  );
  expect(document.body.textContent).not.toContain("No hidden windows");
  // Enter was just used to restore. The safe focus target is the close
  // button, not the empty state's lock action.
  await vi.waitFor(() =>
    expect(document.activeElement?.getAttribute("aria-label")).toBe("Close"),
  );
  await vi.waitFor(() => expect(close).toHaveBeenCalled(), { timeout: 2000 });
});

test.each([
  { failedReads: 1, keepsOtherApp: false },
  { failedReads: 1, keepsOtherApp: true },
  { failedReads: 20, keepsOtherApp: false },
])("restore waits for inventory confirmation after $failedReads failed reads (other app: $keepsOtherApp)",
  async ({ failedReads, keepsOtherApp }) => {
    const editor = "org.example.editor";
    const notes = "org.example.notes";
    state.installed = [[editor, "Editor", ""], [notes, "Notes", ""]];
    state.hidden = keepsOtherApp ? { [editor]: 1, [notes]: 1 } : { [editor]: 1 };
    await render();

    vi.useFakeTimers();
    const original = invoke.getMockImplementation();
    let reads = 0;
    invoke.mockImplementation(async (command, args) => {
      if (command === "hidden_apps" && ++reads <= failedReads) {
        throw new Error("Inventory unavailable");
      }
      return original(command, args);
    });
    try {
      document.querySelector(".row").click();
      await vi.advanceTimersByTimeAsync(149);
      expect(reads).toBe(1);
      expect(document.body.textContent).toContain("Restoring…");
      expect(close).not.toHaveBeenCalled();

      if (failedReads === 20) {
        await vi.advanceTimersByTimeAsync(3_000 - 149);
        expect(reads).toBe(21);
        expect(document.body.textContent).toContain("Could not restore");
        await vi.advanceTimersByTimeAsync(560);
        expect(close).not.toHaveBeenCalled();
      } else {
        await vi.advanceTimersByTimeAsync(1);
        expect(reads).toBe(3);
        expect(document.body.textContent).not.toContain("Could not restore");
        if (keepsOtherApp) {
          expect(rows().map(({ name }) => name)).toEqual(["Notes"]);
          await vi.advanceTimersByTimeAsync(560);
          expect(close).not.toHaveBeenCalled();
        } else {
          expect(document.body.textContent).toContain("Restored.");
          await vi.advanceTimersByTimeAsync(560);
          expect(close).toHaveBeenCalledTimes(1);
        }
      }
    } finally {
      invoke.mockImplementation(original);
      vi.useRealTimers();
    }
  },
);

test("a settings error during the restore refresh stays visible", async () => {
  state.installed = [["org.example.editor", "Editor", ""]];
  state.hidden = { "org.example.editor": 1 };
  await render();

  vi.useFakeTimers();
  const original = invoke.getMockImplementation();
  const refresh = Promise.withResolvers();
  let reads = 0;
  invoke.mockImplementation(async (command, args) => {
    if (command === "hidden_apps" && ++reads === 2) {
      return refresh.promise;
    }
    if (command === "open_settings") throw "Settings unavailable";
    return original(command, args);
  });
  try {
    document.querySelector(".row").click();
    await vi.advanceTimersByTimeAsync(0);
    expect(reads).toBe(2);

    document.querySelector('button[aria-label="Settings"]').click();
    await vi.advanceTimersByTimeAsync(0);
    expect(document.body.textContent).toContain("Settings unavailable");

    refresh.resolve({});
    await vi.advanceTimersByTimeAsync(560);
    expect(document.body.textContent).toContain("Settings unavailable");
    expect(document.body.textContent).not.toContain("Restored.");
    expect(close).not.toHaveBeenCalled();
  } finally {
    refresh.resolve({});
    invoke.mockImplementation(original);
    vi.useRealTimers();
  }
});

test("locking during the last restore confirmation keeps the lock result visible", async () => {
  state.installed = [["org.example.editor", "Text Editor", ""]];
  state.hidden = { "org.example.editor": 1 };
  await render();
  vi.useFakeTimers();
  try {
    document.querySelector(".row").click();
    await vi.advanceTimersByTimeAsync(0);
    const lock = document.querySelector(".blank-actions button:last-child");
    expect(lock.textContent.trim()).toBe("Lock protected apps");
    lock.click();
    await vi.advanceTimersByTimeAsync(600);
    expect(document.body.textContent).toContain("Lock applied.");
    expect(close).not.toHaveBeenCalled();
  } finally {
    vi.useRealTimers();
  }
});

test("a restore that leaves the window hidden shows an error", async () => {
  state.installed = [["org.example.editor", "Text Editor", ""]];
  state.hidden = { "org.example.editor": 1 };
  state.restoreLeavesHidden = true;
  await render();
  document.querySelector(".row").click();
  await vi.waitFor(() => expect(document.body.textContent).toContain("Restoring…"));
  await vi.waitFor(
    () => expect(document.body.textContent).not.toContain("Restoring…"),
    { timeout: 4500 },
  );
  expect(document.body.textContent).toContain("Could not restore the window");
  expect(close).not.toHaveBeenCalled();
});

test("the empty panel explains that only protected apps appear", async () => {
  state.installed = [["org.example.editor", "Text Editor", ""]];
  state.hidden = {};
  await render();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(
      "Protected windows hidden on lock or focus loss appear here.",
    ),
  );
  const buttons = [...document.querySelectorAll(".blank-actions button")];
  expect(buttons.map((button) => button.textContent.trim())).toEqual([
    "Open settings",
    "Lock protected apps",
  ]);
  expect(buttons[1].getAttribute("title")).toBeNull();
  // A stray Enter after the panel opens must not lock the desktop.
  await vi.waitFor(() =>
    expect(document.activeElement?.textContent.trim()).toBe("Open settings"),
  );
});

test("the empty panel hides the lock action when nothing is protected", async () => {
  state.installed = [];
  state.hidden = {};
  await render();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain("No apps are protected yet."),
  );
  expect(
    [...document.querySelectorAll(".blank-actions button")].map((button) =>
      button.textContent.trim(),
    ),
  ).toEqual(["Open settings"]);
  await vi.waitFor(() =>
    expect(document.activeElement?.textContent.trim()).toBe("Open settings"),
  );
});

test("the restore panel shows the shell's lock summary", async () => {
  state.installed = [["org.example.editor", "Text Editor", ""]];
  state.hidden = {};
  await render();
  const lockButton = () => document.querySelector(".blank-actions button:last-child");
  await vi.waitFor(() => expect(lockButton()?.textContent.trim()).toBe("Lock protected apps"));
  lockButton().click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(
      "Lock applied. No protected window matched on this desktop",
    ),
  );
});

test("the top bar opens settings and closes the panel", async () => {
  state.installed = [["org.example.editor", "Text Editor", ""]];
  state.hidden = { "org.example.editor": 1 };
  await render();
  document.querySelector('button[aria-label="Settings"]').click();
  await vi.waitFor(() => expect(close).toHaveBeenCalled());
});

test("post-lock refusals show a restrained reminder above the hidden list", async () => {
  state.installed = [
    ["com.tencent.WeChat", "WeChat", ""],
    ["org.telegram.desktop", "Telegram", ""],
  ];
  state.hidden = { "com.tencent.WeChat": 1 };
  state.refusals = {
    generation: 1,
    count: 2,
    apps: ["com.tencent.WeChat", "org.telegram.desktop"],
  };
  await render("zh-CN");
  await vi.waitFor(() =>
    expect(document.querySelector(".refusal-note")?.textContent?.trim()).toBe(
      "上次锁定后有 2 次被拒绝的访问：WeChat、Telegram",
    ),
  );
  // Keyboard focus stays on the first restore row so Enter still restores.
  expect(document.activeElement?.querySelector(".name")?.textContent).toBe(
    "WeChat",
  );
});

test("post-lock refusals also appear when no window is hidden and clear on lock", async () => {
  state.installed = [["com.tencent.WeChat", "WeChat", ""]];
  state.hidden = {};
  state.refusals = {
    generation: 1,
    count: 1,
    apps: ["com.tencent.WeChat"],
  };
  const original = invoke.getMockImplementation();
  invoke.mockImplementation(async (command, args) => {
    if (command === "lock") {
      state.refusals = { generation: 2, count: 0, apps: [] };
    }
    return original(command, args);
  });
  try {
    await render("en");
    await vi.waitFor(() =>
      expect(document.querySelector(".refusal-note")?.textContent?.trim()).toBe(
        "1 refused attempt since last lock: WeChat",
      ),
    );
    document.querySelector(".blank-actions button:last-child").click();
    await vi.waitFor(() =>
      expect(document.querySelector(".refusal-note")).toBeNull(),
    );
  } finally {
    invoke.mockImplementation(original);
  }
});

test("a failed restore while pam_faillock is locked shows the reset command", async () => {
  state.installed = [["org.example.editor", "Text Editor", ""]];
  state.hidden = { "org.example.editor": 1 };
  state.restoreError = "authentication was rejected";
  state.faillock = {
    known: true,
    locked: true,
    failures: 3,
    deny: 3,
    remainingSeconds: 600,
  };
  await render("en");
  document.querySelector(".row").click();
  await vi.waitFor(() =>
    expect(document.body.textContent).toContain(
      "sudo faillock --user shisa-lock --reset",
    ),
  );
  expect(document.body.textContent).toContain("10 minutes");
});
