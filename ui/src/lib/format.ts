// Display formatting. Sizes use decimal units, like file managers on
// macOS and most drive packaging (a "32 GB" stick).

export function bytes(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n) || n < 0) return "—";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let v = n;
  let i = 0;
  while (v >= 1000 && i < units.length - 1) {
    v /= 1000;
    i++;
  }
  if (i === 0) return `${Math.round(v)} B`;
  // 842 MB, 31.2 GB, 1.2 TB: three significant digits at most.
  const digits = v >= 100 ? 0 : 1;
  return `${v.toFixed(digits).replace(/\.0$/, "")} ${units[i]}`;
}

/** 3:42, 1:02:03. */
export function trackTime(ms: number | null | undefined): string {
  if (ms == null || !Number.isFinite(ms) || ms < 0) return "";
  const s = Math.round(ms / 1000);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  const ss = String(sec).padStart(2, "0");
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

/** "7 h 48 min", "12 min", "45 s". */
export function playTime(ms: number): string {
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s} s`;
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return h > 0 ? `${h} h ${m} min` : `${m} min`;
}

/** "About 24 s", "About 3 min", "About 1 h 5 min". */
export function eta(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "—";
  if (seconds < 60) return `About ${Math.max(1, Math.round(seconds))} s`;
  const m = Math.round(seconds / 60);
  if (m < 60) return m === 1 ? "About 1 minute" : `About ${m} min`;
  return `About ${Math.floor(m / 60)} h ${m % 60} min`;
}

/**
 * Rough seconds a transfer takes: writing, reading back (with Verify), and a
 * fixed cost per file (creating, flushing, renaming, the journal), which
 * dominates for many small files: 100,000 tiny files are minutes, not
 * seconds, over USB (finding Q2).
 */
export function transferSeconds(totalBytes: number, files: number, removable: boolean, verify: boolean): number {
  const write = removable ? 25e6 : 120e6;
  const read = removable ? 35e6 : 400e6;
  const perFile = removable ? 0.03 : 0.002;
  return totalBytes / write + (verify ? totalBytes / read : 0) + files * perFile;
}

/** "1 · 01" for disc 1 track 1; "— · 07" without a disc; "" without both. */
export function discTrack(disc: number | null, track: number | null): string {
  if (disc == null && track == null) return "";
  const t = track == null ? "—" : String(track).padStart(2, "0");
  return `${disc ?? 1} · ${t}`;
}

export function plural(n: number, one: string, many = `${one}s`): string {
  return `${n.toLocaleString("en-GB")} ${n === 1 ? one : many}`;
}

/** Splits "001 - Name.mp3" into ["001 - ", "Name.mp3"] for highlighting. */
export function splitPrefix(name: string): [string, string] {
  const m = /^(\d+ - )(.*)$/s.exec(name);
  return m ? [m[1], m[2]] : ["", name];
}

/** HH:MM:SS in local time. */
export function clock(d: Date): string {
  return [d.getHours(), d.getMinutes(), d.getSeconds()]
    .map((x) => String(x).padStart(2, "0"))
    .join(":");
}

/**
 * The first dates the files get, from the plan's own base time and step
 * (finding C1-L8: the preview was computed apart and did not match).
 */
export function previewDates(firstSecs: number | null | undefined, stepSecs: number, n = 3): string[] {
  // Unknown (no plan, or the check was refused): no dates rather than made-up ones.
  if (!firstSecs || firstSecs <= 0 || !(stepSecs > 0)) return [];
  return Array.from({ length: n }, (_, i) => clock(new Date((firstSecs + i * stepSecs) * 1000)));
}

/** The playlist file shown to the user: the planned name already ends in ".m3u8" (finding Q6). */
export function playlistFile(name: string | null | undefined): string {
  return name ?? "Named after the folder (.m3u8)";
}
