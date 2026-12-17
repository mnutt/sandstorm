<script lang="ts">
  import { onDestroy } from 'svelte';
  import Invitation from './Invitation.svelte';
  import Button from './components/ui/Button.svelte';
  import Panel from './components/ui/Panel.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import type { ShellState } from './lib/model';
  import type { AccountService } from './lib/account';
  import { rememberRoute } from './lib/router';
  import { applicationErrorMessage } from './lib/results';

  let { model, settings }: { model: ShellState; settings: AccountService } = $props();
  const ready = $derived(model.status === 'ready' && !model.fixture);
  $effect(() => { if (ready) void settings.call(); });
  let recipients = $state('');
  let subject = $state('Invitation to Sandstorm on ' + location.host);
  let message = $state('Click the following link to accept your Sandstorm invitation:\n\n$KEY');
  let pending = $state(false);
  let delivered = $state(0);
  let error = $state('');
  let active = true;
  onDestroy(() => { active = false; });

  async function send(event: SubmitEvent) {
    event.preventDefault();
    if (pending) return;
    const list = [...new Set(recipients.split('\n').map(s => s.trim()).filter(Boolean))];
    pending = true;
    error = '';
    delivered = 0;
    try {
      for (const address of list) {
        if (!active || !ready) return;
        try {
          await settings.emailInvitation(address, subject, message);
        } catch (e) {
          error = address + ' — ' + applicationErrorMessage(e, 'Delivery could not be confirmed. Check the mail relay before trying again.');
          return;
        }
        delivered++;
      }
    } finally {
      recipients = list.slice(delivered).join('\n');
      pending = false;
    }
  }
</script>
<Panel>
  {#if model.status === 'signed-out'}<a href="/login" onclick={rememberRoute}>Sign in to manage invitations</a>
  {:else if model.accountSettings.error}<p role="alert">{model.accountSettings.error}</p>
  {:else if !model.fixture && !model.accountSettings.value}<LoadingStatus label="Loading account permissions…" />
  {:else if !model.accountSettings.value?.canInvite}<p>Administrator access is required.</p>
  {:else}
    <Invitation {settings} />
    <form onsubmit={send}>
      <h2>Invite by email</h2>
      <label for="invite-addresses">Recipients (one address per line)</label>
      <textarea id="invite-addresses" required bind:value={recipients} disabled={pending}></textarea>
      <label for="invite-subject">Subject</label>
      <TextInput id="invite-subject" required bind:value={subject} disabled={pending} />
      <label for="invite-message">Message</label>
      <textarea id="invite-message" required rows="4" bind:value={message} disabled={pending}></textarea>
      <p>Use $KEY where the recipient’s invitation link should appear.</p>
      <Button type="submit" disabled={pending || !recipients.trim() || !subject.trim() || !message.includes('$KEY')}>Send invitations</Button>
      {#if delivered}<p role="status">{delivered} {delivered === 1 ? 'invitation' : 'invitations'} accepted by the mail relay.</p>{/if}
      {#if error}<p role="alert">{error}</p>{/if}
    </form>
  {/if}
</Panel>
<style>
  h2 { font-size: var(--ss-text-title); }
  label { display: block; margin: .6rem 0 .2rem; }
  textarea { width: 100%; font: inherit; border: 1px solid var(--ss-control-border); border-radius: var(--ss-radius-control); padding: var(--ss-space-2); }
</style>
