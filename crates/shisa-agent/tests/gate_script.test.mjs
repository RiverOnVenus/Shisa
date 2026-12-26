import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

// Run the same script shisa-agent sends to KWin, with a fake workspace and
// bus. The Rust tests check that the lists and names reach the script. These
// check what the script does with them: matching, concealing, restoring, and
// focus reporting.
const template = readFileSync(new URL("../src/gate-script.js", import.meta.url), "utf8");

function render({ locked = [], allowed = [], restore = [], aliases = {}, generation = 1, foreground = "", journal = { value: "[]" } }) {
  const script = template
    .replace('"@SERVICE@"', JSON.stringify("svc"))
    .replace('/* @SNAPSHOTS@ */ "[]"', JSON.stringify(journal.value))
    .replace('"@PATH@"', JSON.stringify("/window"))
    .replace('"@IFACE@"', JSON.stringify("iface"))
    .replace("/* @PROTECTED@ */ []", JSON.stringify(locked))
    .replace("/* @ALLOWED@ */ []", JSON.stringify(allowed))
    .replace("/* @RESTORE@ */ []", JSON.stringify(restore))
    .replace("/* @ALIASES@ */ {}", JSON.stringify(aliases))
    .replace("/* @GENERATION@ */ 0", String(generation))
    .replace('/* @FOREGROUND@ */ ""', JSON.stringify(foreground));
  assert.ok(!script.includes("@"), "the template has an unreplaced placeholder");
  return script;
}

let nextId = 0;
function makeWindow(desktopFileName, resourceClass, pid = 100) {
  return {
    internalId: String(++nextId),
    desktopFileName,
    resourceClass,
    pid,
    opacity: 1,
    minimized: false,
    hidden: false,
    skipTaskbar: false,
    skipSwitcher: false,
    skipPager: false,
    transientFor: null,
  };
}

/** Load the script with fakes. State requests stay pending until replyState. */
function boot(options = {}) {
  const calls = [];
  const windows = options.windows ?? [];
  const handlers = { added: [], removed: [], activated: [] };
  const timers = [];

  class QTimer {
    constructor() {
      this.interval = 0;
      this.timeout = { connect: (fn) => (this.onTimeout = fn) };
      this.active = false;
      timers.push(this);
    }
    start() {
      this.active = true;
    }
    stop() {
      this.active = false;
    }
    fire() {
      assert.ok(this.active);
      this.onTimeout();
    }
  }

  const workspace = {
    currentDesktop: { id: "desk" },
    activeWindow: options.active ?? null,
    windowList: () => [...windows],
    windowAdded: { connect: (fn) => handlers.added.push(fn) },
    windowRemoved: { connect: (fn) => handlers.removed.push(fn) },
    windowActivated: { connect: (fn) => handlers.activated.push(fn) },
    raiseWindow: (window) => calls.push(["raise", window]),
  };

  function callDBus(...args) {
    calls.push(args);
    if (args[3] === "SaveWindowSnapshots") {
      if (options.failSave) {
        args.at(-1)(false);
        return;
      }
      const commit = () => {
        if (options.journal) options.journal.value = args[6];
        args.at(-1)(true);
      };
      if (options.defer) options.defer.push(commit);
      else commit();
    }
    if (args[3] === "HiddenWindows") {
      args[args.length - 1](!options.rejectHidden);
    }
    if (args[3] === "MediaWindows") {
      args.at(-1)(!options.rejectMediaWindows);
    }
    if (args[3] === "WindowEvent") {
      args[args.length - 1](options.windowEventReply ?? !options.rejectWindowEvent);
    }
  }

  vm.runInContext(
    render(options),
    vm.createContext({ workspace, callDBus, QTimer, Date: options.Date ?? Date }),
  );
  const [retryTimer, watchTimer] = timers;
  return { calls, windows, handlers, retryTimer, watchTimer, workspace, options };
}

function methodCalls(env, method) {
  return env.calls.filter((call) => call[3] === method);
}

function replyState(env, payload = env.options.state) {
  methodCalls(env, "WaitWindowState").at(-1).at(-1)(JSON.stringify(payload));
}

