// App-state tests against a fake backend (the `api` module is replaced).
import { beforeEach, describe, expect, it, vi } from "vitest";

const calls: { cmd: string; args: unknown[] }[] = [];
const replies: Record<string, (...args: unknown[]) => unknown> = {};

vi.mock("../api", async (orig) => {
  const real = await orig<typeof import("../api")>();
  const api = new Proxy({} as typeof real.api, {
    get: (_t, cmd: string) =>
      (...args: unknown[]) => {
        calls.push({ cmd, args });
        const f = replies[cmd];
        return Promise.resolve(f ? f(...args) : null);
      },
  });
  return { ...real, api };
});

const { AppState, MAX_CACHED_ROWS } = await import("../state.svelte");
import type { QueueState, StartInfo, TransferRequest } from "../api";

const REQ: TransferRequest = { method: "both", playlist: true, verify: true, conflict: "skip", replace_earlier: false };
const DEST = { volume_id: "sd", volume_name: "SD CARD", volume_kind: "removable" as const, folder: "Music" };

function qs(order: number[]): QueueState {
  return { name: "Trip", order, can_undo: false, can_redo: false, total_bytes: 0, total_ms: 0 };
}

function info(n: number): StartInfo {
  return {
    files: Array.from({ length: n }, (_, i) => ({ name: `${i}.mp3`, size: 10, source: null })),
    total_bytes: n * 10,
    destination: DEST,
    method: "both",
    verify: true,
    playlist_name: null,
    resume: null,
  };
}

/** An app whose start-up restore has finished (most tests start there). */
function started(): InstanceType<typeof AppState> {
  const app = new AppState();
  app.restoring = false;
  return app;
}

beforeEach(() => {
  calls.length = 0;
  for (const k of Object.keys(replies)) delete replies[k];
  replies.queueRows = (ids) => (ids as number[]).map((id) => ({ id, title: `t${id}` }));
});

describe("session (Q4)", () => {
  it("restores the queue, destination and options, and offers to resume", async () => {
    replies.restoreSession = () => ({ state: qs([1, 2, 3]), destination: DEST, unfinished: { done: 2, total: 3 }, request: REQ });
    const app = started();
    await app.restoreSession();
    expect(app.queue.order).toEqual([1, 2, 3]);
    expect(app.destination).toEqual(DEST);
    expect(app.unfinished).toEqual({ done: 2, total: 3 });
    expect(app.lastRequest).toEqual(REQ);

    replies.resumeSession = () => info(3);
    await app.resumeSession();
    expect(app.unfinished).toBeNull();
    expect(app.progress.phase).toBe("running");
    expect(app.progress.request).toEqual(REQ);
    expect(app.view).toBe("transfers");
  });

  it("after a reload the backend has nothing more to hand over, and the queue stays", async () => {
    const app = started();
    await app.queue.apply(qs([9]));
    await app.restoreSession();
    expect(app.queue.order).toEqual([9]);
    expect(app.restoring).toBe(false);
  });

  it("C2-M1: says it is restoring, and refuses queue changes until the restore is done", async () => {
    let finish!: (v: unknown) => void;
    replies.restoreSession = () => new Promise((r) => (finish = r));
    replies.addFolder = () => ({ state: qs([7]), added: 1, skipped: 0 });
    replies.queueUndo = () => qs([]);
    const app = new AppState();
    expect(app.restoring).toBe(true);
    const restoring = app.restoreSession();
    await app.addFolder();
    await app.undo();
    await app.loadQueue();
    expect(await app.chooseDestination()).toBe(false);
    expect(calls.map((c) => c.cmd)).toEqual(["restoreSession"]);
    expect(app.status === "" || app.status.includes("restoring")).toBe(true);
    finish({ state: qs(Array.from({ length: 100 }, (_, i) => i + 1)), destination: DEST, unfinished: null, request: REQ });
    await restoring;
    expect(app.restoring).toBe(false);
    expect(app.queue.order.length).toBe(100);
    await app.addFolder();
    expect(calls.map((c) => c.cmd)).toContain("addFolder");
  });

  it("C2-M1: a failed restore still ends the restoring state", async () => {
    replies.restoreSession = () => {
      throw new Error("boom");
    };
    const app = new AppState();
    await app.restoreSession();
    expect(app.restoring).toBe(false);
  });

  it("stop and close asks the backend and closes the prompt", async () => {
    const app = started();
    app.closeAsk = true;
    await app.stopAndClose();
    expect(app.closeAsk).toBe(false);
    expect(calls.map((c) => c.cmd)).toContain("stopAndClose");
  });
});

