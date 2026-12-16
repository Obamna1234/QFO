<script lang="ts">
  import { safeText } from "../lib/display";
  import Icon from "./Icon.svelte";
  import { app } from "../lib/state.svelte";
  import { fsLabel, volumeIcon } from "../lib/devices";
  import { bytes } from "../lib/format";
  import type { Volume } from "../lib/api";

  function meta(v: Volume): string {
    if (v.kind === "home") return "Your Music folder";
    if (v.kind === "phone") return v.problem ? v.problem.message : `Phone (MTP) · ${bytes(v.free_bytes)} free`;
    const fs = fsLabel(v.fs);
    return `${fs ? `${fs} · ` : ""}${bytes(v.total_bytes - v.free_bytes)} used`;
  }
</script>

{#if app.restoring}
  <div class="page-head" aria-busy="true">
    <div>
      <h1 id="page-title">Restoring your queue…</h1>
      <p>QFO is opening the queue and destination from last time. A big queue takes a few seconds.</p>
    </div>
  </div>
  <div class="restoring" role="status"><span class="spinner" aria-hidden="true"></span>Restoring your queue…</div>
{:else}
<div class="page-head">
  <div>
    <h1 id="page-title">Welcome to QFO</h1>
    <p>Add music from anywhere, put it in order, and send it to any device. Nothing leaves this computer.</p>
  </div>
</div>
<div class="empty-wrap">
  <section class="dropzone" class:hover={app.dropHover} aria-labelledby="dz-title">
    <div class="dz-icon"><Icon name="upload" size={28} stroke={1.6} /></div>
    <h2 id="dz-title">{app.queue.busy ? "Adding music…" : "Drop music files or folders here"}</h2>
    <p>From this computer, a USB stick, an SD card or an external drive. Folders inside folders are fine.</p>
    <div class="dz-actions">
      <button type="button" class="btn primary lg" onclick={() => app.addFiles()} disabled={app.queue.busy || app.picking}>
        <Icon name="file-plus" />Add files
      </button>
      <button type="button" class="btn lg" onclick={() => app.addFolder()} disabled={app.queue.busy || app.picking}>
        <Icon name="folder-plus" />Add folder
      </button>
      <button type="button" class="btn lg ghost" onclick={() => app.loadQueue()} disabled={app.picking}>Open a saved queue</button>
    </div>
    <div class="dz-formats">MP3 · FLAC · M4A · AAC · OGG · OPUS · WAV · AIFF · WMA</div>
  </section>
  {#if app.volumes.length}
    <section aria-labelledby="dev-title">
      <h2 class="h3" id="dev-title">
        Or load straight from a device · {app.volumes.length} detected
      </h2>
      <ul class="dev-grid">
        {#each app.volumes.slice(0, 4) as v (v.id)}
          <li class="dev-card">
            <div class="top">
              <span class="dicon"><Icon name={volumeIcon(v.kind, v.total_bytes)} /></span>
              <div class="t"><b>{safeText(v.name)}</b><small>{safeText(meta(v))}</small></div>
            </div>
            <button type="button" class="btn" onclick={() => app.addFolder(v.id)} disabled={app.picking || app.queue.busy} aria-label="Browse music on {safeText(v.name)}">
              <Icon name="folder" />Browse music
            </button>
          </li>
        {/each}
      </ul>
    </section>
  {/if}
</div>
{/if}

<style>
  .restoring {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 32px 0;
    color: var(--text-2, inherit);
  }
  .spinner {
    width: 16px;
    height: 16px;
    border-radius: 50%;
    border: 2px solid currentColor;
    border-right-color: transparent;
    animation: spin 0.9s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .spinner {
      animation: none;
    }
  }
  .empty-wrap {
    flex: 1;
    padding: 0 32px 32px;
    display: flex;
    flex-direction: column;
    gap: 24px;
    min-height: 0;
    overflow-y: auto;
  }
  .dropzone {
    flex: 1;
    min-height: 260px;
    border: 2px dashed var(--border-strong);
    border-radius: 16px;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    text-align: center;
    gap: 8px;
    padding: 24px;
    background: radial-gradient(ellipse at 50% 40%, var(--accent-soft), transparent 60%);
    transition: border-color 0.12s, background-color 0.12s;
  }
  .dropzone.hover {
    border-color: var(--accent);
    background-color: var(--accent-soft);
  }
  .dz-icon {
    width: 72px;
    height: 72px;
    border-radius: 20px;
    display: grid;
    place-items: center;
    margin-bottom: 12px;
    background: var(--surface-2);
    border: 1px solid var(--border-strong);
    color: var(--accent-text);
  }
  .dropzone h2 {
    font-size: 22px;
    font-weight: 700;
    letter-spacing: -0.015em;
  }
  .dropzone p {
    color: var(--text-2);
    max-width: 440px;
  }
  .dz-actions {
    display: flex;
    gap: 12px;
    margin-top: 16px;
    flex-wrap: wrap;
    justify-content: center;
  }
  .dz-formats {
    margin-top: 16px;
    font-size: 12px;
    color: var(--text-3);
  }
  .dev-grid {
    list-style: none;
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 12px;
  }
  .dev-card {
    padding: 14px;
    border-radius: 12px;
    background: var(--surface);
    border: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .top {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
  }
  .t {
    min-width: 0;
  }
  .dicon {
    width: 32px;
    height: 32px;
    border-radius: 8px;
    display: grid;
    place-items: center;
    background: var(--surface-2);
    color: var(--text-2);
    flex: none;
  }
  b {
    display: block;
    font-weight: 600;
    line-height: 16px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  small {
    display: block;
    color: var(--text-3);
    font-size: 11.5px;
  }
  .dev-card .btn {
    width: 100%;
    justify-content: center;
  }
  @media (max-width: 1100px) {
    .dev-grid {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }
  @media (max-width: 1279px) {
    .empty-wrap {
      padding: 0 20px 20px;
      gap: 16px;
    }
    .dropzone {
      flex: none;
      min-height: 0;
      padding-top: 20px;
      padding-bottom: 20px;
    }
  }
</style>