test("an idle state watch applies a new revision without waiting for a timer", () => {
  const window = makeWindow("app", "app");
  const env = boot({ windows: [window] });
  env.retryTimer.fire();
  assert.equal(env.retryTimer.active, false);
  assert.equal(env.watchTimer.interval, 6000);
  assert.equal(methodCalls(env, "WaitWindowState").length, 1);

  replyState(env, [1, 1, [], [], [], ""]);
  assert.equal(env.retryTimer.active, false);
  assert.equal(methodCalls(env, "WaitWindowState").length, 2);

  replyState(env, [1, 2, ["app"], [], [], ""]);
  assert.equal(window.opacity, 0);
  assert.deepEqual(methodCalls(env, "WaitWindowState").at(-1).slice(4, 6), ["1", "2"]);
  assert.equal(methodCalls(env, "WindowState").length, 0);
});

test("an unanswered state watch is renewed and its late reply is ignored", () => {
  const window = makeWindow("app", "app");
  const env = boot({ windows: [window] });
  const lateReply = methodCalls(env, "WaitWindowState")[0].at(-1);
  env.watchTimer.fire();
  lateReply(JSON.stringify([1, 3, ["app"], [], [], ""]));
  assert.equal(window.opacity, 1);
  assert.equal(methodCalls(env, "WaitWindowState").length, 2);

  replyState(env, [1, 2, ["app"], [], [], ""]);
  assert.equal(window.opacity, 0);
  assert.deepEqual(methodCalls(env, "WaitWindowState").at(-1).slice(4, 6), ["1", "2"]);
});

test("an empty activation reports focus loss while the state watch is pending", () => {
  const window = makeWindow("app", "app");
  const env = boot({ locked: ["app"], allowed: ["app"], windows: [window], active: window });
  env.retryTimer.fire();
  env.workspace.activeWindow = null;
  env.handlers.activated[0](null);
  assert.equal(env.retryTimer.interval, 250);
  env.retryTimer.fire();
  assert.equal(methodCalls(env, "WindowEvent").at(-1)[6], "unfocused");
  assert.equal(methodCalls(env, "WaitWindowState").length, 1);
});

test("the media inventory reports background PIDs and retries a rejected snapshot", () => {
  const hidden = makeWindow("app", "app", 101);
  const allowed = makeWindow("other", "other", 102);
  const unrelated = makeWindow("unprotected", "unprotected", 103);
  const env = boot({
    locked: ["app", "other"],
    allowed: ["other"],
    windows: [hidden, allowed, unrelated],
    rejectMediaWindows: true,
  });
  const expected = [[101, "app"], [102, "other"], [103, ""]];
  assert.deepEqual(JSON.parse(methodCalls(env, "MediaWindows").at(-1)[6]), expected);
  env.options.rejectMediaWindows = false;
  env.retryTimer.fire();
  assert.equal(env.retryTimer.active, false);
  const reports = methodCalls(env, "MediaWindows");
  assert.equal(reports.length, 2);
  assert.deepEqual(JSON.parse(reports[1][6]), expected);

  env.windows.push(makeWindow("other", "other", 101));
  env.handlers.added[0](env.windows.at(-1));
  assert.deepEqual(JSON.parse(methodCalls(env, "MediaWindows").at(-1)[6]),
    [[101, ""], [102, "other"], [103, ""]]);
});

test("an unprotected window sharing a PID prevents media attribution", () => {
  const hidden = makeWindow("app", "app", 101);
  const unrelated = makeWindow("unprotected", "unprotected", 101);
  const env = boot({ locked: ["app"], windows: [hidden, unrelated] });
  assert.deepEqual(JSON.parse(methodCalls(env, "MediaWindows")[0][6]), [[101, ""]]);
});

test("a locked app's window is concealed in every surface", () => {
  const window = makeWindow("org.kde.kate", "kate");
  const env = boot({ locked: ["org.kde.kate"], windows: [window] });
  assert.equal(window.opacity, 0);
  assert.equal(window.minimized, true);
  assert.equal(window.skipTaskbar, true);
  assert.equal(window.skipSwitcher, true);
  assert.equal(window.skipPager, true);

  const checked = methodCalls(env, "WindowsChecked");
  assert.equal(checked.length, 1);
  assert.deepEqual(checked[0].slice(4, 7), ["1", "1", "1"]);
  assert.equal(checked[0][7], "", "a fully concealed window has no missed app");

  const hidden = methodCalls(env, "HiddenWindows");
  assert.equal(hidden.length, 1);
  assert.equal(hidden[0][6], "1\torg.kde.kate");
});

