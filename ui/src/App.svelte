<script lang="ts">
  const name = "QFO";
</script>

<main>
  <div class="mark" aria-hidden="true">Q</div>
  <h1>{name}</h1>
  <p>Quick File Organiser</p>
  <p class="status">In development</p>
</main>

<style>
  main {
    height: 100vh;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 8px;
  }
  .mark {
    width: 64px;
    height: 64px;
    border-radius: 16px;
    display: grid;
    place-items: center;
    background: var(--accent-soft);
    border: 1px solid var(--accent-line);
    color: var(--accent);
    font-size: 32px;
    font-weight: 700;
    margin-bottom: 8px;
  }
  h1 {
    margin: 0;
    font-size: 32px;
    letter-spacing: -0.02em;
  }
  p {
    margin: 0;
    color: var(--text-2);
  }
  .status {
    margin-top: 16px;
    padding: 4px 12px;
    border-radius: 999px;
    background: var(--surface-2);
    border: 1px solid var(--border);
    color: var(--text-3);
    font-size: 13px;
  }
</style>
