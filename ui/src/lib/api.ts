// The bridge to the Rust backend. The interface only ever sends track ids,
// volume ids and options: every path comes from a dialog or a drop that the
// backend handles itself. QFO's phone browser gets opaque tokens for the
// folders and files the backend listed, and sends only those back.

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

/**
 * "external": a drive in /Volumes or /media not known to be removable (finding R10).
 * "phone": a phone or player reached over MTP.
 */
export type VolumeKind = "home" | "internal" | "removable" | "external" | "phone";
export type Role = "ready" | "source" | "destination";
export type OrderMethod = "numbered_prefix" | "sequential_timestamps" | "both";
export type Conflict = "skip" | "keep_both" | "replace";
export type SortKey = "auto" | "title" | "artist" | "file_name";

export interface CmdError {
  code: string;
  message: string;
  fix: string;
  /** The queue position of the file the error is about, if any. */
  index?: number;
}

export interface Row {
  id: number;
  title: string;
  artist: string;
  album: string;
  disc: number | null;
  track: number | null;
  duration_ms: number | null;
  size: number;
  file: string;
  source: string | null;
  source_kind: VolumeKind | null;
}

export interface QueueState {
  name: string;
  order: number[];
  can_undo: boolean;
  can_redo: boolean;
  total_bytes: number;
  total_ms: number;
}

export interface AddResult {
  state: QueueState;
  added: number;
  skipped: number;
  /** The user stopped adding: nothing was added. */
  stopped?: boolean;
}

export interface Volume {
  id: string;
  name: string;
  kind: VolumeKind;
  fs: string;
  total_bytes: number;
  free_bytes: number;
  role: Role;
  /** Why the device cannot be used now (a locked or busy phone, an iPhone). */
  problem: CmdError | null;
}

/** One level of QFO's phone browser. */
export interface PhoneFolder {
  volume_id: string;
  phone_name: string;
  /** This folder's token; null for the list of the phone's storages. */
  folder: string | null;
  crumbs: { token: string | null; name: string }[];
  entries: PhoneEntry[];
  can_create: boolean;
  /** Entries left out (names QFO cannot use, hidden files). */
  hidden: number;
}

export interface PhoneEntry {
  token: string;
  name: string;
  folder: boolean;
  size: number;
  audio: boolean;
}

export interface Destination {
  volume_id: string | null;
  volume_name: string;
  volume_kind: VolumeKind | null;
  folder: string;
}

export interface TransferRequest {
  method: OrderMethod;
  playlist: boolean;
  verify: boolean;
  conflict: Conflict;
  replace_earlier: boolean;
}

export interface Issue {
  severity: "error" | "warning";
  code: string;
  message: string;
  fix: string;
}

export interface PlanSummary {
  tracks: number;
  total_bytes: number;
  destination: Destination;
  fs_name: string;
  fat32: boolean;
  free_bytes: number | null;
  fits: boolean;
  too_large: number;
  earlier_files: number;
  /** Other audio files already in the folder (not from QFO). */
  other_audio_files: number;
  recommended: OrderMethod;
  /** The playlist's file name, with ".m3u8". */
  playlist_name: string | null;
  examples: string[];
  step_secs: number;
  /** The first file's date if the transfer starts now (seconds since 1970). */
  first_date_secs: number;
  blocked: boolean;
  /** Set when starting resumes an unfinished run of this transfer. */
  resume: ResumeInfo | null;
  issues: Issue[];
}

export interface ResumeInfo {
  done: number;
  total: number;
  /** Bytes of the files already done. */
  bytes: number;
}

/** What the last session left, restored when QFO starts. */
export interface Session {
  state: QueueState;
  destination: Destination | null;
  unfinished: ResumeInfo | null;
  request: TransferRequest | null;
}

export interface PlannedRow {
  name: string;
  size: number;
  source: string | null;
}

export interface StartInfo {
  /** This run's number; its end event carries the same one. */
  run?: number;
  files: PlannedRow[];
  total_bytes: number;
  destination: Destination;
  method: OrderMethod;
  verify: boolean;
  playlist_name: string | null;
  /** Set when this run continues an unfinished transfer (finding Q8). */
  resume: ResumeInfo | null;
}

export interface VerifyResult {
  ok: boolean;
  checked: number;
  hashes_matched: number;
  problems: number;
  /** Other audio files in the folder, which players mix in with these. */
  other_audio: number;
}

