<script lang="ts">
  import ToolbarHeading from './ui/ToolbarHeading.svelte';
  import { onMount } from 'svelte';
  import Button from './ui/Button.svelte';
  import LoadingStatus from './ui/LoadingStatus.svelte';
  import { applicationErrorMessage } from '../lib/results';

  let { onclose, warning, prepare }: {onclose: () => void; warning: string; prepare: () => Promise<string>} = $props();
  let preparing = $state(false);
  let url = $state('');
  let error = $state('');
  onMount(() => {
    if (!warning) void createBackup();
  });

  async function createBackup() {
    if (preparing) return;
    preparing = true;
    error = '';
    try {
      url = await prepare();
    } catch (cause) {
      error = applicationErrorMessage(cause, 'Could not prepare the backup. Please try again.');
    } finally {
      preparing = false;
    }
  }
</script>

<ToolbarHeading icon="download" label="Download backup" {onclose} />
<div class="backup">
  {#if warning}<p>{warning}</p>{/if}
  {#if preparing}<LoadingStatus label="Preparing backup…" />
  {:else if url}
    <a href={url} target="_blank" rel="noreferrer" download onclick={onclose}>Download ZIP</a>
  {:else}
    {#if error}<p role="alert">{error}</p>{/if}
    <Button onclick={createBackup}>{error ? 'Try again' : 'Prepare backup'}</Button>
  {/if}
</div>

<style>
  .backup { overflow: auto; padding: 1rem; }
  a {
    display: inline-block;
    padding: .5rem 1rem;
    background: var(--ss-brand);
    border-radius: var(--ss-radius-control);
    color: white;
    text-decoration: none;
    font-weight: 600;
  }
  a:hover { background: var(--ss-brand-hover); }
  p { margin: 0 0 1rem; color: var(--ss-muted); overflow-wrap: anywhere; }
  p[role=alert] { color: #ffbdb7; }
</style>
