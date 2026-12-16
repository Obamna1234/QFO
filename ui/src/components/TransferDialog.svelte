<script lang="ts">
  import { safeText } from "../lib/display";
  import { onMount, tick, untrack } from "svelte";
  import Icon from "./Icon.svelte";
  import { app } from "../lib/state.svelte";
  import { api, asError, type CmdError, type Conflict, type OrderMethod, type PlanSummary, type TransferRequest } from "../lib/api";
  import { bytes, eta, plural, playlistFile, previewDates, splitPrefix, transferSeconds } from "../lib/format";
  import { isPlugged, volumeIcon } from "../lib/devices";
  import { mixWarnings } from "../lib/transfer";

  let { onClose }: { onClose: () => void } = $props();

  // The last transfer's options, if any (so an unfinished one resumes).
  const last = app.lastRequest;
  let method = $state<OrderMethod>(last?.method ?? "both");
  let playlist = $state(last?.playlist ?? true);
  let verify = $state(last?.verify ?? true);
  let conflict = $state<Conflict>(last?.conflict ?? "keep_both");
  // On by default: earlier files left in the folder are mixed into the new
  // order by players (C1-M4).
  let replaceEarlier = $state(true);
  let plan = $state.raw<PlanSummary | null>(null);
  /** The check itself was refused (e.g. a queued file is no longer the one added): shown here (C1-L5). */
  let planError = $state.raw<CmdError | null>(null);
  let planning = $state(false);
  let starting = $state(false);
  let prefixExamples = $state.raw<string[]>([]);
  let dialog: HTMLDivElement | undefined = $state();
  let opener: Element | null = null;
  let seq = 0;

  const request = $derived<TransferRequest>({
    method,
    playlist,
    verify,
    conflict,
    replace_earlier: replaceEarlier && verify && (plan?.earlier_files ?? 0) > 0,
  });

  async function refresh() {
    const mine = ++seq;
    planning = true;
    let p: PlanSummary | null = null;
    let failed: CmdError | null = null;
    try {
      p = await api.planTransfer(request);
    } catch (e) {
      failed = asError(e);
    }
    if (mine !== seq) return;
    planning = false;
    planError = failed;
    if (failed) plan = null;
    if (p) {
      plan = p;
      if (p.examples.length && method !== "sequential_timestamps") prefixExamples = p.examples;
    }
  }

  let first = true;
  $effect(() => {
    // Re-check whenever an option that changes the plan changes.
    void method;
    void playlist;
    if (first) {
      first = false;
      return;
    }
    // Only these two re-check. refresh() reads `request`, which follows the
    // plan (earlier_files): tracked, every answer would ask again, forever.
    untrack(() => void refresh());
  });

  onMount(() => {
    opener = document.activeElement;
    void (async () => {
      await refresh();
      if (plan && !last) method = plan.recommended;
      await tick();
      dialog?.querySelector<HTMLElement>("[data-autofocus]")?.focus();
    })();
    return () => {
      if (opener instanceof HTMLElement) opener.focus();
    };
  });

  async function changeFolder() {
    const vid = plan?.destination.volume_id ?? null;
    if (await app.chooseDestination(vid)) await refresh();
  }

  async function start() {
    starting = true;
    const ok = await app.startTransfer(request);
    starting = false;
    if (ok) onClose();
  }

  /** Esc closes the dialog wherever the focus is (it may have left the dialog, C1-L5). */
  function onWindowKey(e: KeyboardEvent) {
    if (e.key === "Escape" && !e.defaultPrevented) {
      e.preventDefault();
      onClose();
    }
  }

  /** Takes the track the refused check named out of the queue, then checks again. */
  async function removeNamed() {
    const id = planError?.index != null ? app.queue.order[planError.index] : undefined;
    if (id === undefined) return;
    await app.removeTracks([id]);
    await refresh();
  }

  async function removeMissing() {
    await app.removeMissingFromQueue();
    await refresh();
  }

  function onKey(e: KeyboardEvent) {
    if (e.key !== "Tab" || !dialog) return;
    // Keep focus inside the dialog.
    const f = Array.from(
      dialog.querySelectorAll<HTMLElement>("button:not(:disabled), input:not(:disabled), [tabindex='0']"),
    );
    if (!f.length) return;
    const i = f.indexOf(document.activeElement as HTMLElement);
    if (e.shiftKey && i <= 0) {
      e.preventDefault();
      f[f.length - 1].focus();
    } else if (!e.shiftKey && i === f.length - 1) {
      e.preventDefault();
      f[0].focus();
    }
  }

  /** Arrow keys move between radio options, like native radio groups. */
  function radioKeys<T>(e: KeyboardEvent, options: readonly T[], current: T, set: (v: T) => void) {
    const d = e.key === "ArrowDown" || e.key === "ArrowRight" ? 1 : e.key === "ArrowUp" || e.key === "ArrowLeft" ? -1 : 0;
    if (!d) return;
    e.preventDefault();
    const next = options[(options.indexOf(current) + d + options.length) % options.length];
    set(next);
    tick().then(() =>
      (e.currentTarget as HTMLElement | null)?.querySelector<HTMLElement>("[aria-checked='true']")?.focus(),
    );
  }

  const METHODS: { id: OrderMethod; title: string; text: string }[] = [
    {
      id: "numbered_prefix",
      title: "Numbered file names",
      text: "Adds a number to the start of each file name. Works on almost every player, car stereo and file manager.",
    },
    {
      id: "sequential_timestamps",
      title: "Keep names, copy in order",
      text: "Copies one file at a time and sets dates a moment apart, so players that sort by date show your order. File names stay the same.",
    },
    {
      id: "both",
      title: "Both",
      text: "Numbered names and ordered dates together. Most reliable: players and file managers show your order whichever way they sort.",
    },
  ];
  const CONFLICTS: { id: Conflict; label: string }[] = [
    { id: "skip", label: "Skip" },
    { id: "keep_both", label: "Keep both" },
    { id: "replace", label: "Replace" },
  ];

  const dates = $derived(plan ? previewDates(plan.first_date_secs, plan.step_secs) : []);
  const stepText = $derived((plan?.step_secs ?? 1) === 1 ? "one second apart" : `${plan?.step_secs} seconds apart`);
  const tracks = $derived(plan?.tracks ?? app.queue.order.length);
  const destName = $derived(safeText(plan?.destination.volume_name ?? app.destination?.volume_name) || "the destination");
  const errors = $derived(plan?.issues.filter((i) => i.severity === "error") ?? []);
  const warnings = $derived([
    ...(plan ? mixWarnings(plan, replaceEarlier && verify) : []),
    ...(plan?.issues.filter((i) => i.severity === "warning" && i.code !== "QFO-E117") ?? []),
  ]);
  const canStart = $derived(!!plan && !plan.blocked && plan.fits && !planning && !starting);
  const estimate = $derived.by(() => {
    if (!plan) return "";
    const removable = isPlugged(plan.destination.volume_kind);
    const left = plan.resume ? 1 - plan.resume.done / Math.max(1, plan.resume.total) : 1;
    const secs = transferSeconds(plan.total_bytes, plan.tracks, removable, verify) * left;
    return `${eta(secs)} ${removable ? "over USB" : "on this computer"}`;
  });
