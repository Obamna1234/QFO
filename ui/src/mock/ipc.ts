// DEVELOPMENT ONLY: a fake backend so the real interface runs in a plain
// browser for screenshots (`npm run dev:mock`, or `vite build --mode mock`).
// It is loaded only when Vite's mode is "mock"; production builds drop it.
//
// URL parameters: ?scene=arrange|empty|options|progress|disconnect|removed|settings|scroll|resume|close
//                         |phone-dest|phone-source|phone-locked|phone-options|phone-progress
//                         |troubleshooting|copy-preview
//                 &theme=dark|light  &rows=120 (up to 200000)

import { mockIPC } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import type {
  Destination,
  LogLine,
  LogSeverity,
  LogView,
  PhoneFolder,
  PlanSummary,
  QueueState,
  Row,
  StartInfo,
  Volume,
} from "../lib/api";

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
  "Backup HDD": "external",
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
const phoneScene = scene.startsWith("phone-");
const PHONE_ID = "phone:3f9a0c1d2e4b5a69";
const volumes: Volume[] = [
  { id: "home", name: "This computer", kind: "home", fs: "ext4", total_bytes: 982 * GB, free_bytes: 412 * GB, role: "source", problem: null },
  { id: "usb", name: "SANDISK USB", kind: "removable", fs: "exfat", total_bytes: 32 * GB, free_bytes: 11.4 * GB, role: "source", problem: null },
  { id: "sd", name: "SD CARD", kind: "removable", fs: "vfat", total_bytes: 64 * GB, free_bytes: 51.2 * GB, role: phoneScene ? "ready" : "destination", problem: null },
  { id: "hdd", name: "Backup HDD", kind: "external", fs: "ntfs", total_bytes: 2000 * GB, free_bytes: 1200 * GB, role: "source", problem: null },
  {
    id: PHONE_ID,
    name: "Galaxy S24",
    kind: "phone",
    fs: "MTP",
    total_bytes: scene === "phone-locked" ? 0 : 128 * GB,
    free_bytes: scene === "phone-locked" ? 0 : 31.2 * GB,
    role: scene === "phone-options" || scene === "phone-progress" ? "destination" : "ready",
    problem:
      scene === "phone-locked"
        ? {
            code: "QFO-E121",
            message: "The phone is locked or not set to File transfer.",
            fix: 'Unlock the phone, pull down its notifications, tap the USB notification and choose "File transfer".',
          }
        : null,
  },
];
if (scene === "phone-locked") {
  volumes.push({
    id: "phone:77c1e0aa9b3d4f12",
    name: "iPhone",
    kind: "phone",
    fs: "MTP",
    total_bytes: 0,
    free_bytes: 0,
    role: "ready",
    problem: {
      code: "QFO-E123",
      message: "iPhone isn't supported.",
      fix: "iPhones and iPads do not let other programs copy music onto them over USB: only Apple's Music app or Finder can.",
    },
  });
}
let destination: Destination | null =
  scene === "empty" || scene === "phone-dest" || scene === "phone-source" || scene === "phone-locked"
    ? null
    : phoneScene
      ? { volume_id: PHONE_ID, volume_name: "Galaxy S24", volume_kind: "phone", folder: "Music/Road Trip" }
      : { volume_id: "sd", volume_name: "SD CARD", volume_kind: "removable", folder: "Music/Road Trip" };
if (scene === "empty") for (const v of volumes) v.role = "ready";

