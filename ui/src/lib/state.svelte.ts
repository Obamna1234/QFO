// App state. The backend owns the queue; this keeps the order, a cache of
// display rows by id, the selection and the transfer's progress.

import { safeText } from "./display";
import {
  api,
  asError,
  type CmdError,
  type Destination,
  type QueueState,
  type ResumeInfo,
  type Row,
  type SortKey,
  type StartInfo,
  type TransferEnd,
  type TransferEvent,
  type TransferRequest,
  type Volume,
} from "./api";
import * as sel from "./selection";
import { stepTarget } from "./reorder";
import { plural } from "./format";
import { finishedTitle, isActive, type Phase } from "./transfer";
import { ALL_CHIPS, type Chips } from "./logview";

export type View = "arrange" | "transfers" | "settings";
export type SettingsSection = "general" | "appearance" | "transfers" | "troubleshooting" | "about";
export type ThemeChoice = "system" | "light" | "dark";

/**
 * Rows kept in the interface at most. Rows are fetched for what is on
 * screen (and a margin), never for the whole queue: a 10,000-track queue
 * held every row and pushed the web process's memory up (finding C1-M3).
 */
export const MAX_CACHED_ROWS = 1_500;
/** The most rows fetched in one call. */
const ROW_CHUNK = 500;

export class QueueStore {
  name = $state("New queue");
  order = $state.raw<number[]>([]);
  canUndo = $state(false);
  canRedo = $state(false);
  totalBytes = $state(0);
  totalMs = $state(0);
  /** Bumped when rows arrive, so views re-read the (non-reactive) cache. */
  rowsVersion = $state(0);
  /** Display rows by id: only those recently shown (see {@link ensureRows}). */
  rows = new Map<number, Row>();
  private fetching = new Set<number>();
  selection = $state.raw<sel.Selection>(sel.empty());
  /** The focused row, as an index into `shown`. */
  focus = $state(0);
  query = $state("");
  filtered = $state.raw<number[] | null>(null);
  busy = $state(false);
  sortKey = $state<SortKey>("auto");

  shown = $derived(this.filtered ?? this.order);
  /** How many selected tracks Delete would remove. */
  selectedCount = $derived(
    this.filtered ? sel.actionable(this.selection.ids, this.order, this.filtered).length : this.selection.ids.size,
  );
  filtering = $derived(this.filtered !== null);

  async apply(s: QueueState): Promise<void> {
    this.name = s.name;
    this.order = s.order;
    this.canUndo = s.can_undo;
    this.canRedo = s.can_redo;
    this.totalBytes = s.total_bytes;
    this.totalMs = s.total_ms;
    const present = new Set(s.order);
    this.selection = sel.prune(this.selection, present);
    for (const id of this.rows.keys()) if (!present.has(id)) this.rows.delete(id);
    if (this.query.trim()) await this.search(this.query);
    this.focus = Math.max(0, Math.min(this.focus, this.shown.length - 1));
  }

  async search(q: string): Promise<void> {
    this.query = q;
    if (!q.trim()) {
      this.filtered = null;
      return;
    }
    const ids = await api.queueSearch(q);
    // A newer search may have started meanwhile.
    if (this.query === q) this.filtered = ids;
  }

  /**
   * Fetches the rows of `ids` that are not cached yet (the table asks for
   * the rows on screen). The cache keeps the most recently used rows.
   */
  async ensureRows(ids: readonly number[]): Promise<void> {
    const missing: number[] = [];
    for (const id of ids) {
      const r = this.rows.get(id);
      if (r) {
        // Most recently used last, so the oldest go first.
        this.rows.delete(id);
        this.rows.set(id, r);
      } else if (!this.fetching.has(id)) {
        missing.push(id);
      }
    }
    for (let i = 0; i < missing.length; i += ROW_CHUNK) {
      const part = missing.slice(i, i + ROW_CHUNK);
      for (const id of part) this.fetching.add(id);
      try {
        const rows = await api.queueRows(part);
        for (const r of rows) this.rows.set(r.id, r);
      } finally {
        for (const id of part) this.fetching.delete(id);
      }
    }
    const keep = Math.max(MAX_CACHED_ROWS, ids.length);
    if (this.rows.size > keep) {
      let drop = this.rows.size - keep;
      for (const id of this.rows.keys()) {
        if (drop-- <= 0) break;
        this.rows.delete(id);
      }
    }
    if (missing.length) this.rowsVersion++;
  }