test("a window the script could not conceal is named in the report", () => {
  const window = makeWindow("org.kde.kate", "kate");
  // KWin accepted the hide() calls but did not give this window the switcher
  // flag, so it is not concealed even though it looks hidden.
  Object.defineProperty(window, "skipSwitcher", {
    get: () => false,
    set: () => {},
  });
  const env = boot({ locked: ["org.kde.kate"], windows: [window] });
  const checked = methodCalls(env, "WindowsChecked");
  assert.deepEqual(checked[0].slice(4, 8), ["1", "1", "0", "1\torg.kde.kate"]);
});

test("a rejected hidden-window report is sent again", () => {
  const window = makeWindow("org.kde.kate", "kate");
  const env = boot({
    locked: ["org.kde.kate"],
    windows: [window],
    rejectHidden: true,
  });
  assert.equal(methodCalls(env, "HiddenWindows").length, 1);
  env.retryTimer.fire();
  assert.equal(methodCalls(env, "HiddenWindows").length, 2);
});

test("a rejected focus report is sent again", () => {
  const window = makeWindow("org.kde.kate", "kate");
  const env = boot({
    locked: ["org.kde.kate"],
    windows: [window],
    active: window,
    rejectWindowEvent: true,
  });
  assert.equal(methodCalls(env, "WindowEvent").length, 1);
  env.retryTimer.fire();
  assert.equal(methodCalls(env, "WindowEvent").length, 2);
});

test("a wrapped rejection is retried", () => {
  const active = makeWindow("app", "app");
  const env = boot({ locked: ["app"], active, windows: [active], windowEventReply: [false] });
  env.retryTimer.fire();
  assert.equal(methodCalls(env, "WindowEvent").length, 2);
});

test("a refocus in another process supersedes the app's rejected unfocus", () => {
  const first = makeWindow("app", "app", 1);
  const second = makeWindow("app", "app", 2);
  const env = boot({ locked: ["app"], allowed: ["app"], active: first, windows: [first, second] });
  env.options.rejectWindowEvent = true;
  env.handlers.activated[0](makeWindow("other", "other"));
  env.options.rejectWindowEvent = false;
  env.workspace.activeWindow = second;
  env.handlers.activated[0](second);
  env.retryTimer.fire();
  assert.equal(methodCalls(env, "WindowEvent").at(-1)[6], "focused");
});

test("a rejected close report is sent again", () => {
  const window = makeWindow("org.kde.kate", "kate");
  const env = boot({
    locked: ["org.kde.kate"],
    windows: [window],
    rejectWindowEvent: true,
  });
  env.windows.splice(0, 1);
  env.handlers.removed.forEach((fn) => fn(window));
  assert.equal(methodCalls(env, "WindowEvent").length, 1);
  env.retryTimer.fire();
  assert.equal(methodCalls(env, "WindowEvent").length, 2);
});

test("an app id that would split the report line is left out", () => {
  const window = makeWindow("a\nb", "a\nb");
  Object.defineProperty(window, "skipSwitcher", {
    get: () => false,
    set: () => {},
  });
  const env = boot({ locked: ["a\nb"], windows: [window] });
  const checked = methodCalls(env, "WindowsChecked");
  assert.deepEqual(checked[0].slice(4, 8), ["1", "1", "0", ""]);
});

test("an allowed app is left visible", () => {
  const window = makeWindow("org.kde.kate", "kate");
  boot({ locked: ["org.kde.kate"], allowed: ["org.kde.kate"], windows: [window] });
  assert.equal(window.opacity, 1);
  assert.equal(window.minimized, false);
  assert.equal(window.skipTaskbar, false);
});

test("resourceClass matches when desktopFileName does not", () => {
  const window = makeWindow("something.else", "org.kde.kate");
  boot({ locked: ["org.kde.kate"], windows: [window] });
  assert.equal(window.opacity, 0);
  assert.equal(window.minimized, true);
});

test("a window alias maps a short app id to the protected app", () => {
  const window = makeWindow("wechat", "wechat");
  const env = boot({
    locked: ["com.tencent.wechat"],
    aliases: { wechat: "com.tencent.wechat" },
    windows: [window],
  });
  assert.equal(window.opacity, 0);
  assert.equal(window.minimized, true);
  // Reports and hides carry the desktop id, not the window's short id.
  assert.equal(methodCalls(env, "HiddenWindows")[0][6], "1\tcom.tencent.wechat");
});

