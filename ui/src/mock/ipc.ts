// DEVELOPMENT ONLY: a fake backend so the real interface runs in a plain
// browser for screenshots (`npm run dev:mock`, or `vite build --mode mock`).
// It is loaded only when Vite's mode is "mock"; production builds drop it.
//
// URL parameters: ?scene=arrange|empty|options|progress|disconnect|removed|settings|scroll|resume|close
//                 &theme=dark|light  &rows=120 (up to 200000)

import { mockIPC } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import type { Destination, PlanSummary, QueueState, Row, StartInfo, Volume } from "../lib/api";

const params = new URLSearchParams(location.search);
const scene = params.get("scene") ?? "arrange";
const theme = params.get("theme");
const rowCount = Math.min(200_000, Number(params.get("rows") ?? (scene === "empty" ? 0 : 120)));

const BASE: [string, string, string, number, number, number, string][] = [
  ["Neon Harbour", "The Paper Lanterns", "Coastline Radio", 1, 1, 222, "SANDISK USB"],
  ["Slow Satellites", "The Paper Lanterns", "Coastline Radio", 1, 2, 245, "SANDISK USB"],
  ["Gravel and Gold", "Mara Velde", "Open Roads", 1, 3, 198, "This computer"],
  ["Midnight Exit 14", "Mara Velde", "Open Roads", 1, 7, 291, "This computer"],
  ["Paper Planes Over Leeds", "Hollow Pinewood", "Northern Static", 1, 2, 213, "Backup HDD"],
  ["Copperline", "Hollow Pinewood", "Northern Static (Deluxe)", 2, 1, 312, "Backup HDD"],
  ["Weathervane", "Juno Kestrel", "Small Hours", 1, 5, 207, "SANDISK USB"],
  ["Static Bloom", "Juno Kestrel", "Small Hours", 1, 6, 178, "SANDISK USB"],
  ["Lighthouse Keeper", "Ostara Lane", "Tidewater", 1, 1, 254, "This computer"],
  ["Overpass Lullaby", "Ostara Lane", "Tidewater", 1, 9, 229, "This computer"],
  ["Kilometre Zero", "The Dune Cartographers", "Mirage Atlas", 1, 3, 362, "Backup HDD"],
  ["Last Exit Sunrise", "The Dune Cartographers", "Mirage Atlas", 1, 11, 277, "Backup HDD"],
];
const KIND: Record<string, Row["source_kind"]> = {
  "SANDISK USB": "removable",
  "This computer": "home",
  "Backup HDD": "removable",
};

const rows = new Map<number, Row>();
let order: number[] = [];
for (let i = 0; i < rowCount; i++) {
  const b = BASE[i % BASE.length];
  const round = Math.floor(i / BASE.length);
  const id = i + 1;
  rows.set(id, {
    id,
    title: round ? `${b[0]} ${round + 1}` : b[0],
    artist: b[1],
    album: b[2],
    disc: b[3],
    track: b[4],
    duration_ms: b[5] * 1000,
    size: Math.round(b[5] * 30_000),
    file: `${b[0]}.mp3`,
    source: b[6],
    source_kind: KIND[b[6]],
  });
  order.push(id);
}
const undo: number[][] = [];
const redo: number[][] = [];

const GB = 1e9;
const volumes: Volume[] = [
  { id: "home", name: "This computer", kind: "home", fs: "ext4", total_bytes: 982 * GB, free_bytes: 412 * GB, role: "source" },
  { id: "usb", name: "SANDISK USB", kind: "removable", fs: "exfat", total_bytes: 32 * GB, free_bytes: 11.4 * GB, role: "source" },
  { id: "sd", name: "SD CARD", kind: "removable", fs: "vfat", total_bytes: 64 * GB, free_bytes: 51.2 * GB, role: "destination" },
  { id: "hdd", name: "Backup HDD", kind: "removable", fs: "ntfs", total_bytes: 2000 * GB, free_bytes: 1200 * GB, role: "source" },
];
let destination: Destination | null =
  scene === "empty" ? null : { volume_id: "sd", volume_name: "SD CARD", volume_kind: "removable", folder: "Music/Road Trip" };
if (scene === "empty") for (const v of volumes) v.role = "ready";

function state(): QueueState {
  let bytes = 0;
  let ms = 0;
  for (const id of order) {
    const r = rows.get(id)!;
    bytes += r.size;
    ms += r.duration_ms ?? 0;
  }
  return { name: "Road Trip", order: [...order], can_undo: undo.length > 0, can_redo: redo.length > 0, total_bytes: bytes, total_ms: ms };
}

function change(next: number[]) {
  undo.push(order);
  redo.length = 0;
  order = next;
}