/** The last transfer, as the backend knows it (for a reloaded window). */
export interface TransferSnapshot {
  info: StartInfo;
  request: TransferRequest;
  running: boolean;
  paused: boolean;
  index: number | null;
  copied: number;
  verified: number;
  skipped: number;
  /** Already there, identical (C2-L4). */
  already_there: number;
  bytes_done: number;
  bytes_total: number;
  playlist_done: boolean;
  read_back_started: boolean;
  end: TransferEnd | null;
}

export interface TransferEnd {
  run?: number;
  outcome: "finished" | "failed" | "cancelled";
  error: CmdError | null;
  /** Copied by this run (C2-L4: each file is counted once). */
  copied: number;
  /** Already there, identical, from an earlier transfer. */
  already_there: number;
  /** Finished before a stop, by the run this one resumed. */
  done_before: number;
  /** Not there as planned: a different file has the name, or the user skipped it. */
  skipped: number;
  bytes: number;
  verify: VerifyResult | null;
}

/** Core events (qfo-core `Event`, tagged by `event`). */
export type TransferEvent =
  | { event: "transfer_started"; files: number; total_bytes: number; resume_from: number; bytes_done: number }
  | { event: "file_started"; index: number; name: string; size: number }
  | {
      event: "progress";
      index: number;
      file_bytes: number;
      file_size: number;
      bytes_done: number;
      bytes_total: number;
      bytes_per_sec: number;
    }
  | { event: "file_done"; index: number; name: string; verified: boolean }
  | { event: "file_skipped"; index: number; name: string; reason: string; identical: boolean }
  | { event: "paused" }
  | { event: "resumed" }
  | { event: "playlist_written"; name: string }
  | { event: "transfer_failed"; code: string; message: string }
  | { event: "transfer_finished"; copied: number; already_there: number; done_before: number; skipped: number; bytes: number }
  | { event: "read_back_started" }
  | { event: "part_cleaned_up" | "journal_damaged" | "earlier_file_removed" };

/** Activity log (Settings > Troubleshooting). Every text is scrubbed in the backend. */
export type LogSeverity = "debug" | "info" | "warning" | "error";

export interface LogLine {
  seq: number;
  /** Local clock time, "14:02:11". */
  time: string;
  severity: LogSeverity;
  code: string | null;
  text: string;
  fix: string | null;
}

export interface LogView {
  /** Changes when the log is cleared. */
  generation: number;
  first_seq: number;
  next_seq: number;
  lines: LogLine[];
  counts: Record<LogSeverity, number>;
  entries: number;
  bytes: number;
  max_entries: number;
  max_bytes: number;
  debug: boolean;
}

/** Exactly what Copy to clipboard copies. */
export interface LogPreview {
  id: number;
  text: string;
  lines: number;
  bytes: number;
  hidden: number;
  severities: LogSeverity[];
}

export interface SavedLog {
  lines: number;
  bytes: number;
}

export type DropEvent =
  | { state: "enter" | "leave" | "busy" }
  | { state: "done"; added: number; skipped: number }
  | { state: "error"; error: CmdError };

