<script lang="ts">
  import { safeText } from "../lib/display";
  import Icon from "./Icon.svelte";
  import { app } from "../lib/state.svelte";
  import { bytes, playlistFile, plural } from "../lib/format";
  import type { OrderMethod } from "../lib/api";
  import { finishedTitle, isActive, stoppedActions, timeLeftText, transferTitle } from "../lib/transfer";

  const p = $derived(app.progress);
  const info = $derived(app.transferInfo);
  const n = $derived(info?.files.length ?? 0);
  const pct = $derived(p.bytesTotal > 0 ? Math.min(100, (p.bytesDone / p.bytesTotal) * 100) : 0);
  const copiedPct = $derived(n > 0 ? (p.copied / n) * 100 : 0);
  const current = $derived(info && p.index >= 0 ? info.files[p.index] : undefined);
  const upNext = $derived(info && p.index >= 0 ? info.files.slice(p.index + 1, p.index + 4) : (info?.files.slice(0, 3) ?? []));
  const filePct = $derived(p.fileSize > 0 ? Math.round((p.fileBytes / p.fileSize) * 100) : 0);
  const left = $derived(p.speed > 0 ? (p.bytesTotal - p.bytesDone) / p.speed : NaN);
  const dest = $derived(info?.destination);
  const destName = $derived(safeText(dest?.volume_name) || "the destination");
  const active = $derived(isActive(p.phase));
  const err = $derived(p.end?.error ?? null);
  const disconnected = $derived(err?.code === "QFO-E103");
  const full = $derived(err?.code === "QFO-E104");
  /** The folder was deleted or moved, the drive is still there (finding Q11). */
  const removed = $derived(err?.code === "QFO-E119");
  /**
   * A source file is missing, changed, unusable or replaced by a link: offer
   * to go on without it (C1-M2, C2-L2); a file the transfer cannot copy can be skipped.
   */
  const actions = $derived(stoppedActions(err));
  const sourceProblem = $derived(actions.removeUnusable);
  const skipIndex = $derived(actions.skipIndex);

  const METHOD_TEXT: Record<OrderMethod, string> = {
    numbered_prefix: "Numbered names",
    sequential_timestamps: "Ordered dates",
    both: "Numbered names + ordered dates",
  };

  type StepState = "done" | "run" | "wait" | "off" | "fail";
  interface Step {
    title: string;
    sub: string;
    state: StepState;
    value: string;
  }
  const finished = $derived(p.phase === "finished");
  const steps = $derived.by<Step[]>(() => {
    if (!info) return [];
    const running = active ? "run" : "wait";
    const copyState: StepState = finished ? "done" : p.copied > 0 || active ? running : "wait";
    const out: Step[] = [
      { title: "Check destination", sub: "Space, name length, 4 GB limit", state: "done", value: "Done" },
      {
        title: "Copy in order",
        sub: "One file at a time, in your order",
        state: copyState,
        value: finished ? "Done" : `${p.copied.toLocaleString("en-GB")} / ${n.toLocaleString("en-GB")}`,
      },
    ];
    if (info.verify) {
      out.push({
        title: "Verify checksums",
        sub: "Runs right behind the copy",
        state: finished ? "done" : copyState,
        value: finished ? "Done" : `${p.verified.toLocaleString("en-GB")} / ${n.toLocaleString("en-GB")}`,
      });
    }
    if (info.method !== "numbered_prefix") {
      out.push({
        title: "Set ordered dates",
        sub: "A moment apart, in order",
        state: finished ? "done" : copyState,
        value: finished ? "Done" : copyState === "run" ? "With each file" : "Waiting",
      });
    }
    if (info.verify) {
      const s: StepState =
        p.readBack === "done" ? "done" : p.readBack === "fail" ? "fail" : p.readBack === "run" ? "run" : "wait";
      out.push({
        title: "Read back order",
        sub: "Confirms the drive sees your order",
        state: s,
        value: s === "done" ? "Done" : s === "fail" ? "Problem" : s === "run" ? "Checking" : "Waiting",
      });
    }
    if (info.playlist_name) {
      out.push({
        title: "Write playlist",
        sub: playlistFile(info.playlist_name),
        state: p.playlistDone || finished ? "done" : "wait",
        value: p.playlistDone || finished ? "Done" : "Waiting",
      });
    }
    return out;
  });

  /** Announce progress in 10% steps, not every update. */
  const spoken = $derived(active ? `${Math.floor(pct / 10) * 10}% sent` : "");