test("a window alias applies to the resource class too", () => {
  const window = makeWindow("something.else", "wechat");
  boot({
    locked: ["com.tencent.wechat"],
    aliases: { wechat: "com.tencent.wechat" },
    windows: [window],
  });
  assert.equal(window.opacity, 0);
});

test("an alias from a new state revision hides a newly matching window", () => {
  const window = makeWindow("wechat", "wechat");
  const env = boot({ windows: [window] });
  assert.equal(window.opacity, 1);
  env.options.state = [
    1,
    2,
    ["com.tencent.wechat"],
    [],
    [],
    "",
    { wechat: "com.tencent.wechat" },
  ];
  replyState(env);
  assert.equal(window.opacity, 0);
  assert.equal(window.minimized, true);
});

test("an app id with a quote still runs", () => {
  const window = makeWindow('a"b', 'a"b');
  boot({ locked: ['a"b'], windows: [window] });
  assert.equal(window.opacity, 0);
});

test("a window hidden by an earlier generation is restored", () => {
  const window = makeWindow("old.app", "old");
  window.opacity = 0.75;
  window.skipPager = true;
  window.minimized = true;
  const journal = { value: "[]" };
  boot({ locked: ["old.app"], windows: [window], journal });
  assert.equal(window.opacity, 0);
  boot({ restore: ["old.app"], windows: [window], journal, generation: 2 });
  assert.equal(window.opacity, 0.75);
  assert.equal(window.minimized, true);
  assert.equal(window.skipTaskbar, false);
  assert.equal(window.skipPager, true);
  assert.equal(journal.value, "[]");
});

test("a window the user minimized by hand stays minimized", () => {
  const window = makeWindow("unrelated.app", "unrelated");
  window.minimized = true;
  boot({ windows: [window] });
  assert.equal(window.opacity, 1);
  assert.equal(window.minimized, true);
});

test("a new window of a locked app is concealed", () => {
  const env = boot({ locked: ["org.kde.kate"], windows: [] });
  const window = makeWindow("org.kde.kate", "kate");
  env.windows.push(window);
  env.handlers.added[0](window);
  assert.equal(window.opacity, 0);
  assert.equal(window.minimized, true);
});

test("the last window of a protected app reports its close", () => {
  const window = makeWindow("org.kde.motrix", "motrix");
  const env = boot({
    locked: ["org.kde.motrix"],
    allowed: ["org.kde.motrix"],
    windows: [window],
  });
  // The first pass records what was already open and reports nothing.
  assert.equal(
    methodCalls(env, "WindowEvent").filter((call) => call[6] === "closed").length,
    0,
  );
  env.windows.pop();
  env.handlers.removed[0](window);
  const closed = methodCalls(env, "WindowEvent").filter((call) => call[6] === "closed");
  assert.equal(closed.length, 1);
  assert.deepEqual(closed[0].slice(4, 7), ["org.kde.motrix", "", "closed"]);
  // A repeated removal does not ask the agent to hide the app again.
  env.handlers.removed[0](window);
  assert.equal(
    methodCalls(env, "WindowEvent").filter((call) => call[6] === "closed").length,
    1,
  );
});

test("a close is reported even when the app has no window permission", () => {
  const window = makeWindow("org.kde.kate", "kate");
  const env = boot({ locked: ["org.kde.kate"], windows: [window] });
  env.windows.pop();
  env.handlers.removed[0](window);
  // The script's window state can lag a grant, so the report cannot depend
  // on the cached permission. The agent's Hide is a no-op without one.
  assert.equal(
    methodCalls(env, "WindowEvent").filter((call) => call[6] === "closed").length,
    1,
  );
});

test("closing one of several windows leaves the app open", () => {
  const first = makeWindow("org.kde.kate", "kate");
  const second = makeWindow("org.kde.kate", "kate");
  const env = boot({
    locked: ["org.kde.kate"],
    allowed: ["org.kde.kate"],
    windows: [first, second],
  });
  env.windows.pop();
  env.handlers.removed[0](second);
  assert.equal(
    methodCalls(env, "WindowEvent").filter((call) => call[6] === "closed").length,
    0,
  );
  env.windows.pop();
  env.handlers.removed[0](first);
  assert.equal(
    methodCalls(env, "WindowEvent").filter((call) => call[6] === "closed").length,
    1,
  );
});