  /** The selected tracks an action applies to (only shown ones while searching). */
  selectedInOrder(): number[] {
    return sel.actionable(this.selection.ids, this.order, this.filtered);
  }
}

export interface ProgressState {
  phase: Phase;
  request: TransferRequest | null;
  index: number;
  fileBytes: number;
  fileSize: number;
  bytesDone: number;
  bytesTotal: number;
  speed: number;
  copied: number;
  verified: number;
  /** Left alone: a different file has the name (a problem). */
  skipped: number;
  /** Already there, identical: nothing to do (not a problem, C2-L4). */
  alreadyThere: number;
  playlistDone: boolean;
  readBack: "wait" | "run" | "done" | "fail";
  end: TransferEnd | null;
  queueName: string;
}

function idleProgress(): ProgressState {
  return {
    phase: "idle",
    request: null,
    index: -1,
    fileBytes: 0,
    fileSize: 0,
    bytesDone: 0,
    bytesTotal: 0,
    speed: 0,
    copied: 0,
    verified: 0,
    skipped: 0,
    alreadyThere: 0,
    playlistDone: false,
    readBack: "wait",
    end: null,
    queueName: "",
  };
}

export interface PhoneBrowserState {
  mode: "source" | "destination";
  volumeId: string;
  done: (ok: boolean) => void;
}

export class AppState {
  view = $state<View>("arrange");
  settings = $state<SettingsSection>("appearance");
  theme = $state<ThemeChoice>("system");
  volumes = $state.raw<Volume[]>([]);
  destination = $state.raw<Destination | null>(null);
  dropHover = $state(false);
  dialogOpen = $state(false);
  error = $state.raw<CmdError | null>(null);
  /** Polite status messages for everyone, including screen readers. */
  status = $state("");
  progress = $state<ProgressState>(idleProgress());
  /** The started transfer's file list (kept raw: it can be 100,000 long). */
  transferInfo = $state.raw<StartInfo | null>(null);
  /** The options of the last transfer (the dialog starts with them). */
  lastRequest = $state.raw<TransferRequest | null>(null);
  /** An unfinished transfer left by the last session (finding Q4). */
  unfinished = $state.raw<ResumeInfo | null>(null);
  /** The user tried to close QFO while a transfer runs. */
  closeAsk = $state(false);
  /** QFO's phone browser, when open: adding from a phone, or choosing a folder on it. */
  phoneBrowser = $state.raw<PhoneBrowserState | null>(null);
  /** Troubleshooting: "Include full file names" (off by default, never saved). */
  logIncludeNames = $state(false);
  /** Troubleshooting: the severity filter chips. */
  logChips = $state<Chips>({ ...ALL_CHIPS });
  /** The "Preview before copying" window is open. */
  copyPreview = $state(false);
  queue = new QueueStore();

  fail(e: unknown): void {
    this.error = asError(e);
  }

  /** Opens Settings > Troubleshooting (from an error toast). */
  openTroubleshooting(): void {
    this.view = "settings";
    this.settings = "troubleshooting";
    this.error = null;
  }

  announce(text: string): void {
    // Re-setting the same text must still be announced.
    this.status = "";
    const shown = safeText(text);
    queueMicrotask(() => (this.status = shown));
  }

  async run<T>(f: () => Promise<T>): Promise<T | undefined> {
    try {
      this.error = null;
      return await f();
    } catch (e) {
      this.fail(e);
      return undefined;
    }
  }

  // ---------------------------------------------------------------- queue

