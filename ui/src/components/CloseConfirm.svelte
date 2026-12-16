<script lang="ts">
  // Asked when the window is closed while a transfer runs (finding Q4).
  import { onMount, tick } from "svelte";
  import Icon from "./Icon.svelte";
  import { app } from "../lib/state.svelte";

  let box: HTMLDivElement | undefined = $state();
  let stopping = $state(false);

  onMount(() => {
    const opener = document.activeElement;
    void tick().then(() => box?.querySelector<HTMLElement>("[data-autofocus]")?.focus());
    return () => {
      if (opener instanceof HTMLElement) opener.focus();
    };
  });

  function keep() {
    app.closeAsk = false;
  }

  async function stop() {
    stopping = true;
    await app.stopAndClose();
    stopping = false;
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      keep();
      return;
    }
    if (e.key !== "Tab" || !box) return;
    const f = Array.from(box.querySelectorAll<HTMLElement>("button:not(:disabled)"));
    const i = f.indexOf(document.activeElement as HTMLElement);
    if (e.shiftKey && i <= 0) {
      e.preventDefault();
      f[f.length - 1]?.focus();
    } else if (!e.shiftKey && i === f.length - 1) {
      e.preventDefault();
      f[0]?.focus();
    }
  }
</script>

<div class="scrim">
  <div
    class="dialog confirm"
    role="alertdialog"
    aria-modal="true"
    aria-labelledby="close-title"
    aria-describedby="close-desc"
    tabindex="-1"
    bind:this={box}
    onkeydown={onKey}
  >
    <div class="dialog-head">
      <Icon name="warn" size={20} />
      <div>
        <h2 id="close-title">A transfer is running</h2>
        <p id="close-desc">Stop and close? You can resume next time: files already copied are kept.</p>
      </div>
    </div>
    <div class="dialog-foot">
      <span class="spacer"></span>
      <button type="button" class="btn" data-autofocus onclick={keep} disabled={stopping}>Keep sending</button>
      <button type="button" class="btn danger" onclick={stop} disabled={stopping}>
        {stopping ? "Stopping…" : "Stop and close"}
      </button>
    </div>
  </div>
</div>

<style>
  .dialog.confirm {
    width: 460px;
    max-width: calc(100vw - 48px);
  }
  .dialog.confirm :global(svg) {
    color: var(--warn);
    flex: none;
    margin-top: 2px;
  }
  .dialog:focus {
    outline: none;
  }
</style>