test("a window the app hides without destroying reports a close", () => {
  const window = makeWindow("org.kde.motrix", "motrix");
  let hiddenChanged;
  window.hiddenChanged = { connect(fn) { hiddenChanged = fn; } };
  const env = boot({
    locked: ["org.kde.motrix"],
    allowed: ["org.kde.motrix"],
    windows: [window],
  });
  window.hidden = true;
  hiddenChanged();
  const closed = methodCalls(env, "WindowEvent").filter((call) => call[6] === "closed");
  assert.equal(closed.length, 1);
  assert.deepEqual(closed[0].slice(4, 7), ["org.kde.motrix", "", "closed"]);
});

test("focus loss and gain are reported for protected apps", () => {
  const kate = makeWindow("org.kde.kate", "kate", 100);
  const terminal = makeWindow("org.kde.konsole", "konsole", 200);
  const env = boot({
    locked: ["org.kde.kate"],
    windows: [kate, terminal],
    active: kate,
  });
  const focused = methodCalls(env, "WindowEvent").filter((call) => call[6] === "focused");
  assert.deepEqual(focused[0].slice(4, 7), ["org.kde.kate", "100", "focused"]);

  env.workspace.activeWindow = terminal;
  env.handlers.activated[0](terminal);
  const unfocused = methodCalls(env, "WindowEvent").filter((call) => call[6] === "unfocused");
  assert.deepEqual(unfocused[0].slice(4, 7), ["org.kde.kate", "100", "unfocused"]);
});

test("activating a locked window requests a restore after concealing it", () => {
  const kate = makeWindow("org.kde.kate", "kate");
  const env = boot({ locked: ["org.kde.kate"], windows: [kate] });
  const before = methodCalls(env, "WindowEvent").length;
  env.workspace.activeWindow = kate;
  env.handlers.activated[0](kate);
  assert.equal(kate.opacity, 0);
  assert.equal(kate.minimized, true);
  assert.equal(methodCalls(env, "WindowEvent").length, before);
  const restore = methodCalls(env, "RestoreActivatedWindow");
  assert.equal(restore.length, 1);
  assert.equal(restore[0][4], "org.kde.kate");
});

test("a focus change caused by concealing a window does not request a restore", () => {
  const kate = makeWindow("org.kde.kate", "kate");
  const terminal = makeWindow("org.kde.konsole", "konsole");
  const env = boot({
    windows: [kate, terminal],
    active: kate,
    state: [1, 2, ["org.kde.kate", "org.kde.konsole"], [], [], ""],
  });
  let minimized = false;
  Object.defineProperty(kate, "minimized", {
    get: () => minimized,
    set: (value) => {
      minimized = value;
      env.workspace.activeWindow = terminal;
      env.handlers.activated[0](terminal);
    },
  });
  replyState(env);
  assert.equal(kate.minimized, true);
  assert.equal(terminal.minimized, true);
  assert.equal(methodCalls(env, "RestoreActivatedWindow").length, 0);
});

test("a reopened locked window waits for concealment before requesting a restore", () => {
  const kate = makeWindow("org.kde.kate", "kate");
  const defer = [];
  const env = boot({ locked: ["org.kde.kate"], defer });
  env.windows.push(kate);
  env.handlers.added[0](kate);
  env.handlers.activated[0](kate);
  assert.equal(methodCalls(env, "RestoreActivatedWindow").length, 0);
  defer.shift()();
  assert.equal(kate.opacity, 0);
  assert.equal(kate.minimized, true);
  assert.equal(methodCalls(env, "RestoreActivatedWindow")[0][4], "org.kde.kate");
});

test("activating an allowed window asks for no restore", () => {
  const kate = makeWindow("org.kde.kate", "kate");
  const env = boot({
    locked: ["org.kde.kate"],
    allowed: ["org.kde.kate"],
    windows: [kate],
  });
  env.workspace.activeWindow = kate;
  env.handlers.activated[0](kate);
  assert.equal(kate.opacity, 1);
  assert.equal(kate.minimized, false);
  assert.equal(methodCalls(env, "RestoreActivatedWindow").length, 0);
});

test("a state revision applies a new protection list", () => {
  const kate = makeWindow("org.kde.kate", "kate");
  const env = boot({
    windows: [kate],
    state: [1, 2, ["org.kde.kate"], [], [], ""],
  });
  assert.equal(kate.opacity, 1);
  replyState(env);
  assert.equal(kate.opacity, 0);
  assert.equal(kate.minimized, true);
  const checked = methodCalls(env, "WindowsChecked");
  assert.equal(checked.at(-1)[4], "2");
});