  /**
   * A file dialog is open, or its choice is being added. Buttons that open
   * dialogs are disabled, and a click that gets through anyway does nothing
   * (finding Q10; the backend refuses a second dialog too).
   */
  picking = $state(false);

  /**
   * The last session is still being restored (finding C2-M1). The window
   * says so instead of showing an empty Welcome page, and actions that
   * change the queue or the destination wait until it is done (the backend
   * makes such a change wait for the restore as well).
   */
  restoring = $state(true);

  /** True (and says why) while the session is being restored. */
  private stillRestoring(): boolean {
    if (this.restoring) this.announce("Still restoring your queue. One moment.");
    return this.restoring;
  }

  private async pick<T>(f: () => Promise<T>): Promise<T | undefined> {
    if (this.picking || this.stillRestoring()) return undefined;
    this.picking = true;
    try {
      return await this.run(f);
    } finally {
      this.picking = false;
    }
  }

  async addFiles(volumeId: string | null = null): Promise<void> {
    await this.adding(() => api.addFiles(volumeId));
  }

  async addFolder(volumeId: string | null = null): Promise<void> {
    if (this.isPhoneVolume(volumeId)) {
      await this.openPhone("source", volumeId!);
      return;
    }
    await this.adding(() => api.addFolder(volumeId));
  }

  private isPhoneVolume(id: string | null): boolean {
    return !!id && this.volumes.some((v) => v.id === id && v.kind === "phone");
  }

  /**
   * Opens QFO's phone browser. Resolves when it closes: true if music was
   * added (source) or a folder was chosen (destination).
   */
  openPhone(mode: "source" | "destination", volumeId: string): Promise<boolean> {
    if (this.stillRestoring()) return Promise.resolve(false);
    if (this.picking) return Promise.resolve(false);
    const v = this.volumes.find((x) => x.id === volumeId);
    if (v?.problem) {
      this.error = v.problem;
      return Promise.resolve(false);
    }
    this.picking = true;
    return new Promise((resolve) => {
      this.phoneBrowser = {
        mode,
        volumeId,
        done: (ok) => {
          this.phoneBrowser = null;
          this.picking = false;
          resolve(ok);
        },
      };
    });
  }

  /** Adds what was picked in the phone browser. */
  async addFromPhone(items: string[]): Promise<boolean> {
    if (!items.length) return false;
    this.queue.busy = true;
    try {
      const r = await this.run(() => api.phoneAdd(items));
      if (!r) return false;
      if (r.stopped) {
        this.announce("Nothing added");
        return false;
      }
      await this.queue.apply(r.state);
      this.announce(this.addedText(r.added, r.skipped));
      this.view = "arrange";
      this.volumes = (await this.run(api.listVolumes)) ?? this.volumes;
      return true;
    } finally {
      this.queue.busy = false;
    }
  }

  /** Sends the music to the phone folder picked in the phone browser. */
  async sendToPhoneFolder(folder: string): Promise<boolean> {
    const d = await this.run(() => api.phoneSetDestination(folder));
    if (!d) return false;
    this.destination = d;
    this.volumes = (await this.run(api.listVolumes)) ?? this.volumes;
    this.announce(`Sending to ${d.volume_name}${d.folder ? ` / ${d.folder}` : ""}`);
    return true;
  }

  private async adding(f: () => Promise<{ state: QueueState; added: number; skipped: number } | null>) {
    if (this.picking) return;
    this.queue.busy = true;
    try {
      const r = await this.pick(f);
      if (r) {
        await this.queue.apply(r.state);
        this.announce(this.addedText(r.added, r.skipped));
        this.view = "arrange";
      }
    } finally {
      this.queue.busy = false;
    }
  }

  addedText(added: number, skipped: number): string {
    const s = `Added ${plural(added, "track")}`;
    return skipped ? `${s}, ${plural(skipped, "file")} skipped` : s;
  }

