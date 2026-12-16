<script lang="ts">
  import { safeText } from "../lib/display";
  // Settings > Troubleshooting: the live activity log. Every line arrives
  // scrubbed from the backend; Copy log shows the exact text first, and
  // only the backend writes it to the clipboard (QFO never reads it).
  import { onMount } from "svelte";
  import Icon from "./Icon.svelte";
  import CopyPreview from "./CopyPreview.svelte";
  import { app } from "../lib/state.svelte";
  import { api, events, type LogView } from "../lib/api";
  import { bytes } from "../lib/format";
  import {
    chipCounts,
    chipSeverities,
    filterLines,
    merge,
    nextSince,
    oneAtATime,
    placeholders,
    type Chip,
    type Lines,
  } from "../lib/logview";

  let current = $state.raw<Lines | null>(null);
  let view = $state.raw<LogView | null>(null);
  let list: HTMLDivElement | undefined = $state();
  let stick = true;

  const shown = $derived(filterLines(current?.lines ?? [], app.logChips));
  const counts = $derived(chipCounts(view?.counts ?? { debug: 0, info: 0, warning: 0, error: 0 }));
  const CHIPS: { id: Chip; label: string; icon: "info" | "warn" | "err" }[] = [
    { id: "info", label: "Info", icon: "info" },
    { id: "warning", label: "Warning", icon: "warn" },
    { id: "error", label: "Error", icon: "err" },
  ];

  // One request at a time; a reset (names switch, Clear) asked for while
  // one is on its way is never lost, and that answer is dropped.
  const refresh = oneAtATime(async (reset, superseded) => {
    try {
      if (reset) current = null;
      const v = await api.logView(nextSince(current), app.logIncludeNames);
      if (superseded()) return;
      view = v;
      current = merge(current, v);
      if (stick) queueMicrotask(() => list && (list.scrollTop = list.scrollHeight));
    } catch (e) {
      app.fail(e);
    }
  });

  onMount(() => {
    void refresh(true);
    const sub = events.log(() => void refresh());
    return () => void sub.then((un) => un());
  });

  function onScroll() {
    if (list) stick = list.scrollHeight - list.scrollTop - list.clientHeight < 24;
  }

  function toggleChip(c: Chip) {
    app.logChips = { ...app.logChips, [c]: !app.logChips[c] };
  }

  function setIncludeNames(on: boolean) {
    app.logIncludeNames = on;
    void refresh(true);
  }

  async function setDebug(on: boolean) {
    await app.run(() => api.logSetDebug(on));
    void refresh();
  }

  async function clear() {
    await app.run(() => api.logClear());
    stick = true;
    await refresh(true);
    app.announce("Log cleared");
  }

  async function save() {
    const r = await app.run(() => api.saveLog(app.logIncludeNames, chipSeverities(app.logChips)));
    if (r) app.announce(`Log saved: ${r.lines} lines, scrubbed`);
  }

  const debugOn = $derived(view?.debug ?? false);
  /** The limit is 2 MiB: shown as "2 MB". */
  const limit = $derived(`${Math.round((view?.max_bytes ?? 2_097_152) / 1_048_576)} MB`);
</script>

