import { describe, expect, it } from "vitest";
import {
  activeDescendant,
  edgeScroll,
  insertionIndex,
  revealScroll,
  rowAt,
  visibleWindow,
} from "../virtual";
import { applyMove, dropTarget, isNoOpDrop, stepTarget } from "../reorder";
import * as sel from "../selection";
import { globalAction, tableAction, type KeyLike } from "../keys";
import { bytes, clock, discTrack, eta, playTime, playlistFile, previewDates, splitPrefix, trackTime, transferSeconds } from "../format";
import { countsText, finishedTitle, isActive, mixWarnings, stoppedActions, timeLeftText, transferTitle } from "../transfer";
import { fsLabel, isPhone, isPlugged, kindLabel, phoneReady, usedPercent, volumeIcon, volumeMeta } from "../devices";
import { resolveTheme } from "../theme";

const ROW = 40;

describe("virtual list", () => {
  it("points aria-activedescendant only at a rendered row (R3)", () => {
    const shown = Array.from({ length: 1000 }, (_, i) => i + 100);
    const win = visibleWindow(0, 400, 40, shown.length);
    expect(activeDescendant(shown, 3, win)).toBe("qrow-103");
    expect(activeDescendant(shown, 900, win)).toBeUndefined();
    expect(activeDescendant(shown, -1, win)).toBeUndefined();
    const far = visibleWindow(900 * 40, 400, 40, shown.length);
    expect(activeDescendant(shown, 900, far)).toBe("qrow-1000");
    expect(activeDescendant([], 0, visibleWindow(0, 400, 40, 0))).toBeUndefined();
  });

  it("renders only the rows in view plus overscan, for 100,000 rows", () => {
    const w = visibleWindow(2_000_000, 520, ROW, 100_000, 6);
    expect(w.total).toBe(4_000_000);
    expect(w.start).toBe(50_000 - 6);
    expect(w.end).toBe(50_000 + 13 + 6);
    expect(w.end - w.start).toBeLessThan(40);
  });

  it("clamps at both ends and handles empty lists", () => {
    expect(visibleWindow(-50, 400, ROW, 5)).toEqual({ start: 0, end: 5, total: 200 });
    const end = visibleWindow(1e9, 400, ROW, 1000, 2);
    expect(end.end).toBe(1000);
    expect(end.start).toBe(1000 - 10 - 2);
    expect(visibleWindow(0, 400, ROW, 0)).toEqual({ start: 0, end: 0, total: 0 });
  });

  it("finds insertion points and rows under the pointer", () => {
    expect(insertionIndex(-30, ROW, 10)).toBe(0);
    expect(insertionIndex(19, ROW, 10)).toBe(0);
    expect(insertionIndex(21, ROW, 10)).toBe(1);
    expect(insertionIndex(10_000, ROW, 10)).toBe(10);
    expect(insertionIndex(50, ROW, 0)).toBe(0);
    expect(rowAt(85, ROW, 10)).toBe(2);
    expect(rowAt(-1, ROW, 10)).toBe(-1);
    expect(rowAt(400, ROW, 10)).toBe(-1);
  });

  it("scrolls just enough to reveal a row", () => {
    expect(revealScroll(10, 0, 200, ROW)).toBe(240); // below: align bottom
    expect(revealScroll(2, 400, 200, ROW)).toBe(80); // above: align top
    expect(revealScroll(3, 100, 200, ROW)).toBe(100); // visible: stay
  });

  it("auto-scrolls faster nearer the edges", () => {
    expect(edgeScroll(200, 400)).toBe(0);
    expect(edgeScroll(0, 400)).toBe(-18);
    expect(edgeScroll(30, 400)).toBeLessThan(0);
    expect(edgeScroll(399, 400)).toBeGreaterThan(0);
  });
});