export const api = {
  queueState: () => invoke<QueueState>("queue_state"),
  queueRows: (ids: number[]) => invoke<Row[]>("queue_rows", { ids }),
  queueMove: (ids: number[], to: number) => invoke<QueueState>("queue_move", { ids, to }),
  queueRemove: (ids: number[]) => invoke<QueueState>("queue_remove", { ids }),
  queueUndo: () => invoke<QueueState>("queue_undo"),
  queueRedo: () => invoke<QueueState>("queue_redo"),
  queueSort: (key: SortKey, ignoreThe: boolean) => invoke<QueueState>("queue_sort", { key, ignoreThe }),
  queueSearch: (query: string) => invoke<number[]>("queue_search", { query }),
  addFiles: (volumeId: string | null = null) => invoke<AddResult | null>("add_files", { volumeId }),
  addFolder: (volumeId: string | null = null) => invoke<AddResult | null>("add_folder", { volumeId }),
  saveQueue: () => invoke<QueueState | null>("save_queue"),
  loadQueue: () => invoke<QueueState | null>("load_queue"),
  chooseDestination: (volumeId: string | null = null) =>
    invoke<Destination | null>("choose_destination", { volumeId }),
  destination: () => invoke<Destination | null>("destination"),
  listVolumes: () => invoke<Volume[]>("list_volumes"),
  phoneBrowse: (volumeId: string, folder: string | null = null) =>
    invoke<PhoneFolder>("phone_browse", { volumeId, folder }),
  phoneCreateFolder: (folder: string, name: string) => invoke<PhoneFolder>("phone_create_folder", { folder, name }),
  phoneAdd: (items: string[]) => invoke<AddResult>("phone_add", { items }),
  phoneAddStop: () => invoke<void>("phone_add_stop"),
  phoneSetDestination: (folder: string) => invoke<Destination | null>("phone_set_destination", { folder }),
  planTransfer: (request: TransferRequest) => invoke<PlanSummary>("plan_transfer", { request }),
  startTransfer: (request: TransferRequest) => invoke<StartInfo>("start_transfer", { request }),
  retryTransfer: () => invoke<StartInfo>("retry_transfer"),
  transferSnapshot: () => invoke<TransferSnapshot | null>("transfer_snapshot"),
  dismissTransfer: () => invoke<void>("dismiss_transfer"),
  skipTransferFile: (index: number) => invoke<QueueState>("skip_transfer_file", { index }),
  removeUnavailable: () => invoke<{ state: QueueState; removed: number }>("remove_unavailable"),
  pauseTransfer: () => invoke<void>("pause_transfer"),
  resumeTransfer: () => invoke<void>("resume_transfer"),
  cancelTransfer: () => invoke<void>("cancel_transfer"),
  verifyTransfer: () => invoke<VerifyResult>("verify_transfer"),
  restoreSession: () => invoke<Session | null>("restore_session"),
  resumeSession: () => invoke<StartInfo>("resume_session"),
  stopAndClose: () => invoke<void>("stop_and_close"),
  logView: (since: number, includeNames: boolean) => invoke<LogView>("log_view", { since, includeNames }),
  logPreview: (includeNames: boolean, severities: LogSeverity[]) =>
    invoke<LogPreview>("log_preview", { includeNames, severities }),
  /** The only clipboard access in QFO: the backend writes the previewed text. */
  copyLog: (previewId: number, includeNames: boolean) =>
    invoke<SavedLog>("copy_log", { previewId, includeNames }),
  saveLog: (includeNames: boolean, severities: LogSeverity[]) =>
    invoke<SavedLog | null>("save_log", { includeNames, severities }),
  logClear: () => invoke<void>("log_clear"),
  logSetDebug: (on: boolean) => invoke<void>("log_set_debug", { on }),
};

export const events = {
  queue: (f: (s: QueueState) => void): Promise<UnlistenFn> => listen<QueueState>("qfo://queue", (e) => f(e.payload)),
  volumes: (f: (v: Volume[]) => void): Promise<UnlistenFn> => listen<Volume[]>("qfo://volumes", (e) => f(e.payload)),
  transfer: (f: (e: TransferEvent) => void): Promise<UnlistenFn> =>
    listen<TransferEvent>("qfo://transfer", (e) => f(e.payload)),
  transferEnd: (f: (e: TransferEnd) => void): Promise<UnlistenFn> =>
    listen<TransferEnd>("qfo://transfer-end", (e) => f(e.payload)),
  drop: (f: (e: DropEvent) => void): Promise<UnlistenFn> => listen<DropEvent>("qfo://drop", (e) => f(e.payload)),
  phoneAdd: (f: (e: { found: number }) => void): Promise<UnlistenFn> =>
    listen<{ found: number }>("qfo://phone-add", (e) => f(e.payload)),
  closeRequested: (f: () => void): Promise<UnlistenFn> => listen("qfo://close-requested", () => f()),
  log: (f: () => void): Promise<UnlistenFn> => listen("qfo://log", () => f()),
};

/** A CmdError from whatever a failed invoke threw. */
export function asError(e: unknown): CmdError {
  if (e && typeof e === "object" && "code" in e && "message" in e) {
    const o = e as Partial<CmdError>;
    const out: CmdError = { code: String(o.code), message: String(o.message), fix: String(o.fix ?? "") };
    if (typeof o.index === "number" && Number.isInteger(o.index) && o.index >= 0) out.index = o.index;
    return out;
  }
  return { code: "QFO-E199", message: String(e), fix: "Try again." };
}
