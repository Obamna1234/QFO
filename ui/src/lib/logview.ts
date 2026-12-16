// The Troubleshooting panel's logic: merging new log entries, the severity
// filter chips and placeholder highlighting. Every text already comes
// scrubbed from the backend.

import type { LogLine, LogPreview, LogSeverity, LogView, SavedLog } from "./api";

/** The filter chips. Debug entries show under Info. */
export type Chip = "info" | "warning" | "error";
export type Chips = Record<Chip, boolean>;

export const ALL_CHIPS: Chips = { info: true, warning: true, error: true };

export function chipOf(s: LogSeverity): Chip {
  return s === "debug" ? "info" : s;
}

export function filterLines(lines: LogLine[], chips: Chips): LogLine[] {
  if (chips.info && chips.warning && chips.error) return lines;
  return lines.filter((l) => chips[chipOf(l.severity)]);
}

/** The severities a copy or save includes. */
export function chipSeverities(chips: Chips): LogSeverity[] {
  const out: LogSeverity[] = [];
  if (chips.info) out.push("debug", "info");
  if (chips.warning) out.push("warning");
  if (chips.error) out.push("error");
  return out;
}

/** "Info · Warning · Error" for the preview. */
export function severityLabel(sev: LogSeverity[]): string {
  const names: [LogSeverity, string][] = [
    ["info", "Info"],
    ["warning", "Warning"],
    ["error", "Error"],
  ];
  const shown = names.filter(([s]) => sev.includes(s)).map(([, n]) => n);
  return shown.length ? shown.join(" · ") : "Nothing";
}

/** Counts per chip (debug counted with info). */
export function chipCounts(counts: Record<LogSeverity, number>): Record<Chip, number> {
  return { info: counts.info + counts.debug, warning: counts.warning, error: counts.error };
}

export interface Lines {
  generation: number;
  lines: LogLine[];
}

/**
 * Adds a view's new lines to those already shown. A cleared log (a new
 * generation) starts afresh; lines the backend dropped (older than
 * `first_seq`) are dropped here too.
 */
export function merge(current: Lines | null, view: LogView): Lines {
  if (!current || current.generation !== view.generation) {
    return { generation: view.generation, lines: view.lines.slice(-view.max_entries) };
  }
  const last = current.lines.length ? current.lines[current.lines.length - 1].seq : -1;
  const kept = current.lines.filter((l) => l.seq >= view.first_seq);
  const added = view.lines.filter((l) => l.seq > last);
  const lines = kept.concat(added);
  return { generation: view.generation, lines: lines.slice(-view.max_entries) };
}

/** Where to ask from next time. */
export function nextSince(current: Lines | null): number {
  if (!current || !current.lines.length) return 0;
  return current.lines[current.lines.length - 1].seq + 1;
}

/**
 * Text split into plain parts and scrubbed parts: each run of text without
 * spaces that holds one of the scrubber's placeholders (`<file-1>`), such
 * as a whole path `<HOME>/Music/<file-1>.mp3`, for highlighting.
 */
export function placeholders(text: string): { text: string; ph: boolean }[] {
  const out: { text: string; ph: boolean }[] = [];
  const push = (t: string, ph: boolean) => {
    if (!t) return;
    const prev = out[out.length - 1];
    if (prev && prev.ph === ph) prev.text += t;
    else out.push({ text: t, ph });
  };
  const re = /\S*<[A-Za-z][A-Za-z0-9*-]*>\S*/g;
  let last = 0;
  for (const m of text.matchAll(re)) {
    const i = m.index ?? 0;
    push(text.slice(last, i), false);
    // Brackets and punctuation around the path stay plain text.
    const [, lead, core, tail] = /^([("'‘“]*)(.*?)([)\]"'’”,;:.!?]*)$/s.exec(m[0]) ?? ["", "", m[0], ""];
    push(lead, false);
    push(core, true);
    push(tail, false);
    last = i + m[0].length;
  }
  push(text.slice(last), false);
  return out;
}

export interface PreviewLine {
  /** The whole line. */
  text: string;
  kind: "head" | "warn" | "err" | "plain";
  /** Time and the coloured severity and code ("WARN  QFO-W211 "), then the rest. */
  time: string;
  mark: string;
  rest: string;
}

/** Preview text lines, with the severity and code of warnings and errors marked for colouring. */
export function previewLines(text: string): PreviewLine[] {
  const lines = text.replace(/\n$/, "").split("\n");
  let head = true;
  return lines.map((t) => {
    if (head) {
      if (t === "") head = false;
      return { text: t, kind: "head", time: "", mark: "", rest: t };
    }
    const m = /^(\d\d:\d\d:\d\d )((WARN |ERROR)\s(QFO-[A-Z]\d{3} )?)(.*)$/s.exec(t);
    if (!m) return { text: t, kind: "plain", time: "", mark: "", rest: t };
    return { text: t, kind: m[3] === "WARN " ? "warn" : "err", time: m[1], mark: m[2], rest: m[5] };
  });
}

/** The two backend calls the preview window makes. */
export interface PreviewApi {
  logPreview(includeNames: boolean, severities: LogSeverity[]): Promise<LogPreview>;
  copyLog(previewId: number, includeNames: boolean): Promise<SavedLog>;
}

/** Asks for the text Copy would copy, for the chips that are on. */
export function loadPreview(api: PreviewApi, includeNames: boolean, chips: Chips): Promise<LogPreview> {
  return api.logPreview(includeNames, chipSeverities(chips));
}

/**
 * Copies exactly the previewed text: the backend is given only its id, and
 * what the "Include full file names" switch shows now. The backend refuses
 * a preview made with the switch the other way, or copied before.
 */
export function copyPreviewed(api: PreviewApi, preview: LogPreview, includeNames: boolean): Promise<SavedLog> {
  return api.copyLog(preview.id, includeNames);
}

/**
 * Runs `task` one call at a time. A call made while one runs is run once
 * after it, and a reset asked for meanwhile is kept (finding R10); the
 * running task can see that a reset is waiting (`superseded`) and drop
 * its now stale answer.
 */
export function oneAtATime(
  task: (reset: boolean, superseded: () => boolean) => Promise<void>,
): (reset?: boolean) => Promise<void> {
  let busy = false;
  let again = false;
  let resetAgain = false;
  const run = async (reset = false): Promise<void> => {
    if (busy) {
      again = true;
      resetAgain ||= reset;
      return;
    }
    busy = true;
    try {
      await task(reset, () => resetAgain);
    } finally {
      busy = false;
      if (again) {
        const r = resetAgain;
        again = false;
        resetAgain = false;
        void run(r);
      }
    }
  };
  return run;
}
