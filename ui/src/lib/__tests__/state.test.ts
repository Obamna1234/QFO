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
