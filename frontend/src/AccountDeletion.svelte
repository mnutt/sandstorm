<script lang="ts">
  import { applicationErrorMessage } from './lib/results';
  import Button from './components/ui/Button.svelte';
  import Modal from './components/ui/Modal.svelte';
  import TextInput from './components/ui/TextInput.svelte';

  let { scheduleDeletion }: {scheduleDeletion: (feedback: string) => Promise<void>} = $props();
  let open = $state(false);
  let pending = $state(false);
  let confirmation = $state('');
  let feedback = $state('');
  let error = $state('');
  const confirmed = $derived(confirmation.toLowerCase() === 'delete my account');

  async function schedule() {
    if (!confirmed || pending) return;
    pending = true;
    error = '';
    try {
      await scheduleDeletion(feedback);
    } catch (cause) {
      error = applicationErrorMessage(cause, 'Could not confirm whether deletion was scheduled.');
      pending = false;
    }
  }
</script>

<section aria-labelledby="delete-title">
  <h3 id="delete-title">Account deletion</h3>
  <Modal bind:open busy={pending} triggerLabel="Delete my account" title="Delete your account?"
    onTrigger={() => { confirmation = ''; feedback = ''; error = ''; }}
    description="You’ll be signed out immediately. Everyone will lose access to grains you own. After seven days, your account and those grains will be permanently deleted.">
    <p>Sign in again within seven days to cancel deletion and restore access.</p>
    <label for="delete-confirm">Type “delete my account” to confirm</label>
    <TextInput id="delete-confirm" bind:value={confirmation} disabled={pending} autocomplete="off" />
    <label for="delete-feedback">Feedback for the server administrators (optional)</label>
    <textarea id="delete-feedback" rows="3" maxlength="2000" bind:value={feedback} disabled={pending}></textarea>
    {#if error}<p role="alert">{error}</p>{/if}
    <div class="actions">
      <Button variant="secondary" disabled={pending} onclick={() => open = false}>Cancel</Button>
      <Button variant="danger" disabled={!confirmed || pending} onclick={schedule}>
        {pending ? 'Scheduling…' : 'Schedule deletion'}
      </Button>
    </div>
  </Modal>
</section>

<style>
  section { margin-top: 1.5rem; }
  h3 { font-size: var(--ss-text-small); margin: 1rem 0 .5rem; }
  label { display: block; margin: 1rem 0 .4rem; font-weight: 600; }
  textarea {
    width: 100%; padding: .5rem; resize: vertical; font: inherit;
    border: 1px solid var(--ss-control-border); border-radius: var(--ss-radius-control);
    background: var(--ss-surface); color: var(--ss-text);
  }
  .actions { display: flex; justify-content: flex-end; gap: .5rem; margin-top: 1rem; }
  [role=alert] { color: var(--ss-danger); }
</style>