describe("reordering", () => {
  const order = [1, 2, 3, 4, 5, 6, 7, 8];

  it("turns a drop position into the core's block target", () => {
    // Drag 7 and 8 between 2 and 3 (drop before index 2).
    const s = new Set([7, 8]);
    const to = dropTarget(order, s, 2);
    expect(to).toBe(2);
    expect(applyMove(order, s, to)).toEqual([1, 2, 7, 8, 3, 4, 5, 6]);
    // Drag 1 and 3 to the end.
    const s2 = new Set([1, 3]);
    expect(applyMove(order, s2, dropTarget(order, s2, 8))).toEqual([2, 4, 5, 6, 7, 8, 1, 3]);
  });

  it("knows when a drop changes nothing", () => {
    const s = new Set([3, 4]);
    expect(isNoOpDrop(order, s, 2)).toBe(true);
    expect(isNoOpDrop(order, s, 3)).toBe(true);
    expect(isNoOpDrop(order, s, 4)).toBe(true);
    expect(isNoOpDrop(order, s, 5)).toBe(false);
    expect(isNoOpDrop(order, new Set([1, 3]), 1)).toBe(false); // gathers the block
    expect(isNoOpDrop(order, new Set(), 3)).toBe(true);
  });

  it("moves the selection one step with Alt+arrows", () => {
    const s = new Set([3, 4]);
    expect(applyMove(order, s, stepTarget(order, s, -1)!)).toEqual([1, 3, 4, 2, 5, 6, 7, 8]);
    expect(applyMove(order, s, stepTarget(order, s, 1)!)).toEqual([1, 2, 5, 3, 4, 6, 7, 8]);
    expect(stepTarget(order, new Set([1]), -1)).toBeNull();
    expect(stepTarget(order, new Set([8]), 1)).toBeNull();
    expect(stepTarget(order, new Set(), 1)).toBeNull();
    // Scattered rows gather next to the first (up) or last (down).
    const sc = new Set([2, 5]);
    expect(applyMove(order, sc, stepTarget(order, sc, -1)!)).toEqual([2, 5, 1, 3, 4, 6, 7, 8]);
    expect(applyMove(order, sc, stepTarget(order, sc, 1)!)).toEqual([1, 3, 4, 6, 2, 5, 7, 8]);
  });

  it("handles 100,000 rows quickly", () => {
    const big = Array.from({ length: 100_000 }, (_, i) => i + 1);
    const s = new Set([99_999, 100_000]);
    const t0 = performance.now();
    const to = dropTarget(big, s, 0);
    const moved = applyMove(big, s, to);
    expect(moved.slice(0, 3)).toEqual([99_999, 100_000, 1]);
    expect(performance.now() - t0).toBeLessThan(500);
  });
});

describe("selection", () => {
  const shown = [10, 20, 30, 40, 50];

  it("acts only on shown rows while a search filters (R1)", () => {
    const picked = new Set([10, 30, 50]);
    expect(sel.actionable(picked, shown, null)).toEqual([10, 30, 50]);
    expect(sel.actionable(picked, shown, [30, 40])).toEqual([30]);
    expect(sel.actionable(picked, shown, [])).toEqual([]);
  });

  it("click selects one, toggle adds and removes, shift selects a range", () => {
    let s = sel.click(sel.empty(), shown, 1, { shift: false, toggle: false });
    expect([...s.ids]).toEqual([20]);
    s = sel.click(s, shown, 3, { shift: false, toggle: true });
    expect([...s.ids].sort()).toEqual([20, 40]);
    s = sel.click(s, shown, 3, { shift: false, toggle: true });
    expect([...s.ids]).toEqual([20]);
    s = sel.click(sel.click(sel.empty(), shown, 1, { shift: false, toggle: false }), shown, 3, {
      shift: true,
      toggle: false,
    });
    expect([...s.ids]).toEqual([20, 30, 40]);
    expect(s.anchor).toBe(1);
    // Shift upwards from the same anchor replaces the range.
    s = sel.click(s, shown, 0, { shift: true, toggle: false });
    expect([...s.ids]).toEqual([10, 20]);
  });

  it("selects all, prunes removed ids and lists in queue order", () => {
    const a = sel.all(shown);
    expect(a.ids.size).toBe(5);
    const p = sel.prune(a, new Set([10, 30]));
    expect([...p.ids]).toEqual([10, 30]);
    expect(sel.prune(p, new Set([10, 30]))).toBe(p);
    expect(sel.inOrder(new Set([50, 10]), shown)).toEqual([10, 50]);
    expect(sel.click(sel.empty(), shown, 99, { shift: false, toggle: false }).ids.size).toBe(0);
  });
});