// A pretend phone for QFO's phone browser.
interface PNode {
  name: string;
  folder: boolean;
  size: number;
  children?: PNode[];
}
const dir = (name: string, children: PNode[] = []): PNode => ({ name, folder: true, size: 0, children });
const mp3 = (name: string, mb: number): PNode => ({ name, folder: false, size: Math.round(mb * 1e6), children: undefined });
const PHONE: PNode = dir("Internal storage", [
  dir("Alarms"),
  dir("DCIM", [dir("Camera")]),
  dir("Documents"),
  dir("Download", [mp3("voice-note.m4a", 1.2), { name: "boarding-pass.pdf", folder: false, size: 210_000 }]),
  dir("Music", [
    dir("Coastline Radio", [
      mp3("01 Neon Harbour.mp3", 6.7),
      mp3("02 Slow Satellites.mp3", 7.4),
      mp3("03 Harbour Lights.mp3", 6.1),
      mp3("04 Low Tide.mp3", 8.2),
      { name: "cover.jpg", folder: false, size: 412_000 },
    ]),
    dir("Open Roads", [mp3("03 Gravel and Gold.mp3", 5.9), mp3("07 Midnight Exit 14.mp3", 8.7)]),
    dir("Podcasts"),
    mp3("Weathervane.mp3", 6.2),
    mp3("Static Bloom.flac", 24.1),
  ]),
  dir("Notifications"),
  dir("Podcasts"),
  dir("Ringtones"),
]);
const tokens = new Map<string, PNode[]>();
let nextToken = 1;
function tokenFor(chain: PNode[]): string {
  const t = `t${nextToken++}`;
  tokens.set(t, chain);
  return t;
}
const AUDIO = /\.(mp3|flac|m4a|aac|ogg|opus|wav|wma|aiff?)$/i;
function phoneFolder(chain: PNode[]): PhoneFolder {
  const here = chain[chain.length - 1];
  const crumbs: PhoneFolder["crumbs"] = [{ token: null, name: "Galaxy S24" }];
  for (let i = 1; i < chain.length; i++) crumbs.push({ token: tokenFor(chain.slice(0, i + 1)), name: chain[i].name });
  const kids = [...(here.children ?? [])].sort((a, b) => Number(b.folder) - Number(a.folder) || a.name.localeCompare(b.name));
  return {
    volume_id: PHONE_ID,
    phone_name: "Galaxy S24",
    folder: tokenFor(chain),
    crumbs,
    entries: kids.map((k) => ({ token: tokenFor([...chain, k]), name: k.name, folder: k.folder, size: k.size, audio: !k.folder && AUDIO.test(k.name) })),
    can_create: true,
    hidden: here.name === "Internal storage" ? 2 : 0,
  };
}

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
    fs_name: phoneScene ? "MTP" : "vfat",
    fat32: !phoneScene,
    free_bytes: phoneScene ? 31.2 * GB : 51.2 * GB,
    fits: true,
    too_large: 0,
    earlier_files: 0,
    other_audio_files: 0,
    recommended: "both",
    playlist_name: "Road Trip.m3u8",
    examples: order.slice(0, 2).map((id, i) => `${String(i + 1).padStart(w, "0")} - ${rows.get(id)!.file}`),
    step_secs: phoneScene ? 1 : 2,
    first_date_secs: (Math.floor(Date.now() / 1000) - order.length * 2 - 2) & ~1,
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

// The activity log, as the backend sends it: already scrubbed.
const FIX_E103 = "Reconnect the destination drive, then resume. Files already copied are kept.";
const FIX_E104 = "Free up space on the destination or remove some files from the list, then resume.";
const LOG: [string, LogSeverity, string | null, string, string | null][] = [
  ["14:01:58", "info", null, "QFO started. Debug logging off", null],
  ["14:01:58", "info", null, "Watching for devices", null],
  ["14:02:11", "info", null, "Phone connected: <device-1> (MTP) <device-serial>", null],
  ["14:02:12", "info", null, "Drive connected: <device-2> (USB drive or card, exfat, 32 GB)", null],
  ["14:02:40", "info", null, "Added 48 files from /media/<USER>/<device-2>/Music/<folder-1> (2 skipped)", null],
  ["14:02:52", "info", null, "Added 72 files from <HOME>/Music/<folder-2>", null],
  ["14:03:05", "info", null, "Sorted by artist › album › disc › track (120 tracks)", null],
  ["14:05:20", "info", null, "Destination: <phone>/Music/<folder-3>", null],
  [
    "14:05:22",
    "info",
    null,
    "Transfer started: 120 files to <phone>/Music/<folder-3> · numbered + dates, verify on, playlist on",
    null,
  ],
  ["14:05:22", "info", null, "Copying 120 files (842 MB)", null],
  [
    "14:05:31",
    "warning",
    "QFO-W211",
    "Tags could not be read, the file name is used: <HOME>/Music/<folder-2>/<file-1>.mp3",
    "Fix the file's tags in a tag editor to sort it by album and track.",
  ],
  ["14:07:48", "error", "QFO-E103", "Transfer stopped: the destination was disconnected while copying", FIX_E103],
  ["14:07:49", "info", null, "Phone disconnected: <device-1>", null],
  ["14:08:20", "info", null, "Phone connected: <device-1> (MTP) <device-serial>", null],
  ["14:08:24", "info", null, "Copying 120 files (842 MB), resuming at file 48", null],
  [
    "14:09:57",
    "error",
    "QFO-E104",
    "Transfer stopped: not enough space on the destination (needs 212 MB, 0 B free)",
    FIX_E104,
  ],
  [
    "14:09:57",
    "warning",
    "QFO-E122",
    "The phone did not keep the file dates QFO set",
    "Choose the numbered-prefix method (or Both): file names keep the order on every player.",
  ],
  ["14:10:04", "info", null, "Read back: 96 files checked, 96 checksums matched, order kept", null],
];
const NAMES: Record<string, string> = {
  "<folder-1>": "Road Trip",
  "<folder-2>": "Mixes",
  "<folder-3>": "Road Trip",
  "<file-1>.mp3": "Neon Harbour (demo).mp3",
};
let logLines: LogLine[] = LOG.map(([time, severity, code, text, fix], seq) => ({ seq, time, severity, code, text, fix }));
let logGen = 0;
let logDebug = false;
let previewText = "";
let previewId = 0;
let previewNames = false;