test("a foreground app is raised and activated", () => {
  const kate = makeWindow("org.kde.kate", "kate");
  const env = boot({
    locked: ["org.kde.kate"],
    windows: [kate],
    state: [1, 2, ["org.kde.kate"], ["org.kde.kate"], [], "org.kde.kate"],
  });
  assert.equal(kate.minimized, true);
  replyState(env);
  assert.equal(kate.minimized, false);
  assert.equal(kate.opacity, 1);
  assert.equal(env.workspace.activeWindow, kate);
  assert.ok(env.calls.some((call) => call[0] === "raise" && call[1] === kate));
});

test("a transient follows its protected ancestor for concealment and inventory", () => {
  const parent = makeWindow("app", "app");
  const child = makeWindow("", "");
  const dialog = makeWindow("", "");
  dialog.transientFor = child;
  child.transientFor = parent;
  const env = boot({ locked: ["app"], windows: [parent, child, dialog] });
  assert.ok(dialog.minimized);
  assert.deepEqual(methodCalls(env, "WindowsChecked")[0].slice(5, 7), ["3", "3"]);
  assert.equal(methodCalls(env, "HiddenWindows")[0][6], "3\tapp");
  env.handlers.activated[0](dialog);
  assert.equal(methodCalls(env, "RestoreActivatedWindow").at(-1)[4], "app");
});

test("a separately identified application keeps its own window policy", () => {
  const parent = makeWindow("app", "app");
  const other = makeWindow("other.app", "other", 200);
  other.transientFor = parent;
  boot({ locked: ["app", "other.app"], allowed: ["other.app"], windows: [parent, other] });
  assert.equal(other.minimized, false);
  boot({ locked: ["app"], windows: [parent, other] });
  assert.equal(other.minimized, false);
});


test("a newly assigned transient parent updates the window and its descendants", () => {
  const parent = makeWindow("app", "app");
  const child = makeWindow("", "");
  let changed;
  child.transientChanged = { connect(fn) { changed = fn; } };
  const grandchild = makeWindow("", "");
  grandchild.transientFor = child;
  boot({ locked: ["app"], windows: [parent, child, grandchild] });
  assert.equal(grandchild.minimized, false);
  child.transientFor = parent;
  changed();
  assert.equal(grandchild.minimized, true);
});


test("a hidden-looking unrelated window keeps all its properties", () => {
  const w = makeWindow("other", "other");
  Object.assign(w, { opacity: 0, minimized: true, skipTaskbar: true, skipPager: true, skipSwitcher: true });
  const before = { ...w };
  boot({ locked: ["app"], windows: [w] });
  assert.deepEqual(w, before);
});

test("a closed window cannot pass its snapshot to a new window of the same app", () => {
  const old = makeWindow("app", "app");
  old.opacity = 0.4;
  const defer = [];
  const journal = { value: "[]" };
  const env = boot({ locked: ["app"], windows: [old], journal, defer });
  assert.equal(old.opacity, 0.4);
  assert.equal(methodCalls(env, "WindowsChecked").length, 0);
  env.windows.pop();
  env.handlers.removed[0](old);
  const next = makeWindow("app", "app");
  env.windows.push(next);
  env.handlers.added[0](next);
  while (defer.length) defer.shift()();
  assert.equal(next.opacity, 0);
  assert.deepEqual(JSON.parse(journal.value).map(([id]) => id), [next.internalId]);
  boot({ windows: [next], journal, generation: 2 });
  assert.equal(next.opacity, 1);
  assert.equal(journal.value, "[]");
});

test("explicit restore activates a visible window and preserves its minimized sibling", () => {
  const minimized = makeWindow("app", "app");
  minimized.minimized = true;
  const visible = makeWindow("app", "app");
  const env = boot({ locked: ["app"], windows: [minimized, visible],
    state: [1, 2, ["app"], ["app"], [], "app"] });
  replyState(env);
  assert.equal(minimized.minimized, true);
  assert.equal(env.workspace.activeWindow, visible);
});

