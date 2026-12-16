<script lang="ts">
  import { safeText } from "./lib/display";
  import { onMount } from "svelte";
  import Sidebar from "./components/Sidebar.svelte";
  import ArrangeView from "./components/ArrangeView.svelte";
  import TransferView from "./components/TransferView.svelte";
  import SettingsView from "./components/SettingsView.svelte";
  import TransferDialog from "./components/TransferDialog.svelte";
  import Icon from "./components/Icon.svelte";
  import CloseConfirm from "./components/CloseConfirm.svelte";
  import PhoneBrowser from "./components/PhoneBrowser.svelte";
  import { app } from "./lib/state.svelte";
  import { api, events } from "./lib/api";
  import { globalAction, isMac } from "./lib/keys";
  import { applyTheme, loadTheme } from "./lib/theme";

  const mac = isMac(navigator.platform);
  let searchInput: HTMLInputElement | undefined = $state();

  onMount(() => {
    app.theme = loadTheme();
    applyTheme(app.theme);
    const mq = window.matchMedia?.("(prefers-color-scheme: dark)");
    const onScheme = () => applyTheme(app.theme);
    mq?.addEventListener("change", onScheme);

    const subs = [
      events.queue((s) => void app.queue.apply(s)),
      events.volumes((v) => (app.volumes = v)),
      events.transfer((e) => app.onTransferEvent(e)),
      events.transferEnd((e) => app.onTransferEnd(e)),
      events.drop((e) => {
        app.dropHover = e.state === "enter";
        if (e.state === "busy") app.queue.busy = true;
        if (e.state === "done" || e.state === "error") app.queue.busy = false;
        if (e.state === "done") {
          app.view = "arrange";
          app.announce(app.addedText(e.added, e.skipped));
        }
        if (e.state === "error") app.error = e.error;
      }),
      events.closeRequested(() => (app.closeAsk = true)),
    ];
    void (async () => {
      await app.run(async () => {
        await app.queue.apply(await api.queueState());
        app.volumes = await api.listVolumes();
        app.destination = await api.destination();
        // After the window's content was reloaded, a transfer may be running.
        await app.restoreTransfer();
      });
      // Always asked, so "Restoring your queue…" always ends (C2-M1).
      await app.restoreSession();
    })();
    return () => {
      mq?.removeEventListener("change", onScheme);
      for (const s of subs) void s.then((un) => un());
    };
  });

  function typing(t: EventTarget | null): boolean {
    return t instanceof HTMLElement && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName));
  }

  function onKey(e: KeyboardEvent) {
    if (app.dialogOpen || app.closeAsk || app.phoneBrowser || app.copyPreview) return;
    const a = globalAction(e, mac);
    if (!a) return;
    if (a === "find") {
      e.preventDefault();
      app.view = "arrange";
      searchInput?.focus();
      searchInput?.select();
      return;
    }
    if (typing(e.target) || app.view !== "arrange") return;
    e.preventDefault();
    void (a === "undo" ? app.undo() : app.redo());
  }

  async function openTransfer() {
    if (!app.destination && !(await app.chooseDestination(null))) return;
    app.dialogOpen = true;
  }
</script>

<svelte:window onkeydown={onKey} />

<div class="app" class:drop={app.dropHover && app.queue.order.length > 0}>
  <Sidebar />
  {#if app.view === "arrange"}
    <ArrangeView onTransfer={openTransfer} bind:searchInput />
  {:else if app.view === "transfers"}
    <TransferView />
  {:else}
    <SettingsView />
  {/if}
  {#if app.dropHover && app.queue.order.length > 0}
    <div class="drop-overlay" aria-hidden="true"><Icon name="upload" size={28} />Drop to add to the end of the queue</div>
  {/if}
</div>

{#if app.error}
  <div class="toast err" role="alert">
    <Icon name="err" size={18} />
    <div>
      <b><span class="mono">{app.error.code}</span> {safeText(app.error.message)}</b>
      {#if app.error.fix}<small>{safeText(app.error.fix)}</small>{/if}
      {#if !(app.view === "settings" && app.settings === "troubleshooting")}
        <button type="button" class="link" onclick={() => app.openTroubleshooting()}>Open Troubleshooting</button>
      {/if}
    </div>
    <button type="button" class="btn icon ghost" aria-label="Dismiss" onclick={() => (app.error = null)}><Icon name="x" /></button>
  </div>
{/if}

<div class="sr-only" role="status" aria-live="polite">{safeText(app.status)}</div>

{#if app.dialogOpen}
  <TransferDialog onClose={() => (app.dialogOpen = false)} />
{/if}

{#if app.phoneBrowser}
  <PhoneBrowser browser={app.phoneBrowser} />
{/if}

{#if app.closeAsk}
  <CloseConfirm />
{/if}

<style>
  .app {
    height: 100%;
    display: flex;
    min-height: 0;
    position: relative;
  }
  .drop-overlay {
    position: absolute;
    inset: 12px 12px 12px 268px;
    border: 2px dashed var(--accent);
    border-radius: 16px;
    background: var(--accent-soft);
    display: flex;
    gap: 12px;
    align-items: center;
    justify-content: center;
    font-size: 18px;
    font-weight: 600;
    color: var(--accent-text);
    pointer-events: none;
    z-index: 10;
  }
  .toast {
    position: fixed;
    right: 24px;
    bottom: 96px;
    max-width: 480px;
    display: flex;
    gap: 12px;
    align-items: flex-start;
    padding: 12px 12px 12px 16px;
    border-radius: 12px;
    background: var(--surface);
    border: 1px solid var(--err-line);
    box-shadow: var(--shadow);
    z-index: 40;
    color: var(--err);
  }
  .toast b {
    display: block;
    color: var(--text);
    font-weight: 600;
  }
  .toast small {
    color: var(--text-2);
    font-size: 12px;
  }
  .toast .link {
    display: block;
    margin-top: 4px;
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent-text);
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
  }
  .toast .link:hover {
    text-decoration: underline;
  }
</style>
