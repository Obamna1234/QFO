<script lang="ts">
  // The QFO mark: three lines of growing length and an arrow.
</script>

<div class="logo" aria-hidden="true">
  <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke-linecap="round">
    <path class="l1" d="M4 6h7" stroke-width="2.6" />
    <path class="l2" d="M4 12h11" stroke-width="2.6" />
    <path class="l3" d="M4 18h15" stroke-width="2.6" />
    <path class="l4" d="M17 4.5l2.5 2.5-2.5 2.5" stroke-width="2" stroke-linejoin="round" />
  </svg>
</div>

<style>
  .logo {
    width: 36px;
    height: 36px;
    border-radius: 10px;
    display: grid;
    place-items: center;
    background: var(--logo-bg);
    box-shadow: inset 0 0 0 1px var(--logo-ring);
    flex: none;
  }
  .l1 {
    stroke: var(--logo-1);
  }
  .l2 {
    stroke: var(--logo-2);
  }
  .l3 {
    stroke: var(--logo-3);
  }
  .l4 {
    stroke: var(--logo-4);
  }
</style>
