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

  // The agent names the apps whose notification fields it still holds. The
  // daemon's hiding list can make undo pending without a journal entry, so a
  // missing list is not the same as zero affected apps.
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

<section class="set" bind:this={card}>
  <div class="list">
    <div class="prefrow">
      <div class="who">
        <div class="name-line">
          <span class="name">{t("notificationRecovery.title")}</span>
          {@render help("file-changes", t("notificationRecovery.title"), [
            t("notificationRecovery.help.action"),
            {
              before: t("notificationRecovery.help.file"),
              code: "$XDG_CONFIG_HOME/plasmanotifyrc",
            },
            t("notificationRecovery.help.absent"),
          ])}
        </div>
        {#if status?.restorePhase === "conflict"}
          <div class="sub bad">{t("notificationRecovery.conflict")}</div>
        {:else if status && !status.undoPending}
          <div class="sub" role="status">{restored ? t("notificationRecovery.restored") : t("notificationRecovery.empty")}</div>
        {:else if status?.undoPending}
          <div class="sub">
            {pendingApps > 0
              ? t("notificationRecovery.pending.count", { count: pendingApps })
              : t("notificationRecovery.pending")}
          </div>
        {/if}
        {#if actionError || statusError}
          <div class="sub bad" role="status" title={actionError || statusError}>{t("notificationRecovery.error")}</div>
        {/if}
      </div>
      <button
        class="text action"
        class:danger={canUndo && !working}
        bind:this={actionButton}
        disabled={working || !canUndo}
        aria-expanded={confirming}
        aria-controls={confirming ? "file-changes-confirm" : undefined}
        onclick={start}
      >{t("notificationRecovery.action")}</button>
    </div>
    {#if confirming}
      <div
        class="confirm"
        id="file-changes-confirm"
        role="group"
        aria-labelledby="file-changes-confirm-title"
      >
        <h3 id="file-changes-confirm-title">{t("notificationRecovery.confirmTitle")}</h3>
        <p>{t("notificationRecovery.effects")}</p>
        <div class="actions">
          <button class="text" bind:this={cancelButton} disabled={working} onclick={cancel}>{t("notificationRecovery.cancel")}</button>
          <button class="text action danger" disabled={working} onclick={apply}>{t("notificationRecovery.confirm")}</button>
        </div>
      </div>
    {/if}
  </div>
</section>

<style>
  /* The confirmation reads as a danger zone without turning the whole card
     red: a red-tinted top rule and a very light wash carry the warning. */
  .confirm {
    padding: 12px 16px 13px;
    border-top: 1px solid color-mix(in srgb, var(--red) 22%, var(--line));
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
