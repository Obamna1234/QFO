<script lang="ts">
  import { safeText } from "../lib/display";
  // QFO's own phone browser: phones are not folders the system's file
  // dialogs can open. Everything listed comes from the backend, with
  // opaque tokens; only tokens go back (never a path).
  import { onMount, tick } from "svelte";
  import Icon from "./Icon.svelte";
  import { app, type PhoneBrowserState } from "../lib/state.svelte";
  import { api, asError, events, type CmdError, type PhoneFolder } from "../lib/api";
  import { bytes, plural } from "../lib/format";

  let { browser }: { browser: PhoneBrowserState } = $props();

  const source = $derived(browser.mode === "source");
  let level = $state.raw<PhoneFolder | null>(null);
  let loading = $state(true);
  let error = $state.raw<CmdError | null>(null);
  let picked = $state.raw<Set<string>>(new Set());
  let naming = $state(false);
  let newName = $state("");
  let working = $state(false);
  let adding = $state(false);
  let found = $state(0);
  let box: HTMLDivElement | undefined = $state();
  let nameInput: HTMLInputElement | undefined = $state();

  async function open(folder: string | null) {
    loading = true;
    error = null;
    try {
      level = await api.phoneBrowse(browser.volumeId, folder);
      picked = new Set();
      naming = false;
    } catch (e) {
      error = asError(e);
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    const opener = document.activeElement;
    void open(null).then(() => tick()).then(() => box?.querySelector<HTMLElement>("[data-autofocus]")?.focus());
    return () => {
      if (opener instanceof HTMLElement) opener.focus();
    };
  });

  const items = $derived(level?.entries.filter((e) => e.folder || e.audio) ?? []);
  const others = $derived((level?.entries.length ?? 0) - items.length + (level?.hidden ?? 0));
  const title = $derived(source ? "Add music from a phone" : "Choose a folder on the phone");
  const here = $derived(level?.crumbs[level.crumbs.length - 1]?.name ?? "");

  function toggle(token: string) {
    const s = new Set(picked);
    if (s.has(token)) s.delete(token);
    else s.add(token);
    picked = s;
  }

  async function addPicked() {
    const list = picked.size ? [...picked] : level?.folder != null ? [level.folder] : [];
    if (!list.length) return;
    working = true;
    adding = true;
    found = 0;
    const off = await events.phoneAdd((e) => (found = e.found)).catch(() => null);
    try {
      const ok = await app.addFromPhone(list);
      if (ok) browser.done(true);
    } finally {
      off?.();
      working = false;
      adding = false;
    }
  }

  function stopAdding() {
    void api.phoneAddStop().catch(() => {});
  }

  async function sendHere() {
    if (level?.folder == null) return;
    working = true;
    const ok = await app.sendToPhoneFolder(level.folder);
    working = false;
    if (ok) browser.done(true);
  }

  async function startNaming() {
    naming = true;
    newName = "";
    await tick();
    nameInput?.focus();
  }

  async function makeFolder(e: SubmitEvent) {
    e.preventDefault();
    if (level?.folder == null || !newName.trim()) return;
    working = true;
    error = null;
    try {
      level = await api.phoneCreateFolder(level.folder, newName);
      picked = new Set();
      naming = false;
    } catch (err) {
      error = asError(err);
    } finally {
      working = false;
    }
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      if (naming) naming = false;
      else if (adding) stopAdding();
      else browser.done(false);
      return;
    }
    if (e.key !== "Tab" || !box) return;
    const f = Array.from(box.querySelectorAll<HTMLElement>("button:not(:disabled), input:not(:disabled)"));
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
    class="dialog phone"
    role="dialog"
    aria-modal="true"
    aria-labelledby="phone-title"
    tabindex="-1"
    bind:this={box}
    onkeydown={onKey}
  >
    <div class="dialog-head">
      <span class="pic"><Icon name="phone" size={20} /></span>
      <div>
        <h2 id="phone-title">{safeText(title)}</h2>
        <p>{safeText(level?.phone_name ?? "")}{source ? " · Pick folders or tracks, or add the whole folder you are in." : " · The music goes into the folder you are in."}</p>
      </div>
      <button type="button" class="btn icon ghost" aria-label="Close" onclick={() => (adding ? stopAdding() : browser.done(false))}><Icon name="x" /></button>
    </div>

    <nav class="path" aria-label="Folder">
      {#each level?.crumbs ?? [] as c, i (i)}
        {#if i > 0}<Icon name="chev-right" size={12} />{/if}
        {#if i < (level?.crumbs.length ?? 0) - 1}
          <button type="button" class="crumb" onclick={() => open(c.token)} disabled={loading || working}>{safeText(c.name)}</button>
        {:else}
          <span class="crumb here" aria-current="location">{safeText(c.name)}</span>
        {/if}
      {/each}
    </nav>

    <div class="list" aria-busy={loading}>
      {#if error}
        <div class="problem" role="alert">
          <Icon name="err" size={16} />
          <div><b><span class="mono">{error.code}</span> {safeText(error.message)}</b>{#if error.fix}<small>{safeText(error.fix)}</small>{/if}</div>
        </div>
      {/if}
      {#if loading}
        <p class="hint pad">Reading the phone…</p>
      {:else if level}
        <ul aria-label="Contents of {here}">
          {#each items as e, i (e.token)}
            <li class:on={picked.has(e.token)}>
              {#if source}
                <button
                  type="button"
                  class="check"
                  class:on={picked.has(e.token)}
                  role="checkbox"
                  aria-checked={picked.has(e.token)}
                  aria-label="Pick {safeText(e.name)}"
                  onclick={() => toggle(e.token)}
                  data-autofocus={i === 0 ? true : undefined}
                >{#if picked.has(e.token)}<Icon name="check" size={12} />{/if}</button>
              {/if}
              {#if e.folder}
                <button type="button" class="entry" onclick={() => open(e.token)} disabled={working} data-autofocus={!source && i === 0 ? true : undefined}>
                  <Icon name="folder" size={16} /><span class="nm">{safeText(e.name)}</span><Icon name="chev-right" size={14} />
                </button>
              {:else}
                <span class="entry file"><Icon name="music" size={16} /><span class="nm">{safeText(e.name)}</span><span class="sz">{bytes(e.size)}</span></span>
              {/if}
            </li>
          {:else}
            <li class="hint pad">{source ? "No music or folders here." : "No folders here."}</li>
          {/each}
        </ul>
        {#if others > 0}
          <p class="hint pad">{plural(others, "other item")} not shown (not music, hidden, or a name QFO cannot use).</p>
        {/if}
      {/if}
    </div>

    <div class="dialog-foot">
      {#if !source && level?.can_create}
        {#if naming}
          <form class="newf" onsubmit={makeFolder}>
            <input bind:this={nameInput} bind:value={newName} maxlength="120" aria-label="New folder name" placeholder="Folder name" disabled={working} />
            <button type="submit" class="btn" disabled={working || !newName.trim()}>Create</button>
          </form>
        {:else}
          <button type="button" class="btn" onclick={startNaming} disabled={working || loading}><Icon name="folder-plus" size={14} />New folder</button>
        {/if}
      {/if}
      <span class="spacer"></span>
      {#if adding}
        <span class="hint" role="status">{found ? `${plural(found, "track")} found…` : "Looking for music…"}</span>
        <button type="button" class="btn" onclick={stopAdding}>Stop</button>
      {:else}
        <button type="button" class="btn" onclick={() => browser.done(false)} disabled={working}>Cancel</button>
      {/if}
      {#if source}
        <button type="button" class="btn primary" onclick={addPicked} disabled={working || loading || (!picked.size && level?.folder == null)}>
          {working ? "Adding…" : picked.size ? `Add ${plural(picked.size, "item")}` : "Add this folder"}
        </button>
      {:else}
        <button type="button" class="btn primary" onclick={sendHere} disabled={working || loading || level?.folder == null}>
          Send here
        </button>
      {/if}
    </div>
  </div>
</div>

<style>
  .dialog.phone {
    width: 560px;
    height: min(600px, calc(100vh - 48px));
  }
  .dialog:focus {
    outline: none;
  }
  .pic {
    width: 36px;
    height: 36px;
    border-radius: 10px;
    display: grid;
    place-items: center;
    background: var(--surface-2);
    color: var(--text-2);
    flex: none;
  }
  .path {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px;
    padding: 10px 24px;
    border-bottom: 1px solid var(--border);
    color: var(--text-3);
    font-size: 12.5px;
    min-height: 40px;
  }
  .crumb {
    border: 0;
    background: transparent;
    color: var(--text-2);
    padding: 2px 4px;
    border-radius: 4px;
    max-width: 200px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .crumb:hover:not(:disabled) {
    background: var(--surface-2);
    color: var(--text);
  }
  .crumb.here {
    color: var(--text);
    font-weight: 600;
  }
  .list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 6px 12px;
  }
  ul {
    list-style: none;
  }
  li {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 0 12px;
    min-height: 38px;
    border-radius: 8px;
  }
  li.on {
    background: var(--accent-soft);
  }
  .entry {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 10px;
    border: 0;
    background: transparent;
    color: var(--text);
    text-align: left;
    height: 36px;
    padding: 0;
  }
  button.entry:hover:not(:disabled) .nm {
    text-decoration: underline;
  }
  .entry :global(svg) {
    color: var(--text-3);
    flex: none;
  }
  .nm {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .sz {
    color: var(--text-3);
    font-size: 12px;
  }
  .pad {
    padding: 10px 12px;
  }
  .problem {
    display: flex;
    gap: 10px;
    padding: 10px 12px;
    margin: 6px 0;
    border-radius: 8px;
    background: var(--surface-2);
    color: var(--text);
  }
  .problem :global(svg) {
    color: var(--err);
    flex: none;
    margin-top: 2px;
  }
  .problem small {
    display: block;
    color: var(--text-2);
    margin-top: 2px;
  }
  .newf {
    display: flex;
    gap: 6px;
  }
  .newf input {
    height: 32px;
    border-radius: 8px;
    border: 1px solid var(--border-strong);
    background: var(--surface);
    color: var(--text);
    padding: 0 10px;
    width: 180px;
  }
</style>
