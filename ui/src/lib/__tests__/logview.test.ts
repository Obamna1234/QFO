// The Troubleshooting panel: filters, merging live entries, placeholders
// and the copy preview.
import { describe, expect, it } from "vitest";
import type { LogLine, LogPreview, LogSeverity, LogView } from "../api";
import {
  ALL_CHIPS,
  chipCounts,
  chipSeverities,
  copyPreviewed,
  filterLines,
  loadPreview,
  merge,
  nextSince,
  oneAtATime,
  placeholders,
  previewLines,
  severityLabel,
  type PreviewApi,
} from "../logview";

function line(seq: number, severity: LogSeverity, text = `entry ${seq}`): LogLine {
  return { seq, time: "14:02:11", severity, code: null, text, fix: null };
}

function view(lines: LogLine[], extra: Partial<LogView> = {}): LogView {
  return {
    generation: 0,
    first_seq: lines[0]?.seq ?? 0,
    next_seq: (lines[lines.length - 1]?.seq ?? -1) + 1,
    lines,
    counts: { debug: 0, info: 0, warning: 0, error: 0 },
    entries: lines.length,
    bytes: 0,
    max_entries: 5000,
    max_bytes: 2 * 1024 * 1024,
    debug: false,
    ...extra,
  };
}

const sample = [line(0, "info"), line(1, "debug"), line(2, "warning"), line(3, "error"), line(4, "info")];

describe("severity filter", () => {
  it("shows everything with every chip on", () => {
    expect(filterLines(sample, ALL_CHIPS)).toBe(sample);
  });
  it("shows only the chosen severities; debug entries go with info", () => {
    const seqs = (c: typeof ALL_CHIPS) => filterLines(sample, c).map((l) => l.seq);
    expect(seqs({ info: false, warning: true, error: true })).toEqual([2, 3]);
    expect(seqs({ info: true, warning: false, error: false })).toEqual([0, 1, 4]);
    expect(seqs({ info: false, warning: false, error: true })).toEqual([3]);
    expect(seqs({ info: false, warning: false, error: false })).toEqual([]);
  });
  it("copies and saves what the chips show", () => {
    expect(chipSeverities(ALL_CHIPS)).toEqual(["debug", "info", "warning", "error"]);
    expect(chipSeverities({ info: false, warning: true, error: true })).toEqual(["warning", "error"]);
    expect(severityLabel(["debug", "info", "warning", "error"])).toBe("Info · Warning · Error");
    expect(severityLabel(["error"])).toBe("Error");
    expect(severityLabel([])).toBe("Nothing");
  });
  it("counts debug entries with info", () => {
    expect(chipCounts({ debug: 4, info: 31, warning: 2, error: 2 })).toEqual({ info: 35, warning: 2, error: 2 });
  });
});

describe("live merging", () => {
  it("appends new entries and asks from the next sequence number", () => {
    let cur = merge(null, view(sample.slice(0, 2)));
    expect(nextSince(cur)).toBe(2);
    cur = merge(cur, view(sample.slice(2), { first_seq: 0 }));
    expect(cur.lines.map((l) => l.seq)).toEqual([0, 1, 2, 3, 4]);
    expect(nextSince(null)).toBe(0);
  });
  it("never shows a line twice", () => {
    const cur = merge(merge(null, view(sample)), view(sample.slice(3), { first_seq: 0 }));
    expect(cur.lines.map((l) => l.seq)).toEqual([0, 1, 2, 3, 4]);
  });
  it("drops entries the backend dropped", () => {
    const cur = merge(merge(null, view(sample)), view([line(5, "info")], { first_seq: 3 }));
    expect(cur.lines.map((l) => l.seq)).toEqual([3, 4, 5]);
  });
  it("starts afresh after Clear", () => {
    const cur = merge(merge(null, view(sample)), view([line(9, "info")], { generation: 1, first_seq: 9 }));
    expect(cur.lines.map((l) => l.seq)).toEqual([9]);
    expect(cur.generation).toBe(1);
  });
  it("keeps at most the backend's entry limit", () => {
    const many = Array.from({ length: 30 }, (_, i) => line(i, "info"));
    const cur = merge(null, view(many, { max_entries: 10 }));
    expect(cur.lines.length).toBe(10);
    expect(cur.lines[0].seq).toBe(20);
  });
});

