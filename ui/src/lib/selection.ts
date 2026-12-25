// Row selection, like a file manager: click selects one, Ctrl/Cmd+click
// toggles, Shift+click selects a range from the anchor.

export interface Selection {
  ids: Set<number>;
  /** Index (in the shown list) where range selection starts. */
  anchor: number;
}

export function empty(): Selection {
  return { ids: new Set(), anchor: -1 };
}

export interface ClickMods {
  shift: boolean;
  toggle: boolean;
}

/** The selection after clicking row `index` of `shown`. */
export function click(sel: Selection, shown: readonly number[], index: number, mods: ClickMods): Selection {
  const id = shown[index];
  if (id === undefined) return sel;
  if (mods.shift && sel.anchor >= 0 && sel.anchor < shown.length) {
    const ids = mods.toggle ? new Set(sel.ids) : new Set<number>();
    const [a, b] = sel.anchor <= index ? [sel.anchor, index] : [index, sel.anchor];
    for (let i = a; i <= b; i++) ids.add(shown[i]);
    return { ids, anchor: sel.anchor };
  }
  if (mods.toggle) {
    const ids = new Set(sel.ids);
    if (ids.has(id)) ids.delete(id);
    else ids.add(id);
    return { ids, anchor: index };
  }
  return { ids: new Set([id]), anchor: index };
}

export function all(shown: readonly number[]): Selection {
  return { ids: new Set(shown), anchor: shown.length ? 0 : -1 };
}

/** Drops ids that are no longer in the queue. */
export function prune(sel: Selection, present: ReadonlySet<number>): Selection {
  let changed = false;
  const ids = new Set<number>();
  for (const id of sel.ids) {
    if (present.has(id)) ids.add(id);
    else changed = true;
  }
  return changed ? { ids, anchor: sel.anchor } : sel;
}

/** Selected ids in the order they appear in `order`. */
export function inOrder(sel: ReadonlySet<number>, order: readonly number[]): number[] {
  if (sel.size === 0) return [];
  return order.filter((id) => sel.has(id));
}

/**
 * The selected ids an action applies to, in queue order: while a search
 * filters the list, only the selected rows that are shown (finding R1:
 * Delete removed selected tracks the search had hidden).
 */
export function actionable(sel: ReadonlySet<number>, order: readonly number[], shown: readonly number[] | null): number[] {
  const ids = inOrder(sel, order);
  if (!shown) return ids;
  const visible = new Set(shown);
  return ids.filter((id) => visible.has(id));
}