function plan(): PlanSummary {
  const total = order.reduce((s, id) => s + rows.get(id)!.size, 0);
  const w = String(order.length).length;
  return {
    tracks: order.length,
    total_bytes: total,
    destination: destination!,
    fs_name: "vfat",
    fat32: true,
    free_bytes: 51.2 * GB,
    fits: true,
    too_large: 0,
    earlier_files: 0,
    recommended: "both",
    playlist_name: "Road Trip.m3u8",
    examples: order.slice(0, 2).map((id, i) => `${String(i + 1).padStart(w, "0")} - ${rows.get(id)!.file}`),
    step_secs: 2,
    blocked: false,
    resume: scene === "resume" ? { done: 47, total: order.length, bytes: 47 * 7_400_000 } : null,
    issues: [],
  };
}

function startInfo(): StartInfo {
  const p = plan();
  const w = String(order.length).length;
  return {
    files: order.map((id, i) => ({
      name: `${String(i + 1).padStart(w, "0")} - ${rows.get(id)!.file}`,
      size: rows.get(id)!.size,
      source: rows.get(id)!.source,
    })),
    total_bytes: p.total_bytes,
    destination: destination!,
    method: "both",
    verify: true,
    playlist_name: "Road Trip.m3u8",
    resume: p.resume,
  };
}

type Args = Record<string, unknown>;

// ?scene=resume starts empty, as QFO does, and restores the last session.
let restored = scene !== "resume";

function handle(cmd: string, a: Args): unknown {
  switch (cmd) {
    case "queue_state":
      return restored ? state() : { ...state(), order: [], total_bytes: 0, total_ms: 0 };
    case "queue_rows":
      return (a.ids as number[]).map((id) => rows.get(id)).filter(Boolean);
    case "queue_move": {
      const ids = new Set(a.ids as number[]);
      const block = order.filter((id) => ids.has(id));
      const rest = order.filter((id) => !ids.has(id));
      const to = Math.min(a.to as number, rest.length);
      change([...rest.slice(0, to), ...block, ...rest.slice(to)]);
      return state();
    }
    case "queue_remove": {
      const ids = new Set(a.ids as number[]);
      change(order.filter((id) => !ids.has(id)));
      return state();
    }
    case "queue_undo":
      if (undo.length) {
        redo.push(order);
        order = undo.pop()!;
      }
      return state();
    case "queue_redo":
      if (redo.length) {
        undo.push(order);
        order = redo.pop()!;
      }
      return state();
    case "queue_sort": {
      const key = (r: Row) => `${r.artist}\u0000${r.album}\u0000${r.disc}\u0000${String(r.track).padStart(4, "0")}`;
      change([...order].sort((x, y) => key(rows.get(x)!).localeCompare(key(rows.get(y)!))));
      return state();
    }
    case "queue_search": {
      const words = String(a.query).toLowerCase().split(/\s+/).filter(Boolean);
      return order.filter((id) => {
        const r = rows.get(id)!;
        const hay = `${r.title} ${r.artist} ${r.album} ${r.file}`.toLowerCase();
        return words.every((w) => hay.includes(w));
      });
    }
    case "add_files":
    case "add_folder":
    case "save_queue":
    case "load_queue":
      return null; // the dialog was "cancelled"
    case "choose_destination":
      return destination;
    case "destination":
      return restored ? destination : null;
    case "list_volumes":
      return volumes;
    case "plan_transfer":
      return plan();
    case "start_transfer":
    case "retry_transfer":
      return startInfo();
    case "pause_transfer":
      void emit("qfo://transfer", { event: "paused" });
      return null;
    case "resume_transfer":
      void emit("qfo://transfer", { event: "resumed" });
      return null;
    case "cancel_transfer":
      return null;
    case "restore_session":
      restored = true;
      return scene === "resume"
        ? {
            state: state(),
            destination,
            unfinished: { done: 47, total: order.length, bytes: 47 * 7_400_000 },
            request: { method: "both", playlist: true, verify: true, conflict: "keep_both", replace_earlier: false },
          }
        : null;
    case "resume_session":
      return startInfo();
    case "stop_and_close":
      return null;
    case "verify_transfer":
      return { ok: true, checked: order.length, hashes_matched: order.length, problems: 0 };
  }
  throw new Error(`mock: unknown command ${cmd}`);
}

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function until<T>(f: () => T | null | undefined, tries = 100): Promise<T> {
  for (let i = 0; i < tries; i++) {
    const v = f();
    if (v) return v;
    await wait(20);
  }
  throw new Error("mock: element not found");
}

function pointer(type: string, el: Element, x: number, y: number) {
  el.dispatchEvent(
    new PointerEvent(type, { bubbles: true, clientX: x, clientY: y, button: 0, pointerId: 1, isPrimary: true }),
  );
}

/** ?scene=scroll: scrolls through the list and records frame times. */
async function scrollTest() {
  const sc = await until(() => document.querySelector<HTMLElement>(".scroller"));
  await until(() => document.querySelector('[data-index="0"]'));
  const times: number[] = [];
  for (let i = 0; i < 60; i++) {
    const t0 = performance.now();
    sc.scrollTop = (i + 1) * 61_000;
    sc.dispatchEvent(new Event("scroll"));
    await new Promise((r) => setTimeout(r, 0));
    void sc.querySelector(".content")?.getBoundingClientRect(); // force layout
    times.push(performance.now() - t0);
  }
  const rendered = document.querySelectorAll("[data-index]").length;
  times.sort((a, b) => a - b);
  document.documentElement.dataset.perf = JSON.stringify({
    rows: order.length,
    rendered,
    median_ms: times[30].toFixed(2),
    max_ms: times[59].toFixed(2),
    first: document.querySelector("[data-index]")?.getAttribute("data-index"),
  });
}

