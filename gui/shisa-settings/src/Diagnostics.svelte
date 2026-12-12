<script>
  // Renders the general page's diagnostics card. The parent reads the daemon,
  // polls it and derives the health state. This component only displays
  // `diag`, which is null when the daemon is too old to answer.
  import { ago, duration, formatFaillockRemaining } from "./format.js";
  import { plural } from "./i18n.js";
  import { fold } from "./motion.js";

  let { t, lang, diag, faillock = null, onview } = $props();
  const faillockLocked = $derived(Boolean(faillock?.known && faillock?.locked));
</script>

<section class="set">
  <div class="list">
    <details class="advanced" use:fold>
      <summary class="prefrow adv-toggle">
        <span class="who">
          <span class="name">{t("diag.title")}</span>
          <!-- The sidebar health line does not report policy load or marking failures. -->
          {#if diag?.configFailed > 0}
            <span class="sub bad">
              {t("diag.configFailed.sub", {
                ago: ago(diag.configFailed, Date.now(), t),
              })}
            </span>
          {/if}
          {#if diag?.failed > 0}
            <span class="sub bad">{t("diag.last.failed", { ago: ago(diag.failed, Date.now(), t) })}</span>
          {/if}
          {#if faillockLocked}
            <span class="sub bad">
              {t("diag.faillock.locked", {
                remaining: formatFaillockRemaining(faillock.remainingSeconds, t),
              })}
            </span>
          {/if}
        </span>
        <svg class="chev" viewBox="0 0 16 16" aria-hidden="true">
          <path d="m4 6 4 4 4-4" />
        </svg>
      </summary>
      <div class="prefrow">
        <button class="text action" onclick={onview}>{t("diag.view")}</button>
      </div>
      {#if diag}
        <div class="prefrow">
          <div class="who">
            <div class="name">shisad {diag.version}</div>
            <div class="sub">
              {t("diag.uptime", {
                duration: duration(Date.now() - diag.started, t),
                reloaded: diag.reloaded
                  ? t("diag.reloaded.at", { ago: ago(diag.reloaded, Date.now(), t) })
                  : t("diag.reloaded.never"),
              })}
            </div>
          </div>
        </div>
        <div class="prefrow">
          <div class="who">
            <div class="name">{t("diag.apps.name")}</div>
            <div class="sub">{t("diag.apps.sub", {
              apps: diag.apps,
              marked: diag.marked,
              appWord: plural(lang, diag.apps, "app", "apps"),
              pathWord: plural(lang, diag.marked, "path", "paths"),
            })}</div>
          </div>
        </div>
        {#if diag.config}
          <div class="prefrow">
            <div class="who">
              <div class="name">{t("diag.config")}</div>
              <div class="sub mono">{diag.config}</div>
            </div>
          </div>
        {/if}
        {#if faillockLocked}
          <div class="prefrow">
            <div class="who">
              <div class="name">{t("diag.faillock.name")}</div>
              <div class="sub bad">
                {t("diag.faillock.locked", {
                  remaining: formatFaillockRemaining(faillock.remainingSeconds, t),
                })}
              </div>
            </div>
          </div>
        {/if}
      {:else}
        <div class="prefrow">
          <div class="who">
            <div class="sub">{t("diag.unavailable")}</div>
          </div>
        </div>
      {/if}
    </details>
  </div>
</section>