function named(text: string, on: boolean): string {
  return on ? text.replace(/<(folder-\d|file-1>\.mp3)>?/g, (m) => NAMES[m] ?? m) : text;
}

function logView(since: number, includeNames: boolean): LogView {
  const counts = { debug: 0, info: 0, warning: 0, error: 0 };
  for (const l of logLines) counts[l.severity]++;
  return {
    generation: logGen,
    first_seq: logLines[0]?.seq ?? 0,
    next_seq: (logLines[logLines.length - 1]?.seq ?? -1) + 1,
    lines: logLines.filter((l) => l.seq >= since).map((l) => ({ ...l, text: named(l.text, includeNames) })),
    counts,
    entries: logLines.length,
    bytes: logLines.reduce((n, l) => n + 96 + l.text.length * 2, 0),
    max_entries: 5000,
    max_bytes: 2 * 1024 * 1024,
    debug: logDebug,
  };
}

function logPreview(includeNames: boolean, severities: LogSeverity[]) {
  const head = [
    "QFO log · v0.1.0 · Windows x86_64 · 2026-12-15",
    includeNames
      ? "Scrubbed: user names, home folders, tags, devices, serials hidden (file names included)"
      : "Scrubbed: names, paths, tags, devices, serials hidden",
    logDebug ? "Debug logging on" : "Debug logging off",
    "",
  ];
  const body: string[] = [];
  for (const l of logLines) {
    if (!severities.includes(l.severity)) continue;
    const sev = l.severity === "warning" ? "WARN" : l.severity.toUpperCase();
    body.push(`${l.time} ${sev.padEnd(5)} ${l.code ? l.code + " " : ""}${named(l.text, includeNames)}`);
    if (l.fix) body.push(`${" ".repeat(15)}Fix: ${l.fix}`);
  }
  previewText = head.concat(body).join("\n") + "\n";
  previewNames = includeNames;
  return {
    id: ++previewId,
    text: previewText,
    lines: head.length + body.length,
    bytes: new TextEncoder().encode(previewText).length,
    hidden: (previewText.match(/<[a-zA-Z][\w*-]*>/g) ?? []).length,
    severities,
  };
}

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
    case "phone_browse": {
      const chain = a.folder == null ? [PHONE] : tokens.get(a.folder as string);
      if (!chain) throw { code: "QFO-E107", message: "not chosen", fix: "" };
      return phoneFolder(chain);
    }
    case "phone_create_folder": {
      const chain = tokens.get(a.folder as string)!;
      const made = dir(String(a.name).trim());
      chain[chain.length - 1].children!.push(made);
      return phoneFolder([...chain, made]);
    }
    case "phone_add":
      return { state: state(), added: 0, skipped: 0, stopped: false };
    case "phone_add_stop":
      return undefined;
    case "phone_set_destination": {
      const chain = tokens.get(a.folder as string)!;
      destination = {
        volume_id: PHONE_ID,
        volume_name: "Galaxy S24",
        volume_kind: "phone",
        folder: chain.slice(1).map((n) => n.name).join("/"),
      };
      for (const v of volumes) v.role = v.id === PHONE_ID ? "destination" : v.role === "destination" ? "ready" : v.role;
      return destination;
    }
    case "plan_transfer":
      return plan();
    case "start_transfer":
    case "retry_transfer":
      return startInfo();
    case "skip_transfer_file":
      change(order.filter((_, i) => i !== (a.index as number)));
      return state();
    case "transfer_snapshot":
    case "dismiss_transfer":
      return null;
    case "remove_unavailable":
      return { state: state(), removed: 0 };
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
      return { ok: true, checked: order.length, hashes_matched: order.length, problems: 0, other_audio: 0 };
    case "log_view":
      return logView(a.since as number, a.includeNames as boolean);
    case "log_preview":
      return logPreview(a.includeNames as boolean, a.severities as LogSeverity[]);
    case "copy_log":
      // Like the backend: only the latest preview, as the switch shows it.
      if (a.previewId !== previewId || a.includeNames !== previewNames)
        throw { code: "QFO-E199", message: "the log changed since the preview was shown", fix: "" };
      return { lines: previewText.split("\n").length - 1, bytes: previewText.length };
    case "save_log":
      // The mock never touches the clipboard or the disk.
      return { lines: previewText.split("\n").length - 1, bytes: previewText.length };
    case "log_clear":
      logLines = [];
      logGen++;
      return null;
    case "log_set_debug":
      logDebug = a.on as boolean;
      return null;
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

