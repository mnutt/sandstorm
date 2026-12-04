<script lang="ts">
  import Modal from './ui/Modal.svelte';
  import Button from './ui/Button.svelte';
  import ShellIcon from './ui/ShellIcon.svelte';
  import LoadingStatus from './ui/LoadingStatus.svelte';
  import { applicationErrorMessage } from '../lib/results';

  let { title, warning, prepare }: {title: string; warning: string; prepare: () => Promise<string>} = $props();
  let open = $state(false);
  let preparing = $state(false);
  let url = $state('');
  let error = $state('');
  let generation = 0;

  function setOpen(value: boolean) {
    if (open === value) return;
    open = value;
    generation++;
    preparing = false;
    url = '';
    error = '';
    if (open && !warning) void createBackup();
  }

  async function createBackup() {
    if (preparing) return;
    const current = generation;
    preparing = true;
    error = '';
    try {
      const prepared = await prepare();
      if (current === generation) url = prepared;
    } catch (cause) {
      if (current === generation) error = applicationErrorMessage(cause, 'Could not prepare the backup. Please try again.');
    } finally {
      if (current === generation) preparing = false;
    }
  }
</script>

<Modal bind:open={() => open, setOpen} title="Download backup" description={title} triggerLabel="Download backup" triggerVariant="chrome">
  {#snippet triggerContent()}<ShellIcon name="download" toolbar />{/snippet}
  {#if warning}<p>{warning}</p>{/if}
  {#if preparing}<LoadingStatus label="Preparing backup…" />
  {:else if url}
    <a href={url} target="_blank" rel="noreferrer" download onclick={() => setOpen(false)}>Download ZIP</a>
  {:else}
    {#if error}<p role="alert">{error}</p>{/if}
    <Button onclick={createBackup}>{error ? 'Try again' : 'Prepare backup'}</Button>
  {/if}
  <Button variant="secondary" onclick={() => setOpen(false)}>Close</Button>
</Modal>

<style>
  a { display: inline-block; margin-right: var(--ss-space-3); color: var(--ss-brand); font-weight: 600; }
  p { color: var(--ss-muted); }
</style>
