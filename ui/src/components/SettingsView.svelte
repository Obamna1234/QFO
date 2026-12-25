<script lang="ts">
  import Icon from "./Icon.svelte";
  import { app, type ThemeChoice } from "../lib/state.svelte";
  import { applyTheme, saveTheme } from "../lib/theme";

  const TITLES = {
    general: ["General", "How QFO behaves."],
    appearance: ["Appearance", "Light or dark, or follow this computer."],
    transfers: ["Transfers", "Defaults for new transfers."],
    troubleshooting: ["Troubleshooting", "A live record of what QFO is doing, to help when something goes wrong."],
    about: ["About", "QFO, the Quick File Organiser."],
  } as const;

  const THEMES: { id: ThemeChoice; label: string }[] = [
    { id: "system", label: "System" },
    { id: "light", label: "Light" },
    { id: "dark", label: "Dark" },
  ];

  function setTheme(t: ThemeChoice) {
    app.theme = t;
    saveTheme(t);
    applyTheme(t);
  }

  function themeKeys(e: KeyboardEvent) {
    const d = e.key === "ArrowRight" || e.key === "ArrowDown" ? 1 : e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 0;
    if (!d) return;
    e.preventDefault();
    const i = THEMES.findIndex((t) => t.id === app.theme);
    setTheme(THEMES[(i + d + THEMES.length) % THEMES.length].id);
    queueMicrotask(() =>
      (e.currentTarget as HTMLElement | null)?.querySelector<HTMLElement>("[aria-checked='true']")?.focus(),
    );
  }

  const title = $derived(TITLES[app.settings]);
</script>

<main class="main" aria-labelledby="page-title">
  <div class="page-head">
    <div>
      <div class="crumbs">Settings <Icon name="chev-right" size={14} /> {title[0]}</div>
      <h1 id="page-title">{title[0]}</h1>
      <p>{title[1]}</p>
    </div>
  </div>
  <div class="body">
    {#if app.settings === "appearance"}
      <section class="card row">
        <div>
          <b id="theme-label">Theme</b>
          <small>System follows your computer's light or dark setting.</small>
        </div>
        <div class="seg" role="radiogroup" aria-labelledby="theme-label" tabindex="-1" onkeydown={themeKeys}>
          {#each THEMES as t (t.id)}
            <button
              type="button"
              role="radio"
              aria-checked={app.theme === t.id}
              tabindex={app.theme === t.id ? 0 : -1}
              onclick={() => setTheme(t.id)}>{t.label}</button
            >
          {/each}
        </div>
      </section>
    {:else if app.settings === "general"}
      <section class="card row">
        <div>
          <b>Nothing to set up</b>
          <small>QFO has no account, no sign-in and no online features. It works the same offline.</small>
        </div>
      </section>
    {:else if app.settings === "transfers"}
      <section class="card row">
        <div>
          <b>Choose for each transfer</b>
          <small>The order method, playlist, verify and conflict options are picked in the Transfer dialog every time.</small>
        </div>
      </section>
    {:else if app.settings === "troubleshooting"}
      <section class="privacy">
        <Icon name="lock" size={20} />
        <span
          ><b>Coming soon.</b> The activity log, with Copy log and Save log to file, arrives in a later version. It will stay
          on this computer and be scrubbed of names and paths before you copy it.</span
        >
      </section>
    {:else}
      <section class="card about">
        <dl>
          <div><dt>Version</dt><dd>0.1.0</dd></div>
          <div><dt>Licence</dt><dd>MIT, open source</dd></div>
          <div><dt>Privacy</dt><dd>No tracking, no analytics, no accounts. Nothing is sent anywhere.</dd></div>
          <div><dt>Font</dt><dd>Inter, SIL Open Font License 1.1</dd></div>
        </dl>
      </section>
    {/if}
  </div>
</main>

<style>
  .main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    overflow-y: auto;
  }
  .body {
    padding: 0 32px 24px;
    display: flex;
    flex-direction: column;
    gap: 16px;
    max-width: 880px;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 16px;
    padding: 14px 16px;
    justify-content: space-between;
  }
  b {
    font-weight: 600;
    display: block;
    line-height: 18px;
  }
  small {
    color: var(--text-3);
    font-size: 12px;
  }
  .seg:focus {
    outline: none;
  }
  .privacy {
    display: flex;
    gap: 12px;
    align-items: center;
    padding: 14px 16px;
    border-radius: 12px;
    border: 1px solid var(--accent-line);
    background: var(--accent-soft);
    color: var(--text-2);
  }
  .privacy :global(svg) {
    color: var(--accent-text);
  }
  .privacy b {
    display: inline;
    color: var(--text);
  }
  .about {
    padding: 4px 16px;
  }
  .about div {
    display: grid;
    grid-template-columns: 120px 1fr;
    padding: 10px 0;
    border-bottom: 1px solid var(--border);
  }
  .about div:last-child {
    border-bottom: 0;
  }
  dt {
    color: var(--text-3);
  }
  @media (max-width: 1279px) {
    .body {
      padding: 0 20px 20px;
    }
  }
</style>
