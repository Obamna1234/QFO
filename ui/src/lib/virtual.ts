// Windowed rendering math for the track table: only the rows in view (plus
// a few either side) are in the DOM, so 100,000 rows scroll smoothly.

export interface Window {
  /** First rendered row (inclusive). */
  start: number;
  /** Last rendered row (exclusive). */
  end: number;
  /** Height of the whole list in pixels. */
  total: number;
}

/** The rows to render for a scroll position. */
export function visibleWindow(
  scrollTop: number,
  viewport: number,
  rowHeight: number,
  count: number,
  overscan = 6,
): Window {
  const total = Math.max(0, count) * rowHeight;
  if (count <= 0 || rowHeight <= 0) return { start: 0, end: 0, total: 0 };
  const top = Math.max(0, Math.min(scrollTop, Math.max(0, total - viewport)));
  const first = Math.floor(top / rowHeight);
  const last = Math.ceil((top + Math.max(0, viewport)) / rowHeight);
  return {
    start: Math.max(0, first - overscan),
    end: Math.min(count, last + overscan),
    total,
  };
}

/**
 * Where a dragged block would be inserted for a pointer at `y` pixels from
 * the top of the list content: an index from 0 (before the first row) to
 * `count` (after the last).
 */
export function insertionIndex(y: number, rowHeight: number, count: number): number {
  if (count <= 0) return 0;
  return Math.max(0, Math.min(count, Math.round(y / rowHeight)));
}

/** The row under `y` pixels from the top of the content, or -1. */
export function rowAt(y: number, rowHeight: number, count: number): number {
  const i = Math.floor(y / rowHeight);
  return i >= 0 && i < count ? i : -1;
}

/** The scroll position that brings row `index` fully into view. */
export function revealScroll(
  index: number,
  scrollTop: number,
  viewport: number,
  rowHeight: number,
): number {
  const top = index * rowHeight;
  const bottom = top + rowHeight;
  if (top < scrollTop) return top;
  if (bottom > scrollTop + viewport) return Math.max(0, bottom - viewport);
  return scrollTop;
}

/** Auto-scroll speed (px per frame) while dragging near an edge. */
export function edgeScroll(pointerY: number, viewport: number, edge = 40, max = 18): number {
  if (pointerY < edge) return -Math.ceil(((edge - pointerY) / edge) * max);
  if (pointerY > viewport - edge) return Math.ceil(((pointerY - (viewport - edge)) / edge) * max);
  return 0;
}

/**
 * The id of the focused row's element for aria-activedescendant, or undefined when that row is not
 * rendered: the attribute must never point at an element that does not exist.
 */
export function activeDescendant(
  shown: readonly number[],
  focus: number,
  win: Window,
): string | undefined {
  if (focus < win.start || focus >= win.end) return undefined;
  const id = shown[focus];
  return id === undefined ? undefined : `qrow-${id}`;
}
