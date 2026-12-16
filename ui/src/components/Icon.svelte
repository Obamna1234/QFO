<script lang="ts">
  import { ICONS, type IconName, type Shape } from "../lib/icons";

  let { name, size = 16, stroke = 1.8 }: { name: IconName; size?: number; stroke?: number } = $props();
  const shapes = $derived(ICONS[name] as Shape[]);
</script>

<svg
  class="i"
  width={size}
  height={size}
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
  stroke-width={stroke}
  stroke-linecap="round"
  stroke-linejoin="round"
  aria-hidden="true"
  focusable="false"
>
  {#each shapes as s, i (i)}
    {#if s.t === "path"}
      <path d={s.d} fill={s.fill ? "currentColor" : undefined} />
    {:else if s.t === "circle"}
      <circle cx={s.cx} cy={s.cy} r={s.r} />
    {:else}
      <rect x={s.x} y={s.y} width={s.width} height={s.height} rx={s.rx} />
    {/if}
  {/each}
</svg>

<style>
  .i {
    flex: none;
  }
</style>