  async op(f: () => Promise<QueueState>): Promise<void> {
    if (this.stillRestoring()) return;
    const s = await this.run(f);
    if (s) await this.queue.apply(s);
  }

  /** Takes these tracks out of the queue (undoable). */
  async removeTracks(ids: number[]): Promise<void> {
    await this.op(() => api.queueRemove(ids));
    this.announce(`${plural(ids.length, "track")} removed from the queue`);
  }

  /** Takes every track whose file is missing or unusable out of the queue (undoable). */
  async removeMissingFromQueue(): Promise<number> {
    if (this.stillRestoring()) return 0;
    const r = await this.run(api.removeUnavailable);
    if (!r) return 0;
    await this.queue.apply(r.state);
    this.announce(`${plural(r.removed, "missing file")} removed from the queue`);
    return r.removed;
  }

  undo = () => this.op(api.queueUndo);
  redo = () => this.op(api.queueRedo);

  async sort(key: SortKey = this.queue.sortKey): Promise<void> {
    this.queue.sortKey = key;
    await this.op(() => api.queueSort(key, false));
    this.announce("Sorted");
  }

  async removeSelected(): Promise<void> {
    const ids = this.queue.selectedInOrder();
    if (!ids.length) return;
    await this.op(() => api.queueRemove(ids));
    this.announce(`Removed ${plural(ids.length, "track")}. Press ${modKey()}+Z to undo.`);
  }

  async move(ids: number[], to: number): Promise<void> {
    if (!ids.length) return;
    await this.op(() => api.queueMove(ids, to));
  }

  private moves: Promise<unknown> = Promise.resolve();

  /**
   * Moves the selected tracks one step up or down (Alt+Arrow). Steps run one
   * after another, each from the order the one before left, so fast key
   * presses are never lost (finding R9). Resolves to the new position, or
   * null if nothing moved.
   */
  stepSelected(dir: -1 | 1): Promise<number | null> {
    const next = this.moves.then(async () => {
      const q = this.queue;
      const to = stepTarget(q.order, q.selection.ids, dir);
      if (to === null) return null;
      await this.move(q.selectedInOrder(), to);
      q.focus = to;
      return to;
    });
    this.moves = next.catch(() => null);
    return next;
  }

  async saveQueue(): Promise<void> {
    const s = await this.pick(api.saveQueue);
    if (s) {
      await this.queue.apply(s);
      this.announce("Queue saved");
    }
  }

  async loadQueue(): Promise<void> {
    const s = await this.pick(api.loadQueue);
    if (s) {
      this.queue.rows.clear();
      this.queue.selection = sel.empty();
      await this.queue.apply(s);
      this.announce(`Opened ${s.name}: ${plural(s.order.length, "track")}`);
    }
  }

  // ---------------------------------------------------- drives and destination

  async chooseDestination(volumeId: string | null = null): Promise<boolean> {
    if (this.isPhoneVolume(volumeId)) return this.openPhone("destination", volumeId!);
    const d = await this.pick(() => api.chooseDestination(volumeId));
    if (d) {
      this.destination = d;
      this.volumes = (await this.run(api.listVolumes)) ?? this.volumes;
      return true;
    }
    return false;
  }

  // ---------------------------------------------------------------- session

  /**
   * Restores the last session's queue and destination at start-up. The
   * backend hands it over once (after a reload of the window: nothing), as
   * it is now; until then `restoring` is set (C2-M1).
   */
  async restoreSession(): Promise<void> {
    try {
      const s = await this.run(api.restoreSession);
      if (!s) return;
      await this.queue.apply(s.state);
      this.destination = s.destination;
      this.lastRequest = s.request;
      this.unfinished = s.unfinished;
      if (s.unfinished) {
        const left = s.unfinished.total - s.unfinished.done;
        this.announce(`An unfinished transfer can be resumed: ${plural(left, "track")} left`);
      } else if (s.state.order.length) {
        this.announce(`Restored your queue: ${plural(s.state.order.length, "track")}`);
      }
    } finally {
      this.restoring = false;
    }
  }

