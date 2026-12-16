<script lang="ts">
  import { safeText } from "../lib/display";
  import Icon from "./Icon.svelte";
  import Logo from "./Logo.svelte";
  import { app, type SettingsSection } from "../lib/state.svelte";
  import { kindLabel, phoneReady, roleLabel, usedPercent, volumeIcon, volumeMeta } from "../lib/devices";
  import type { IconName } from "../lib/icons";

  const VERSION = "0.1.0";

  const sections: { id: SettingsSection; icon: IconName; label: string }[] = [
    { id: "general", icon: "gear", label: "General" },
    { id: "appearance", icon: "palette", label: "Appearance" },
    { id: "transfers", icon: "transfer", label: "Transfers" },
    { id: "troubleshooting", icon: "wrench", label: "Troubleshooting" },
    { id: "about", icon: "about", label: "About" },
  ];

  const transferActive = $derived(app.progress.phase !== "idle");
</script>

{#if app.view === "settings"}
  <aside class="sidebar" aria-label="Settings sections">
    <div class="brand">
      <Logo />
      <div><b>Settings</b><small>QFO v{VERSION}</small></div>
    </div>
    <button type="button" class="back" onclick={() => (app.view = "arrange")}>
      <Icon name="arrow-left" size={14} />Back to Arrange
    </button>
    <nav class="nav" aria-label="Settings">
      {#each sections as s (s.id)}
        <button
          type="button"
          class:active={app.settings === s.id}
          aria-current={app.settings === s.id ? "page" : undefined}
          onclick={() => (app.settings = s.id)}
        >
          <Icon name={s.icon} />{s.label}
        </button>
      {/each}
    </nav>
    <div class="foot">
      <div class="ver"><span>Open source</span><span>Offline</span></div>
    </div>
  </aside>
{:else}
  <aside class="sidebar" aria-label="QFO">
    <div class="brand">
      <Logo />
      <div><b>QFO</b><small>Quick File Organiser</small></div>
    </div>
    <nav class="nav" aria-label="Main">
      <button
        type="button"
        class:active={app.view === "arrange"}
        aria-current={app.view === "arrange" ? "page" : undefined}
        onclick={() => (app.view = "arrange")}
      >
        <Icon name="queue" />Arrange
        <span class="count" aria-label="{app.queue.order.length} tracks">{app.queue.order.length.toLocaleString("en-GB")}</span>
      </button>
      <button
        type="button"
        class:active={app.view === "transfers"}
        aria-current={app.view === "transfers" ? "page" : undefined}
        onclick={() => (app.view = "transfers")}
      >
        <Icon name="transfer" />Transfers
        {#if transferActive}<span class="count">{app.progress.phase === "running" ? "Running" : ""}</span>{/if}
      </button>
    </nav>

    <div class="section-label">
      <span id="devices-label">Devices</span>
      <span class="live"><span class="dot" aria-hidden="true"></span>Watching</span>
    </div>
    <ul class="devices" aria-labelledby="devices-label">
      {#each app.volumes as v (v.id)}
        <li class="device" class:dest={v.role === "destination"} class:problem={!!v.problem}>
          <div class="dicon" role="img" title={kindLabel(v.kind)} aria-label={kindLabel(v.kind)}><Icon name={volumeIcon(v.kind, v.total_bytes)} /></div>
          <div class="dtext">
            <div class="dname">
              <span class="nm">{safeText(v.name)}</span>
              {#if v.problem}
                <span class="role off">Unavailable</span>
              {:else}
                <span class="role" class:dest={v.role === "destination"}>{roleLabel(v.role)}</span>
              {/if}
            </div>
            <div class="dmeta" title={v.problem ? `${v.problem.code}: ${safeText(v.problem.fix)}` : undefined}>{volumeMeta(v)}</div>
          </div>
          {#if v.problem}
            <p class="fix">{safeText(v.problem.fix)} <span class="mono">{v.problem.code}</span></p>
          {:else if phoneReady(v)}
            <div class="acts">
              <button type="button" class="link" onclick={() => app.addFolder(v.id)} disabled={app.picking || app.restoring || app.queue.busy}>Add music</button>
              <button type="button" class="link" onclick={() => app.chooseDestination(v.id)} disabled={app.picking || app.restoring || transferActive}>Send here</button>
            </div>
          {/if}
          {#if !v.problem}
          <div
            class="bar"
            role="meter"
            aria-label="{safeText(v.name)} used space"
            aria-valuemin="0"
            aria-valuemax="100"
            aria-valuenow={Math.round(usedPercent(v))}
          >
            <i style:width="{usedPercent(v)}%"></i>
          </div>
          {/if}
        </li>
      {:else}
        <li class="none hint">No drives found yet</li>
      {/each}
    </ul>

    <div class="foot">
      <nav class="nav" aria-label="Settings">
        <button type="button" onclick={() => (app.view = "settings")}><Icon name="gear" />Settings</button>
      </nav>
      <div class="ver"><span>v{VERSION} · Offline</span><span>No tracking</span></div>
    </div>
  </aside>
{/if}

<style>
  .sidebar {
    width: 256px;
    flex: none;
    background: var(--sidebar);
    border-right: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    padding: 16px 12px;
    min-height: 0;
    overflow-y: auto;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 4px 8px 16px;
  }
  .brand b {
    display: block;
    font-size: 16px;
    font-weight: 700;
    letter-spacing: -0.01em;
  }
  .brand small {
    display: block;
    font-size: 11.5px;
    color: var(--text-3);
  }
  .nav {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .nav button {
    display: flex;
    align-items: center;
    gap: 12px;
    height: 36px;
    padding: 0 12px;
    border-radius: 8px;
    color: var(--text-2);
    font-weight: 500;
    border: 0;
    background: transparent;
    text-align: left;
    width: 100%;
  }
  .nav button:hover {
    background: var(--surface-2);
    color: var(--text);
  }
  .nav button.active {
    background: var(--surface-2);
    color: var(--text);
    box-shadow: inset 3px 0 0 var(--accent);
  }
  .count {
    margin-left: auto;
    font-size: 11.5px;
    color: var(--text-3);
    font-weight: 500;
  }
  .back {
    display: flex;
    align-items: center;
    gap: 8px;
    color: var(--text-2);
    font-weight: 500;
    padding: 4px 12px 16px;
    border: 0;
    background: transparent;
    text-align: left;
  }
  .back:hover {
    color: var(--text);
  }
  .section-label {
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--text-3);
    padding: 0 8px;
    margin: 24px 0 8px;
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  .live {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    letter-spacing: 0;
    text-transform: none;
    font-weight: 500;
  }
  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--accent);
    display: inline-block;
  }
  .devices {
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .device {
    border: 1px solid transparent;
    border-radius: 10px;
    padding: 10px;
    display: grid;
    grid-template-columns: 32px minmax(0, 1fr);
    column-gap: 10px;
    row-gap: 6px;
  }
  .device.dest {
    background: var(--accent-soft);
    border-color: var(--accent-line);
  }
  .dicon {
    width: 32px;
    height: 32px;
    border-radius: 8px;
    display: grid;
    place-items: center;
    background: var(--surface-2);
    color: var(--text-2);
  }
  .device.dest .dicon {
    background: var(--accent);
    color: var(--accent-ink);
  }
  .dname {
    display: flex;
    align-items: center;
    gap: 6px;
    font-weight: 600;
    font-size: 13px;
    line-height: 16px;
  }
  .nm {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dmeta {
    font-size: 11.5px;
    color: var(--text-3);
    line-height: 15px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .bar {
    grid-column: 2;
    height: 4px;
    border-radius: 2px;
    background: var(--surface-3);
    overflow: hidden;
  }
  .bar i {
    display: block;
    height: 100%;
    background: var(--text-3);
    border-radius: 2px;
  }
  .device.dest .bar i {
    background: var(--accent);
  }
  .role {
    margin-left: auto;
    font-size: 10.5px;
    font-weight: 600;
    padding: 1px 6px;
    border-radius: 4px;
    letter-spacing: 0.02em;
    color: var(--text-2);
    background: var(--surface-3);
    flex: none;
  }
  .role.off {
    color: var(--warn);
  }
  .role.dest {
    color: var(--accent-ink);
    background: var(--accent);
  }
  .none {
    padding: 4px 8px;
  }
  .fix {
    grid-column: 2;
    font-size: 11.5px;
    line-height: 15px;
    color: var(--text-2);
  }
  .fix .mono {
    color: var(--text-3);
    font-size: 10.5px;
  }
  .device.problem .dmeta {
    color: var(--warn);
    white-space: normal;
  }
  .acts {
    grid-column: 2;
    display: flex;
    gap: 12px;
  }
  .link {
    border: 0;
    background: transparent;
    padding: 0;
    font-size: 12px;
    font-weight: 600;
    color: var(--accent-text);
  }
  .link:hover:not(:disabled) {
    text-decoration: underline;
  }
  .link:disabled {
    color: var(--text-3);
  }
  .foot {
    margin-top: auto;
    padding-top: 16px;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .ver {
    font-size: 11px;
    color: var(--text-3);
    padding: 8px 12px 0;
    display: flex;
    justify-content: space-between;
  }
</style>
