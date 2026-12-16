<script lang="ts">
  import { safeText } from "../lib/display";
  import Icon from "./Icon.svelte";
  import Menu, { type MenuItem } from "./Menu.svelte";
  import TrackTable from "./TrackTable.svelte";
  import EmptyState from "./EmptyState.svelte";
  import { app, modKey } from "../lib/state.svelte";
  import { bytes, playTime, plural } from "../lib/format";
  import { volumeIcon } from "../lib/devices";
  import type { SortKey } from "../lib/api";

  let { onTransfer, searchInput = $bindable() }: { onTransfer: () => void; searchInput?: HTMLInputElement } =
    $props();

  const q = app.queue;
  const SORT_LABELS: Record<SortKey, string> = {
    auto: "Artist › Album › Disc › Track",
    artist: "Track artist › Album › Track",
    title: "Title",
    file_name: "File name",
  };

  const sortItems = $derived<MenuItem[]>(
    (Object.keys(SORT_LABELS) as SortKey[]).map((k) => ({
      label: SORT_LABELS[k],
      checked: q.sortKey === k,
      action: () => void app.sort(k),
    })),
  );
  const moreItems: MenuItem[] = [
    { label: "Open queue…", action: () => void app.loadQueue() },
    { label: "Save queue…", action: () => void app.saveQueue() },
  ];
  const destItems = $derived<MenuItem[]>([
    ...app.volumes.map((v) => ({
      label: `${safeText(v.name)}…`,
      hint: v.role === "destination" ? "Current" : undefined,
      action: () => void app.chooseDestination(v.id),
    })),
    { label: "Another folder…", separator: app.volumes.length > 0, action: () => void app.chooseDestination(null) },
  ]);

  let searchText = $state(q.query);
  let timer: ReturnType<typeof setTimeout> | undefined;
  function onSearch() {
    clearTimeout(timer);
    timer = setTimeout(() => void app.run(() => q.search(searchText)), 120);
  }
  function clearSearch() {
    searchText = "";
    void q.search("");
  }
  const selCount = $derived(q.selectedCount);
  const empty = $derived(q.order.length === 0);
</script>

