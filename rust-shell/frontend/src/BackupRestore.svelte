<script lang="ts">
  import { presentation } from './lib/shell-configuration';
  import { onDestroy } from 'svelte';
  import Modal from './components/ui/Modal.svelte';
  import Button from './components/ui/Button.svelte';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import type { ShellService } from './lib/shell';
  import type { RestorePhase } from './lib/backup-restore';
  import { FailureCode } from './generated/shell';
  import { ApplicationError, applicationErrorMessage } from './lib/results';
  import { grainRoute } from './lib/router';
  let {service, navigate}: {service:ShellService; navigate:(path:string)=>void} = $props();
  let open = $state(false);
  let file = $state<File>();
  let busy = $state(false);
  let phase = $state<RestorePhase>('preparing');
  let error = $state('');
  let quotaExceeded = $state(false);
  const lifetime = new AbortController();
  onDestroy(() => lifetime.abort());
  async function restore() {
    if (!file || busy) return;
    busy = true; error = ''; quotaExceeded=false;
    try {
      const id = await service.restoreBackup(file, lifetime.signal, value => phase = value);
      if (!lifetime.signal.aborted) { open = false; navigate(grainRoute(id)); }
    } catch (reason) {
      quotaExceeded=reason instanceof ApplicationError && reason.code===FailureCode.QUOTA_EXCEEDED;
      if (!lifetime.signal.aborted) error = applicationErrorMessage(reason,
        'Could not confirm the restore. It was not retried. Check your grains before trying again.');
    } finally { busy = false; }
  }
</script>
<Modal bind:open title="Restore a backup" description="Choose a Sandstorm ZIP backup. Install its app first; restoring creates a new grain."
  triggerLabel="Restore backup" {busy} onTrigger={() => {file = undefined; error = '';}}>
  <label for="backup-file">Backup file</label>
  <input id="backup-file" type="file" accept=".zip,application/zip" disabled={busy}
    onchange={event => {file = event.currentTarget.files?.[0]; error = '';}} />
  {#if busy}<LoadingStatus label={phase === 'preparing' ? 'Preparing restore…' : phase === 'uploading' ? 'Uploading backup…' : 'Restoring grain…'} />{/if}
  {#if error}<p role="alert">{error}</p>{#if quotaExceeded && $presentation.billingPromptUrl}<a href={$presentation.billingPromptUrl}>Manage hosting quota</a>{/if}{/if}
  <div class="actions">
    <Button variant="secondary" disabled={busy} onclick={() => open = false}>Cancel</Button>
    <Button disabled={busy || !file} onclick={restore}>Restore</Button>
  </div>
</Modal>
<style>
  label { display:block; margin-bottom:var(--ss-space-2); }
  input { display:block; max-width:100%; margin-bottom:var(--ss-space-4); }
  .actions { display:flex; justify-content:flex-end; gap:var(--ss-space-2); margin-top:var(--ss-space-4); }
</style>