describe("search and selection (R1)", () => {
  it("Delete while searching removes only the selected tracks that are shown", async () => {
    const app = started();
    await app.queue.apply(qs([1, 2, 3, 4, 5]));
    app.queue.selection = { ids: new Set([1, 2, 4]), anchor: 0 };
    replies.queueSearch = () => [2, 3, 4];
    await app.queue.search("x");
    expect(app.queue.selectedCount).toBe(2);
    replies.queueRemove = (ids) => qs([1, 3, 5].concat((ids as number[]).length === 2 ? [] : [99]));
    await app.removeSelected();
    const call = calls.find((c) => c.cmd === "queueRemove")!;
    expect(call.args[0]).toEqual([2, 4]);
    // Without a search, the whole selection.
    await app.queue.search("");
    app.queue.selection = { ids: new Set([1, 3]), anchor: 0 };
    expect(app.queue.selectedInOrder()).toEqual([1, 3]);
  });
});

describe("transfer phase (R8, Q9, Q8)", () => {
  async function running() {
    const app = started();
    replies.startTransfer = () => info(3);
    expect(await app.startTransfer(REQ)).toBe(true);
    return app;
  }

  it("changes phase only on the backend's events, never after a failed call", async () => {
    const app = await running();
    replies.pauseTransfer = () => {
      throw { code: "QFO-E199", message: "no", fix: "" };
    };
    await app.pause();
    expect(app.progress.phase).toBe("running");
    expect(app.error?.code).toBe("QFO-E199");

    replies.pauseTransfer = () => null;
    await app.pause();
    expect(app.progress.phase).toBe("running"); // not until the engine says so
    app.onTransferEvent({ event: "paused" });
    expect(app.progress.phase).toBe("paused");

    // The transfer ends while paused; a late "resumed" does not revive it.
    app.onTransferEnd({ outcome: "cancelled", copied: 1, already_there: 0, done_before: 0, skipped: 0, bytes: 10, error: null, verify: null });
    await app.resume();
    app.onTransferEvent({ event: "resumed" });
    expect(app.progress.phase).toBe("cancelled");
  });

  it("C2-L4: identical files already there are not counted as problems", async () => {
    const app = await running();
    app.onTransferEvent({ event: "file_skipped", index: 0, name: "a", reason: "already copied", identical: true });
    app.onTransferEvent({ event: "file_skipped", index: 1, name: "b", reason: "name taken", identical: false });
    expect(app.progress.alreadyThere).toBe(1);
    expect(app.progress.skipped).toBe(1);
  });

  it("keeps Transfer disabled while a transfer is running or paused", async () => {
    const app = await running();
    expect(app.transferActive).toBe(true);
    app.onTransferEvent({ event: "paused" });
    expect(app.transferActive).toBe(true);
    app.onTransferEnd({ outcome: "failed", copied: 1, already_there: 0, done_before: 0, skipped: 0, bytes: 10, error: null, verify: null });
    expect(app.transferActive).toBe(false);
  });

  it("continues the overall progress after a resume instead of starting at 0", async () => {
    const app = await running();
    app.onTransferEvent({
      event: "progress",
      index: 1,
      file_bytes: 5,
      file_size: 10,
      bytes_done: 15,
      bytes_total: 30,
      bytes_per_sec: 1,
    });
    app.onTransferEnd({ outcome: "failed", copied: 1, already_there: 0, done_before: 0, skipped: 0, bytes: 15, error: null, verify: null });
    replies.retryTransfer = () => ({ ...info(3), resume: { done: 1, total: 3, bytes: 10 } });
    await app.retryTransfer();
    expect(app.progress.phase).toBe("running");
    expect(app.progress.bytesDone).toBe(10);
    expect(app.progress.copied).toBe(1);
    app.onTransferEvent({ event: "transfer_started", files: 3, total_bytes: 30, resume_from: 1, bytes_done: 10 });
    expect(app.progress.bytesDone).toBe(10);
  });
});

