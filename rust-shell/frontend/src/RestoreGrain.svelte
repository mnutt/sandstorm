<script lang="ts">
  import { onDestroy } from 'svelte';
  import Button from './components/ui/Button.svelte';
  import { applicationErrorMessage } from './lib/results';

  let { restore, reopen }: { restore: () => Promise<void>; reopen: () => void } = $props();
  let pending = $state(false);
  let error = $state('');
  let active = true;
  onDestroy(() => { active = false; });

  async function restoreGrain() {
    if (pending) return;
    pending = true;
    error = '';
    try {
      await restore();
      if (active) reopen();
    } catch (failure) {
      error = applicationErrorMessage(failure, 'Could not confirm the restore. Check your grain list.');
    } finally { pending = false; }
  }
</script>

<p>This grain is in your Trash.</p>
{#if error}<p role="alert">{error}</p>{/if}
<Button disabled={pending} onclick={restoreGrain}>Restore from Trash</Button>
