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
  let confirmHeading = $state(null);
  let reading = false;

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
    confirmHeading?.focus();
  }

  async function cancel() {
    confirming = false;
    await tick();
    actionButton?.focus();
  }

  async function apply() {
    working = true;
    actionError = "";
    try {
      await invoke("undo_file_changes");
      restored = true;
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

<svelte:window onfocus={loadStatus} />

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
        {:else if restored}
          <div class="sub" role="status">{t("notificationRecovery.restored")}</div>
        {:else if status && !status.undoPending}
          <div class="sub">{t("notificationRecovery.empty")}</div>
        {/if}
        {#if actionError || statusError}
          <div class="sub bad" role="status" title={actionError || statusError}>{t("notificationRecovery.error")}</div>
        {/if}
      </div>
      <button
        class="text action"
        bind:this={actionButton}
        disabled={working || !status?.undoPending || !!status.configError || status.restorePhase === "conflict"}
        aria-expanded={confirming}
        aria-controls={confirming ? "file-changes-confirm" : undefined}
        onclick={start}
      >{t("notificationRecovery.action")}</button>
    </div>
    {#if confirming}
      <div class="confirm" id="file-changes-confirm">
        <h3 tabindex="-1" bind:this={confirmHeading}>{t("notificationRecovery.confirmTitle")}</h3>
        <p>{t("notificationRecovery.effects")}</p>
        <div class="actions">
          <button class="text action" disabled={working} onclick={cancel}>{t("notificationRecovery.cancel")}</button>
          <button class="text action danger" disabled={working} onclick={apply}>{t("notificationRecovery.confirm")}</button>
        </div>
      </div>
    {/if}
  </div>
</section>

<style>
  .confirm {
    padding: 12px 16px;
    border-top: 1px solid var(--line);
  }

  h3 {
    margin: 0 0 6px;
    color: var(--fg);
    font-size: var(--text-sm);
  }

  h3:focus {
    outline: none;
  }

  p {
    margin: 4px 0 10px;
    color: var(--fg-2);
    font-size: var(--text-sm);
  }

  .actions {
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: 6px;
  }
</style>