describe("a stopped transfer's source problems (C1-M2)", () => {
  const E102 = { code: "QFO-E102", message: "'a.mp3' changed while it was being copied", fix: "", index: 1 };
  const E115 = { code: "QFO-E115", message: "the destination check found problems: 'b.mp3' cannot be found", fix: "", index: 2 };
  async function failed() {
    const app = started();
    replies.startTransfer = () => info(3);
    await app.startTransfer(REQ);
    app.onTransferEnd({ outcome: "failed", copied: 1, already_there: 0, done_before: 0, skipped: 0, bytes: 10, error: E102, verify: null });
    return app;
  }

  it("shows the newest error when resuming fails, never the stale one", async () => {
    const app = await failed();
    replies.retryTransfer = () => {
      throw E115;
    };
    await app.retryTransfer();
    expect(app.progress.phase).toBe("failed");
    expect(app.progress.end?.error).toEqual(E115);
    expect(app.error).toBeNull(); // on the transfer screen, not a second toast
    // A cancelled transfer whose resume fails shows the failure too.
    app.onTransferEnd({ outcome: "cancelled", copied: 1, already_there: 0, done_before: 0, skipped: 0, bytes: 10, error: null, verify: null });
    await app.retryTransfer();
    expect(app.progress.phase).toBe("failed");
    expect(app.progress.end?.error?.code).toBe("QFO-E115");
  });

  it("skips the file, or removes the missing ones, and goes on", async () => {
    const app = await failed();
    replies.skipTransferFile = () => qs([1, 3]);
    replies.retryTransfer = () => info(2);
    await app.skipFile(1);
    expect(calls.find((c) => c.cmd === "skipTransferFile")?.args).toEqual([1]);
    expect(app.queue.order).toEqual([1, 3]);
    expect(app.progress.phase).toBe("running");

    app.onTransferEnd({ outcome: "failed", copied: 1, already_there: 0, done_before: 0, skipped: 0, bytes: 10, error: E115, verify: null });
    replies.removeUnavailable = () => ({ state: qs([1]), removed: 1 });
    replies.retryTransfer = () => info(1);
    await app.removeUnavailable();
    expect(app.queue.order).toEqual([1]);
    expect(app.progress.phase).toBe("running");
  });
});

describe("a run that ends before its start answers (C1-M1)", () => {
  it("shows the end instead of 'Sending… 0%' forever", async () => {
    const app = started();
    const E110 = { code: "QFO-E110", message: "another transfer to this destination is already running", fix: "" };
    replies.startTransfer = () => {
      // The backend's run fails at once; its end event overtakes the reply.
      app.onTransferEnd({ run: 7, outcome: "failed", copied: 0, already_there: 0, done_before: 0, skipped: 0, bytes: 0, error: E110, verify: null });
      return { ...info(3), run: 7 };
    };
    expect(await app.startTransfer(REQ)).toBe(true);
    expect(app.progress.phase).toBe("failed");
    expect(app.progress.end?.error?.code).toBe("QFO-E110");
    expect(app.transferActive).toBe(false);
  });

  it("ignores the end of another run", async () => {
    const app = started();
    replies.startTransfer = () => ({ ...info(3), run: 8 });
    await app.startTransfer(REQ);
    app.onTransferEnd({ run: 3, outcome: "failed", copied: 0, already_there: 0, done_before: 0, skipped: 0, bytes: 0, error: null, verify: null });
    expect(app.progress.phase).toBe("running");
    app.onTransferEnd({ run: 8, outcome: "cancelled", copied: 0, already_there: 0, done_before: 0, skipped: 0, bytes: 0, error: null, verify: null });
    expect(app.progress.phase).toBe("cancelled");
  });
});

describe("a reloaded window (C1-M3)", () => {
  const snap = (over: object = {}) => ({
    info: { ...info(4), run: 5 },
    request: REQ,
    running: true,
    paused: false,
    index: 2,
    copied: 2,
    verified: 2,
    skipped: 0,
    bytes_done: 25,
    bytes_total: 40,
    playlist_done: false,
    read_back_started: false,
    end: null,
    ...over,
  });

  it("shows a transfer that is still running, so it can be seen and cancelled", async () => {
    replies.transferSnapshot = () => snap({ paused: true });
    const app = started();
    await app.restoreTransfer();
    expect(app.view).toBe("transfers");
    expect(app.progress.phase).toBe("paused");
    expect(app.progress.copied).toBe(2);
    expect(app.progress.bytesDone).toBe(25);
    expect(app.transferActive).toBe(true);
    await app.cancel();
    expect(calls.map((c) => c.cmd)).toContain("cancelTransfer");
    // Its end event is taken (same run).
    app.onTransferEnd({ run: 5, outcome: "cancelled", copied: 2, already_there: 0, done_before: 0, skipped: 0, bytes: 25, error: null, verify: null });
    expect(app.progress.phase).toBe("cancelled");
  });

  it("shows the result of a transfer that ended meanwhile; nothing when there was none", async () => {
    const end = { run: 5, outcome: "finished" as const, copied: 4, skipped: 0, bytes: 40, error: null, verify: null };
    replies.transferSnapshot = () => snap({ running: false, end });
    const app = started();
    await app.restoreTransfer();
    expect(app.progress.phase).toBe("finished");
    app.dismissTransfer();
    expect(calls.map((c) => c.cmd)).toContain("dismissTransfer");

    const fresh = started();
    replies.transferSnapshot = () => null;
    await fresh.restoreTransfer();
    expect(fresh.view).toBe("arrange");
    expect(fresh.progress.phase).toBe("idle");
  });
});

