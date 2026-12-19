<script lang="ts">
  import { presentation } from './lib/shell-configuration';
  import type { AccountService } from './lib/account';
  import { rememberRoute } from './lib/router';
  import { applicationErrorMessage } from './lib/results';
  import TextInput from './components/ui/TextInput.svelte';
  import Button from './components/ui/Button.svelte';

  let { settings, invitationKey, signedIn = true }: { settings: AccountService; invitationKey?: string; signedIn?: boolean } = $props();
  let link = $state('');
  let accepted = $state(false);
  let pending = $state(false);
  let error = $state('');
  async function submit() {
    if (pending) return;
    pending = true;
    error = '';
    try {
      if (invitationKey) {
        await settings.acceptInvitation(invitationKey);
        accepted = true;
      } else {
        link = await settings.createInvitation();
      }
    } catch (e) {
      error = applicationErrorMessage(e, 'Could not confirm the invitation. Check your connection and account status.');
    } finally { pending = false; }
  }
</script>

<section>
  {#if invitationKey}
    <h2>Server invitation</h2>
    {#if !accepted && $presentation.signupDialog}<p>{$presentation.signupDialog}</p>{/if}
    {#if accepted}<p role="status">Your account has access.</p><a href="/apps">Browse apps</a>
    {:else if signedIn}<p>Accept this invitation to install apps and create grains on this server.</p><Button onclick={submit} disabled={pending}>Accept invitation</Button>
    {:else}<a href="/login" onclick={rememberRoute}>Sign in to accept this invitation</a>{/if}
  {:else}
    <h2>Invite a user</h2>
    <p>Anyone with this single-use link can accept the invitation.</p>
    <Button onclick={submit} disabled={pending}>Create invitation link</Button>
    {#if link}<label for="server-invite-link">Invitation link</label><TextInput id="server-invite-link" readonly value={link} onfocus={event => event.currentTarget.select()} />{/if}
  {/if}
  {#if error}<p role="alert">{error}</p>{/if}
</section>
<style>
  section { margin-block: 1rem; }
  h2 { font-size: var(--ss-text-title); }
  label { display: block; margin-top: .5rem; }
</style>
