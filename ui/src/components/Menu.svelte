<script lang="ts" module>
  export interface MenuItem {
    label: string;
    hint?: string;
    checked?: boolean;
    disabled?: boolean;
    separator?: boolean;
    action: () => void;
  }
</script>

<script lang="ts">
  import { safeText } from "../lib/display";
  import type { Snippet } from "svelte";
  import { tick } from "svelte";

  let {
    items,
    label,
    trigger,
    align = "left",
    up = false,
    radio = false,
  }: {
    items: MenuItem[];
    label: string;
    trigger: Snippet<[{ open: boolean; toggle: () => void; attrs: Record<string, string | boolean> }]>;
    align?: "left" | "right";
    up?: boolean;
    radio?: boolean;
  } = $props();

  let open = $state(false);
  let root: HTMLDivElement | undefined = $state();
  let menu: HTMLDivElement | undefined = $state();
  const id = `menu-${Math.random().toString(36).slice(2, 9)}`;

  function buttons(): HTMLButtonElement[] {
    return menu ? Array.from(menu.querySelectorAll<HTMLButtonElement>("button:not(:disabled)")) : [];
  }

  async function toggle() {
    open = !open;
    if (open) {
      await tick();
      const b = buttons();
      (b.find((x) => x.getAttribute("aria-checked") === "true") ?? b[0])?.focus();
    }
  }

  function close(refocus = true) {
    open = false;
    if (refocus) root?.querySelector<HTMLElement>("[aria-haspopup]")?.focus();
  }

  function onKey(e: KeyboardEvent) {
    const b = buttons();
    const i = b.indexOf(document.activeElement as HTMLButtonElement);
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close();
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      b[(i + 1) % b.length]?.focus();
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      b[(i - 1 + b.length) % b.length]?.focus();
    } else if (e.key === "Home") {
      e.preventDefault();
      b[0]?.focus();
    } else if (e.key === "End") {
      e.preventDefault();
      b[b.length - 1]?.focus();
    } else if (e.key === "Tab") {
      close(false);
    }
  }

  function onWindowPointer(e: PointerEvent) {
    if (open && root && !root.contains(e.target as Node)) close(false);
  }

  function pick(item: MenuItem) {
    close();
    item.action();
  }
</script>

<svelte:window onpointerdown={onWindowPointer} />

<div class="mwrap" bind:this={root}>
  {@render trigger({
    open,
    toggle,
    attrs: { "aria-haspopup": "menu", "aria-expanded": open, "aria-controls": id },
  })}
  {#if open}
    <!-- svelte-ignore a11y_interactive_supports_focus -->
    <div
      class="menu"
      class:right={align === "right"}
      class:up
      role="menu"
      {id}
      aria-label={safeText(label)}
      bind:this={menu}
      onkeydown={onKey}
    >
      {#each items as item, i (i)}
        {#if item.separator}
          <hr />
        {/if}
        <button
          type="button"
          role={radio ? "menuitemradio" : "menuitem"}
          aria-checked={radio ? (item.checked ?? false) : undefined}
          disabled={item.disabled}
          onclick={() => pick(item)}
        >
          {#if radio}<span class="mcheck" aria-hidden="true">{item.checked ? "✓" : ""}</span>{/if}
          {safeText(item.label)}
          {#if item.hint}<small>{item.hint}</small>{/if}
        </button>
      {/each}
    </div>
  {/if}
</div>

<style>
  .mwrap {
    position: relative;
    display: inline-flex;
  }
  .menu {
    top: calc(100% + 4px);
    left: 0;
  }
  .menu.right {
    left: auto;
    right: 0;
  }
  .menu.up {
    top: auto;
    bottom: calc(100% + 6px);
  }
</style>