  /**
   * Shows the backend's last transfer again: after the window's content was
   * reloaded (its web process stopped, finding C1-M3), a running transfer
   * can be seen, paused and cancelled, and an ended one shows its result.
   */
  async restoreTransfer(): Promise<void> {
    const s = await this.run(api.transferSnapshot);
    if (!s) return;
    this.transferInfo = s.info;
    this.lastRequest = s.request;
    this.unfinished = null;
    this.progress = {
      ...idleProgress(),
      phase: s.paused ? "paused" : "running",
      request: s.request,
      index: s.index ?? -1,
      bytesDone: s.bytes_done,
      bytesTotal: s.bytes_total,
      copied: s.copied,
      verified: s.verified,
      skipped: s.skipped,
      alreadyThere: s.already_there,
      playlistDone: s.playlist_done,
      readBack: s.read_back_started ? "run" : "wait",
      queueName: this.queue.name,
    };
    if (s.end) this.onTransferEnd(s.end);
    this.view = "transfers";
  }

  async resumeSession(): Promise<void> {
    const req = this.lastRequest;
    const info = await this.run(api.resumeSession);
    this.unfinished = null;
    if (info && req) this.beginProgress(info, req);
  }

  async stopAndClose(): Promise<void> {
    this.closeAsk = false;
    this.announce("Stopping the transfer and closing");
    await this.run(api.stopAndClose);
  }

  // --------------------------------------------------------------- transfer

  async startTransfer(req: TransferRequest): Promise<boolean> {
    const info = await this.run(() => api.startTransfer(req));
    if (!info) return false;
    this.unfinished = null;
    this.beginProgress(info, req);
    return true;
  }

  async retryTransfer(): Promise<void> {
    const before = this.progress;
    const req = before.request;
    let info: StartInfo;
    try {
      this.error = null;
      info = await api.retryTransfer();
    } catch (e) {
      this.transferFailed(asError(e));
      return;
    }
    // Until the backend says how much is in place, keep what was shown:
    // a resumed transfer never jumps back to 0 (finding Q8).
    if (info && req) this.beginProgress(info, req, before);
  }

  /**
   * Resuming a stopped transfer failed: the transfer screen shows this
   * newest error, never the one from before (finding C1-M2).
   */
  private transferFailed(e: CmdError): void {
    const p = this.progress;
    if (isActive(p.phase) || p.phase === "idle") {
      this.fail(e);
      return;
    }
    p.end = { outcome: "failed", copied: 0, already_there: 0, done_before: 0, skipped: 0, bytes: 0, verify: null, ...p.end, error: e };
    p.phase = "failed";
    this.announce(`Transfer stopped: ${e.message}`);
  }

  /** "Skip this file": takes it out of the queue, then goes on (C1-M2). */
  async skipFile(index: number): Promise<void> {
    try {
      await this.queue.apply(await api.skipTransferFile(index));
    } catch (e) {
      this.transferFailed(asError(e));
      return;
    }
    this.announce(`File ${index + 1} skipped`);
    await this.retryTransfer();
  }

  /** "Remove missing files from the queue", then go on (C1-M2). */
  async removeUnavailable(): Promise<void> {
    let removed: number;
    try {
      const r = await api.removeUnavailable();
      await this.queue.apply(r.state);
      removed = r.removed;
    } catch (e) {
      this.transferFailed(asError(e));
      return;
    }
    this.announce(`${plural(removed, "missing file")} removed from the queue`);
    await this.retryTransfer();
  }

  /** A transfer is running or paused: Transfer stays disabled (finding Q9). */
  get transferActive(): boolean {
    return isActive(this.progress.phase);
  }