<main class="main" aria-labelledby="page-title">
  {#if empty}
    <EmptyState />
  {:else}
    <div class="page-head">
      <div>
        <div class="crumbs">Arrange <Icon name="chev-right" size={14} /> Queue</div>
        <h1 id="page-title">{safeText(q.name)}</h1>
        <p>Drag tracks into the order you want. The destination will play them in exactly this order.</p>
      </div>
    </div>
    <div class="toolbar" role="toolbar" aria-label="Queue tools">
      <button type="button" class="btn" onclick={() => app.addFiles()} disabled={q.busy || app.picking || app.restoring} aria-label="Add files" title="Add files">
        <Icon name="file-plus" /><span class="lbl">Add files</span>
      </button>
      <button type="button" class="btn" onclick={() => app.addFolder()} disabled={q.busy || app.picking || app.restoring} aria-label="Add folder" title="Add folder">
        <Icon name="folder-plus" /><span class="lbl">Add folder</span>
      </button>
      <span class="vsep" aria-hidden="true"></span>
      <div class="btn-group">
        <button type="button" class="btn" onclick={() => app.sort()} aria-label="Auto-sort by {SORT_LABELS[q.sortKey]}">
          <Icon name="sort" /><span class="lbl">Auto-sort</span>
        </button>
        <Menu items={sortItems} label="Sort by" radio>
          {#snippet trigger({ toggle, attrs })}
            <button type="button" class="btn" onclick={toggle} {...attrs} aria-label="Sort key: {SORT_LABELS[q.sortKey]}">
              <span class="key">{SORT_LABELS[q.sortKey]}</span><span class="chev"><Icon name="chev-down" size={14} /></span>
            </button>
          {/snippet}
        </Menu>
      </div>
      <span class="vsep" aria-hidden="true"></span>
      <button
        type="button"
        class="btn icon ghost"
        title="Undo ({modKey()}+Z)"
        aria-label="Undo"
        disabled={!q.canUndo}
        onclick={app.undo}><Icon name="undo" /></button
      >
      <button
        type="button"
        class="btn icon ghost"
        title="Redo ({modKey()}+Shift+Z)"
        aria-label="Redo"
        disabled={!q.canRedo}
        onclick={app.redo}><Icon name="redo" /></button
      >
      <Menu items={moreItems} label="Queue file">
        {#snippet trigger({ toggle, attrs })}
          <button type="button" class="btn icon ghost" title="Open or save the queue" aria-label="Queue file" onclick={toggle} {...attrs}>
            <Icon name="more" />
          </button>
        {/snippet}
      </Menu>
      <span class="spacer"></span>
      <div class="search" role="search">
        <Icon name="search" />
        <input
          type="search"
          placeholder="Search queue"
          aria-label="Search queue"
          bind:this={searchInput}
          bind:value={searchText}
          oninput={onSearch}
          onkeydown={(e) => e.key === "Escape" && clearSearch()}
        />
        <span class="kbd" aria-hidden="true">{modKey()} F</span>
      </div>
    </div>
    {#if app.unfinished}
      {@const u = app.unfinished}
      <div class="resume-bar" role="region" aria-label="Unfinished transfer">
        <Icon name="info" size={16} />
        <span
          >An earlier transfer to <b>{safeText(app.destination?.volume_name ?? "the destination")}</b> did not finish:
          {u.done.toLocaleString("en-GB")} of {plural(u.total, "track")} sent.</span
        >
        <span class="spacer"></span>
        <button type="button" class="btn ghost" onclick={() => (app.unfinished = null)}>Not now</button>
        <button type="button" class="btn primary" onclick={() => void app.resumeSession()}>
          <Icon name="transfer" />Resume
        </button>
      </div>
    {/if}
    {#if q.filtering}
      <div class="filterbar hint" role="status">
        Showing {q.shown.length.toLocaleString("en-GB")} of {plural(q.order.length, "track")}. Clear the search to drag
        tracks into a new order.
        <button type="button" class="btn ghost" onclick={clearSearch}>Clear search</button>
      </div>
    {/if}
    <TrackTable />
  {/if}

  <div class="bottombar">
    <div class="stat" title="{bytes(q.totalBytes)} · {playTime(q.totalMs)}">
      <b>{plural(q.order.length, "track")}</b><span>in queue</span>
    </div>
    <span class="vsep wide" aria-hidden="true"></span>
    <div class="stat wide"><b>{bytes(q.totalBytes)}</b><span>total size</span></div>
    <span class="vsep wide" aria-hidden="true"></span>
    <div class="stat wide"><b>{playTime(q.totalMs)}</b><span>play time</span></div>
    {#if selCount > 0}
      <span class="vsep" aria-hidden="true"></span>
      <div class="stat"><b class="ok">{selCount.toLocaleString("en-GB")} selected</b><span>Del to remove</span></div>
    {/if}
    <span class="spacer"></span>
    <Menu items={destItems} label="Send to" align="right" up>
      {#snippet trigger({ toggle, attrs })}
        <button type="button" class="dest-picker" onclick={toggle} {...attrs}>
          <span class="dicon" class:none={!app.destination}>
            <Icon name={app.destination ? volumeIcon(app.destination.volume_kind) : "folder"} size={14} />
          </span>
          <span class="dtxt">
            <small>Send to</small>
            {#if app.destination}
              <b
                >{safeText(app.destination.volume_name)}
                {#if app.destination.folder}<em aria-hidden="true">›</em>
                  <span class="sr-only">folder</span>{safeText(app.destination.folder)}{/if}</b
              >
            {:else}
              <b class="choose">Choose a drive or folder</b>
            {/if}
          </span>
          <span class="chev"><Icon name="chev-down" size={14} /></span>
        </button>
      {/snippet}
    </Menu>
    <button type="button" class="btn primary lg" disabled={empty || app.transferActive} onclick={onTransfer}>
      <Icon name="transfer" />Transfer
    </button>
  </div>
</main>

<style>
  .main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .toolbar {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 0 32px 16px;
  }
  .key {
    color: var(--text-2);
  }
  .chev {
    color: var(--text-3);
    display: grid;
  }
  .search {
    height: 32px;
    flex: 0 1 240px;
    min-width: 140px;
    border-radius: 8px;
    border: 1px solid var(--border-strong);
    background: var(--surface);
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 0 10px;
    color: var(--text-3);
  }
  .search:focus-within {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .search input {
    flex: 1;
    min-width: 0;
    border: 0;
    background: transparent;
    color: var(--text);
    outline: none;
  }
  .search input::placeholder {
    color: var(--text-3);
  }
  .search input::-webkit-search-cancel-button {
    display: none;
  }
  .kbd {
    margin-left: auto;
    font-size: 11px;
    border: 1px solid var(--border-strong);
    border-radius: 4px;
    padding: 0 5px;
    line-height: 16px;
    white-space: nowrap;
  }
  .resume-bar {
    margin: 0 32px 12px;
    padding: 8px 8px 8px 14px;
    display: flex;
    align-items: center;
    gap: 10px;
    border: 1px solid var(--accent);
    border-radius: 10px;
    background: var(--accent-soft);
  }
  .resume-bar > :global(svg) {
    color: var(--accent-text);
    flex: none;
  }
  .filterbar {
    margin: 0 32px 8px;
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .bottombar {
    flex: none;
    height: 72px;
    margin-top: 16px;
    border-top: 1px solid var(--border);
    background: var(--sidebar);
    display: flex;
    align-items: center;
    padding: 0 32px;
    gap: 16px;
  }
  .bottombar .vsep {
    height: 32px;
  }
  .dest-picker {
    height: 40px;
    border-radius: 10px;
    border: 1px solid var(--border-strong);
    background: var(--surface);
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 0 12px 0 8px;
    text-align: left;
    max-width: 340px;
  }
  .dest-picker:hover {
    background: var(--surface-2);
  }
  .dicon {
    width: 26px;
    height: 26px;
    border-radius: 6px;
    background: var(--accent);
    color: var(--accent-ink);
    display: grid;
    place-items: center;
    flex: none;
  }
  .dicon.none {
    background: var(--surface-3);
    color: var(--text-2);
  }
  .dtxt {
    min-width: 0;
  }
  .dtxt small {
    display: block;
    font-size: 10.5px;
    color: var(--text-3);
    line-height: 12px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    font-weight: 600;
  }
  .dtxt b {
    font-weight: 600;
    font-size: 13px;
    line-height: 16px;
    display: block;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .dtxt b em {
    font-style: normal;
    color: var(--text-3);
    font-weight: 400;
  }
  .dtxt b.choose {
    color: var(--text-2);
  }
  .bottombar .stat {
    white-space: nowrap;
  }

  /* Narrow windows (down to the 900 x 600 minimum, finding Q5): every tool
     stays reachable. Buttons keep their icon and accessible name, the sort
     key shows in its menu, and the bottom bar drops its small captions. */
  @media (max-width: 1279px) {
    .toolbar .lbl,
    .toolbar .key,
    .kbd {
      display: none;
    }
    .toolbar .btn:has(.lbl) {
      padding: 0 9px;
    }
    .toolbar {
      padding: 0 20px 12px;
    }
    .resume-bar,
    .filterbar {
      margin: 0 20px 10px;
    }
    .bottombar {
      padding: 0 20px;
      gap: 12px;
      height: 60px;
      margin-top: 10px;
    }
    .bottombar .stat span,
    .bottombar .wide {
      display: none;
    }
    .bottombar .vsep {
      height: 20px;
    }
    .dest-picker {
      max-width: 230px;
    }
  }
</style>
