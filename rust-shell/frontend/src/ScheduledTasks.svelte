<script lang="ts">
  import ShellIcon from './components/ui/ShellIcon.svelte';
  import Modal from './components/ui/Modal.svelte';
  import Button from './components/ui/Button.svelte';
  import type { listScheduledTasks } from './lib/grain-management';

  type Page = Awaited<ReturnType<typeof listScheduledTasks>>;
  let { load, title }: { load: (after:string) => Promise<Page>; title:string } = $props();
  let open = $state(false);
  let cursors = $state(['']);
  let page = $state<Page>();
  let error = $state('');
  let revision = $state(0);
  $effect(() => {
    if (!open) return;
    const cursor = cursors[cursors.length - 1];
    revision;
    let active = true;
    page = undefined;
    error = '';
    load(cursor).then(value => { if (active) page = value; }, reason => {
      if (active) error = reason instanceof Error ? reason.message : 'Could not load scheduled tasks.';
    });
    return () => { active = false; };
  });
  function localDate(value:string) { return value ? new Date(value).toLocaleString() : 'Unknown'; }
</script>

<Modal bind:open title="Scheduled tasks" description={title} triggerLabel="Scheduled tasks" triggerVariant="chrome"
  onTrigger={() => { cursors = ['']; }} wide>
  {#snippet triggerContent()}<ShellIcon name="calendar-clock" toolbar />{/snippet}
  {#if error}<p role="alert">{error}</p>
  {:else if !page}<p role="status">Loading scheduled tasks…</p>
  {:else if !page.tasks.length}<p>No scheduled tasks on this page.</p>
  {:else}
    <table>
      <thead><tr><th>Description</th><th>Period</th><th>Runs next at</th><th>Created at</th></tr></thead>
      <tbody>{#each page.tasks as task}
        <tr><td>{task.description}</td><td>{task.period}</td><td>{task.stopped ? 'Stopped' : localDate(task.next)}</td><td>{localDate(task.created)}</td></tr>
      {/each}</tbody>
    </table>
  {/if}
  <div class="actions">
    {#if cursors.length > 1}<Button variant="secondary" onclick={() => { cursors = cursors.slice(0,-1); }}>Previous</Button>{/if}
    {#if page?.nextCursor}<Button variant="secondary" onclick={() => { if (page?.nextCursor) cursors = [...cursors,page.nextCursor]; }}>Next</Button>{/if}
    <Button variant="secondary" disabled={!page && !error} onclick={() => revision++}>{error ? 'Retry' : 'Refresh'}</Button>
    <Button onclick={() => { open = false; }}>Close</Button>
  </div>
</Modal>

<style>
  table { width:100%; border-collapse:collapse; font-size:var(--ss-text-small); }
  td, th { padding:.45rem; border-bottom:1px solid var(--ss-border); text-align:left; overflow-wrap:anywhere; }
  .actions { display:flex; flex-wrap:wrap; gap:.5rem; margin-top:1rem; }
</style>