<div class="ts">
  <section class="privacy">
    <Icon name="lock" size={20} />
    <span><b>This log stays on this computer.</b> Kept in memory, cleared when QFO closes, and scrubbed before you copy it.</span>
  </section>

  <div class="ts-bar">
    <div class="chips" role="group" aria-label="Show severities">
      {#each CHIPS as c (c.id)}
        <button
          type="button"
          class="chip {c.id}"
          class:on={app.logChips[c.id]}
          aria-pressed={app.logChips[c.id]}
          onclick={() => toggleChip(c.id)}
        >
          <Icon name={c.icon} size={14} />{c.label} <span class="n">{counts[c.id]}</span>
        </button>
      {/each}
    </div>
    <span class="spacer"></span>
    <button type="button" class="btn primary" onclick={() => (app.copyPreview = true)}>
      <Icon name="copy" />Copy log
    </button>
    <button type="button" class="btn" onclick={save}><Icon name="save" />Save log to file</button>
    <button type="button" class="btn ghost danger" onclick={clear}><Icon name="trash" />Clear</button>
  </div>

  <div class="card log">
    <div class="log-head">
      <span class="live"><span class="dot"></span>Live</span>
      <span>·</span>
      <span>{view?.entries ?? 0} entries · {bytes(view?.bytes ?? 0)} of {limit} limit</span>
      <span class="right">Newest at the bottom</span>
    </div>
    <!-- Focusable so the log can be scrolled with the keyboard. -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="entries" bind:this={list} onscroll={onScroll} role="log" aria-live="off" aria-label="Activity log" tabindex="0">
      {#each shown as l (l.seq)}
        <div class="entry e-{l.severity}">
          <span class="t mono">{l.time}</span>
          <span class="sev {l.severity}">{l.severity === "warning" ? "WARN" : l.severity.toUpperCase()}</span>
          <div class="msg">
            {#if l.code}<span class="code mono">{l.code}</span>{/if}{#each placeholders(l.text) as p, i (i)}{#if p.ph}<span
                  class="ph mono">{safeText(p.text)}</span
                >{:else}{safeText(p.text)}{/if}{/each}
            {#if l.fix}
              <div class="fix"><Icon name="arrow-right" size={14} />{safeText(l.fix)}</div>
            {/if}
          </div>
        </div>
      {:else}
        <p class="empty">{current?.lines.length ? "No entries match the filter." : "Nothing logged yet."}</p>
      {/each}
    </div>
  </div>

  <div class="ts-opts">
    <div class="card ts-opt">
      <div>
        <b id="opt-names">Include full file names</b>
        <small>{app.logIncludeNames ? "On: file and folder names are shown and copied" : "Off: names show as <file-1>, <folder-1>"}</small>
      </div>
      <button
        type="button"
        class="toggle"
        role="switch"
        aria-checked={app.logIncludeNames}
        aria-labelledby="opt-names"
        onclick={() => setIncludeNames(!app.logIncludeNames)}
      ></button>
    </div>
    <div class="card ts-opt">
      <div>
        <b id="opt-debug">Debug logging</b>
        <small>{debugOn ? "On: also records every file and scan detail" : "Off: records only key events and errors"}</small>
      </div>
      <button
        type="button"
        class="toggle"
        role="switch"
        aria-checked={debugOn}
        aria-labelledby="opt-debug"
        onclick={() => setDebug(!debugOn)}
      ></button>
    </div>
  </div>
</div>

{#if app.copyPreview}
  <CopyPreview onClose={() => (app.copyPreview = false)} />
{/if}

<style>
  .ts {
    flex: 1;
    min-height: 0;
    padding: 0 32px 24px;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .privacy {
    display: flex;
    gap: 12px;
    align-items: center;
    padding: 12px 16px;
    border-radius: 12px;
    border: 1px solid var(--accent-line);
    background: var(--accent-soft);
    color: var(--text-2);
  }
  .privacy :global(svg) {
    color: var(--accent-text);
    flex: none;
  }
  .privacy b {
    color: var(--text);
    font-weight: 600;
  }
  .ts-bar {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .chips {
    display: flex;
    gap: 8px;
  }
  .chip {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 28px;
    padding: 0 10px;
    border-radius: 14px;
    font-weight: 500;
    font-size: 12px;
    border: 1px solid var(--border-strong);
    color: var(--text-2);
    background: var(--surface);
    cursor: pointer;
  }
  .chip .n {
    font-size: 11px;
    color: var(--text-3);
  }
  .chip.on.info {
    background: var(--info-soft);
    border-color: color-mix(in srgb, var(--info) 45%, transparent);
    color: var(--info);
  }
  .chip.on.warning {
    background: var(--warn-soft);
    border-color: var(--warn-line);
    color: var(--warn);
  }
  .chip.on.error {
    background: var(--err-soft);
    border-color: var(--err-line);
    color: var(--err);
  }
  .chip.on .n {
    color: inherit;
    opacity: 0.8;
  }
  .btn.danger {
    color: var(--err);
  }
  .log {
    flex: 1;
    min-height: 160px;
    overflow: hidden;
    display: flex;
    flex-direction: column;
  }
  .log-head {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 16px;
    border-bottom: 1px solid var(--border);
    background: var(--surface-2);
    font-size: 12px;
    color: var(--text-3);
  }
  .log-head .live {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    color: var(--text-2);
    font-weight: 500;
  }
  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--accent);
    display: inline-block;
  }
  .right {
    margin-left: auto;
  }
  .entries {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
  }
  .entries:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: -2px;
  }
  .entry {
    display: grid;
    grid-template-columns: 64px 62px 1fr;
    gap: 12px;
    padding: 7px 16px;
    border-bottom: 1px solid var(--border);
    align-items: start;
    /* Thousands of entries: the browser skips laying out the hidden ones. */
    content-visibility: auto;
    contain-intrinsic-size: auto 34px;
  }
  .entry .t {
    font-size: 12px;
    color: var(--text-3);
    padding-top: 1px;
  }
  .sev {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    height: 18px;
    border-radius: 4px;
    font-size: 10.5px;
    font-weight: 700;
    letter-spacing: 0.04em;
    width: 56px;
    margin-top: 1px;
    background: var(--info-soft);
    color: var(--info);
  }
  .sev.debug {
    background: var(--surface-2);
    color: var(--text-3);
  }
  .sev.warning {
    background: var(--warn-soft);
    color: var(--warn);
  }
  .sev.error {
    background: var(--err-soft);
    color: var(--err);
  }
  .msg {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .msg .ph {
    font-size: 12px;
    color: var(--text-2);
    background: var(--surface-2);
    border-radius: 4px;
    padding: 0 4px;
  }
  .code {
    font-size: 11.5px;
    font-weight: 600;
    margin-right: 6px;
  }
  .entry.e-error {
    background: var(--err-soft);
  }
  .entry.e-warning .code {
    color: var(--warn);
  }
  .entry.e-error .code {
    color: var(--err);
  }
  .entry.e-debug .msg {
    color: var(--text-2);
  }
  .fix {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-top: 3px;
    font-size: 12px;
    color: var(--text-2);
  }
  .fix :global(svg) {
    color: var(--accent-text);
    flex: none;
  }
  .empty {
    padding: 24px 16px;
    color: var(--text-3);
  }
  .ts-opts {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 12px;
  }
  .ts-opt {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 12px 16px;
  }
  .ts-opt b {
    font-weight: 600;
    display: block;
    line-height: 18px;
  }
  .ts-opt small {
    color: var(--text-3);
    font-size: 12px;
  }
  .ts-opt .toggle {
    margin-left: auto;
    cursor: pointer;
  }
  @media (max-width: 1279px) {
    .ts {
      padding: 0 20px 20px;
    }
  }
</style>