test("explicit restore opens one minimized main window when none is visible", () => {
  const hidden = makeWindow("app", "app");
  hidden.hidden = true;
  const dialog = makeWindow("app", "app");
  const main = makeWindow("app", "app");
  const sibling = makeWindow("app", "app");
  dialog.transientFor = main;
  for (const window of [hidden, main, sibling]) window.normalWindow = true;
  const windows = [hidden, dialog, main, sibling];
  for (const window of windows) window.minimized = true;

  const env = boot({ locked: ["app"], windows });
  // Authentication can restore the snapshot before the activation arrives.
  env.options.state = [1, 2, ["app"], ["app"], [], ""];
  replyState(env);
  assert.equal(main.opacity, 1);
  assert.equal(main.minimized, true);

  env.options.state = [1, 3, ["app"], ["app"], [], "app"];
  replyState(env);
  assert.equal(env.workspace.activeWindow, main);
  assert.equal(main.minimized, false);
  assert.deepEqual([hidden, dialog, sibling].map((window) => window.minimized), [true, true, true]);
});

test("a concealed known window missing from the journal is restored, an unrelated one is not", () => {
  const app = makeWindow("app", "app");
  const unrelated = makeWindow("unrelated", "unrelated");
  for (const w of [app, unrelated]) {
    Object.assign(w, { minimized: true, opacity: 0, skipTaskbar: true, skipPager: true, skipSwitcher: true });
  }
  boot({ locked: ["app"], allowed: ["app"], windows: [app, unrelated] });
  assert.equal(app.opacity, 1);
  assert.equal(unrelated.opacity, 0);
});

test("a corrupt snapshot journal starts empty instead of failing the script", () => {
  const window = makeWindow("app", "app");
  const journal = { value: "{" };
  boot({ locked: ["app"], windows: [window], journal });
  assert.equal(window.opacity, 0);
  assert.equal(window.minimized, true);
  const written = JSON.parse(journal.value);
  assert.ok(Array.isArray(written));
  assert.equal(written.length, 1);
});

test("a snapshot with the wrong shape is ignored", () => {
  const window = makeWindow("app", "app");
  const journal = {
    value: JSON.stringify([[String(window.internalId), { opacity: "zero" }]]),
  };
  boot({ locked: ["app"], windows: [window], journal });
  assert.equal(window.opacity, 0);
  const written = JSON.parse(journal.value);
  assert.equal(written.length, 1);
  assert.equal(written[0][1].opacity, 1);
});

test("a snapshot that cannot be saved still conceals after a bounded retry", () => {
  let now = 0;
  class ClockDate extends Date {
    static now() {
      return now;
    }
  }
  const window = makeWindow("app", "app");
  window.opacity = 0.4;
  const journal = { value: "[]" };
  const env = boot({
    locked: ["app"],
    windows: [window],
    journal,
    failSave: true,
    Date: ClockDate,
  });
  assert.equal(window.opacity, 0.4);
  // Two retries, then the third save attempt gives up and conceals with the
  // captured original still in memory.
  for (let i = 0; i < 2; i++) {
    now += 500;
    env.retryTimer.fire();
  }
  assert.equal(window.opacity, 0);
  assert.equal(window.minimized, true);
  assert.equal(journal.value, "[]");

  // Unlocking in the same generation restores the captured values.
  env.options.state = [1, 2, ["app"], ["app"], [], ""];
  now += 500;
  replyState(env);
  assert.equal(window.opacity, 0.4);
  assert.equal(window.minimized, false);
});

test("a corrupt journal migrates a concealed known window back", () => {
  const window = makeWindow("app", "app");
  Object.assign(window, {
    opacity: 0,
    minimized: true,
    skipTaskbar: true,
    skipSwitcher: true,
    skipPager: true,
  });
  const journal = { value: "{" };
  boot({
    locked: ["app"],
    allowed: ["app"],
    windows: [window],
    journal,
  });
  assert.equal(window.opacity, 1);
  assert.equal(window.minimized, false);
});

test("a concealed window missing from a valid journal is recovered when allowed", () => {
  let now = 0;
  class ClockDate extends Date {
    static now() {
      return now;
    }
  }
  const window = makeWindow("app", "app");
  window.opacity = 0.4;
  const journal = { value: "[]" };
  const env = boot({
    locked: ["app"],
    windows: [window],
    journal,
    failSave: true,
    Date: ClockDate,
  });
  // The save cannot complete, so the fallback conceals with the values in
  // memory while the older empty journal stays on disk.
  for (let i = 0; i < 2; i++) {
    now += 500;
    env.retryTimer.fire();
  }
  assert.equal(window.opacity, 0);
  assert.equal(window.minimized, true);
  assert.equal(journal.value, "[]");

  // A fresh generation reads the valid empty journal and finds a concealed
  // known window. It recovers the window with the defaults.
  boot({
    locked: ["app"],
    allowed: ["app"],
    windows: [window],
    journal,
    generation: 2,
  });
  assert.equal(window.opacity, 1);
  assert.equal(window.minimized, false);
  assert.equal(journal.value, "[]");
});

