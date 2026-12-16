<script lang="ts">
  import { safeText } from "../lib/display";
  import Icon from "./Icon.svelte";
  import { app } from "../lib/state.svelte";
  import { discTrack, trackTime, plural } from "../lib/format";
  import {
    activeDescendant,
    edgeScroll,
    insertionIndex,
    revealScroll,
    visibleWindow,
  } from "../lib/virtual";
  import { dropTarget, isNoOpDrop } from "../lib/reorder";
  import * as sel from "../lib/selection";
  import { isMac, tableAction } from "../lib/keys";
  import { volumeIcon } from "../lib/devices";
  import type { Row } from "../lib/api";

  const ROW = 40;
  const DRAG_START_PX = 4;
  const mac = isMac(navigator.platform);
  const q = app.queue;

  let grid: HTMLDivElement | undefined = $state();
  let scroller: HTMLDivElement | undefined = $state();
  let content: HTMLDivElement | undefined = $state();
  let box: HTMLDivElement | undefined = $state();
  let scrollTop = $state(0);
  let viewport = $state(400);

  const shown = $derived(q.shown);
  const win = $derived(visibleWindow(scrollTop, viewport, ROW, shown.length));
  const visible = $derived.by(() => {
    void q.rowsVersion;
    const out: { index: number; id: number; row: Row | undefined }[] = [];
    for (let i = win.start; i < win.end; i++) {
      const id = shown[i];
      out.push({ index: i, id, row: q.rows.get(id) });
    }
    return out;
  });
  const selectedIds = $derived(q.selection.ids);
  /** Rows are fetched for the window on screen and a margin (C1-M3). */
  const MARGIN = 60;
  $effect(() => {
    const ids = shown.slice(Math.max(0, win.start - MARGIN), win.end + MARGIN);
    void q.ensureRows(ids);
  });
  const activeId = $derived(activeDescendant(shown, q.focus, win));

  // ------------------------------------------------------------ dragging

  interface Pending {
    index: number;
    id: number;
    x: number;
    y: number;
    shift: boolean;
    toggle: boolean;
  }
  let pending: Pending | null = null;
  let dragging = $state(false);
  let dropIndex = $state(-1);
  let pointer = $state({ x: 0, y: 0 });
  let raf = 0;

  const dragIds = $derived(dragging ? q.selectedInOrder() : []);
  $effect(() => {
    if (dragIds.length) void q.ensureRows(dragIds.slice(0, 2));
  });
  const firstDragged = $derived.by(() => {
    void q.rowsVersion;
    return dragIds.length ? q.rows.get(dragIds[0]) : undefined;
  });
  const secondDragged = $derived.by(() => {
    void q.rowsVersion;
    return dragIds.length > 1 ? q.rows.get(dragIds[1]) : undefined;
  });
  const ghostPos = $derived.by(() => {
    const r = box?.getBoundingClientRect();
    if (!r) return { x: 0, y: 0 };
    const x = Math.max(8, Math.min(pointer.x - r.left + 16, r.width - 372));
    return { x, y: pointer.y - r.top + 10 };
  });

  function indexFromEvent(e: PointerEvent): number {
    const el = (e.target as Element | null)?.closest<HTMLElement>("[data-index]");
    return el ? Number(el.dataset.index) : -1;
  }

  function updateDrop() {
    if (!content) return;
    const y = pointer.y - content.getBoundingClientRect().top;
    dropIndex = insertionIndex(y, ROW, shown.length);
  }

  function autoScroll() {
    if (!dragging || !scroller) return;
    const r = scroller.getBoundingClientRect();
    const v = edgeScroll(pointer.y - r.top, r.height);
    if (v) {
      scroller.scrollTop += v;
      updateDrop();
    }
    raf = requestAnimationFrame(autoScroll);
  }

  function onPointerDown(e: PointerEvent) {
    if (e.button !== 0) return;
    const index = indexFromEvent(e);
    if (index < 0) return;
    grid?.focus({ preventScroll: true });
    const toggle = mac ? e.metaKey : e.ctrlKey;
    if ((e.target as Element).closest(".check")) {
      q.selection = sel.click(q.selection, shown, index, { shift: e.shiftKey, toggle: true });
      q.focus = index;
      return;
    }
    pending = { index, id: shown[index], x: e.clientX, y: e.clientY, shift: e.shiftKey, toggle };
    try {
      scroller?.setPointerCapture(e.pointerId);
    } catch {
      // Synthetic or already-ended pointers cannot be captured.
    }
    pointer = { x: e.clientX, y: e.clientY };
  }

  function onPointerMove(e: PointerEvent) {
    if (!pending) return;
    pointer = { x: e.clientX, y: e.clientY };
    if (!dragging) {
      const far = Math.abs(e.clientY - pending.y) + Math.abs(e.clientX - pending.x) > DRAG_START_PX;
      if (!far || q.filtering || pending.shift || pending.toggle) return;
      if (!selectedIds.has(pending.id)) {
        q.selection = { ids: new Set([pending.id]), anchor: pending.index };
      }
      q.focus = pending.index;
      dragging = true;
      raf = requestAnimationFrame(autoScroll);
    }
    updateDrop();
  }

  function endDrag() {
    cancelAnimationFrame(raf);
    dragging = false;
    dropIndex = -1;
    pending = null;
  }

  async function onPointerUp(e: PointerEvent) {
    const p = pending;
    if (!p) return;
    if (scroller?.hasPointerCapture(e.pointerId)) scroller.releasePointerCapture(e.pointerId);
    if (dragging) {
      const drop = dropIndex;
      const ids = q.selectedInOrder();
      const set = new Set(ids);
      endDrag();
      if (drop >= 0 && !isNoOpDrop(q.order, set, drop)) {
        const to = dropTarget(q.order, set, drop);
        await app.move(ids, to);
        q.focus = to;
        app.announce(`Moved ${plural(ids.length, "track")} to position ${to + 1}`);
      }
      return;
    }
    endDrag();
    q.selection = sel.click(q.selection, shown, p.index, { shift: p.shift, toggle: p.toggle });
    q.focus = p.index;
  }

  // ------------------------------------------------------------ keyboard

  function reveal(index: number) {
    if (!scroller) return;
    const top = revealScroll(index, scroller.scrollTop, scroller.clientHeight, ROW);
    if (top !== scroller.scrollTop) scroller.scrollTop = top;
  }

  function focusTo(index: number, mode: "select" | "extend") {
    if (!shown.length) return;
    const i = Math.max(0, Math.min(shown.length - 1, index));
    const prev = q.focus;
    q.focus = i;
    q.selection =
      mode === "extend"
        ? sel.click(q.selection.anchor < 0 ? { ...q.selection, anchor: prev } : q.selection, shown, i, {
            shift: true,
            toggle: false,
          })
        : sel.click(q.selection, shown, i, { shift: false, toggle: false });
    reveal(i);
  }

  async function moveStep(dir: -1 | 1) {
    if (q.filtering) {
      app.announce("Clear the search to reorder tracks");
      return;
    }
    if (!selectedIds.size && shown[q.focus] !== undefined) {
      q.selection = { ids: new Set([shown[q.focus]]), anchor: q.focus };
    }
    const to = await app.stepSelected(dir);
    if (to === null) return;
    reveal(to);
    app.announce(`Moved to position ${to + 1} of ${q.order.length}`);
  }

  function onKeyDown(e: KeyboardEvent) {
    const a = tableAction(e, mac);
    if (!a || a === "undo" || a === "redo" || a === "find") return; // handled by the window
    e.preventDefault();
    const page = Math.max(1, Math.floor(viewport / ROW) - 1);
    switch (a) {
      case "focus-up":
        return focusTo(q.focus - 1, "select");
      case "focus-down":
        return focusTo(q.focus + 1, "select");
      case "extend-up":
        return focusTo(q.focus - 1, "extend");
      case "extend-down":
        return focusTo(q.focus + 1, "extend");
      case "first":
        return focusTo(0, e.shiftKey ? "extend" : "select");
      case "last":
        return focusTo(shown.length - 1, e.shiftKey ? "extend" : "select");
      case "page-up":
        return focusTo(q.focus - page, e.shiftKey ? "extend" : "select");
      case "page-down":
        return focusTo(q.focus + page, e.shiftKey ? "extend" : "select");
      case "toggle":
        q.selection = sel.click(q.selection, shown, q.focus, { shift: false, toggle: true });
        return;
      case "select-all":
        q.selection = sel.all(shown);
        app.announce(`${plural(shown.length, "track")} selected`);
        return;
      case "remove":
        void app.removeSelected();
        return;
      case "move-up":
        void moveStep(-1);
        return;
      case "move-down":
        void moveStep(1);
        return;
      case "escape":
        if (dragging) endDrag();
        else q.selection = sel.empty();
        return;
    }
  }
