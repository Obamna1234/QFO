// Turning a drop position or an Alt+Arrow press into the core's move:
// `queue_move(ids, to)` moves the selected tracks, as one block in their
// current order, so the block starts at `to` in the resulting list.

/**
 * The `to` for dropping `selected` before row `drop` (0..order.length) of
 * the full order.
 */
export function dropTarget(order: readonly number[], selected: ReadonlySet<number>, drop: number): number {
  let before = 0;
  const end = Math.max(0, Math.min(drop, order.length));
  for (let i = 0; i < end; i++) if (selected.has(order[i])) before++;
  return end - before;
}

/** Whether dropping at `drop` would leave the order unchanged. */
export function isNoOpDrop(order: readonly number[], selected: ReadonlySet<number>, drop: number): boolean {
  const positions: number[] = [];
  order.forEach((id, i) => {
    if (selected.has(id)) positions.push(i);
  });
  if (positions.length === 0) return true;
  const contiguous = positions.every((p, i) => i === 0 || p === positions[i - 1] + 1);
  return contiguous && dropTarget(order, selected, drop) === positions[0];
}

/**
 * The `to` for Alt+Up (`-1`) or Alt+Down (`+1`): a contiguous block moves
 * one row; scattered rows gather into a block next to the first (up) or
 * last (down) selected row. `null` when nothing would move.
 */
export function stepTarget(order: readonly number[], selected: ReadonlySet<number>, dir: -1 | 1): number | null {
  let first = -1;
  let last = -1;
  let k = 0;
  order.forEach((id, i) => {
    if (selected.has(id)) {
      if (first < 0) first = i;
      last = i;
      k++;
    }
  });
  if (k === 0) return null;
  const contiguous = last - first + 1 === k;
  const to = dir < 0 ? Math.max(0, first - 1) : Math.min(order.length - k, last - k + 2);
  if (contiguous && to === first) return null;
  return to;
}

/** Applies a move locally (used for instant feedback and in tests). */
export function applyMove(order: readonly number[], selected: ReadonlySet<number>, to: number): number[] {
  const block = order.filter((id) => selected.has(id));
  const rest = order.filter((id) => !selected.has(id));
  const at = Math.max(0, Math.min(to, rest.length));
  return [...rest.slice(0, at), ...block, ...rest.slice(at)];
}
