<script lang="ts">
  import type { Moved } from './api'

  let {
    list,
    there,
    busy,
    onclose,
    onaccept,
  }: {
    list: Moved[]
    /** Everyday name of the other computer. */
    there: string
    busy: boolean
    onclose: () => void
    /** The moves the person ticked, as [from, to]. */
    onaccept: (moves: [string, string][]) => void
  } = $props()

  // Every move without a problem starts ticked: the person moved it on purpose, and an unticked
  // folder only stays paused. A move with a problem cannot be ticked at all.
  const ticked = $state<Record<string, boolean>>({})
  $effect.pre(() => {
    for (const m of list) if (!(m.id in ticked)) ticked[m.id] = m.problem === null
  })
  const chosen = $derived(list.filter((m) => m.problem === null && ticked[m.id]))
</script>

<div class="scrim" role="presentation" onclick={onclose}></div>
<div class="sheet" role="dialog" aria-modal="true" aria-labelledby="moved-title">
  <header>
    <h2 id="moved-title">Folders you moved</h2>
    <p class="muted">
      These synced folders are no longer where Setu had them. Setu found each one at its new place. Ticked folders are moved on
      {there} too, by renaming: nothing is copied again and no file is doubled.
    </p>
  </header>

  <div class="body">
    <ul>
      {#each list as m (m.id)}
        <li class:bad={m.problem}>
          <input type="checkbox" id="mv-{m.id}" disabled={m.problem !== null || busy} bind:checked={ticked[m.id]} />
          <label for="mv-{m.id}">
            <span class="mono">{m.from}</span> <span class="muted">to</span> <span class="mono">{m.to}</span>
            {#if m.problem}<small>{m.problem}</small>{/if}
          </label>
        </li>
      {/each}
    </ul>
    <p class="muted small">
      Not ticked: the folder stays paused until you move it back or tick it here later. Setu never syncs it at the new place as
      a new folder, because that would copy it twice.
    </p>
  </div>

  <footer>
    <button class="btn" onclick={onclose}>Not now</button>
    <button class="btn primary" disabled={busy || chosen.length === 0} onclick={() => onaccept(chosen.map((m) => [m.from, m.to]))}>
      {busy ? 'Saving…' : `Move ${chosen.length === 1 ? 'it' : `these ${chosen.length}`}`}
    </button>
  </footer>
</div>

<style>
  .scrim {
    position: fixed;
    inset: 0;
    background: rgb(10 12 20 / 45%);
  }
  .sheet {
    position: fixed;
    top: 50%;
    left: 50%;
    width: min(720px, calc(100vw - 32px));
    max-height: calc(100vh - 64px);
    transform: translate(-50%, -50%);
    display: flex;
    flex-direction: column;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 16px;
    box-shadow: var(--shadow);
  }
  header {
    padding: 20px 24px 8px;
  }
  h2 {
    margin: 0 0 4px;
    font-size: 18px;
  }
  header p {
    margin: 0;
  }
  .body {
    padding: 8px 24px;
    overflow: auto;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  li {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    padding: 8px 0;
    border-bottom: 1px solid var(--line);
  }
  li input {
    margin-top: 3px;
  }
  label {
    overflow-wrap: anywhere;
  }
  label small {
    display: block;
    margin-top: 2px;
  }
  li.bad small {
    color: var(--bad);
  }
  .small {
    font-size: 12.5px;
  }
  footer {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    padding: 12px 24px 18px;
  }
</style>