describe("keyboard", () => {
  const k = (key: string, m: Partial<KeyLike> = {}): KeyLike => ({
    key,
    altKey: false,
    ctrlKey: false,
    metaKey: false,
    shiftKey: false,
    ...m,
  });

  it("maps undo/redo/find with Ctrl, or Cmd on a Mac", () => {
    expect(globalAction(k("z", { ctrlKey: true }), false)).toBe("undo");
    expect(globalAction(k("Z", { ctrlKey: true, shiftKey: true }), false)).toBe("redo");
    expect(globalAction(k("y", { ctrlKey: true }), false)).toBe("redo");
    expect(globalAction(k("z", { metaKey: true }), true)).toBe("undo");
    expect(globalAction(k("z", { ctrlKey: true }), true)).toBeNull();
    expect(globalAction(k("z", { metaKey: true }), false)).toBeNull();
    expect(globalAction(k("f", { ctrlKey: true }), false)).toBe("find");
    expect(globalAction(k("z"), false)).toBeNull();
  });

  it("maps table keys", () => {
    expect(tableAction(k("ArrowUp", { altKey: true }), false)).toBe("move-up");
    expect(tableAction(k("ArrowDown", { altKey: true }), true)).toBe("move-down");
    expect(tableAction(k("ArrowDown"), false)).toBe("focus-down");
    expect(tableAction(k("ArrowUp", { shiftKey: true }), false)).toBe("extend-up");
    expect(tableAction(k("Delete"), false)).toBe("remove");
    expect(tableAction(k("Backspace"), false)).toBeNull();
    expect(tableAction(k("Backspace"), true)).toBe("remove");
    expect(tableAction(k("a", { ctrlKey: true }), false)).toBe("select-all");
    expect(tableAction(k("a", { metaKey: true }), true)).toBe("select-all");
    expect(tableAction(k("a"), false)).toBeNull();
    expect(tableAction(k(" "), false)).toBe("toggle");
    expect(tableAction(k("Home"), false)).toBe("first");
    expect(tableAction(k("PageDown"), false)).toBe("page-down");
    expect(tableAction(k("Escape"), false)).toBe("escape");
    expect(tableAction(k("z", { ctrlKey: true, shiftKey: true }), false)).toBe("redo");
  });
});

describe("formatting", () => {
  it("formats sizes and times like the mockups", () => {
    expect(bytes(842e6)).toBe("842 MB");
    expect(bytes(31.2e9)).toBe("31.2 GB");
    expect(bytes(1.2e12)).toBe("1.2 TB");
    expect(bytes(32e9)).toBe("32 GB");
    expect(bytes(512)).toBe("512 B");
    expect(bytes(null)).toBe("—");
    expect(trackTime(222_000)).toBe("3:42");
    expect(trackTime(3_723_000)).toBe("1:02:03");
    expect(trackTime(null)).toBe("");
    expect(playTime(28_080_000)).toBe("7 h 48 min");
    expect(playTime(45_000)).toBe("45 s");
    expect(eta(24)).toBe("About 24 s");
    expect(eta(65)).toBe("About 1 minute");
    // Q2: many tiny files cost time per file, not just per byte.
    const tiny = transferSeconds(100_000 * 3_244, 100_000, true, true);
    expect(tiny).toBeGreaterThan(30 * 60);
    expect(transferSeconds(100_000 * 3_244, 100_000, false, true)).toBeGreaterThan(100);
    // Few large files: about the bytes over the write speed (plus read-back).
    const big = transferSeconds(5e9, 500, true, false);
    expect(big).toBeGreaterThan(5e9 / 25e6);
    expect(big).toBeLessThan(5e9 / 25e6 + 30);
    expect(transferSeconds(5e9, 500, true, true)).toBeGreaterThan(big);
    expect(discTrack(1, 1)).toBe("1 · 01");
    expect(discTrack(null, 7)).toBe("1 · 07");
    expect(discTrack(null, null)).toBe("");
    expect(splitPrefix("001 - Neon Harbour.mp3")).toEqual(["001 - ", "Neon Harbour.mp3"]);
    expect(splitPrefix("Neon - Harbour.mp3")).toEqual(["", "Neon - Harbour.mp3"]);
  });

  it("describes drives", () => {
    const v = {
      id: "usb",
      name: "SANDISK USB",
      kind: "removable" as const,
      fs: "exfat",
      total_bytes: 32e9,
      free_bytes: 11.4e9,
      role: "source" as const,
      problem: null,
    };
    expect(volumeMeta(v)).toBe("32 GB exFAT · 11.4 GB free");
    expect(volumeMeta({ ...v, fs: "fuseblk" })).toBe("32 GB · 11.4 GB free");
    expect(volumeMeta({ ...v, kind: "home" })).toBe("Local disk · 11.4 GB free");
    expect(Math.round(usedPercent(v))).toBe(64);
    expect(usedPercent({ ...v, total_bytes: 0 })).toBe(0);
    expect(fsLabel("vfat")).toBe("FAT32");
    expect(volumeIcon("removable", 2e12)).toBe("hdd");
    expect(volumeIcon("removable", 32e9)).toBe("usb");
    expect(volumeIcon("home")).toBe("laptop");
  });

  it("describes phones, and why one cannot be used", () => {
    const p = {
      id: "phone:3f9a0c1d2e4b5a69",
      name: "Galaxy S24",
      kind: "phone" as const,
      fs: "MTP",
      total_bytes: 128e9,
      free_bytes: 31.2e9,
      role: "ready" as const,
      problem: null,
    };
    expect(volumeMeta(p)).toBe("Phone (MTP) · 31.2 GB free");
    expect(volumeIcon("phone", 128e9)).toBe("phone");
    expect(kindLabel("phone")).toBe("Phone (MTP)");
    expect(isPlugged("phone")).toBe(true);
    expect(isPhone(p)).toBe(true);
    expect(phoneReady(p)).toBe(true);
    const locked = {
      ...p,
      problem: { code: "QFO-E121", message: "The phone is locked or not set to File transfer.", fix: "Unlock it." },
    };
    expect(phoneReady(locked)).toBe(false);
    expect(volumeMeta(locked)).toBe("The phone is locked or not set to File transfer.");
    expect(phoneReady({ ...p, kind: "removable" })).toBe(false);
  });

  it("follows the system theme unless overridden", () => {
    expect(resolveTheme("system", true)).toBe("dark");
    expect(resolveTheme("system", false)).toBe("light");
    expect(resolveTheme("light", true)).toBe("light");
    expect(resolveTheme("dark", false)).toBe("dark");
  });
});

