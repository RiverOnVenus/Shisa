<script>
  import { invoke } from "@tauri-apps/api/core";
  import { onMount, tick } from "svelte";

  let { t, help, card = $bindable() } = $props();
  let status = $state(null);
  let confirming = $state(false);
  let working = $state(false);
  let statusError = $state("");
  let actionError = $state("");
  let restored = $state(false);
  let actionButton = $state(null);
  let cancelButton = $state(null);
  let reading = false;

  let pendingApps = $derived(status?.apps?.length ?? 0);
  // A conflict or an unreadable file disables the action, so the row must not
  // paint it as ready just because the daemon still reports hiding as on.
  let canUndo = $derived(
    Boolean(
      status?.undoPending &&
        !status.configError &&
        status.restorePhase !== "conflict",
    ),
  );

  async function loadStatus() {
    if (reading || working || confirming) return;
    reading = true;
    try {
      status = await invoke("notification_status");
      statusError = status.configError ?? "";
    } catch (error) {
      status = null;
      statusError = String(error);
    } finally {
      reading = false;
    }
  }

  async function start() {
    restored = false;
    actionError = "";
    confirming = true;
    await tick();
    // The safe action takes focus, so Enter on a repeated press cancels
    // instead of running the destructive one.
    cancelButton?.focus();
  }

  async function cancel() {
    confirming = false;
    await tick();
    actionButton?.focus();
  }

  function keydown(event) {
    if (event.key === "Escape" && confirming && !working) {
      event.preventDefault();
      cancel();
    }
  }

  async function apply() {
    working = true;
    actionError = "";
    try {
      await invoke("undo_file_changes");
      restored = true;
      // Paint the result now; the status read confirms it. Without this the
      // row would flash the pending count until that read lands.
      status = { ...status, undoPending: false, apps: [], restorePhase: "none" };
    } catch (error) {
      actionError = String(error);
    } finally {
      working = false;
      confirming = false;
      void loadStatus();
    }
  }

  onMount(() => {
    void loadStatus();
    const timer = setInterval(loadStatus, 6_000);
    return () => clearInterval(timer);
  });
</script>

<svelte:window onkeydown={keydown} onfocus={loadStatus} />

<section class="set" aria-labelledby="file-changes-title" bind:this={card}>
  <header class="change-header">
    <div class="name-line">
      <h2 id="file-changes-title">{t("fileChanges.title")}</h2>
      {@render help("file-changes", t("fileChanges.title"), [t("fileChanges.help")])}
    </div>
    <button
      class="text action"
      bind:this={actionButton}
      disabled={working || confirming || !canUndo}
      aria-expanded={confirming}
      aria-controls={confirming ? "file-changes-confirm" : undefined}
      onclick={start}
    >{t("fileChanges.action")}</button>
  </header>
  <div class="list change-panel">
    <ul class="change-list">
      <li class="change-row">
        <div class="change-file">
          <div class="change-name">{t("fileChanges.notifications.name")}</div>
          <code>{status?.configPath ?? "$XDG_CONFIG_HOME/plasmanotifyrc"}</code>
        </div>
        {#if pendingApps > 0}
          <span class="change-count">{t("fileChanges.notifications.count", { count: pendingApps })}</span>
        {/if}
      </li>
    </ul>
    {#if status?.restorePhase === "conflict"}
      <div class="feedback bad" role="status">{t("fileChanges.conflict")}</div>
    {:else if status && !status.undoPending}
      <div class="feedback" role="status">{restored ? t("fileChanges.restored") : t("fileChanges.empty")}</div>
    {/if}
    {#if actionError || statusError}
      <div class="feedback bad" role="status" title={actionError || statusError}>{t("fileChanges.error")}</div>
    {/if}
    {#if confirming}
      <div
        class="confirm"
        id="file-changes-confirm"
        role="group"
        aria-labelledby="file-changes-confirm-title"
      >
        <h3 id="file-changes-confirm-title">{t("fileChanges.confirmTitle")}</h3>
        <p>{t("fileChanges.notifications.effects")}</p>
        <div class="actions">
          <button class="text" bind:this={cancelButton} disabled={working} onclick={cancel}>{t("fileChanges.cancel")}</button>
          <button class="text action danger" disabled={working} onclick={apply}>{t("fileChanges.confirm")}</button>
        </div>
      </div>
    {/if}
  </div>
</section>

<style>
  section {
    margin-bottom: 12px;
  }

  .change-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin-bottom: 6px;
    padding-inline: 2px;
  }

  h2 {
    margin: 0;
    color: var(--fg);
    font-size: var(--text-lg);
    font-weight: 600;
  }

  .list.change-panel {
    border-radius: 8px;
  }

  .change-list {
    margin: 0;
    padding: 0;
    list-style: none;
  }

  .change-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 16px;
    padding: 10px 14px;
  }

  .feedback {
    border-top: 1px solid var(--line-2);
  }

  .change-file {
    flex: 1 1 200px;
    min-width: 0;
  }

  .change-name {
    font-weight: 500;
  }

  code {
    display: block;
    margin-top: 2px;
    font: var(--text-sm)/1.45 var(--code);
    color: var(--muted);
    overflow-wrap: anywhere;
    user-select: text;
  }

  .change-count,
  .feedback {
    color: var(--muted);
    font-size: var(--text-sm);
  }

  .change-count {
    margin-inline-start: auto;
    white-space: nowrap;
  }

  .feedback {
    padding: 6px 14px;
  }

  .feedback.bad {
    color: color-mix(in srgb, var(--red) 72%, var(--fg));
  }

  .text {
    border-radius: 5px;
  }

  .confirm {
    padding: 12px 16px 13px;
    border-top: 1px solid color-mix(in srgb, var(--red) 22%, var(--line));
    border-radius: 0 0 7px 7px;
    background: color-mix(in srgb, var(--red) 3.5%, var(--card));
  }

  h3 {
    margin: 0 0 5px;
    color: var(--fg);
    font-size: var(--text-sm);
    font-weight: 600;
  }

  p {
    margin: 0 0 12px;
    max-width: 62ch;
    color: var(--fg-2);
    font-size: var(--text-sm);
    line-height: 1.55;
  }

  .actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: 6px;
  }

  /* Cancel is the quiet way out. It keeps the destructive button's height
     without drawing a second border into the confirmation. */
  .actions .text:not(.action) {
    height: 26px;
    padding: 0 10px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }

  /* Red carries the destructive action at rest. The neutral chip made Cancel
     look like the safer primary while the undo read as a link. The label
     mixes toward the body text so 12px red keeps its contrast on red-soft. */
  .text.action.danger {
    border-color: color-mix(in srgb, var(--red) 42%, var(--line));
    background: var(--red-soft);
    color: color-mix(in srgb, var(--red) 64%, var(--fg));
  }

  .text.action.danger:hover {
    border-color: var(--red);
    background: var(--red-soft);
    color: color-mix(in srgb, var(--red) 64%, var(--fg));
  }
</style>