async function playScene() {
  if (scene === "scroll") return scrollTest();
  if (scene === "settings") {
    const b = await until(() =>
      Array.from(document.querySelectorAll<HTMLButtonElement>("button")).find((x) => x.textContent?.trim() === "Settings"),
    );
    b.click();
    return;
  }
  if (scene === "arrange") {
    // Select rows 7 and 8 and drag them between rows 2 and 3.
    const row7 = await until(() => document.querySelector<HTMLElement>('[data-index="6"]'));
    const row8 = document.querySelector<HTMLElement>('[data-index="7"]')!;
    const r7 = row7.getBoundingClientRect();
    const r8 = row8.getBoundingClientRect();
    pointer("pointerdown", row7, r7.left + 300, r7.top + 20);
    pointer("pointerup", row7, r7.left + 300, r7.top + 20);
    row8.dispatchEvent(
      new PointerEvent("pointerdown", { bubbles: true, clientX: r8.left + 300, clientY: r8.top + 20, button: 0, pointerId: 1, shiftKey: true }),
    );
    pointer("pointerup", row8, r8.left + 300, r8.top + 20);
    await wait(50);
    pointer("pointerdown", row7, r7.left + 20, r7.top + 20);
    const target = r7.top - 4 * 40 + 2;
    for (let y = r7.top + 20; y >= target; y -= 20) {
      pointer("pointermove", row7, r7.left + 320, y);
      await wait(10);
    }
    pointer("pointermove", row7, r7.left + 330, target);
    (document.querySelector('[role="grid"]') as HTMLElement | null)?.focus();
  }
  if (scene === "close") {
    await until(() => document.querySelector('[data-index="0"]'));
    await emit("qfo://close-requested", null);
    return;
  }
  if (scene === "options" || scene === "progress" || scene === "disconnect" || scene === "removed") {
    const btn = await until(() =>
      Array.from(document.querySelectorAll<HTMLButtonElement>("button")).find((b) => b.textContent?.trim() === "Transfer"),
    );
    btn.click();
    if (scene === "options") return;
    const go = await until(() =>
      Array.from(document.querySelectorAll<HTMLButtonElement>("button")).find(
        (b) => b.textContent?.trim() === "Start transfer" && !b.disabled,
      ),
    );
    go.click();
    await wait(100);
    const info = startInfo();
    const total = info.total_bytes;
    const done = scene === "progress" ? 58 : 47;
    await emit("qfo://transfer", { event: "transfer_started", files: info.files.length, total_bytes: total, resume_from: 0, bytes_done: 0 });
    let bytes = 0;
    for (let i = 0; i < done; i++) {
      bytes += info.files[i].size;
      await emit("qfo://transfer", { event: "file_done", index: i, name: info.files[i].name, verified: i < done - 2 });
    }
    await emit("qfo://transfer", { event: "file_started", index: done, name: info.files[done].name, size: info.files[done].size });
    await emit("qfo://transfer", {
      event: "progress",
      index: done,
      file_bytes: Math.round(info.files[done].size * 0.64),
      file_size: info.files[done].size,
      bytes_done: Math.round(total * 0.48),
      bytes_total: total,
      bytes_per_sec: 18_400_000,
    });
    void bytes;
    if (scene === "disconnect") {
      await emit("qfo://transfer-end", {
        outcome: "failed",
        error: {
          code: "QFO-E103",
          message: "the destination was disconnected while copying",
          fix: "Reconnect the destination drive, then resume. Files already copied are kept.",
        },
        copied: 0,
        skipped: 0,
        bytes: 0,
        verify: null,
      });
    }
    if (scene === "removed") {
      await emit("qfo://transfer-end", {
        outcome: "failed",
        error: {
          code: "QFO-E119",
          message: "the destination folder was deleted or moved while creating a file",
          fix: "The drive is still connected, but the folder QFO was copying into is gone. Choose a folder again and start the transfer.",
        },
        copied: 0,
        skipped: 0,
        bytes: 0,
        verify: null,
      });
    }
  }
}

export function installMock(): void {
  // Report Content-Security-Policy violations (screenshots are taken with
  // the app's CSP sent as a header) in the page title and a data attribute.
  const seen: string[] = [];
  document.addEventListener("securitypolicyviolation", (e) => {
    seen.push(`${e.violatedDirective} ${e.blockedURI} ${e.sample}`);
    document.documentElement.dataset.csp = seen.join(" | ");
  });
  if (theme === "light" || theme === "dark") localStorage.setItem("qfo.theme", theme);
  mockIPC((cmd, args) => handle(cmd, (args ?? {}) as Args), { shouldMockEvents: true });
  void wait(150).then(playScene);
}