describe("playlist file (Q6)", () => {
  it("shows the planned name as it is, without a second extension", () => {
    expect(playlistFile("run1.m3u8")).toBe("run1.m3u8");
    expect(playlistFile("Road Trip (2).m3u8")).toBe("Road Trip (2).m3u8");
    expect(playlistFile(null)).toMatch(/\.m3u8\)$/);
  });
});

describe("transfer wording (Q7)", () => {
  it("never says Sending once the transfer stopped", () => {
    expect(transferTitle("running", "SD")).toBe("Sending to SD");
    expect(transferTitle("paused", "SD")).toBe("Paused: sending to SD");
    expect(transferTitle("finished", "SD")).toBe("Sent to SD");
    for (const ph of ["failed", "cancelled"] as const) {
      expect(transferTitle(ph, "SD")).not.toMatch(/sending/i);
      expect(timeLeftText(ph, 30)).toBe("—");
      expect(isActive(ph)).toBe(false);
    }
    expect(timeLeftText("running", 30)).toBe("About 30 s");
    expect(timeLeftText("paused", 30)).toBe("Paused");
    expect(isActive("paused")).toBe(true);
  });
});

describe("other files in the destination folder (C1-M4)", () => {
  const v = { ok: true, checked: 190, hashes_matched: 190, problems: 0, other_audio: 0 };
  it("never calls a mixed folder simply 'in order'", () => {
    expect(finishedTitle(190, v)).toBe("All 190 tracks copied and verified in order");
    const mixed = finishedTitle(190, { ...v, other_audio: 190 });
    expect(mixed).toBe("Your 190 tracks are in order, but 190 other files in this folder are mixed in");
    expect(mixed).not.toMatch(/verified in order/);
    expect(finishedTitle(1, { ...v, other_audio: 1 })).toBe("Your track is in order, but 1 other file in this folder is mixed in");
    expect(finishedTitle(3, { ...v, ok: false })).toMatch(/problem/);
    expect(finishedTitle(3, null)).toBe("All 3 tracks copied in order");
  });
  it("warns in the dialog unless the earlier set is replaced", () => {
    expect(mixWarnings({ earlier_files: 0, other_audio_files: 0 }, false)).toEqual([]);
    const kept = mixWarnings({ earlier_files: 190, other_audio_files: 0 }, false);
    expect(kept).toHaveLength(1);
    expect(kept[0].message).toMatch(/190 files from an earlier QFO transfer .* mix them into your order/);
    expect(mixWarnings({ earlier_files: 190, other_audio_files: 0 }, true)).toEqual([]);
    const other = mixWarnings({ earlier_files: 190, other_audio_files: 2 }, true);
    expect(other).toHaveLength(1);
    expect(other[0].message).toMatch(/^2 other audio files are in this folder/);
    expect(other[0].fix).toMatch(/empty folder/);
  });
});