test("a concealed window missing from a valid journal stays hidden while locked", () => {
  const window = makeWindow("app", "app");
  Object.assign(window, {
    opacity: 0,
    minimized: true,
    skipTaskbar: true,
    skipSwitcher: true,
    skipPager: true,
  });
  const journal = { value: "[]" };
  const env = boot({
    locked: ["app"],
    windows: [window],
    journal,
    generation: 2,
  });
  // The recovery records the defaults, but the app is still locked.
  assert.equal(window.opacity, 0);
  assert.equal(window.minimized, true);
  assert.notEqual(journal.value, "[]");

  env.options.state = [2, 3, ["app"], ["app"], [], ""];
  replyState(env);
  assert.equal(window.opacity, 1);
  assert.equal(window.minimized, false);
  assert.equal(journal.value, "[]");
});

test("a restore that KWin delays is retried", () => {
  let now = 0;
  class ClockDate extends Date {
    static now() {
      return now;
    }
  }
  const window = makeWindow("app", "app");
  let minimized = false;
  let blockRestore = true;
  Object.defineProperty(window, "minimized", {
    get: () => minimized,
    set: (value) => {
      if (value === false && blockRestore) return;
      minimized = value;
    },
  });
  const env = boot({
    locked: ["app"],
    windows: [window],
    journal: { value: "[]" },
    Date: ClockDate,
  });
  assert.equal(window.opacity, 0);
  assert.equal(minimized, true);

  // Unlock: the first restore is blocked, so the script keeps the original
  // and schedules a retry.
  env.options.state = [1, 2, ["app"], ["app"], [], ""];
  now += 250;
  replyState(env);
  assert.equal(minimized, true);

  blockRestore = false;
  now += 500;
  env.retryTimer.fire();
  assert.equal(minimized, false);
});

test("Dolphin caption, open, and activation events report DolphinActivity", () => {
  const captionListeners = [];
  const classListeners = [];
  const existing = makeWindow("org.kde.dolphin", "dolphin", 420);
  existing.captionChanged = { connect: (fn) => captionListeners.push(fn) };
  const other = makeWindow("org.kde.kate", "kate", 421);
  const env = boot({ windows: [existing, other] });

  // Existing windows connect captionChanged without firing on boot.
  assert.equal(methodCalls(env, "DolphinActivity").length, 0);
  assert.equal(captionListeners.length, 1);

  captionListeners[0]();
  assert.deepEqual(
    methodCalls(env, "DolphinActivity").map((call) => call.slice(4, 6)),
    [["420", "1"]],
  );

  // Non-Dolphin activation does not report DolphinActivity.
  for (const handler of env.handlers.activated) handler(other);
  assert.equal(methodCalls(env, "DolphinActivity").length, 1);

  // A new window that acquires Dolphin's desktopFileName after windowAdded
  // reports once and starts watching captionChanged.
  const late = makeWindow("", "", 422);
  late.desktopFileNameChanged = { connect: (fn) => classListeners.push(fn) };
  late.captionChanged = { connect: (fn) => captionListeners.push(fn) };
  env.windows.push(late);
  for (const handler of env.handlers.added) handler(late);
  assert.equal(methodCalls(env, "DolphinActivity").length, 1);

  late.desktopFileName = "org.kde.dolphin";
  for (const fn of classListeners) fn();
  assert.equal(captionListeners.length, 2);
  assert.deepEqual(
    methodCalls(env, "DolphinActivity").map((call) => call.slice(4, 6)),
    [
      ["420", "1"],
      ["422", "2"],
    ],
  );

  captionListeners[1]();
  assert.equal(methodCalls(env, "DolphinActivity").length, 3);
});

test("a locked Dolphin window does not report DolphinActivity", () => {
  const captionListeners = [];
  const dolphin = makeWindow("org.kde.dolphin", "dolphin", 430);
  dolphin.captionChanged = { connect: (fn) => captionListeners.push(fn) };
  const env = boot({
    locked: ["org.kde.dolphin"],
    windows: [dolphin],
    journal: { value: "[]" },
  });
  captionListeners[0]();
  assert.equal(methodCalls(env, "DolphinActivity").length, 0);
});