</script>

<svelte:window onkeydown={onWindowKey} />

<div class="scrim">
  <div
    class="dialog opts"
    role="dialog"
    aria-modal="true"
    aria-labelledby="xfer-title"
    aria-describedby="xfer-desc"
    tabindex="-1"
    bind:this={dialog}
    onkeydown={onKey}
  >
    <div class="dialog-head">
      <div>
        <h2 id="xfer-title">Transfer {plural(tracks, "track")} to {destName}</h2>
        <p id="xfer-desc">Choose how QFO makes the {plan?.destination.volume_kind === "phone" ? "phone" : "drive"} keep your order. You can change this every time.</p>
      </div>
      <button type="button" class="btn icon ghost" aria-label="Close" onclick={onClose}><Icon name="x" /></button>
    </div>
    <div class="cols">
      <div class="left">
        <h3 class="h3" id="method-label">How to keep the order</h3>
        <div
          class="methods"
          role="radiogroup"
          aria-labelledby="method-label"
          tabindex="-1"
          onkeydown={(e) => radioKeys(e, METHODS.map((m) => m.id), method, (v) => (method = v))}
        >
          {#each METHODS as m (m.id)}
            {@const on = method === m.id}
            <div
              class="method"
              class:on
              role="radio"
              aria-checked={on}
              tabindex={on ? 0 : -1}
              data-autofocus={on ? "" : undefined}
              aria-labelledby="m-{m.id}"
              aria-describedby="md-{m.id}"
              onclick={() => (method = m.id)}
              onkeydown={(e) => (e.key === " " || e.key === "Enter") && (e.preventDefault(), (method = m.id))}
            >
              <span class="radio" class:on aria-hidden="true"></span>
              <div>
                <b id="m-{m.id}"
                  >{safeText(m.title)}
                  {#if plan?.recommended === m.id}<span class="tag"
                      ><Icon name="check" size={12} stroke={2.2} />Recommended for this device</span
                    >{/if}</b
                >
                <p id="md-{m.id}">{safeText(m.text)}</p>
                {#if m.id !== "sequential_timestamps" && prefixExamples.length}
                  <div class="eg" aria-label="Example names">
                    {#each prefixExamples as ex (ex)}
                      {@const [pre, rest] = splitPrefix(ex)}
                      <code class="mono"><em>{pre}</em>{rest}</code>
                    {/each}
                  </div>
                {/if}
                {#if m.id === "sequential_timestamps"}
                  <div class="works">
                    <Icon name="info" size={14} />Some apps sort by name, not date. Those will ignore this.
                  </div>
                {:else if m.id === "both" && dates.length}
                  <!-- Only when the dates are known: the check ran and was not refused (C1-L8). -->
                  <div class="works">
                    <Icon name="clock" size={14} />Dated {dates.join(", ")} and so on ({stepText})
                  </div>
                {/if}
              </div>
            </div>
          {/each}
        </div>
      </div>
      <div class="right">
        <div>
          <h3 class="h3">Destination folder</h3>
          <div class="field">
            <Icon name={volumeIcon(plan?.destination.volume_kind ?? null)} size={14} />
            <span class="fname"
              >{destName}{#if plan?.destination.folder}{" "}<em aria-hidden="true">›</em>
                {safeText(plan.destination.folder)}{/if}</span
            >
            <button type="button" class="btn ghost" onclick={changeFolder} disabled={app.picking}>Change</button>
          </div>
        </div>
        <div class="opts-list">
          <div class="opt-row">
            <button
              type="button"
              class="check"
              class:on={playlist}
              role="checkbox"
              aria-checked={playlist}
              aria-labelledby="pl-label"
              aria-describedby="pl-desc"
              onclick={() => (playlist = !playlist)}
            >
              {#if playlist}<Icon name="check" size={12} stroke={2.4} />{/if}
            </button>
            <div>
              <b id="pl-label">Also write a playlist file (.m3u8)</b>
              <small id="pl-desc">{playlistFile(plan?.playlist_name)}, for players that read playlists</small>
            </div>
          </div>
          <div class="opt-row">
            <button
              type="button"
              class="toggle"
              role="switch"
              aria-checked={verify}
              aria-labelledby="vf-label"
              aria-describedby="vf-desc"
              onclick={() => (verify = !verify)}
            ></button>
            <div>
              <b id="vf-label">Verify after copy</b>
              <small id="vf-desc">Checks every file with checksums and reads back the order</small>
            </div>
          </div>
          {#if plan && plan.earlier_files > 0}
            <div class="opt-row">
              <button
                type="button"
                class="check"
                class:on={replaceEarlier && verify}
                role="checkbox"
                aria-checked={replaceEarlier && verify}
                aria-labelledby="re-label"
                aria-describedby="re-desc"
                disabled={!verify}
                onclick={() => (replaceEarlier = !replaceEarlier)}
              >
                {#if replaceEarlier && verify}<Icon name="check" size={12} stroke={2.4} />{/if}
              </button>
              <div>
                <b id="re-label">Replace {plural(plan.earlier_files, "file")} from an earlier QFO transfer</b>
                <small id="re-desc"
                  >Removed only after every new file is verified{verify ? "" : " (needs Verify after copy)"}</small
                >
              </div>
            </div>
          {/if}
        </div>
        <div>
          <h3 class="h3" id="conflict-label">If a file already exists</h3>
          <div
            class="seg"
            role="radiogroup"
            aria-labelledby="conflict-label"
            tabindex="-1"
            onkeydown={(e) => radioKeys(e, CONFLICTS.map((c) => c.id), conflict, (v) => (conflict = v))}
          >
            {#each CONFLICTS as c (c.id)}
              <button
                type="button"
                role="radio"
                aria-checked={conflict === c.id}
                tabindex={conflict === c.id ? 0 : -1}
                onclick={() => (conflict = c.id)}>{c.label}</button
              >
            {/each}
          </div>
        </div>
        <div>
          <h3 class="h3">Summary</h3>
          <dl class="summary" aria-busy={planning}>
            <div><dt>Tracks</dt><dd>{tracks.toLocaleString("en-GB")}</dd></div>
            {#if plan?.resume}
              <div>
                <dt>Already sent</dt>
                <dd class="ok">
                  <Icon name="check" size={14} stroke={2.2} />{plan.resume.done.toLocaleString("en-GB")} (resumes there)
                </dd>
              </div>
            {/if}
            <div><dt>Total size</dt><dd>{bytes(plan?.total_bytes ?? app.queue.totalBytes)}</dd></div>
            <div>
              <dt>Free on {destName}</dt>
              <dd class:ok={plan?.fits} class:err-text={plan && !plan.fits}>
                {#if plan}<Icon name={plan.fits ? "check" : "x"} size={14} stroke={2.2} />{/if}
                {plan?.free_bytes != null ? bytes(plan.free_bytes) : "Unknown"}
                {#if plan && !plan.fits}<span class="sr-only">: not enough space</span>{/if}
              </dd>
            </div>
            {#if plan?.fat32}
              <div>
                <dt>4 GB file limit (FAT32)</dt>
                <dd class:ok={plan.too_large === 0} class:err-text={plan.too_large > 0}>
                  <Icon name={plan.too_large === 0 ? "check" : "x"} size={14} stroke={2.2} />
                  {plan.too_large === 0 ? "All files fit" : `${plural(plan.too_large, "file")} too large`}
                </dd>
              </div>
            {/if}
          </dl>
        </div>
        {#if planError}
          <ul class="issues" aria-label="The check was refused">
            <li class="err" role="alert">
              <Icon name="err" size={14} />
              <span
                ><b class="mono">{planError.code}</b> {safeText(planError.message)}<small>{safeText(planError.fix)}</small>
                {#if planError.index != null}
                  <button type="button" class="btn" onclick={removeNamed}>Remove from queue</button>
                {/if}
              </span>
            </li>
          </ul>
        {/if}
        {#if errors.some((i) => i.code === "QFO-E101")}
          <button type="button" class="btn" onclick={removeMissing}>Remove missing files from the queue</button>
        {/if}
        {#if errors.length || warnings.length}
          <ul class="issues" aria-label="Problems found">
            {#each [...errors, ...warnings].slice(0, 4) as i, n (n)}
              <li class:err={i.severity === "error"}>
                <Icon name={i.severity === "error" ? "err" : "warn"} size={14} />
                <span><b class="mono">{i.code}</b> {safeText(i.message)}<small>{safeText(i.fix)}</small></span>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    </div>
    <div class="dialog-foot">
      <span class="hint" aria-live="polite">{planning ? "Checking the destination…" : estimate}</span>
      <span class="spacer"></span>
      <button type="button" class="btn" onclick={onClose}>Cancel</button>
      <button type="button" class="btn primary" disabled={!canStart} onclick={start}>
        <Icon name="transfer" />{plan?.resume ? "Resume transfer" : "Start transfer"}
      </button>
    </div>
  </div>
</div>

<style>
  .dialog.opts {
    width: 960px;
    max-width: calc(100vw - 48px);
  }
  .dialog:focus {
    outline: none;
  }
  .cols {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 360px;
    min-height: 0;
    overflow-y: auto;
  }
  .left {
    padding: 20px 24px;
    border-right: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .left .h3 {
    margin-bottom: 0;
  }
  .methods {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .methods:focus {
    outline: none;
  }
  .right {
    padding: 20px 24px;
    display: flex;
    flex-direction: column;
    gap: 18px;
    background: var(--surface);
  }
  .method {
    display: grid;
    grid-template-columns: 18px 1fr;
    gap: 12px;
    padding: 14px 16px;
    border-radius: 12px;
    border: 1px solid var(--border);
    background: var(--surface-2);
    cursor: pointer;
  }
  .method.on {
    border-color: var(--accent);
    background: var(--accent-soft);
    box-shadow: inset 0 0 0 1px var(--accent);
  }
  .method .radio {
    margin-top: 1px;
  }
  .method b {
    font-weight: 600;
    font-size: 14px;
    display: flex;
    align-items: center;
    gap: 8px;
    line-height: 20px;
  }
  .method p {
    color: var(--text-2);
    margin-top: 2px;
  }
  .eg {
    margin-top: 8px;
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .eg code {
    font-size: 11.5px;
    padding: 2px 7px;
    border-radius: 5px;
    background: var(--code-bg);
    border: 1px solid var(--border);
    color: var(--text-2);
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .eg em {
    font-style: normal;
    color: var(--accent-text);
  }
  .works {
    margin-top: 8px;
    font-size: 12px;
    color: var(--text-3);
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .opts-list {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .opt-row {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .opt-row b {
    font-weight: 500;
  }
  .opt-row small {
    display: block;
    color: var(--text-3);
    font-size: 12px;
  }
  .opt-row .check {
    padding: 0;
  }
  .opt-row .toggle {
    padding: 0;
  }
  .field {
    height: 36px;
    border-radius: 8px;
    border: 1px solid var(--border-strong);
    background: var(--surface-2);
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 0 4px 0 10px;
  }
  .fname {
    flex: 1;
    font-weight: 500;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .fname em {
    font-style: normal;
    color: var(--text-3);
  }
  .field .btn {
    height: 28px;
  }
  .summary {
    border-radius: 12px;
    border: 1px solid var(--border);
    background: var(--surface-2);
    padding: 4px 14px;
  }
  .summary div {
    display: flex;
    align-items: center;
    justify-content: space-between;
    height: 32px;
    border-bottom: 1px solid var(--border);
  }
  .summary div:last-child {
    border-bottom: 0;
  }
  .summary dt {
    color: var(--text-2);
  }
  .summary dd {
    font-weight: 600;
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .issues {
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .issues li {
    display: flex;
    gap: 8px;
    color: var(--warn);
    font-size: 12px;
  }
  .issues li.err {
    color: var(--err);
  }
  .issues span {
    color: var(--text-2);
  }
  .issues small {
    display: block;
    color: var(--text-3);
  }
  @media (max-width: 760px) {
    .cols {
      grid-template-columns: 1fr;
    }
    .left {
      border-right: 0;
      border-bottom: 1px solid var(--border);
    }
  }
</style>