describe("drive kinds (R10)", () => {
  it("calls a drive removable only when the system says so", () => {
    expect(kindLabel("external")).toBe("External drive");
    expect(kindLabel("external")).not.toMatch(/removable/i);
    expect(kindLabel("removable")).toBe("Removable drive");
    expect(volumeIcon("external", 32e9)).toBe("usb");
    expect(volumeIcon("external", 2e12)).toBe("hdd");
    expect(isPlugged("external") && isPlugged("removable")).toBe(true);
    expect(isPlugged("home") || isPlugged("internal") || isPlugged(null)).toBe(false);
  });
});

describe("date preview (C1-L8)", () => {
  it("starts at the plan's own first date and steps by its step", () => {
    const first = Date.UTC(2026, 11, 16, 9, 0, 0) / 1000;
    const want = [0, 2, 4].map((s) => clock(new Date((first + s) * 1000)));
    expect(previewDates(first, 2)).toEqual(want);
    expect(previewDates(first, 1, 2)).toEqual([clock(new Date(first * 1000)), clock(new Date((first + 1) * 1000))]);
  });
  it("shows no dates when they are not known (no plan, the check refused)", () => {
    expect(previewDates(0, 1)).toEqual([]);
    expect(previewDates(null, 1)).toEqual([]);
    expect(previewDates(undefined, 2)).toEqual([]);
    expect(previewDates(1_800_000_000, 0)).toEqual([]);
  });
});

describe("a stopped transfer's choices (C1-M2, C2-L2)", () => {
  const e = (code: string, index?: number) => ({ code, message: "m", fix: "f", index });
  it("a file replaced by a link (E107) can be skipped or removed, like E115", () => {
    expect(stoppedActions(e("QFO-E107", 3))).toEqual({ skipIndex: 3, removeUnusable: true });
    expect(stoppedActions(e("QFO-E115", 0))).toEqual({ skipIndex: 0, removeUnusable: true });
  });
  it("missing or changed files too; a name the drive refuses can only be skipped", () => {
    expect(stoppedActions(e("QFO-E101", 1))).toEqual({ skipIndex: 1, removeUnusable: true });
    expect(stoppedActions(e("QFO-E102"))).toEqual({ skipIndex: null, removeUnusable: true });
    expect(stoppedActions(e("QFO-E106", 2))).toEqual({ skipIndex: 2, removeUnusable: false });
  });
  it("errors not about one file offer neither", () => {
    expect(stoppedActions(e("QFO-E107"))).toEqual({ skipIndex: null, removeUnusable: false });
    expect(stoppedActions(e("QFO-E103", 4))).toEqual({ skipIndex: null, removeUnusable: false });
    expect(stoppedActions(null)).toEqual({ skipIndex: null, removeUnusable: false });
  });
});

describe("a finished transfer's counts (C2-L4)", () => {
  const v = { ok: true, checked: 190, hashes_matched: 190, problems: 0, other_audio: 0 };
  const c = (copied: number, already_there = 0, done_before = 0, skipped = 0) => ({ copied, already_there, done_before, skipped });
  it("sending identical files again: on the drive, none copied, none 'skipped'", () => {
    const t = finishedTitle(190, v, c(0, 190));
    expect(t).toBe("All 190 tracks are on the drive: 0 copied now, 190 already there");
    expect(t).not.toMatch(/skipped|copied and verified/);
  });
  it("after a resume, files finished before the stop are not 'skipped'", () => {
    expect(finishedTitle(190, v, c(29, 0, 161))).toBe("All 190 tracks are on the drive: 29 copied now, 161 copied before the resume");
  });
  it("only files really left out count as skipped, and the headline says so", () => {
    expect(finishedTitle(190, v, c(150, 38, 0, 2))).toBe("188 of 190 tracks are on the drive: 150 copied now, 38 already there, 2 skipped");
    expect(countsText(c(1, 0, 0, 0))).toBe("1 copied now");
  });
  it("a plain transfer keeps its headline", () => {
    expect(finishedTitle(34, v, c(34))).toBe("All 34 tracks copied and verified in order");
    expect(finishedTitle(1, null, c(0, 1))).toBe("All 1 track is on the drive: 0 copied now, 1 already there");
  });
});
