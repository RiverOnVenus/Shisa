<script>
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { flip } from "svelte/animate";
  import { cubicOut } from "svelte/easing";
  import { onMount, tick, untrack } from "svelte";
  import { fade, fly, slide } from "svelte/transition";
  import Diagnostics from "./Diagnostics.svelte";
  import FileChanges from "./FileChanges.svelte";
  import {
    ago,
    detail,
    formatFaillockBanner,
    formatFaillockRemaining,
    gracePresets,
    iconPixels,
    isPreset,
    isRelockPreset,
    kindText,
    matches,
    outcomeClass,
    reasonText,
    relockPresets,
  } from "./format.js";
  import {
    createTranslator,
    languageFromTag,
    languages,
    plural,
  } from "./i18n.js";
  import { fold, motionMs, pageIn, paintTheme } from "./motion.js";

  let { language: initialLanguage = "en" } = $props();
  // The language is read once when the window mounts. Later changes come
  // from the selector below, so the prop is deliberately not reactive.
  let lang = $state(untrack(() => languageFromTag(initialLanguage)));
  const t = $derived(createTranslator(lang));

  const win = getCurrentWindow();
  const edges = [
    ["n", "North"], ["s", "South"], ["e", "East"], ["w", "West"],
    ["ne", "NorthEast"], ["nw", "NorthWest"], ["se", "SouthEast"], ["sw", "SouthWest"],
  ];
  const filters = ["all", "protected", "unlocked"];
  // The account that holds the app-lock password, as created by
  // data/shisa-lock.sysusers. The first run has no password yet,
  // and every authentication fails until root sets one.
  const adminUser = "shisa-lock";

  let apps = $state([]); // {id, name, icon, protected, unlocked, paths, effective}
  // Until the first list read finishes, the sidebar shows nothing rather than
  // a false "no apps" state.
  let appsReady = $state(false);
  let query = $state("");
  let filter = $state("all");
  let currentId = $state(null);
  // The row that owns the sidebar list's single tab stop.
  let rovingId = $state(null);
  let viewEl;
  // "app" is the selected application's page, "general" the shared settings,
  // "activity" the live list of the daemon's launch decisions.
  let page = $state("app");

  // App page. `ready` keeps the controls hidden until the daemon answered, so
  // they never show defaults and then jump.
  // notifications is null when the daemon predates the option or the
  // read failed, and the page then leaves the control out.
  let config = $state({ grace: 300, autostart: false, relock: 0, notifications: null, protected: false, ready: false });
  let resolved = $state([]);
  let notes = $state([]);
  // Null while the resolve request is in flight, true on a successful read,
  // false when it failed. Only a successful empty read proves that the app
  // has no launch entry worth protecting.
  let resolveOk = $state(null);
  // Whether the grace picker shows its number field. Set when the stored value
  // is not one of the presets, or when the custom button is clicked.
  let graceApp = $state(false);
  // Whether the relock picker shows its number field.
  let relockApp = $state(false);

  let global = $state({
    grace: 300,
    clearOnLock: true,
    promptTimeout: 60,
    clipboardOnLock: null,
  });
  let graceGlobal = $state(false);
  let globalGeneration = 0;
  let newPath = $state("");
  // Bumped by every full refresh and every authenticated change, so a poll
  // that started earlier cannot put its pre-change snapshot back.
  let generation = 0;
  // Bumped by every app selection. The id alone cannot order two reads of the
  // same app, which A → B → A can start.
  let selectGeneration = 0;
  // Ticket polling does not take a full refresh generation. Track it
  // separately so concurrent focus and timer polls can only publish their
  // newest answer, including their failure state.
  let ticketGeneration = 0;
  let globalReady = $state(false);

  let busy = $state(0);
  // A change that finishes quickly must not flash a full-window sheet. The
  // overlay only appears after the work has lasted long enough to notice.
  let busyShown = $state(false);
  // What the busy overlay says. A lock takes no authentication, so it must
  // not claim to be waiting for one.
  let busyLabel = $state("");
  let error = $state("");
  // A short confirmation for an action whose only other feedback is a state
  // label far away from the button.
  let toast = $state("");
  let toastTimer = 0;
  // Rows that appeared or changed outcome since the last activity poll. The
  // class clears after the highlight has been read.
  let freshIds = $state(new Set());
  const freshTimers = new Map();
  let icons = $state({});
  // Whether shisad answered the last list request. The sidebar foot says it.
  let daemon = $state(false);
  // Whether shisa-agent owns its session bus name. The tray and window
  // hiding are separate from shisad, so they get their own line.
  let agent = $state(false);
  let appVersion = $state("");
  let agentGeneration = 0;
  let diagGeneration = 0;
  let faillockGeneration = 0;
  // The general page's search narrows the cards to those whose words it
  // holds. It reads the rendered cards, so it cannot drift from what the page
  // says.
  let settingsQuery = $state("");
  // Whether the last filter pass had a query. Clearing the query folds the
  // cards again, while a refresh without a search leaves folds the user
  // opened by hand alone.
  let wasSearching = false;
  // The language card renders before the daemon answers, so the search reads
  // it separately from the cards below it.
  let languageCard = $state(null);
  let notificationCard = $state(null);
  // The element the general page's cards live in, for the search filter.
  let settingsRoot = $state(null);
  let hintActive = $state(null);
  let hintPinned = $state(false);
  let hintFromSearch = false;

  // The activity page: the daemon's recent launch decisions and the totals
  // it keeps since it started.
  let launches = $state([]);
  let activityCounts = $state({ requests: 0, allowed: 0, denied: 0 });
  let activityNote = $state("");
  // "all" or "denied". The audit list is worth reading mostly for refusals.
  let activityFilter = $state("all");
  // The 800ms poll, the 10s tick and a page switch can overlap. Only the
  // newest read may write the list.
  let activityGeneration = 0;
  // The general page's diagnostics card, read from the daemon. Null when the
  // daemon is too old to answer.
  let diag = $state(null);
  // Active pam_faillock status for `shisa-lock`. Null when the daemon predates
  // the method or has not answered yet.
  let faillock = $state(null);
  const faillockLocked = $derived(Boolean(faillock?.known && faillock?.locked));
  // After an upgrade the old shisad keeps running until its service is
  // restarted. The two versions can then disagree about D-Bus methods and
  // settings, so say so instead of letting the window fail method by method.
  const versionMismatch = $derived(
    Boolean(diag && appVersion && diag.version !== appVersion),
  );
  // One line for the whole health state. It includes setup problems, not only
  // whether the two services answer: "Running normally" while every
  // authentication fails for a missing password is not true. Naming both
  // services only when they are healthy would repeat the same sentence in
  // every window, so the healthy case stays short and the tooltip carries the
  // breakdown.
  const health = $derived.by(() => {
    if (daemon && agent) {
      if (diag?.adminReady === false) return t("health.password");
      if (faillockLocked) return t("health.faillock");
      if (versionMismatch) return t("health.version");
      return t("health.ok");
    }
    if (!daemon && !agent) return t("health.bothOff");
    return !daemon ? t("health.daemonOff") : t("health.agentOff");
  });
  // A single level, so the dot cannot be told to be both off and warning.
  const healthLevel = $derived(
    !daemon && !agent
      ? "bad"
      : !daemon ||
          !agent ||
          diag?.adminReady === false ||
          faillockLocked ||
          versionMismatch
        ? "warn"
        : "ok",
  );
  const healthDetail = $derived.by(() => {
    const lines = [
      t(daemon ? "daemon.online" : "daemon.offline"),
      t(agent ? "agent.online" : "agent.offline"),
    ];
    if (!agent) lines.push(t("agent.hint.off"));
    if (daemon && diag?.adminReady === false) lines.push(t("health.hint.password"));
    if (daemon && faillockLocked) lines.push(t("health.hint.faillock"));
    if (versionMismatch) lines.push(t("health.hint.version"));
    return lines.join("\n");
  });
  // Locking only takes state away, so the button is pointless when nothing
  // is protected. Null means the daemon has not answered yet or is offline,
  // which is not the same as a known empty list. The tray menu applies the
  // known-empty rule on its own.
  const hasProtected = $derived(
    daemon ? apps.some((app) => app.protected) : null,
  );
  const lockAllTitle = $derived(
    hasProtected === true
      ? t("top.lockAllHint")
      : hasProtected === false
        ? t("top.lockAllNone")
        : t("daemon.offline"),
  );

  const nameOf = (id) => apps.find((a) => a.id === id)?.name ?? id;

  const current = $derived(apps.find((a) => a.id === currentId) ?? null);
  // Several desktop files can share one name; those rows show the id too.
  const nameCounts = $derived.by(() => {
    const counts = new Map();
    for (const app of apps) counts.set(app.name, (counts.get(app.name) ?? 0) + 1);
    return counts;
  });
  const visible = $derived(apps.filter((a) => matches(a, query, filter)));
  // The app page and each app's page are separate view states, not a full
  // rebuild: the action below animates the existing column so focus and a
  // half-typed search survive.
  const viewKey = $derived(page === "app" ? `app:${currentId}` : page);
  // One tab stop for the whole app list, kept on the selected row when it is
  // visible and otherwise on the first row.
  const focusableId = $derived(
    visible.some((a) => a.id === rovingId)
      ? rovingId
      : visible.some((a) => a.id === currentId)
        ? currentId
        : (visible[0]?.id ?? null),
  );
  // Configured paths that the daemon could not mark. A protected app with any
  // of these is only partly gated, which the header says plainly.
  const inactivePaths = $derived(
    (current?.paths ?? []).filter(
      (path) => !(current?.effective ?? []).includes(path),
    ),
  );
  // A successful resolve with no paths means the daemon would refuse the
  // protection request. Do not offer an action that is known to fail.
  const protectBlocked = $derived(
    config.ready &&
      !config.protected &&
      resolveOk === true &&
      resolved.length === 0,
  );
  // The audit list, newest first. The refusals-only filter keeps the rows
  // that ended without the user's yes.
  const failure = $derived([...launches].reverse().find((row) => row.app === currentId && outcomeClass(row.kind) === "bad"));
  const activityRows = $derived(
    [...launches]
      .reverse()
      .filter((row) => activityFilter === "all" || outcomeClass(row.kind) === "bad"),
  );

  function filterSettings() {
    // The language card renders before the daemon answers, so it is searched
    // with the cards the daemon fills in. Comparisons ignore case so an
    // English query matches a capitalised label.
    const cards = [
      languageCard,
      notificationCard,
      ...(settingsRoot?.querySelectorAll(".set") ?? []),
    ].filter(Boolean);
    if (!cards.length) return;
    const needle = settingsQuery.trim().toLowerCase();
    const searching = needle !== "";
    let shown = 0;
    for (const card of cards) {
      const hit = !needle || card.textContent.toLowerCase().includes(needle);
      card.hidden = !hit;
      if (hit) shown++;
    }
    // A match inside a collapsed fold would be invisible, so reveal the fold
    // that holds it. Once the search ends, routine numbers fold again.
    if (searching || wasSearching) {
      for (const card of cards) {
        for (const fold of card.querySelectorAll("details")) {
          fold.open = searching && fold.textContent.toLowerCase().includes(needle);
        }
      }
      const helpText = document.getElementById("help-timeout")?.textContent.toLowerCase();
      if (searching && helpText?.includes(needle)) {
        if (!hintActive) {
          hintActive = "timeout";
          hintPinned = true;
          hintFromSearch = true;
        }
      } else if (hintFromSearch) {
        hintActive = null;
        hintPinned = false;
        hintFromSearch = false;
      }
    }
    wasSearching = searching;
    const none = document.querySelector(".set-none");
    if (none) none.hidden = shown > 0;
  }



  function fail(e) {
    error = e instanceof Error ? e.message : String(e);
  }

  /// Show a short confirmation and then clear it. Errors stay until the user
  /// closes them; a confirmation should not linger over the next task.
  function say(message) {
    toast = message;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => (toast = ""), 2600);
  }

  async function resetScroll() {
    hintActive = null;
    hintPinned = false;
    hintFromSearch = false;
    await tick();
    if (viewEl) viewEl.scrollTop = 0;
  }

  function closeHint() {
    hintActive = null;
    hintPinned = false;
    hintFromSearch = false;
  }

  function toggleHint(id) {
    if (hintActive === id && hintPinned) {
      closeHint();
    } else {
      hintActive = id;
      hintPinned = true;
      hintFromSearch = false;
    }
  }

  const LAST_APP = "shisa.settings.lastApp";
  function readLastApp() {
    try {
      return localStorage.getItem(LAST_APP);
    } catch {
      return null;
    }
  }
  function rememberApp(id) {
    try {
      localStorage.setItem(LAST_APP, id);
    } catch {
      // A private or full store is not worth failing the page over.
    }
  }
  function preferredApp() {
    const saved = readLastApp();
    return (
      apps.find((app) => app.id === saved)?.id ?? apps[0]?.id ?? null
    );
  }

  /// Arrow keys move focus through the app list, which has a single tab stop.
  /// Enter or Space still selects, as on any button.
  function navKeys(event) {
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    const list = event.currentTarget.closest("ul.list");
    const rows = [...(list?.querySelectorAll(".row") ?? [])];
    const index = rows.indexOf(document.activeElement);
    if (index < 0) return;
    event.preventDefault();
    const next =
      event.key === "Home"
        ? 0
        : event.key === "End"
          ? rows.length - 1
          : (index + (event.key === "ArrowDown" ? 1 : -1) + rows.length) %
            rows.length;
    const id = rows[next].dataset.app;
    if (id) rovingId = id;
    rows[next].focus();
  }

  function clearFilters() {
    query = "";
    filter = "all";
  }

  function clearSettingsSearch() {
    settingsQuery = "";
    filterSettings();
  }

  /// The password is set by an administrator outside this window. Re-reading
  /// the daemon's diagnostics is enough to clear the notice. A failed read is
  /// unknown, so it keeps the notice and says that the check did not happen.
  async function recheckSetup() {
    const previous = diag;
    const failure = await loadDiag();
    // A newer diagnostics read owns the card now. That read reports its own
    // result, so this one must not announce a result from a superseded check.
    if (failure === undefined) return;
    if (failure) {
      diag = previous;
      fail(failure);
      return;
    }
    if (diag && diag.adminReady !== false) say(t("password.ready"));
    else say(t("password.missing"));
  }

  /// Re-read the daemon's `pam_faillock` status after the user clears it in a
  /// terminal. A failed or unknown read keeps the notice instead of claiming
  /// unlocked.
  async function recheckFaillock() {
    const previous = faillock;
    const failure = await loadFaillock();
    if (failure === undefined) return;
    if (failure) {
      faillock = previous;
      fail(failure);
      return;
    }
    if (!faillock?.known) {
      faillock = previous;
      fail(t("faillock.unknown"));
      return;
    }
    if (faillock.locked) say(t("faillock.stillLocked"));
    else say(t("faillock.cleared"));
  }

  /// Save a new interface language. This is the shell's own preference, so
  /// no authentication is involved. The window re-renders from `lang`, and
  /// the tray follows the same file on its own.
  async function chooseLanguage(tag) {
    if (tag === lang) return;
    try {
      await invoke("set_ui_language", { language: tag });
    } catch (e) {
      fail(e);
      return;
    }
    // Build the title from the new language directly, so it does not wait
    // for the derived translator to be recomputed.
    const title = createTranslator(tag)("app.title");
    lang = tag;
    document.documentElement.lang = tag;
    document.title = title;
    // The settings search reads the rendered cards, so re-apply it to the
    // new text once they have rendered again.
    await tick();
    filterSettings();
    // The title is cosmetic. A compositor that refuses it must not undo the
    // saved choice in the window.
    await win.setTitle(title).catch(() => {});
  }

  $effect(() => {
    document.title = t("app.title");
  });

  // Fast changes resolve without a sheet. Waiting 160ms keeps a confirmation
  // from flashing over the page for a single frame.
  $effect(() => {
    if (busy > 0) {
      const timer = setTimeout(() => (busyShown = true), 160);
      return () => {
        clearTimeout(timer);
        busyShown = false;
      };
    }
    busyShown = false;
  });

  async function refresh() {
    const gen = ++generation;
    let installed;
    let protectedList;
    try {
      [installed, protectedList] = await Promise.all([
        invoke("list_installed"),
        invoke("list_apps"),
      ]);
    } catch (error) {
      if (gen === generation) throw error;
      return false;
    }
    if (gen !== generation) return false;
    daemon = true;
    const rows = [];
    const byId = new Map();
    for (const [id, name, icon] of installed) {
      const row = { id, name: name || id, icon, protected: false, unlocked: false, paths: [], effective: [] };
      rows.push(row);
      byId.set(id, row);
    }
    for (const [id, unlocked, paths, effective] of protectedList) {
      let row = byId.get(id);
      if (!row) {
        row = { id, name: id, icon: "", protected: false, unlocked: false, paths: [], effective: [] };
        rows.push(row);
        byId.set(id, row);
      }
      row.protected = true;
      row.unlocked = unlocked;
      row.paths = paths;
      row.effective = effective;
    }
    apps = rows;
    appsReady = true;
    loadIcons(rows);
    return true;
  }

  async function loadIcons(rows) {
    // Each lookup runs on the shell's blocking pool. Asking for all of them
    // at once keeps a long app list from painting its icons one by one.
    await Promise.all(
      rows.map(async (row) => {
        if (!row.icon || row.id in icons) return;
        try {
          icons[row.id] = await invoke("icon", {
            name: row.icon,
            px: iconPixels(window.devicePixelRatio),
          });
        } catch {
          icons[row.id] = null;
        }
      }),
    );
  }

  async function select(id) {
    const gen = ++selectGeneration;
    page = "app";
    currentId = id;
    rovingId = id;
    void resetScroll();
    void loadActivity();
    newPath = "";
    rememberApp(id);
    const row = apps.find((a) => a.id === id);
    config = { grace: 0, autostart: false, relock: 0, notifications: null, protected: row?.protected === true, ready: false };
    resolved = [];
    notes = [];
    resolveOk = null;
    // Asking both at once avoids a half-loaded page. A failed resolve is
    // kept as an unknown, not as "this app cannot be protected".
    try {
      const [cfg, res, notifications] = await Promise.all([
        invoke("app_config", { appId: id }),
        invoke("resolve_app", { appId: id }).then(
          (value) => ({ ok: true, value }),
          (reason) => ({ ok: false, reason }),
        ),
        // An unknown answer hides the control rather than showing a guess.
        invoke("notification_settings", { appId: id }).catch(() => null),
      ]);
      // The user may have moved on while the daemon was answering. The
      // generation orders two reads of the same app in an A → B → A switch.
      if (gen !== selectGeneration || currentId !== id || page !== "app") return;
      config = {
        grace: cfg[0],
        autostart: cfg[1],
        relock: cfg[3],
        notifications,
        protected: cfg[2],
        ready: true,
      };
      graceApp = !isPreset(cfg[0]);
      relockApp = !isRelockPreset(cfg[3]);
      // A protected app whose desktop file is gone keeps its switch so it can
      // still be unprotected; the coverage fold carries the failed lookup.
      if (res.ok) {
        resolved = res.value[0];
        notes = res.value[1];
        resolveOk = true;
      } else {
        resolveOk = false;
        notes = [
          res.reason instanceof Error ? res.reason.message : String(res.reason),
        ];
      }
    } catch (e) {
      if (gen === selectGeneration && currentId === id && page === "app") fail(e);
    }
  }

  async function selectGeneral() {
    page = "general";
    currentId = null;
    globalReady = false;
    settingsQuery = "";
    void resetScroll();
    await Promise.all([loadGlobal(), loadDiag(), loadFaillock()]);
    // The diagnostics rows render after the daemon answers. Apply a query
    // typed while they were loading.
    await tick();
    filterSettings();
  }

  /// The live page: the daemon's recent launch decisions, polled while it is
  /// open. A row that was not there before, or whose outcome changed, is
  /// briefly highlighted so the new line is not lost in a list that moves.
  async function selectActivity() {
    page = "activity";
    currentId = null;
    void resetScroll();
    await loadActivity();
  }

  async function loadActivity() {
    if (page !== "activity" && page !== "app") return;
    const gen = ++activityGeneration;
    let rows, counts;
    try {
      [rows, ...counts] = await invoke("recent_launches");
    } catch {
      if (gen !== activityGeneration) return;
      activityNote = daemon
        ? t("activity.note.old")
        : t("activity.note.offline");
      return;
    }
    // A newer read already answered, or a poll raced the page switch.
    if (gen !== activityGeneration) return;
    if (page !== "activity" && page !== "app") return;
    activityNote = "";
    [activityCounts.requests, activityCounts.allowed, activityCounts.denied] = counts;
    // `done` came with the daemon that records when a box was answered; an
    // older one stops at `until`, and the page still renders without it.
    const previous = new Map(launches.map((row) => [row.id, row.kind]));
    const next = rows.map(([id, at, app, pid, kind, until, done]) => ({
      id,
      at,
      app,
      pid,
      kind,
      until,
      resolved_at: done ?? 0,
    }));
    // The first fill of the page is not news. Later rows mark only what
    // appeared or changed outcome, and the tint clears on its own.
    if (page === "activity" && previous.size > 0) {
      const fresh = next.filter((row) => previous.get(row.id) !== row.kind);
      if (fresh.length) {
        const ids = new Set(freshIds);
        for (const row of fresh) {
          ids.add(row.id);
          clearTimeout(freshTimers.get(row.id));
          freshTimers.set(
            row.id,
            setTimeout(() => {
              const remaining = new Set(freshIds);
              remaining.delete(row.id);
              freshIds = remaining;
              freshTimers.delete(row.id);
            }, 1200),
          );
        }
        freshIds = ids;
      }
      const live = new Set(next.map((row) => row.id));
      for (const id of [...freshIds]) {
        if (live.has(id)) continue;
        clearTimeout(freshTimers.get(id));
        freshTimers.delete(id);
        const remaining = new Set(freshIds);
        remaining.delete(id);
        freshIds = remaining;
      }
    }
    launches = next;
  }

  async function loadGlobal() {
    const gen = ++globalGeneration;
    try {
      const [grace, clearOnLock, promptTimeout] = await invoke("global_config");
      if (gen !== globalGeneration) return;
      // The clipboard option is read separately so an older daemon still
      // lets the rest of General load. Null leaves the control out.
      let clipboardOnLock = null;
      try {
        clipboardOnLock = await invoke("clipboard_on_lock");
      } catch {
        clipboardOnLock = null;
      }
      if (gen !== globalGeneration) return;
      global = { grace, clearOnLock, promptTimeout, clipboardOnLock };
      graceGlobal = !isPreset(grace);
      globalReady = true;
      // The cards render after this assignment. Wait for them so the first
      // search, possibly typed while the daemon was answering, reaches them.
      await tick();
      filterSettings();
    } catch (e) {
      if (gen === globalGeneration && page === "general") fail(e);
    }
  }

  /// The daemon's own numbers. An older daemon has no such method, and then
  /// the card says so instead of the window failing.
  async function loadDiag() {
    const gen = ++diagGeneration;
    try {
      const [
        version,
        started,
        reloaded,
        failed,
        apps,
        marked,
        config,
        adminReady,
        configFailed,
      ] = await invoke("diagnostics");
      if (gen !== diagGeneration) return undefined;
      diag = {
        version,
        started,
        reloaded,
        failed,
        apps,
        marked,
        config,
        adminReady,
        configFailed,
      };
      return null;
    } catch (e) {
      if (gen !== diagGeneration) return undefined;
      diag = null;
      return e;
    }
  }

  async function loadFaillock() {
    const gen = ++faillockGeneration;
    try {
      const reply = await invoke("faillock_status");
      if (gen !== faillockGeneration) return undefined;
      faillock = reply ?? null;
      return null;
    } catch (e) {
      if (gen !== faillockGeneration) return undefined;
      faillock = null;
      return e;
    }
  }

  /// Run a change that needs authentication and then reload what it touched.
  /// Both halves report their own error, and `after` runs once either way so
  /// a failed reload cannot leave an unhandled rejection behind.
  async function change(action, after, label = null) {
    // Keyboard activation can reach a focused control through the busy
    // overlay, which only blocks the pointer.
    if (busy > 0) return false;
    busyLabel = label ?? t("busy.auth");
    busy++;
    generation++;
    error = "";
    let ok = true;
    try {
      await action();
      if (faillockLocked) void loadFaillock();
    } catch (e) {
      ok = false;
      const previous = faillock;
      const faillockError = await loadFaillock();
      if (faillockError || !faillock?.known) faillock = previous;
      const banner = formatFaillockBanner(faillock, adminUser, t);
      if (banner) error = banner;
      else fail(e);
    }
    try {
      await after();
    } catch (e) {
      ok = false;
      fail(e);
    } finally {
      busy--;
    }
    return ok;
  }

  function setProtected(on) {
    const id = currentId;
    change(
      () => invoke("set_protected", { appId: id, on }),
      async () => {
        await refresh();
        if (currentId === id) await select(id);
      },
    );
  }

  function setGrace(seconds) {
    // A click on the value already in effect is not a change, and must not
    // open an authentication box.
    if (seconds === config.grace) return;
    const id = currentId;
    change(
      () => invoke("set_grace", { appId: id, seconds }),
      async () => {
        if (currentId === id) await select(id);
      },
    );
  }

  function setAutostart(allow) {
    if (allow === config.autostart) return;
    const id = currentId;
    change(
      () => invoke("set_autostart", { appId: id, allow }),
      async () => {
        if (currentId === id) await select(id);
      },
    );
  }

  function setRelock(seconds) {
    if (seconds === config.relock) return;
    const id = currentId;
    change(
      () => invoke("set_relock", { appId: id, seconds }),
      async () => {
        if (currentId === id) await select(id);
      },
    );
  }

  function setNotificationMode(mode) {
    if (mode === config.notifications?.mode) return;
    const id = currentId;
    change(
      () => invoke("set_notification_mode", { appId: id, mode }),
      async () => {
        if (currentId === id) await select(id);
      },
    );
  }

  function addPath() {
    const id = currentId;
    const path = newPath.trim();
    if (!path || (current?.paths ?? []).includes(path)) return;
    if (!path.startsWith("/")) {
      error = t("app.addPath.absolute");
      return;
    }
    const paths = [...(current?.paths ?? []), path];
    newPath = "";
    change(
      () => invoke("set_paths", { appId: id, paths }),
      async () => {
        await refresh();
        if (currentId === id) await select(id);
      },
    );
  }

  function removePath(path) {
    const id = currentId;
    const paths = (current?.paths ?? []).filter((p) => p !== path);
    change(
      () => invoke("set_paths", { appId: id, paths }),
      async () => {
        await refresh();
        if (currentId === id) await select(id);
      },
    );
  }

  async function lockAll() {
    if (hasProtected !== true) return;
    let report;
    const ok = await change(
      async () => {
        report = await invoke("lock", { appId: "", language: lang });
      },
      refresh,
      t("busy.lock"),
    );
    // The daemon usually closes this window on a global lock. If the signal
    // is late or missing, still confirm what happened.
    if (ok) say(report.summary);
  }

  /// Drop this app's ticket without authentication: locking only ever takes
  /// something away.
  async function lockNow() {
    const id = currentId;
    const name = nameOf(id);
    const ok = await change(
      () => invoke("lock", { appId: id }),
      syncTickets,
      t("busy.lock"),
    );
    if (ok && currentId === id) say(t("toast.locked", { app: name }));
  }

  /// Ask for a ticket now, the way `shisa unlock` does. The box answers first,
  /// then the row's unlocked mark changes.
  async function unlockNow() {
    const id = currentId;
    const name = nameOf(id);
    const ok = await change(
      () => invoke("unlock", { appId: id }),
      syncTickets,
    );
    if (ok && currentId === id) say(t("toast.authorized", { app: name }));
  }

  /// Open an app's own page from its audit row, when the app still exists.
  function openApp(id) {
    if (apps.some((app) => app.id === id)) select(id);
  }

  function setGlobalGrace(seconds) {
    if (seconds === global.grace) return;
    change(
      () => invoke("set_grace", { appId: "", seconds }),
      loadGlobal,
    );
  }

  function setClearOnLock(on) {
    change(
      () => invoke("set_clear_on_lock", { on }),
      loadGlobal,
    );
  }

  function setClipboardOnLock(on) {
    change(
      () => invoke("set_clipboard_on_lock", { on }),
      loadGlobal,
    );
  }

  function setPromptTimeout(seconds) {
    if (seconds === global.promptTimeout) return;
    change(
      () => invoke("set_prompt_timeout", { seconds }),
      loadGlobal,
    );
  }

  /// An emptied or malformed number field restores the value it showed
  /// instead of submitting 0, which would mean "authenticate every launch".
  function setNumber(input, previous, apply) {
    const text = input.value.trim();
    const value = Number(text);
    if (text === "" || !Number.isFinite(value)) {
      input.value = String(previous);
      return;
    }
    apply(value);
  }

  /// The list's protection and unlocked marks go stale as tickets expire and
  /// other tools change protection. Refresh only those fields in place, so the
  /// rows, the open page and the selection stay where they are.
  async function syncTickets() {
    const gen = generation;
    const poll = ++ticketGeneration;
    try {
      const list = await invoke("list_apps");
      // A full refresh or a change finished while this poll was in flight.
      if (gen !== generation || poll !== ticketGeneration) return;
      daemon = true;
      const protectedIds = new Set();
      let missing = false;
      for (const [id, unlocked, paths, effective] of list) {
        protectedIds.add(id);
        const row = apps.find((a) => a.id === id);
        if (row) {
          row.protected = true;
          row.unlocked = unlocked;
          row.paths = paths;
          row.effective = effective;
        } else {
          // Protected from the CLI or another window while this window was
          // open: the row does not exist yet.
          missing = true;
        }
      }
      for (const row of apps) {
        if (!protectedIds.has(row.id)) {
          row.protected = false;
          row.unlocked = false;
          row.paths = [];
          row.effective = [];
        }
      }
      if (missing && gen === generation && poll === ticketGeneration) await refresh();
      // Someone else changed protection or this page is simply older than
      // the daemon. Reload it rather than leave a switch that does the
      // opposite of what it shows.
      const row = page === "app" && currentId ? apps.find((a) => a.id === currentId) : null;
      if (row && config.ready && row.protected !== config.protected) {
        await select(currentId);
      }
    } catch {
      if (gen === generation && poll === ticketGeneration) daemon = false;
      // Keep the last good snapshot. A user action or the next tick retries.
    }
  }

  async function checkAgent() {
    const gen = ++agentGeneration;
    const available = await invoke("agent_status").catch(() => false);
    if (gen === agentGeneration) agent = available;
  }

  async function refreshTickets() {
    if (busy > 0) return;
    if (apps.length === 0) {
      // The window may have opened before shisad was running. A full refresh
      // on this tick brings the list back once it is.
      try {
        if (!(await refresh())) return;
        if (!currentId && page === "app" && apps.length) {
          const target = preferredApp();
          if (target) await select(target);
        }
      } catch {
        // Still down; the next tick tries again.
      }
      return;
    }
    await syncTickets();
  }

  onMount(() => {
    invoke("app_version")
      .then((version) => (appVersion = version))
      .catch(() => {});
    void checkAgent();
    (async () => {
      try {
        await refresh();
        await Promise.all([loadDiag(), loadFaillock()]);
        const target = preferredApp();
        // The daemon may answer after the user already chose a page or
        // another row. Initial selection must not pull them back.
        if (page === "app" && !currentId && target) await select(target);
      } catch (e) {
        daemon = false;
        appsReady = true;
        fail(e);
      }
    })();

    // The desktop's appearance comes from the XDG portal (main.rs), because
    // WebKitGTK follows GTK, which KDE keeps light under a dark Plasma. A
    // null answer means no portal or no preference, and then the media query
    // keeps deciding. main.js has already painted from that query.
    const media = matchMedia("(prefers-color-scheme: dark)");
    let followed = false;
    let themed = false;
    const paint = (dark) => {
      followed = typeof dark === "boolean";
      // The portal's first answer is still the opening paint, not a switch.
      paintTheme(followed ? dark : media.matches, !themed);
      themed = true;
    };
    const onMedia = () => {
      if (!followed) paint(null);
    };
    // A signal that arrives before the first read resolves is newer than
    // that read. Let it paint, and discard the read so it cannot put the
    // previous scheme back.
    let schemeLive = false;
    const unlisten = listen("color_scheme", (event) => {
      if (typeof event.payload === "boolean") schemeLive = true;
      paint(event.payload);
    }).catch(() => () => {});
    invoke("color_scheme")
      .then((dark) => {
        if (!schemeLive) paint(dark);
      })
      .catch(() => {
        if (!schemeLive) paint(null);
      });
    media.addEventListener("change", onMedia);

    const tick = setInterval(() => { refreshTickets(); checkAgent(); if (page === "app") loadActivity(); }, 10000);
    // The activity page follows the daemon while it is open. 800ms keeps a
    // waiting box's answer within a blink of the list.
    const live = setInterval(() => { if (page === "activity") loadActivity(); }, 800);
    const onFocus = () => { refreshTickets(); checkAgent(); };
    window.addEventListener("focus", onFocus);
    return () => {
      clearInterval(tick);
      clearInterval(live);
      clearTimeout(toastTimer);
      for (const timer of freshTimers.values()) clearTimeout(timer);
      freshTimers.clear();
      window.removeEventListener("focus", onFocus);
      media.removeEventListener("change", onMedia);
      unlisten.then((off) => off());
    };
  });
