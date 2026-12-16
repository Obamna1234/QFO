<script lang="ts">
  import { safeText } from "../lib/display";
  // "Preview before copying": exactly the text Copy to clipboard copies.
  // The backend keeps this preview's text and writes only that.
  import { onMount, tick } from "svelte";
  import Icon from "./Icon.svelte";
  import { app } from "../lib/state.svelte";
  import { api, type LogPreview } from "../lib/api";
  import { bytes, plural } from "../lib/format";
  import { copyPreviewed, loadPreview, placeholders, previewLines, severityLabel } from "../lib/logview";

  let { onClose }: { onClose: () => void } = $props();

  let box: HTMLDivElement | undefined = $state();
  let preview = $state.raw<LogPreview | null>(null);
  let copying = $state(false);
  // Only the answer to the latest request is shown (the switch can be
  // flipped while a preview is on its way).
  let asked = 0;

  async function load() {
    const n = ++asked;
    preview = null;
    const p = (await app.run(() => loadPreview(api, app.logIncludeNames, app.logChips))) ?? null;
    if (n === asked) preview = p;
  }

  onMount(() => {
    const opener = document.activeElement;
    void load().then(() => tick().then(() => box?.querySelector<HTMLElement>("[data-autofocus]")?.focus()));
    return () => {
      if (opener instanceof HTMLElement) opener.focus();
    };
  });

  function setIncludeNames(on: boolean) {
    app.logIncludeNames = on;
    void load();
  }

  async function copy() {
    if (!preview || copying) return;
    copying = true;
    const shown = preview;
    const r = await app.run(() => copyPreviewed(api, shown, app.logIncludeNames));
    copying = false;
    if (r) {
      app.announce(`Log copied: ${plural(r.lines, "line")}`);
      onClose();
    } else {
      // Refused or failed: each preview is copied once, so show a new one.
      void load();
    }
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      onClose();
      return;
    }
    if (e.key !== "Tab" || !box) return;
    const f = Array.from(box.querySelectorAll<HTMLElement>("button:not(:disabled), [tabindex='0']"));
    const i = f.indexOf(document.activeElement as HTMLElement);
    if (e.shiftKey && i <= 0) {
      e.preventDefault();
      f[f.length - 1]?.focus();
    } else if (!e.shiftKey && i === f.length - 1) {
      e.preventDefault();
      f[0]?.focus();
    }
  }

  const lines = $derived(preview ? previewLines(preview.text) : []);
</script>

<div class="scrim">
  <div
    class="dialog pv"
    role="dialog"
    aria-modal="true"
    aria-labelledby="pv-title"
    aria-describedby="pv-desc"
    tabindex="-1"
    bind:this={box}
    onkeydown={onKey}
  >
    <div class="dialog-head">
      <div>
        <h2 id="pv-title">Preview before copying</h2>
        <p id="pv-desc">This is exactly what will go to your clipboard. Nothing else.</p>
      </div>
      <button type="button" class="btn icon ghost" aria-label="Close" onclick={onClose}><Icon name="x" /></button>
    </div>
    <div class="pv-body">
      <div class="pv-meta">
        {#if preview}
          <span class="badge">{plural(preview.lines, "line")}</span>
          <span class="badge">{bytes(preview.bytes)}</span>
          <span class="badge"><Icon name="shield" size={12} />{plural(preview.hidden, "item")} hidden</span>
          <span class="badge">{severityLabel(preview.severities)}</span>
        {:else}
          <span class="badge">Preparing…</span>
        {/if}
      </div>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <pre class="pre mono" tabindex="0" aria-label="Text to copy">{#each lines as l, i (i)}<span class={l.kind === "head" ? "head" : ""}
            >{l.time}{#if l.mark}<span class={l.kind}>{l.mark}</span>{/if}{#each placeholders(l.rest) as p, j (j)}{#if p.ph}<span
                  class="ph">{safeText(p.text)}</span
                >{:else}{safeText(p.text)}{/if}{/each}</span
          >{"\n"}{/each}</pre>
      <div class="pv-opt">
        <button
          type="button"
          class="toggle"
          role="switch"
          aria-checked={app.logIncludeNames}
          aria-labelledby="pv-names"
          onclick={() => setIncludeNames(!app.logIncludeNames)}
        ></button>
        <span id="pv-names">Include full file names</span>
        <span class="hint">({app.logIncludeNames ? "on" : "off"})</span>
      </div>
      <div class="pv-note"><Icon name="lock" />Nothing leaves this computer. QFO never reads your clipboard.</div>
    </div>
    <div class="dialog-foot">
      <span class="spacer"></span>
      <button type="button" class="btn" onclick={onClose}>Cancel</button>
      <button type="button" class="btn primary" data-autofocus disabled={!preview || copying} onclick={copy}>
        <Icon name="copy" />Copy to clipboard
      </button>
    </div>
  </div>
</div>

<style>
  .dialog.pv {
    width: 760px;
  }
  .dialog:focus {
    outline: none;
  }
  .pv-body {
    padding: 16px 24px 20px;
    display: flex;
    flex-direction: column;
    gap: 14px;
    min-height: 0;
  }
  .pv-meta {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  .pre {
    background: var(--code-bg);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 14px 16px;
    font-size: 12px;
    line-height: 19px;
    color: var(--text-2);
    white-space: pre;
    height: 360px;
    max-height: calc(100vh - 380px);
    min-height: 120px;
    overflow: auto;
    margin: 0;
  }
  .pre:focus-visible {
    outline: 2px solid var(--accent);
  }
  .pre .head {
    color: var(--text-3);
  }
  .pre .warn {
    color: var(--warn);
  }
  .pre .err {
    color: var(--err);
  }
  .pre .ph {
    color: var(--accent-text);
  }
  .pv-opt {
    display: flex;
    align-items: center;
    gap: 10px;
    color: var(--text-2);
  }
  .pv-opt .toggle {
    cursor: pointer;
  }
  .pv-note {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 10px 14px;
    border-radius: 10px;
    background: var(--accent-soft);
    border: 1px solid var(--accent-line);
    color: var(--text);
    font-weight: 500;
  }
  .pv-note :global(svg) {
    color: var(--accent-text);
  }
</style>