const byText = (t: string, sel = "button") =>
  until(() => Array.from(document.querySelectorAll<HTMLElement>(sel)).find((b) => b.textContent?.trim() === t));

async function playScene() {
  if (scene === "scroll") return scrollTest();
  if (scene === "phone-dest") {
    (await byText("Send here")).click();
    (await byText("Music", ".phone button.entry")).click();
    await until(() => document.querySelector(".phone .crumb.here")?.textContent === "Music" || null);
    (await byText("New folder")).click();
    const input = await until(() => document.querySelector<HTMLInputElement>(".phone .newf input"));
    input.value = "Road Trip";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    return;
  }
  if (scene === "phone-source") {
    (await byText("Add music")).click();
    (await byText("Music", ".phone button.entry")).click();
    (await byText("Coastline Radio", ".phone button.entry")).click();
    await until(() => document.querySelector(".phone .crumb.here")?.textContent === "Coastline Radio" || null);
    const checks = await until(() => {
      const c = document.querySelectorAll<HTMLButtonElement>(".phone button.check");
      return c.length ? c : null;
    });
    checks[0].click();
    checks[1].click();
    checks[3].click();
    return;
  }
  if (scene === "troubleshooting" || scene === "copy-preview") {
    (await byText("Settings")).click();
    (await byText("Troubleshooting")).click();
    await until(() => document.querySelector(".entries .entry"));
    if (scene === "copy-preview") {
      (await byText("Copy log")).click();
      await until(() => document.querySelector(".pv .pre span"));
    }
    return;
  }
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
  if (scene === "phone-options" || scene === "phone-progress") {
    await until(() => document.querySelector('[data-index="0"]'));
  }
  if (
    scene === "options" ||
    scene === "progress" ||
    scene === "disconnect" ||
    scene === "removed" ||
    scene === "phone-options" ||
    scene === "phone-progress"
  ) {
    const btn = await until(() =>
      Array.from(document.querySelectorAll<HTMLButtonElement>("button")).find((b) => b.textContent?.trim() === "Transfer"),
    );
    btn.click();
    if (scene === "options" || scene === "phone-options") return;
    const go = await until(() =>
      Array.from(document.querySelectorAll<HTMLButtonElement>("button")).find(
        (b) => b.textContent?.trim() === "Start transfer" && !b.disabled,
      ),
    );
    go.click();
    await wait(100);
    const info = startInfo();
    const total = info.total_bytes;
    const done = scene === "progress" || scene === "phone-progress" ? 58 : 47;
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
        already_there: 0,
        done_before: 0,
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
        already_there: 0,
        done_before: 0,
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