</script>

{#snippet secondsPicker(value, custom, setCustom, apply, presets, max, step)}
  <div class="val grace">
    <div class="segs">
      {#each presets as [secs, label]}
        <button
          class="opt"
          class:on={!custom && value === secs}
          aria-pressed={!custom && value === secs}
          onclick={() => {
            setCustom(false);
            apply(secs);
          }}>{label}</button>
      {/each}
      <button
        class="opt"
        class:on={custom}
        aria-pressed={custom}
        onclick={() => setCustom(true)}
      >{t("general.custom")}</button>
    </div>
    {#if custom}
      <input
        class="num"
        type="number"
        min="0"
        max={max}
        step={step}
        value={value}
        onchange={(e) => setNumber(e.currentTarget, value, apply)}
      />
      <span class="unit">{t("common.seconds")}</span>
    {/if}
  </div>
{/snippet}

{#snippet help(id, label, lines)}
  <span
    class="field-help"
    role="group"
    aria-label={t("common.helpFor", { label })}
    onpointerenter={(event) => {
      if (event.pointerType === "mouse" && !hintPinned) {
        hintActive = id;
        hintFromSearch = false;
      }
    }}
    onpointerleave={() => {
      if (!hintPinned && hintActive === id) hintActive = null;
    }}
  >
    <button
      type="button"
      class="help-toggle"
      aria-label={t("common.helpFor", { label })}
      aria-controls={`help-${id}`}
      aria-expanded={hintActive === id}
      onclick={() => toggleHint(id)}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <circle cx="8" cy="8" r="6.4" />
        <path d="M6.35 6.15a1.75 1.75 0 1 1 2.7 1.48c-.65.45-1.05.8-1.05 1.62" />
        <path d="M8 11.65v.1" />
      </svg>
    </button>
    <span class="hint-pop" id={`help-${id}`} role="tooltip" hidden={hintActive !== id}>
      {#each lines as line}
        <div class="hint-line">
          {#if typeof line === "string"}
            {line}
          {:else}
            {line.before ?? ""}<code>{line.code}</code>{line.after ?? ""}
          {/if}
        </div>
      {/each}
    </span>
  </span>
{/snippet}

<svelte:window
  onpointerdowncapture={(event) => {
    if (
      hintActive &&
      (!(event.target instanceof Element) || !event.target.closest(".field-help"))
    ) {
      closeHint();
    }
  }}
  onkeydown={(event) => {
    if (event.key === "Escape") closeHint();
  }}
  onblur={() => closeHint()}
/>

{#each edges as [id, direction]}
  <button
    class="edge edge-{id}"
    tabindex="-1"
    aria-hidden="true"
    onpointerdown={() => win.startResizeDragging(direction)}
  ></button>
{/each}

<div class="app">
  <aside class="sidebar">
    <div class="side-top" data-tauri-drag-region>
      <span class="brand" data-tauri-drag-region>
        <svg class="logo" viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
          <ellipse cx="8" cy="8" rx="6" ry="6.5" fill="none" stroke="currentColor" stroke-width="1.5"/>
          <g class="keyhole">
            <circle cx="8" cy="6.7" r="2.4"/>
            <path d="M7.05 8.1L8.95 8.1L9.3 12.25L6.7 12.25Z"/>
          </g>
        </svg>
        <span>Shisa</span>
      </span>
    </div>

    <div class="side-scroll">
      <input
        class="search"
        type="search"
        spellcheck="false"
        autocomplete="off"
        aria-label={t("sidebar.search")}
        placeholder={t("sidebar.search")}
        bind:value={query}
        onkeydown={(event) => {
          if (event.key === "Escape" && query) {
            event.preventDefault();
            query = "";
          }
        }}
      />

      <div class="segs filters">
        {#each filters as key}
          <button
            class="opt"
            class:on={filter === key}
            aria-pressed={filter === key}
            onclick={() => (filter = key)}
          >{t(`filters.${key}`)}</button>
        {/each}
      </div>

      <div class="nav-gl">{t("sidebar.group")}</div>
      <ul class="list">
        {#each visible as app (app.id)}
          <li
            in:fade={{ duration: motionMs(120) }}
            animate:flip={{ duration: motionMs(140), easing: cubicOut }}
          >
            <button
              class="row"
              class:subbed={(nameCounts.get(app.name) ?? 0) > 1}
              class:on={page === "app" && app.id === currentId}
              data-app={app.id}
              tabindex={app.id === focusableId ? 0 : -1}
              aria-current={page === "app" && app.id === currentId ? "page" : undefined}
              onfocus={() => (rovingId = app.id)}
              onkeydown={navKeys}
              onclick={() => select(app.id)}
            >
              {#if icons[app.id]}
                <img src={icons[app.id]} alt="" />
              {:else}
                <span class="icon-gap"></span>
              {/if}
              <span class="who">
                <span class="name">{app.name}</span>
                {#if (nameCounts.get(app.name) ?? 0) > 1}<span class="sub">{app.id}</span>{/if}
              </span>
              {#if app.protected}
                <span
                  class="dot"
                  class:open={app.unlocked}
                  role="img"
                  aria-label={app.unlocked ? t("dot.unlocked") : t("dot.locked")}
                  title={app.unlocked ? t("dot.unlocked") : t("dot.locked")}
                ></span>
              {/if}
            </button>
          </li>
        {/each}
        {#if appsReady && visible.length === 0}
          <li class="empty-state" transition:fade={{ duration: motionMs(120) }}>
            {#if query || filter !== "all"}
              <div>{t("sidebar.empty.match")}</div>
              <button class="text" onclick={clearFilters}>{t("sidebar.empty.clear")}</button>
            {:else}
              <div>{t("sidebar.empty.none")}</div>
            {/if}
          </li>
        {/if}
      </ul>
    </div>

    <div class="side-foot">
      <button
        class="row"
        class:on={page === "general"}
        aria-current={page === "general" ? "page" : undefined}
        onclick={selectGeneral}
      >
        <!-- Drawn here rather than looked up as `preferences-system`: the
             theme lookup only scans apps/ and can miss, and the file's own
             colours would not follow the row's. -->
        <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="M7.22 3.06L6.95 1.38A6.7 6.7 0 0 1 9.05 1.38L8.78 3.06A5 5 0 0 1 11.89 4.85L13.21 3.78A6.7 6.7 0 0 1 14.25 5.6L12.67 6.21A5 5 0 0 1 12.67 9.79L14.25 10.4A6.7 6.7 0 0 1 13.21 12.22L11.89 11.15A5 5 0 0 1 8.78 12.94L9.05 14.62A6.7 6.7 0 0 1 6.95 14.62L7.22 12.94A5 5 0 0 1 4.11 11.15L2.79 12.22A6.7 6.7 0 0 1 1.75 10.4L3.33 9.79A5 5 0 0 1 3.33 6.21L1.75 5.6A6.7 6.7 0 0 1 2.79 3.78L4.11 4.85A5 5 0 0 1 7.22 3.06Z" />
          <circle cx="8" cy="8" r="2.2" />
        </svg>
        <span class="who"><span class="name">{t("sidebar.general")}</span></span>
      </button>
      <div
        class="gw {healthLevel}"
        role="status"
        aria-live="polite"
        aria-label={health}
        title={healthDetail}
      ><i></i><span>{health}</span></div>
    </div>
  </aside>

  <div class="main">
    <div class="top" data-tauri-drag-region>
      <div class="crumb" data-tauri-drag-region>
        <span>{page === "general" || page === "activity" ? t("crumb.settings") : t("crumb.apps")}</span>
        <i>/</i>
        <b>{page === "general" ? t("crumb.general") : page === "activity" ? t("crumb.activity") : current?.name ?? "—"}</b>
      </div>
      {#if page === "general"}
        <input
          class="search top-q"
          type="search"
          spellcheck="false"
          autocomplete="off"
          aria-label={t("top.search")}
          placeholder={t("top.search")}
          bind:value={settingsQuery}
          oninput={filterSettings}
          onkeydown={(event) => {
            if (event.key === "Escape" && settingsQuery) {
              event.preventDefault();
              clearSettingsSearch();
            }
          }}
          transition:fade={{ duration: motionMs(120) }}
        />
      {/if}
      <div class="actions">
        {#if page === "general" || page === "activity" || (page === "app" && current)}
          <button
            class="icon"
            aria-label={t("top.lockAll")}
            title={lockAllTitle}
            disabled={hasProtected !== true}
            onclick={lockAll}
          >
            <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <rect x="3.5" y="7" width="9" height="6.5" rx="1.2" />
              <path d="M5.5 7V5.2a2.5 2.5 0 0 1 5 0V7" />
            </svg>
          </button>
        {/if}
        <button class="icon" aria-label={t("top.minimize")} title={t("top.minimize")} onclick={() => win.minimize()}>
          <svg viewBox="0 0 16 16" width="14" height="14"><path d="M3.5 8h9" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/></svg>
        </button>
        <button class="icon winclose" aria-label={t("top.close")} title={t("top.close")} onclick={() => win.close()}>
          <svg viewBox="0 0 16 16" width="16" height="16"><path d="M3 3l10 10M13 3l-10 10" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>
        </button>
      </div>
    </div>

    <div class="view" bind:this={viewEl}>
      <div class="col" use:pageIn={viewKey}>
      {#if page === "general"}
        {#if diag && diag.adminReady === false}
          <section class="set notice">
            <div class="list">
              <div class="prefrow">
                <div class="who">
                  <div class="name">{t("password.name")}</div>
                  <div class="sub">
                    {t("password.sub")}
                    <code>sudo passwd {adminUser}</code>{t("password.after")}
                  </div>
                </div>
                <button class="text action" onclick={recheckSetup}>{t("password.recheck")}</button>
              </div>
            </div>
          </section>
        {/if}
        {#if faillockLocked}
          <section class="set notice">
            <div class="list">
              <div class="prefrow">
                <div class="who">
                  <div class="name">{t("faillock.name")}</div>
                  <div class="sub">
                    {#if faillock.failures > 0 && faillock.deny > 0}
                      {t("faillock.sub.counts", {
                        failures: faillock.failures,
                        deny: faillock.deny,
                        remaining: formatFaillockRemaining(faillock.remainingSeconds, t),
                      })}
                    {:else}
                      {t("faillock.sub.generic", {
                        remaining: formatFaillockRemaining(faillock.remainingSeconds, t),
                      })}
                    {/if}
                    <code>sudo faillock --user {adminUser} --reset</code>{t("faillock.after")}
                  </div>
                </div>
                <button class="text action" onclick={recheckFaillock}>{t("faillock.recheck")}</button>
              </div>
            </div>
          </section>
        {/if}
        {#if versionMismatch}
          <section class="set notice">
            <div class="list">
              <div class="prefrow">
                <div class="who">
                  <div class="name">{t("version.name")}</div>
                  <div class="sub">
                    {t("version.sub", { daemon: diag.version, app: appVersion })}
                  </div>
                </div>
              </div>
            </div>
          </section>
        {/if}
        <!-- The language is a local preference, so it stays usable while the
             daemon is down and the rest of this page cannot load. -->
        <section class="set" bind:this={languageCard}>
          <div class="list">
            <div class="prefrow">
              <div class="who">
                <div class="name">{t("general.language.name")}</div>
              </div>
              <div class="segs two">
                {#each languages as [tag, name]}
                  <button
                    class="opt"
                    class:on={lang === tag}
                    aria-pressed={lang === tag}
                    onclick={() => chooseLanguage(tag)}
                  >{name}</button>
                {/each}
              </div>
            </div>
          </div>
        </section>
        <FileChanges {t} {help} bind:card={notificationCard} />
        {#if globalReady}
          <div bind:this={settingsRoot} in:fade={{ duration: motionMs(160) }}>
          <section class="set">
            <div class="list">
              <div class="prefrow">
                <div class="who">
                  <div class="name">{t("general.grace.name")}</div>
                </div>
                {@render secondsPicker(global.grace, graceGlobal, (on) => (graceGlobal = on), setGlobalGrace, gracePresets(t), 31536000, 30)}
              </div>
              <div class="prefrow">
                <div class="who">
                  <div class="name">{t("general.clear.name")}</div>
                  <div class="sub">{t("general.clear.note")}</div>
                </div>
                <button
                  class="lib-switch"
                  class:on={global.clearOnLock}
                  role="switch"
                  aria-checked={global.clearOnLock}
                  aria-label={t("general.clear.name")}
                  onclick={() => setClearOnLock(!global.clearOnLock)}
                ><i></i></button>
              </div>
              {#if global.clipboardOnLock !== null}
                <div class="prefrow">
                  <div class="who">
                    <div class="name">{t("general.clipboard.name")}</div>
                    <div class="sub">{t("general.clipboard.note")}</div>
                  </div>
                  <button
                    class="lib-switch"
                    class:on={global.clipboardOnLock}
                    role="switch"
                    aria-checked={global.clipboardOnLock}
                    aria-label={t("general.clipboard.name")}
                    onclick={() => setClipboardOnLock(!global.clipboardOnLock)}
                  ><i></i></button>
                </div>
              {/if}
              <div class="prefrow">
                <div class="who">
                  <div class="name-line">
                    <span class="name" id="timeout-label">{t("general.timeout.name")}</span>
                    {@render help("timeout", t("general.timeout.name"), [
                      t("general.timeout.note"),
                      {
                        code: `sudo faillock --user ${adminUser} --reset`,
                        after: t("general.timeout.after"),
                      },
                    ])}
                  </div>
                </div>
                <div class="val">
                  <input
                    class="num"
                    type="number"
                    aria-labelledby="timeout-label"
                    min="5"
                    max="85"
                    value={global.promptTimeout}
                    onchange={(e) => setNumber(e.currentTarget, global.promptTimeout, setPromptTimeout)}
                  />
                  <span class="unit">{t("general.timeout.unit")}</span>
                </div>
              </div>
            </div>
          </section>
          <Diagnostics {t} {lang} {diag} {faillock} onview={selectActivity} />
          </div>
          <div class="empty set-none" hidden>
            <div>{t("settings.empty.match")}</div>
            <button class="text" onclick={clearSettingsSearch}>{t("settings.empty.clear")}</button>
          </div>
        {:else}
          <div
            class="skeleton-card"
            aria-busy="true"
            aria-label={t("settings.loading")}
          >
            <div class="prefrow">
              <div class="who"><span class="sk sk-name"></span><span class="sk sk-sub"></span></div>
              <span class="sk sk-pill"></span>
            </div>
            <div class="prefrow">
              <div class="who"><span class="sk sk-name"></span><span class="sk sk-sub"></span></div>
              <span class="sk sk-pill"></span>
            </div>
          </div>
        {/if}
      {:else if page === "activity"}
        <div class="act-head">
          <div class="label">{t("activity.title")}</div>
          <div class="segs">
            <button
              class="opt"
              class:on={activityFilter === "all"}
              aria-pressed={activityFilter === "all"}
              onclick={() => (activityFilter = "all")}
            >{t("activity.all")}</button>
            <button
              class="opt"
              class:on={activityFilter === "denied"}
              aria-pressed={activityFilter === "denied"}
              onclick={() => (activityFilter = "denied")}
            >{t("activity.denied")}</button>
          </div>
        </div>
        {#if activityNote}
          <div class="empty">{activityNote}</div>
        {:else}
          <p class="act-summary">
            {t("activity.summary", {
              requests: activityCounts.requests,
              allowed: activityCounts.allowed,
              denied: activityCounts.denied,
              launchWord: plural(lang, activityCounts.requests, "launch", "launches"),
            })}
          </p>
          <section class="set">
          <div class="list">
            {#each activityRows as row (row.id)}
              {@const openable = apps.some((app) => app.id === row.app)}
              <button
                type="button"
                class="prefrow"
                class:click={openable}
                class:fresh={freshIds.has(row.id)}
                animate:flip={{ duration: motionMs(160), easing: cubicOut }}
                disabled={!openable}
                title={openable ? t("activity.open") : undefined}
                onclick={() => openApp(row.app)}
              >
                {#if icons[row.app]}
                  <img class="app-ic" src={icons[row.app]} alt="" />
                {:else}
                  <span class="icon-gap"></span>
                {/if}
                <div class="who">
                  <div class="name">{nameOf(row.app)}<span class="when">{ago(row.at, Date.now(), t)}</span></div>
                  <div class="sub">{detail(row, Date.now(), t)}</div>
                </div>
                <span class="outcome {outcomeClass(row.kind)}">{kindText(row.kind, t)}<span class="why">{reasonText(row.kind, t)}</span></span>
              </button>
            {:else}
              <div class="prefrow">
                <div class="who">
                  {#if launches.length === 0}
                    <div class="sub">{t("activity.empty.none")}</div>
                  {:else}
                    <div class="sub">{t("activity.empty.denied")}</div>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
          </section>
        {/if}
      {:else if current}
        <section class="set">
          <div class="list">
            <div class="prefrow app-head">
              {#if icons[current.id]}<img class="app-ic" src={icons[current.id]} alt="" />{/if}
              <div class="who">
                <div class="name">{current.name}</div>
                <div class="sub">{current.id}</div>
                {#if config.ready && current.protected}
                  {#if (current.effective ?? []).length === 0}
                    <div class="sub bad">{t("app.paths.noneEffective")}</div>
                  {:else if inactivePaths.length > 0}
                    <div class="sub warn">{t("app.inactive.count", { count: inactivePaths.length })}</div>
                  {/if}
                {/if}
              </div>
              {#if config.ready && current.protected}
                <div class="val">
                  <span class="state" class:open={current.unlocked} aria-live="polite">{current.unlocked ? t("app.state.unlocked") : t("app.state.locked")}</span>
                  {#if current.unlocked}
                    <button class="text action" onclick={lockNow}>{t("app.lockNow")}</button>
                  {:else}
                    <button class="text action" onclick={unlockNow}>{t("app.unlockNow")}</button>
                  {/if}
                </div>
              {/if}
            </div>
          </div>
        </section>

        {#if failure && !activityNote}
          <section class="set" in:fade={{ duration: motionMs(140) }}>
            <div class="list">
              <div class="prefrow"><div class="who"><div class="name">{t("app.failure")}</div>
                <div class="sub">{ago(failure.at, Date.now(), t)} · {reasonText(failure.kind, t)}</div>
              </div></div>
            </div>
          </section>
        {/if}
        {#if config.ready}
          <section class="set" in:fade={{ duration: motionMs(160) }}>
            <div class="list">
              <div class="prefrow">
                <div class="who">
                  <div class="name">{t("app.protect.name")}</div>
                  {#if protectBlocked}
                    <div class="sub warn">{t("app.protect.nopath")}</div>
                  {/if}
                </div>
                <button
                  class="lib-switch"
                  class:on={config.protected}
                  role="switch"
                  aria-checked={config.protected}
                  aria-label={t("app.protect.name")}
                  disabled={protectBlocked}
                  title={protectBlocked ? t("app.protect.nopath") : undefined}
                  onclick={() => setProtected(!config.protected)}
                ><i></i></button>
              </div>
              {#if config.protected}
                <div class="prefrow" transition:slide={{ duration: motionMs(180), easing: cubicOut }}>
                  <div class="who">
                    <div class="name">{t("app.grace.name")}</div>
                  </div>
                  {@render secondsPicker(config.grace, graceApp, (on) => (graceApp = on), setGrace, gracePresets(t), 31536000, 30)}
                </div>
                <div class="prefrow" transition:slide={{ duration: motionMs(180), easing: cubicOut }}>
                  <div class="who">
                    <div class="name-line">
                      <div class="name">{t("app.relock.name")}</div>
                      {#if config.relock > 0}
                        {@render help("relock", t("app.relock.name"),
                          config.grace > 0
                            ? [t("app.relock.help"), t("app.relock.warn"), t("app.relock.note")]
                            : [t("app.relock.help"), t("app.relock.authOnly")]
                        )}
                      {/if}
                    </div>
                  </div>
                  <div class="segs">
                    {#each relockPresets(t) as [secs, label]}
                      <button
                        class="opt"
                        class:on={config.relock === secs}
                        aria-pressed={config.relock === secs}
                        onclick={() => setRelock(secs)}
                      >{label}</button>
                    {/each}
                    {#if relockApp}<span class="unit">{config.relock} {t("common.seconds")}</span>{/if}
                  </div>
                </div>
                {#if config.notifications}
                  <div class="prefrow notification-pref" transition:slide={{ duration: motionMs(180), easing: cubicOut }}>
                    <div class="who">
                      <div class="name-line">
                        <div class="name">{t("app.notifications.name")}</div>
                        {#if config.notifications.mode !== "off"}
                          {@render help("notifications", t("app.notifications.name"), [
                            t("app.notifications.help"),
                            t(config.notifications.mode === "always"
                              ? "app.notifications.note.always"
                              : "app.notifications.note.withWindows"),
                            t("app.notifications.warn"),
                          ])}
                        {/if}
                      </div>
                      <div class="sub" class:warn={!config.notifications.recognized}>
                        {t(config.notifications.recognized
                          ? "app.notifications.recognized"
                          : "app.notifications.unconfirmed")}
                      </div>
                    </div>
                    <div class="segs">
                      {#each [["off", "app.notifications.mode.off"], ["with_windows", "app.notifications.mode.withWindows"], ["always", "app.notifications.mode.always"]] as [mode, key]}
                        <button
                          class="opt"
                          class:on={config.notifications.mode === mode}
                          aria-pressed={config.notifications.mode === mode}
                          onclick={() => setNotificationMode(mode)}
                        >{t(key)}</button>
                      {/each}
                    </div>
                  </div>
                {/if}
              {/if}
              <details class="advanced" use:fold>
                <summary class="prefrow adv-toggle">
                  <span class="name">{t(config.protected ? "app.advanced" : "app.coverage.name")}</span>
                  <svg class="chev" viewBox="0 0 16 16" aria-hidden="true">
                    <path d="m4 6 4 4 4-4" />
                  </svg>
                </summary>
                {#if config.protected}
                  <div class="prefrow"><label>{t("app.customRelock")}
                    <input class="num" type="number" min="0" max="86400" value={config.relock}
                      onchange={(e) => setNumber(e.currentTarget, config.relock, setRelock)} /> {t("common.seconds")}
                  </label></div>
                  <div class="prefrow">
                    <div class="who">
                      <div class="name">{t("app.autostart.name")}</div>
                      <div class="sub">{t("app.autostart.sub")}</div>
                      <div class="sub warn">{t("app.autostart.warn")}</div>
                    </div>
                    <div class="segs two">
                      <button class="opt" class:on={!config.autostart} aria-pressed={!config.autostart} onclick={() => setAutostart(false)}>{t("app.autostart.prompt")}</button>
                      <button class="opt" class:on={config.autostart} aria-pressed={config.autostart} onclick={() => setAutostart(true)}>{t("app.autostart.allow")}</button>
                    </div>
                  </div>
                {/if}
                <div class="prefrow">
                  <div class="who">
                    <div class="name">{t("app.paths.name")}</div>
                    {#if !config.protected}
                      {#each resolved as path}
                        <div class="sub mono">{path}</div>
                      {:else}
                        {#if resolveOk}
                          <div class="sub">{t("app.coverage.empty")}</div>
                        {/if}
                      {/each}
                    {/if}
                    {#each notes as note}
                      <div class="sub bad">{note}</div>
                    {/each}
                  </div>
                </div>
                {#if config.protected}
                  {#each current.paths ?? [] as path}
                    <div class="prefrow">
                      <div class="who">
                        <div class="name mono">{path}</div>
                        {#if !(current.effective ?? []).includes(path)}
                          <div class="sub bad">{t("app.path.inactive")}</div>
                        {/if}
                      </div>
                      <button
                        class="text danger"
                        disabled={(current.paths ?? []).length <= 1}
                        onclick={() => removePath(path)}
                      >{t("common.remove")}</button>
                    </div>
                  {/each}
                  <div class="prefrow">
                    <div class="who">
                      {#if (current.paths ?? []).length === 1}
                        <div class="sub">{t("app.path.keep")}</div>
                      {:else if (current.paths ?? []).length === 0}
                        <div class="sub">{t("app.path.none")}</div>
                      {/if}
                      <div class="add">
                        <input class="words" placeholder={t("app.path.placeholder")} bind:value={newPath} />
                        <button class="text action" onclick={addPath} disabled={!newPath.trim()}>{t("common.add")}</button>
                      </div>
                    </div>
                  </div>
                  <div class="prefrow">
                    <div class="who">
                      <div class="sub">{t("app.windows.note")}</div>
                    </div>
                  </div>
                {/if}
              </details>
            </div>
          </section>
        {:else}
          <div
            class="skeleton-card"
            aria-busy="true"
            aria-label={t("settings.loading")}
          >
            <div class="prefrow">
              <div class="who"><span class="sk sk-name"></span><span class="sk sk-sub"></span></div>
              <span class="sk sk-pill"></span>
            </div>
            <div class="prefrow">
              <div class="who"><span class="sk sk-name"></span><span class="sk sk-sub"></span></div>
              <span class="sk sk-pill"></span>
            </div>
          </div>
        {/if}

      {:else if appsReady}
        <div class="empty">{t("app.none")}</div>
      {/if}
      </div>
    </div>
  </div>
</div>

{#if busyShown}
  <div
    class="overlay"
    class:leaving={busy === 0}
    role="status"
    aria-live="polite"
    transition:fade={{ duration: motionMs(120) }}
  >
    <div class="busy">
      <div class="spinner"></div>
      <span>{busyLabel}</span>
    </div>
  </div>
{/if}

{#if error || toast}
  <div
    class="banner"
    class:ok={!error}
    role={error ? "alert" : "status"}
    aria-live={error ? "assertive" : "polite"}
    transition:fly={{ y: 8, duration: motionMs(160), easing: cubicOut }}
  >
    <span>{error || toast}</span>
    {#if error}
      <button class="text" onclick={() => (error = "")}>{t("common.close")}</button>
    {/if}
  </div>
{/if}
