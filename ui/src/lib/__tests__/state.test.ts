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

const { AppState } = await import("../state.svelte");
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

beforeEach(() => {
  calls.length = 0;
  for (const k of Object.keys(replies)) delete replies[k];
  replies.queueRows = (ids) => (ids as number[]).map((id) => ({ id, title: `t${id}` }));
});

describe("session (Q4)", () => {
  it("restores the queue, destination and options, and offers to resume", async () => {
    replies.restoreSession = () => ({ state: qs([1, 2, 3]), destination: DEST, unfinished: { done: 2, total: 3 }, request: REQ });
    const app = new AppState();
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

  it("does not restore over a queue that is already there", async () => {
    const app = new AppState();
    await app.queue.apply(qs([9]));
    await app.restoreSession();
    expect(calls.some((c) => c.cmd === "restoreSession")).toBe(false);
  });

  it("stop and close asks the backend and closes the prompt", async () => {
    const app = new AppState();
    app.closeAsk = true;
    await app.stopAndClose();
    expect(app.closeAsk).toBe(false);
    expect(calls.map((c) => c.cmd)).toContain("stopAndClose");
  });
});

describe("search and selection (R1)", () => {
  it("Delete while searching removes only the selected tracks that are shown", async () => {
    const app = new AppState();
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
    const app = new AppState();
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
    app.onTransferEnd({ outcome: "cancelled", copied: 1, skipped: 0, bytes: 10, error: null, verify: null });
    await app.resume();
    app.onTransferEvent({ event: "resumed" });
    expect(app.progress.phase).toBe("cancelled");
  });

  it("keeps Transfer disabled while a transfer is running or paused", async () => {
    const app = await running();
    expect(app.transferActive).toBe(true);
    app.onTransferEvent({ event: "paused" });
    expect(app.transferActive).toBe(true);
    app.onTransferEnd({ outcome: "failed", copied: 1, skipped: 0, bytes: 10, error: null, verify: null });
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
    app.onTransferEnd({ outcome: "failed", copied: 1, skipped: 0, bytes: 15, error: null, verify: null });
    replies.retryTransfer = () => ({ ...info(3), resume: { done: 1, total: 3, bytes: 10 } });
    await app.retryTransfer();
    expect(app.progress.phase).toBe("running");
    expect(app.progress.bytesDone).toBe(10);
    expect(app.progress.copied).toBe(1);
    app.onTransferEvent({ event: "transfer_started", files: 3, total_bytes: 30, resume_from: 1, bytes_done: 10 });
    expect(app.progress.bytesDone).toBe(10);
  });
});

describe("file dialogs (Q10)", () => {
  it("opens one dialog at a time, however fast the clicks", async () => {
    const app = new AppState();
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
    const app = new AppState();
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
    const app = new AppState();
    app.error = { code: "QFO-E104", message: "full", fix: "" };
    app.openTroubleshooting();
    expect(app.view).toBe("settings");
    expect(app.settings).toBe("troubleshooting");
    expect(app.error).toBeNull();
  });
  it("starts with full file names off and every severity shown", () => {
    const app = new AppState();
    expect(app.logIncludeNames).toBe(false);
    expect(app.logChips).toEqual({ info: true, warning: true, error: true });
    expect(app.copyPreview).toBe(false);
  });
});