describe("rows are fetched for what is shown (C1-M3)", () => {
  it("never fetches or keeps the whole of a big queue", async () => {
    const app = started();
    const order = Array.from({ length: 10_000 }, (_, i) => i + 1);
    await app.queue.apply(qs(order));
    expect(calls.some((c) => c.cmd === "queueRows")).toBe(false);
    await app.queue.ensureRows(order.slice(0, 100));
    expect(app.queue.rows.size).toBe(100);
    // Scrolling through everything keeps at most the cap.
    for (let i = 0; i < order.length; i += 100) await app.queue.ensureRows(order.slice(i, i + 100));
    expect(app.queue.rows.size).toBeLessThanOrEqual(MAX_CACHED_ROWS);
    expect(app.queue.rows.has(10_000)).toBe(true);
    // Rows on screen are not fetched again.
    const before = calls.filter((c) => c.cmd === "queueRows").length;
    await app.queue.ensureRows(order.slice(9_900));
    expect(calls.filter((c) => c.cmd === "queueRows").length).toBe(before);
    // Removed tracks leave the cache.
    await app.queue.apply(qs(order.slice(0, 9_950)));
    expect(app.queue.rows.has(10_000)).toBe(false);
  });
});

describe("removing tracks from the transfer dialog (C1-L5)", () => {
  it("removes the named track, or every missing one", async () => {
    const app = started();
    await app.queue.apply(qs([1, 2, 3]));
    replies.queueRemove = (ids) => qs([1, 2, 3].filter((i) => !(ids as number[]).includes(i)));
    await app.removeTracks([2]);
    expect(app.queue.order).toEqual([1, 3]);
    replies.removeUnavailable = () => ({ state: qs([1]), removed: 1 });
    expect(await app.removeMissingFromQueue()).toBe(1);
    expect(app.queue.order).toEqual([1]);
  });
});

describe("file dialogs (Q10)", () => {
  it("opens one dialog at a time, however fast the clicks", async () => {
    const app = started();
    let release: (v: null) => void = () => {};
    replies.addFolder = () => new Promise((r) => (release = r));
    replies.chooseDestination = () => null;
    replies.loadQueue = () => null;
    replies.saveQueue = () => null;
    const first = app.addFolder("home");
    void app.addFolder("home");
    void app.addFolder("home");
    void app.addFiles();
    void app.loadQueue();
    void app.saveQueue();
    void app.chooseDestination(null);
    expect(app.picking).toBe(true);
    expect(calls.filter((c) => c.cmd !== "queueRows").map((c) => c.cmd)).toEqual(["addFolder"]);
    release(null);
    await first;
    expect(app.picking).toBe(false);
    await app.chooseDestination(null);
    expect(calls.map((c) => c.cmd)).toContain("chooseDestination");
  });
});

describe("keyboard moves (R9)", () => {
  it("applies every fast Alt+Arrow press, one after another", async () => {
    const { applyMove } = await import("../reorder");
    const app = started();
    await app.queue.apply(qs([1, 2, 3, 4, 5]));
    let order = [1, 2, 3, 4, 5];
    replies.queueMove = (ids, to) =>
      new Promise((r) =>
        setTimeout(() => {
          order = applyMove(order, new Set(ids as number[]), to as number);
          r(qs(order));
        }, 5),
      );
    app.queue.selection = { ids: new Set([1]), anchor: 0 };
    const presses = [app.stepSelected(1), app.stepSelected(1), app.stepSelected(1)];
    expect(await Promise.all(presses)).toEqual([1, 2, 3]);
    expect(app.queue.order).toEqual([2, 3, 4, 1, 5]);
    expect(app.queue.focus).toBe(3);
    // A failed step does not block the ones after it.
    replies.queueMove = () => {
      throw { code: "QFO-E199", message: "no", fix: "" };
    };
    await app.stepSelected(1);
    replies.queueMove = (ids, to) => {
      order = applyMove(order, new Set(ids as number[]), to as number);
      return qs(order);
    };
    expect(await app.stepSelected(-1)).toBe(2);
  });
});

describe("troubleshooting", () => {
  it("an error toast links to the Troubleshooting panel", () => {
    const app = started();
    app.error = { code: "QFO-E104", message: "full", fix: "" };
    app.openTroubleshooting();
    expect(app.view).toBe("settings");
    expect(app.settings).toBe("troubleshooting");
    expect(app.error).toBeNull();
  });
  it("starts with full file names off and every severity shown", () => {
    const app = started();
    expect(app.logIncludeNames).toBe(false);
    expect(app.logChips).toEqual({ info: true, warning: true, error: true });
    expect(app.copyPreview).toBe(false);
  });
});