describe("placeholders", () => {
  it("are picked out for highlighting, a whole path at a time", () => {
    expect(placeholders("Added 48 files from <HOME>/Music/<folder-1> (2 skipped)")).toEqual([
      { text: "Added 48 files from ", ph: false },
      { text: "<HOME>/Music/<folder-1>", ph: true },
      { text: " (2 skipped)", ph: false },
    ]);
    expect(placeholders("Phone connected: <device-1> (MTP) <device-serial>")).toEqual([
      { text: "Phone connected: ", ph: false },
      { text: "<device-1>", ph: true },
      { text: " (MTP) ", ph: false },
      { text: "<device-serial>", ph: true },
    ]);
    expect(placeholders("open (C:\\<HOME>\\<file-*>.mp3): denied")).toEqual([
      { text: "open (", ph: false },
      { text: "C:\\<HOME>\\<file-*>.mp3", ph: true },
      { text: "): denied", ph: false },
    ]);
  });
  it("leave neutralised user text alone (the backend turns < > into ‹ ›)", () => {
    expect(placeholders("‹b›bold‹/b›")).toEqual([{ text: "‹b›bold‹/b›", ph: false }]);
    expect(placeholders("")).toEqual([]);
  });
});

describe("copy preview", () => {
  const text =
    "QFO log · v0.1.0 · Linux x86_64 · 2026-12-15\nScrubbed: names\nDebug logging off\n\n" +
    "14:02:11 INFO  ok\n14:05:31 WARN  QFO-W211 x\n14:07:48 ERROR QFO-E103 y\n               Fix: z\n";

  it("colours lines by severity and keeps the header apart", () => {
    const lines = previewLines(text);
    expect(lines.map((l) => l.kind)).toEqual(["head", "head", "head", "head", "plain", "warn", "err", "plain"]);
    expect(lines[5]).toMatchObject({ time: "14:05:31 ", mark: "WARN  QFO-W211 ", rest: "x" });
    expect(lines[6]).toMatchObject({ time: "14:07:48 ", mark: "ERROR QFO-E103 ", rest: "y" });
    // Nothing is lost: the parts make up the line the clipboard gets.
    for (const l of lines) expect(l.time + l.mark + l.rest).toBe(l.text);
  });

  it("asks for the chips' severities and copies only the previewed text, by id", async () => {
    const calls: unknown[][] = [];
    const preview: LogPreview = { id: 7, text, lines: 8, bytes: text.length, hidden: 0, severities: ["warning", "error"] };
    const fake: PreviewApi = {
      logPreview: async (...a) => {
        calls.push(["logPreview", ...a]);
        return preview;
      },
      copyLog: async (...a) => {
        calls.push(["copyLog", ...a]);
        return { lines: 8, bytes: text.length };
      },
    };
    const p = await loadPreview(fake, false, { info: false, warning: true, error: true });
    expect(calls).toEqual([["logPreview", false, ["warning", "error"]]]);
    await copyPreviewed(fake, p, false);
    expect(calls[1]).toEqual(["copyLog", 7, false]);
    expect(calls.length).toBe(2);
  });
});

describe("oneAtATime", () => {
  it("keeps a reset asked for while a refresh is on its way (R10)", async () => {
    const runs: { reset: boolean; superseded: () => boolean; done: () => void }[] = [];
    const refresh = oneAtATime(
      (reset, superseded) => new Promise<void>((done) => runs.push({ reset, superseded, done })),
    );
    void refresh();
    expect(runs.length).toBe(1);
    // Two calls while the first runs: one reset, one plain.
    void refresh(true);
    void refresh();
    expect(runs.length).toBe(1);
    expect(runs[0].superseded()).toBe(true);
    runs[0].done();
    await new Promise((r) => setTimeout(r, 0));
    // One more run, and it is the reset.
    expect(runs.length).toBe(2);
    expect(runs[1].reset).toBe(true);
    expect(runs[1].superseded()).toBe(false);
    runs[1].done();
    await new Promise((r) => setTimeout(r, 0));
    expect(runs.length).toBe(2);
  });
});