</script>

<main class="main" aria-labelledby="page-title">
  {#if !info}
    <div class="page-head">
      <div>
        <div class="crumbs">Transfers</div>
        <h1 id="page-title">No transfer running</h1>
        <p>Arrange your music, choose where to send it, then press Transfer.</p>
      </div>
    </div>
    <div class="idle">
      <button type="button" class="btn" onclick={() => (app.view = "arrange")}><Icon name="arrow-left" />Back to Arrange</button>
    </div>
  {:else}
    <div class="page-head">
      <div>
        <div class="crumbs">Transfers <Icon name="chev-right" size={14} /> {safeText(p.queueName)}</div>
        <h1 id="page-title">
          {transferTitle(p.phase, destName)}
        </h1>
        <p>
          {safeText(dest?.folder || destName)} · {METHOD_TEXT[info.method]} · Verify {info.verify ? "on" : "off"}
        </p>
      </div>
    </div>
    <div class="sr-only" aria-live="polite">{spoken}</div>
    <div class="prog">
      <div class="col">
        <section class="card big" aria-label="Overall progress">
          <div class="row1">
            <div class="pct">{Math.floor(pct)}%</div>
            <div class="of">
              {p.copied.toLocaleString("en-GB")} of {plural(n, "track")} · {bytes(p.bytesDone)} of {bytes(p.bytesTotal)}
            </div>
          </div>
          <div
            class="pbar"
            role="progressbar"
            aria-label="Transfer progress"
            aria-valuemin="0"
            aria-valuemax="100"
            aria-valuenow={Math.floor(pct)}
            aria-valuetext="{Math.floor(pct)}%, {p.copied} of {n} tracks"
          >
            <i class="v" style:width="{pct}%"></i><i style:width="{Math.min(pct, copiedPct)}%"></i>
          </div>
          <div class="metrics">
            <div class="metric"><span>Speed</span><b>{active && p.speed ? `${bytes(p.speed)}/s` : "—"}</b></div>
            <div class="metric">
              <span>Time left</span><b>{timeLeftText(p.phase, left)}</b>
            </div>
            <div class="metric"><span>Verified</span><b>{info.verify ? plural(p.verified, "file") : "Off"}</b></div>
            <div class="metric">
              <span>Problems</span><b class:err-text={!!err}>{err ? "1" : p.skipped ? `${p.skipped} skipped` : "None"}</b>
            </div>
          </div>
        </section>

        {#if current && active}
          <section class="card current" aria-label="Current file">
            <span class="ficon"><Icon name="music" /></span>
            <div class="meta">
              <b class="mono">{safeText(current.name)}</b>
              <small>{current.source ? `From ${safeText(current.source)} · ` : ""}{bytes(current.size)} · {filePct}%</small>
              <div class="mini"><i style:width="{filePct}%"></i></div>
            </div>
          </section>
        {/if}

        {#if upNext.length && active}
          <section class="card upnext" aria-labelledby="upnext-title">
            <h2 class="h3" id="upnext-title">Up next</h2>
            <ul>
              {#each upNext as f, i (i)}
                <li class="un">
                  <span class="mono">{safeText(f.name)}</span><span>{f.source ? `${safeText(f.source)} · ` : ""}{bytes(f.size)}</span>
                </li>
              {/each}
            </ul>
          </section>
        {/if}

        {#if p.phase === "failed" && err}
          <section class="alert" class:err={!disconnected && !full && !removed} role="alert">
            <span class="ai"><Icon name={disconnected ? "unplug" : full ? "hdd" : "err"} size={20} /></span>
            <div>
              <b>
                {disconnected
                  ? `${safeText(destName)} disconnected`
                  : full
                    ? `${safeText(destName)} is full`
                    : removed
                      ? "The destination folder was removed"
                      : "The transfer stopped"}
              </b>
              <p>
                {#if removed}
                  {safeText(dest?.folder || "The folder")} on {safeText(destName)} was deleted or moved while QFO was copying into it.
                  {safeText(destName)} is still connected. Choose a folder again and start the transfer.
                {:else if disconnected}
                  {p.copied} of {n} copied{info.verify ? " and verified" : ""}. Nothing is damaged. Reconnect the drive to
                  resume where it stopped.
                {:else if full}
                  {p.copied} of {n} copied. Nothing is damaged. Free up space on the drive, then resume.
                {:else}
                  <span class="mono">{err.code}</span> {safeText(err.message)}. {safeText(err.fix)}
                {/if}
              </p>
              <div class="acts">
                {#if removed}
                  <button type="button" class="btn primary" onclick={() => { app.dismissTransfer(); app.view = "arrange"; }}>Back to Arrange</button>
                {:else}
                  <button type="button" class="btn primary" onclick={() => app.retryTransfer()}><Icon name="play" size={14} />Resume</button>
                  <button type="button" class="btn" onclick={() => app.retryTransfer()}><Icon name="retry" size={14} />Retry last file</button>
                  {#if skipIndex != null}
                    <button type="button" class="btn" onclick={() => app.skipFile(skipIndex!)}>Skip this file</button>
                  {/if}
                  {#if sourceProblem}
                    <button type="button" class="btn" onclick={() => app.removeUnavailable()}>Remove missing files from the queue</button>
                  {/if}
                  <button type="button" class="btn ghost" onclick={() => app.dismissTransfer()}><Icon name="stop" size={14} />Stop</button>
                {/if}
              </div>
            </div>
          </section>
        {:else if p.phase === "cancelled"}
          <section class="alert" role="status">
            <span class="ai"><Icon name="stop" size={20} /></span>
            <div>
              <b>Transfer cancelled</b>
              <p>{p.copied} of {n} copied. Finished files are kept; partly copied ones were removed.</p>
              <div class="acts">
                <button type="button" class="btn primary" onclick={() => app.retryTransfer()}><Icon name="play" size={14} />Resume</button>
                <button type="button" class="btn ghost" onclick={() => app.dismissTransfer()}>Close</button>
              </div>
            </div>
          </section>
        {:else if finished}
          <section class="alert good" role="status">
            <span class="ai"><Icon name="check" size={20} /></span>
            <div>
              <b>
                {finishedTitle(n, p.end?.verify, p.end)}
              </b>
              <p>
                {p.end?.verify?.ok ? "Read back and verified in order. " : ""}{bytes(p.end?.bytes ?? 0)} written. You can unplug
                {safeText(destName)} once your system says it is safe to remove.
              </p>
              <div class="acts">
                <button type="button" class="btn primary" onclick={() => { app.dismissTransfer(); app.view = "arrange"; }}>Done</button>
              </div>
            </div>
          </section>
        {/if}
      </div>

      <div class="col">
        <section class="card steps" aria-labelledby="steps-title">
          <h2 class="h3 s-title" id="steps-title">Steps</h2>
          <ol>
            {#each steps as s, i (s.title)}
              <li class="step {s.state}">
                <span class="si" aria-hidden="true">
                  {#if s.state === "done"}<Icon name="check" size={14} stroke={2.4} />{:else if s.state === "fail"}!{:else if s.state !== "run"}{i + 1}{/if}
                </span>
                <div><b>{s.title}</b><small>{s.sub}</small></div>
                <span class="val">{s.value}</span>
              </li>
            {/each}
          </ol>
        </section>
        {#if active}
          <div class="ctrls">
            {#if p.phase === "paused"}
              <button type="button" class="btn lg" onclick={() => app.resume()}><Icon name="play" />Resume</button>
            {:else}
              <button type="button" class="btn lg" onclick={() => app.pause()}><Icon name="pause" />Pause</button>
            {/if}
            <button type="button" class="btn lg" onclick={() => app.cancel()}><Icon name="x" />Cancel</button>
          </div>
          <p class="note">
            <Icon name="shield" size={14} /><span
              >Safe to cancel at any point. Partly copied files are removed, finished ones are kept.</span
            >
          </p>
        {/if}
      </div>
    </div>
  {/if}
</main>

<style>
  .main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    overflow-y: auto;
  }
  .idle {
    padding: 0 32px;
  }
  .prog {
    flex: 1;
    padding: 0 32px 24px;
    display: grid;
    grid-template-columns: minmax(0, 1fr) 340px;
    gap: 16px;
    align-content: start;
  }
  .col {
    display: flex;
    flex-direction: column;
    gap: 16px;
    min-width: 0;
  }
  .big {
    padding: 20px;
  }
  .row1 {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 12px;
  }
  .pct {
    font-size: 40px;
    font-weight: 700;
    letter-spacing: -0.02em;
    line-height: 44px;
  }
  .of {
    color: var(--text-2);
    font-size: 14px;
    text-align: right;
  }
  .pbar {
    height: 10px;
    border-radius: 5px;
    background: var(--surface-3);
    overflow: hidden;
    margin: 14px 0 16px;
    position: relative;
  }
  .pbar i {
    position: absolute;
    left: 0;
    top: 0;
    bottom: 0;
    border-radius: 5px;
    background: var(--accent);
  }
  .pbar i.v {
    background: color-mix(in srgb, var(--accent) 45%, var(--surface-3));
  }
  .metrics {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 12px;
  }
  .metric {
    padding: 10px 12px;
    border-radius: 10px;
    background: var(--surface-2);
  }
  .metric span {
    display: block;
    font-size: 11.5px;
    color: var(--text-3);
  }
  .metric b {
    font-size: 15px;
    font-weight: 600;
    white-space: nowrap;
  }
  .current {
    padding: 14px 16px;
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .ficon {
    width: 36px;
    height: 36px;
    border-radius: 8px;
    background: var(--accent-soft);
    color: var(--accent-text);
    display: grid;
    place-items: center;
    flex: none;
  }
  .meta {
    flex: 1;
    min-width: 0;
  }
  .meta b {
    font-weight: 600;
    display: block;
    font-size: 12.5px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .meta small {
    color: var(--text-3);
    font-size: 12px;
  }
  .mini {
    height: 4px;
    border-radius: 2px;
    background: var(--surface-3);
    margin-top: 8px;
    overflow: hidden;
  }
  .mini i {
    display: block;
    height: 100%;
    background: var(--accent);
  }
  .upnext {
    padding: 12px 16px 8px;
  }
  .upnext .h3 {
    margin-bottom: 4px;
  }
  .upnext ul {
    list-style: none;
  }
  .un {
    display: flex;
    justify-content: space-between;
    gap: 12px;
    height: 26px;
    align-items: center;
    font-size: 12.5px;
    color: var(--text-2);
  }
  .un span:first-child {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .un span:last-child {
    color: var(--text-3);
    font-size: 12px;
    white-space: nowrap;
  }
  .steps {
    padding: 6px 0;
  }
  .s-title {
    padding: 10px 16px 6px;
    margin: 0;
  }
  .steps ol {
    list-style: none;
  }
  .step {
    display: grid;
    grid-template-columns: 24px 1fr auto;
    gap: 12px;
    align-items: center;
    padding: 10px 16px;
  }
  .si {
    width: 24px;
    height: 24px;
    border-radius: 50%;
    display: grid;
    place-items: center;
    border: 1.5px solid var(--border-strong);
    color: var(--text-3);
    font-size: 11px;
    font-weight: 600;
  }
  .step.done .si {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-ink);
  }
  .step.fail .si {
    border-color: var(--err);
    color: var(--err);
  }
  .step.run .si {
    border: 2px solid var(--surface-3);
    border-top-color: var(--accent);
    border-right-color: var(--accent);
    animation: spin 1.1s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  .step b {
    font-weight: 600;
    display: block;
    line-height: 18px;
  }
  .step small {
    color: var(--text-3);
    font-size: 12px;
  }
  .step .val {
    font-size: 12px;
    color: var(--text-2);
    font-variant-numeric: tabular-nums;
  }
  .step.wait b {
    color: var(--text-2);
    font-weight: 500;
  }
  .ctrls {
    display: flex;
    gap: 8px;
  }
  .ctrls .btn {
    flex: 1;
    justify-content: center;
  }
  .note {
    font-size: 12px;
    color: var(--text-3);
    display: flex;
    gap: 8px;
    align-items: flex-start;
  }
  /* One column in narrow windows (Q5): Pause and Cancel come right after
     the overall progress and any alert, not below the steps. */
  @media (max-width: 1279px) {
    .prog {
      display: flex;
      flex-direction: column;
      padding: 0 20px 20px;
      gap: 12px;
    }
    .col {
      display: contents;
    }
    .card.big {
      order: 1;
    }
    .alert {
      order: 2;
    }
    .ctrls {
      order: 3;
    }
    .note {
      order: 4;
    }
    .current {
      order: 5;
    }
    .upnext {
      order: 6;
    }
    .steps {
      order: 7;
    }
  }
</style>