  private beginProgress(info: StartInfo, req: TransferRequest, before?: ProgressState) {
    this.transferInfo = info;
    this.lastRequest = req;
    this.progress = {
      ...idleProgress(),
      phase: "running",
      request: req,
      bytesTotal: info.total_bytes,
      bytesDone: info.resume?.bytes ?? (before ? Math.min(before.bytesDone, info.total_bytes) : 0),
      copied: info.resume?.done ?? before?.copied ?? 0,
      verified: req.verify ? (info.resume?.done ?? before?.verified ?? 0) : 0,
      queueName: this.queue.name,
    };
    this.view = "transfers";
    this.announce(`Transfer started: ${plural(info.files.length, "track")}`);
    const early = this.earlyEnds.get(info.run);
    this.earlyEnds.clear();
    if (early) this.onTransferEnd(early);
  }

  // The phase changes only when the backend reports it ("paused",
  // "resumed", the end event): a call that failed, or came after the
  // transfer ended, must not overwrite the real state (finding R8).
  async pause(): Promise<void> {
    await this.run(api.pauseTransfer);
  }

  async resume(): Promise<void> {
    await this.run(api.resumeTransfer);
  }

  async cancel(): Promise<void> {
    await this.run(api.cancelTransfer);
  }

  dismissTransfer(): void {
    this.progress = idleProgress();
    this.transferInfo = null;
    void this.run(api.dismissTransfer);
  }

  onTransferEvent(e: TransferEvent): void {
    const p = this.progress;
    switch (e.event) {
      case "transfer_started":
        p.bytesTotal = e.total_bytes;
        p.bytesDone = e.bytes_done;
        p.copied = e.resume_from;
        p.verified = p.request?.verify ? e.resume_from : 0;
        break;
      case "file_started":
        p.index = e.index;
        p.fileBytes = 0;
        p.fileSize = e.size;
        break;
      case "progress":
        p.index = e.index;
        p.fileBytes = e.file_bytes;
        p.fileSize = e.file_size;
        p.bytesDone = e.bytes_done;
        p.bytesTotal = e.bytes_total;
        p.speed = e.bytes_per_sec;
        break;
      case "file_done":
        p.copied = Math.max(p.copied, e.index + 1);
        if (e.verified) p.verified = Math.max(p.verified, e.index + 1);
        break;
      case "file_skipped":
        if (e.identical) p.alreadyThere++;
        else p.skipped++;
        p.copied = Math.max(p.copied, e.index + 1);
        break;
      case "paused":
        if (p.phase === "running") {
          p.phase = "paused";
          this.announce("Paused");
        }
        break;
      case "resumed":
        if (p.phase === "paused") {
          p.phase = "running";
          this.announce("Resumed");
        }
        break;
      case "playlist_written":
        p.playlistDone = true;
        break;
      case "read_back_started":
        p.readBack = "run";
        break;
    }
  }

  /** End events of runs whose start has not been reported yet (C1-M1). */
  private earlyEnds = new Map<number | undefined, TransferEnd>();

  onTransferEnd(e: TransferEnd): void {
    // A run can end (a second QFO holds the destination, the drive is gone)
    // before its start command has answered: keep the end for it, or the
    // screen would show "Sending… 0%" forever (finding C1-M1).
    if (!this.transferInfo || e.run !== this.transferInfo.run) {
      this.earlyEnds.set(e.run, e);
      if (this.earlyEnds.size > 4) this.earlyEnds.delete(this.earlyEnds.keys().next().value);
      return;
    }
    const p = this.progress;
    p.end = e;
    p.phase = e.outcome;
    if (e.outcome === "finished") {
      p.copied = this.transferInfo?.files.length ?? p.copied;
      p.bytesDone = p.bytesTotal;
      p.readBack = e.verify ? (e.verify.ok ? "done" : "fail") : "wait";
      this.announce(`Done. ${finishedTitle(p.copied, e.verify, e)}.`);
    } else if (e.outcome === "failed") {
      this.announce(`Transfer stopped: ${e.error?.message ?? "an error"}`);
    } else {
      this.announce("Transfer cancelled");
    }
  }
}

export function modKey(): string {
  return /mac/i.test(navigator.platform) ? "Cmd" : "Ctrl";
}

export const app = new AppState();