</script>

<div class="queue" bind:this={box} class:dragging>
  <div
    class="grid"
    role="grid"
    tabindex="0"
    aria-label="Queue, {plural(shown.length, 'track')}. Alt plus arrow keys move the selection."
    aria-rowcount={shown.length + 1}
    aria-colcount="9"
    aria-multiselectable="true"
    aria-activedescendant={activeId}
    bind:this={grid}
    onkeydown={onKeyDown}
  >
    <div role="rowgroup">
      <div class="qrow qhead" role="row" aria-rowindex="1">
        <span role="columnheader"><span class="sr-only">Drag handle</span></span>
        <span role="columnheader"><span class="sr-only">Selected</span></span>
        <span role="columnheader" class="r">#</span>
        <span role="columnheader">Title</span>
        <span role="columnheader">Artist</span>
        <span role="columnheader" class="c-album">Album</span>
        <span role="columnheader" class="r">Disc·Trk</span>
        <span role="columnheader" class="r">Time</span>
        <span role="columnheader" class="c-src">Source</span>
      </div>
    </div>
    <div
      class="scroller"
      role="rowgroup"
      bind:this={scroller}
      bind:clientHeight={viewport}
      onscroll={() => (scrollTop = scroller?.scrollTop ?? 0)}
      onpointerdown={onPointerDown}
      onpointermove={onPointerMove}
      onpointerup={onPointerUp}
      onpointercancel={endDrag}
    >
      <div class="content" bind:this={content} style:height="{win.total}px">
        {#each visible as v (v.id)}
          {@const on = selectedIds.has(v.id)}
          {@const r = v.row}
          <div
            id="qrow-{v.id}"
            class="qrow"
            class:sel={on}
            class:active={v.index === q.focus}
            class:ghosted={dragging && on}
            role="row"
            aria-rowindex={v.index + 2}
            aria-selected={on}
            data-index={v.index}
            style:transform="translateY({v.index * ROW}px)"
          >
            <span role="gridcell" class="grip" aria-label="Drag to reorder"><Icon name="grip" size={14} /></span>
            <span role="gridcell"
              ><span class="check" class:on aria-hidden="true">{#if on}<Icon name="check" size={12} stroke={2.4} />{/if}</span></span
            >
            <span role="gridcell" class="pos">{v.index + 1}</span>
            <span role="gridcell" class="title" dir="auto">{safeText(r?.title ?? "")}</span>
            <span role="gridcell" class="muted" dir="auto">{safeText(r?.artist ?? "")}</span>
            <span role="gridcell" class="muted c-album" dir="auto">{safeText(r?.album ?? "")}</span>
            <span role="gridcell" class="num">{r ? discTrack(r.disc, r.track) : ""}</span>
            <span role="gridcell" class="num">{r ? trackTime(r.duration_ms) : ""}</span>
            <span role="gridcell" class="src c-src">
              {#if r?.source}<span class="badge"><Icon name={volumeIcon(r.source_kind)} />{safeText(r.source)}</span>{/if}
            </span>
          </div>
        {/each}
        {#if dragging && dropIndex >= 0}
          <div class="drop-line" style:transform="translateY({dropIndex * ROW - 1}px)" aria-hidden="true"></div>
        {/if}
      </div>
      {#if q.filtering && shown.length === 0}
        <p class="nomatch hint">No tracks match “{q.query}”.</p>
      {/if}
    </div>
  </div>
  {#if dragging && firstDragged}
    <div class="drag-ghost" style:transform="translate({ghostPos.x}px, {ghostPos.y}px)" aria-hidden="true">
      {#if dragIds.length > 1}<div class="stack"></div>{/if}
      <div class="ghost-row">
        <span class="ggrip"><Icon name="grip" size={14} /></span>
        <span class="gi"><Icon name="music" size={14} /></span>
        <div class="gt">
          <b dir="auto">{safeText(firstDragged.title)}</b><small>{safeText([firstDragged.artist, firstDragged.album].filter(Boolean).join(" · "))}</small>
        </div>
        {#if dragIds.length === 2 && secondDragged}
          <span class="gmore">+ <bdi>{safeText(secondDragged.title)}</bdi></span>
        {:else if dragIds.length > 2}
          <span class="gmore">+ {(dragIds.length - 1).toLocaleString("en-GB")} more</span>
        {/if}
      </div>
      {#if dragIds.length > 1}<span class="drag-count">{dragIds.length.toLocaleString("en-GB")}</span>{/if}
    </div>
  {/if}
</div>

<style>
  .queue {
    flex: 1;
    min-height: 0;
    margin: 0 32px;
    border: 1px solid var(--border);
    border-radius: 12px;
    background: var(--surface);
    overflow: hidden;
    display: flex;
    flex-direction: column;
    position: relative;
    container-type: inline-size;
  }
  .queue:has(.grid:focus-visible) {
    border-color: var(--accent-line);
  }
  .grid {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .grid:focus-visible {
    outline: none;
  }
  .scroller {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overflow-x: hidden;
    position: relative;
    touch-action: none;
    user-select: none;
  }
  .content {
    position: relative;
  }
  .qrow {
    display: grid;
    grid-template-columns: 20px 18px 30px minmax(0, 1fr) 160px 176px 52px 48px 112px;
    column-gap: 12px;
    align-items: center;
    height: 40px;
    padding: 0 16px 0 10px;
    border-bottom: 1px solid var(--border);
  }
  .content .qrow {
    position: absolute;
    left: 0;
    right: 0;
    top: 0;
    cursor: default;
  }
  .content .qrow:hover {
    background: var(--row-hover);
  }
  .qhead {
    height: 34px;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.05em;
    text-transform: uppercase;
    color: var(--text-3);
    background: var(--surface-2);
    flex: none;
  }
  .r {
    text-align: right;
  }
  .grip {
    color: var(--text-3);
    opacity: 0.7;
    display: grid;
    place-items: center;
    cursor: grab;
  }
  .pos {
    color: var(--text-3);
    text-align: right;
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }
  .title {
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .muted {
    color: var(--text-2);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .num {
    color: var(--text-2);
    font-variant-numeric: tabular-nums;
    text-align: right;
    white-space: nowrap;
  }
  .src {
    justify-self: start;
    min-width: 0;
    max-width: 100%;
    display: flex;
  }
  .qrow.sel,
  .content .qrow.sel:hover {
    background: var(--accent-soft);
  }
  .qrow.sel .grip {
    color: var(--accent-text);
    opacity: 1;
  }
  .qrow.sel .pos {
    color: var(--accent-text);
  }
  .grid:focus-visible .qrow.active {
    box-shadow: inset 0 0 0 2px var(--accent);
  }
  .qrow.ghosted > * {
    opacity: 0.28;
  }
  .content .qrow.ghosted {
    background: repeating-linear-gradient(135deg, transparent 0 6px, var(--surface-2) 6px 12px);
  }
  .dragging .scroller {
    cursor: grabbing;
  }
  .drop-line {
    position: absolute;
    left: 10px;
    right: 16px;
    top: 0;
    height: 2px;
    background: var(--accent);
    border-radius: 1px;
    z-index: 3;
    pointer-events: none;
  }
  .drop-line::before {
    content: "";
    position: absolute;
    left: -4px;
    top: -3px;
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--accent);
  }
  .drag-ghost {
    position: absolute;
    left: 0;
    top: 0;
    width: 360px;
    z-index: 5;
    background: var(--surface-2);
    border-radius: 10px;
    box-shadow: var(--shadow-drag);
    pointer-events: none;
  }
  :global(.light) .drag-ghost {
    background: var(--surface);
  }
  .stack {
    position: absolute;
    inset: 0;
    border-radius: 10px;
    background: var(--surface-3);
    transform: translate(5px, 5px);
    z-index: -1;
    box-shadow: 0 0 0 1px var(--border-strong);
  }
  .ghost-row {
    display: flex;
    align-items: center;
    gap: 10px;
    height: 48px;
    padding: 0 14px 0 10px;
  }
  .ggrip {
    color: var(--accent-text);
    display: grid;
  }
  .gi {
    width: 28px;
    height: 28px;
    border-radius: 6px;
    display: grid;
    place-items: center;
    background: var(--accent-soft);
    color: var(--accent-text);
    flex: none;
  }
  .gt {
    min-width: 0;
  }
  .gt b {
    display: block;
    font-weight: 600;
    line-height: 16px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .gt small {
    display: block;
    font-size: 11.5px;
    color: var(--text-3);
    line-height: 15px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .gmore {
    margin-left: auto;
    font-size: 11.5px;
    color: var(--text-2);
    white-space: nowrap;
  }
  .drag-count {
    position: absolute;
    right: -10px;
    top: -10px;
    height: 22px;
    min-width: 22px;
    padding: 0 7px;
    border-radius: 11px;
    background: var(--accent);
    color: var(--accent-ink);
    font-size: 11.5px;
    font-weight: 700;
    display: grid;
    place-items: center;
    box-shadow: 0 2px 6px rgba(0, 0, 0, 0.3);
  }
  .nomatch {
    padding: 16px;
  }

  /* Narrow windows: drop the album, then the source column. */
  @container (max-width: 860px) {
    .qrow {
      grid-template-columns: 20px 18px 30px minmax(0, 1fr) 150px 52px 48px 112px;
    }
    .c-album {
      display: none;
    }
  }
  @container (max-width: 700px) {
    .qrow {
      grid-template-columns: 20px 18px 30px minmax(0, 1fr) 130px 52px 48px;
    }
    .c-src {
      display: none;
    }
  }
  @media (max-width: 1279px) {
    .queue {
      margin: 0 20px;
    }
  }
</style>
