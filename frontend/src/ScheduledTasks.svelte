<script lang="ts">
  import ToolbarHeading from './components/ui/ToolbarHeading.svelte';
  import type { listScheduledTasks } from './lib/grain-management';

  type Page = Awaited<ReturnType<typeof listScheduledTasks>>;
  let { load, onclose }: { load: (after:string) => Promise<Page>; onclose?: () => void } = $props();
  let cursors = $state(['']);
  let page = $state<Page>();
  let error = $state('');
  let revision = $state(0);
  $effect(() => {
    const cursor = cursors[cursors.length - 1];
    revision;
    let active = true;
    page = undefined;
    error = '';
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function refresh() {
      try {
        const value = await load(cursor);
        if (!active) return;
        page = value;
        timer = setTimeout(refresh, 3000);
      } catch (reason) {
        if (!active) return;
        page = undefined;
        error = reason instanceof Error ? reason.message : 'Could not load scheduled tasks.';
      }
    }
    void refresh();
    return () => { active = false; clearTimeout(timer); };
  });
  function localDate(value:string) { return value ? new Date(value).toLocaleString() : 'Unknown'; }
</script>

{#if onclose}<ToolbarHeading label="Scheduled tasks" icon="calendar-clock" {onclose} />{/if}
<div class:admin={!onclose} class="list">
<div class="content">
  {#if error}<p role="alert">{error}</p>
  {:else if !page}<p role="status">Loading scheduled tasks…</p>
  {:else if !page.tasks.length}<p>No scheduled tasks on this page.</p>
  {:else}
    <table>
      <thead><tr>{#if !onclose}<th>Grain ID</th>{/if}<th>Description</th><th>Period</th><th>Runs next at</th><th>Created at</th></tr></thead>
      <tbody>{#each page.tasks as task}
        <tr>{#if !onclose}<td>{task.grainId}</td>{/if}<td>{task.description}</td><td>{task.period}</td><td>{task.stopped ? 'Stopped' : localDate(task.next)}</td><td>{localDate(task.created)}</td></tr>
      {/each}</tbody>
    </table>
  {/if}
</div>
<div class="actions">
  {#if cursors.length > 1}<button onclick={() => { cursors = cursors.slice(0,-1); }}>Previous</button>{/if}
  {#if page?.nextCursor}<button onclick={() => { if (page?.nextCursor) cursors = [...cursors,page.nextCursor]; }}>Next</button>{/if}
  <button class="refresh" disabled={!page && !error} onclick={() => revision++}>{error ? 'Retry' : 'Refresh'}</button>
</div>

</div>
<style>
  .list { display: contents; }
  .admin { display: block; }
  .admin th { background: var(--ss-surface); color: inherit; }
  .admin td { border-color: var(--ss-border); overflow-wrap: anywhere; }
  .admin p { color: inherit; }
  .admin button { border-color: var(--ss-border); }
  .content { overflow: auto; scrollbar-width: thin; }
  p { margin: 1rem; color: #bebec9; }
  p[role="alert"] { color: #ffbdb7; }
  table { width: 100%; border-collapse: collapse; }
  td, th { padding: .625rem 1rem; text-align: left; vertical-align: top; }
  th {
    position: sticky;
    top: 0;
    white-space: nowrap;
    background: #242429;
    color: #c8c8d1;
    font: 600 .75rem var(--ss-font);
  }
  td { border-bottom: 1px solid #ffffff12; font-variant-numeric: tabular-nums; }
  td:first-child { min-width: 9rem; overflow-wrap: anywhere; }
  td:nth-child(n+3) { min-width: 9rem; }
  .actions { display: flex; flex: none; gap: .5rem; padding: .5rem 1rem .75rem; }
  .refresh { margin-left: auto; }
  button {
    padding: .3rem .625rem;
    border: 1px solid #ffffff24;
    border-radius: var(--ss-radius-control);
    background: #ffffff08;
    font: 500 .75rem var(--ss-font);
    color: inherit;
  }
  button:disabled { opacity: .5; }
  button:hover:not(:disabled) { background: #ffffff18; }
</style>
