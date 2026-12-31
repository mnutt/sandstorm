<script lang="ts">
  import PushSettings from './PushSettings.svelte';
  import { onMount } from 'svelte';
  import { presentation } from './lib/shell-configuration';
  import PolicyLinks from './components/configuration/PolicyLinks.svelte';
  import AccountDeletion from './AccountDeletion.svelte';
  import AccountCredentials from './AccountCredentials.svelte';
  import ProfilePicture from './ProfilePicture.svelte';
  import Button from './components/ui/Button.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  import NativeSelect from './components/ui/NativeSelect.svelte';
  import Panel from './components/ui/Panel.svelte';
  import { rememberRoute } from './lib/router';
  import type { ShellService, ShellState } from './lib/shell';
  let { model, service, link }: { model: ShellState; service: ShellService; link:(event:MouseEvent,path:string)=>void } = $props();
  let verification = $state<URLSearchParams | null>(null);
  let waitingForSignIn = false;
  let expiry: ReturnType<typeof setTimeout>;
  function readVerification() {
    const link = new URLSearchParams(location.hash.slice(1));
    if (!link.has('code') || !link.has('email')) return;
    history.replaceState(history.state, '', location.pathname + location.search);
    verification = link;
    waitingForSignIn = false;
    clearTimeout(expiry);
    expiry = setTimeout(() => { verification = null; }, 5 * 60 * 1000);
  }
  onMount(() => { readVerification(); return () => clearTimeout(expiry); });
  function checkAccount() {
    waitingForSignIn = false;
    if (verification && (model.status === 'signed-out' ||
      (model.status === 'ready' && model.accountKey !== verification.get('account')))) service.reconnect();
  }
  let name = $state('');
  let handle = $state('');
  let pronoun = $state('neutral');
  let dirty = $state(false);
  let draftVersion = $state('');
  let acceptedPolicy = $state<string>();
  const policy = $derived(JSON.stringify([model.accountKey,$presentation.termsUrl,$presentation.privacyUrl]));
  const profile = $derived(model.profile);
  const status = $derived(model.status);
  const fixture = $derived(model.fixture);
  $effect(() => {
    if (status === 'ready' && !fixture) void service.loadProfile();
  });
  $effect(() => {
    if (!profile.value) {
      name = ''; handle = ''; pronoun = 'neutral'; dirty = false;
    } else if (!dirty) {
      draftVersion = profile.value.version;
      name = profile.value.name;
      handle = profile.value.handle;
      pronoun = profile.value.pronoun;
    }
  });
  const canSave = $derived($presentation.status !== 'loading' && !profile.stale && !profile.saving && !!name.trim() &&
    ($presentation.needsPolicyAgreement ? acceptedPolicy === policy : dirty));
  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (!canSave) return;
    await service.saveProfile({ name, handle, pronoun, version: draftVersion });
    // Failed saves keep the draft visible; no automatic retries.
    if (!profile.error) {
      dirty = false;
      if ($presentation.needsPolicyAgreement) {
        acceptedPolicy = undefined;
      }
    }
  }
</script>

<svelte:window onhashchange={readVerification} onfocus={() => { if (waitingForSignIn) checkAccount(); }} />
<Panel aria-labelledby="account-title">
  <h2 id="account-title">Account</h2>
  {#if verification && (model.status === 'signed-out' || (model.status === 'ready' && verification.get('account') !== model.accountKey))}
    {#if model.status === 'ready'}<p role="alert">This verification link belongs to another account.</p>{/if}
    <p><a href="/login" target="_blank" rel="noopener" onclick={() => waitingForSignIn = true}>Sign in to the account that requested verification</a> in a new tab, then return here.</p>
    <Button variant="secondary" onclick={checkAccount}>Check sign-in</Button>
  {/if}
  {#if model.status === 'signed-out'}
    {#if model.deletionScheduled}
      <p role="status">Your account is scheduled for deletion. Sign in again within seven days to cancel.</p>
      <a href="/login" onclick={rememberRoute}>Sign in with Sandstorm</a>
    {:else if !verification}
      <p><a href="/login" onclick={rememberRoute}>Sign in with Sandstorm</a> to edit your profile.</p>
    {/if}
  {:else if model.fixture}
    <p>Profile settings require an installed Sandstorm account.</p>
  {:else if model.status !== 'ready'}
    <p role="status">Connecting to Sandstorm…</p>
  {:else}
    <p>Your profile is shared with apps.</p>
    {#if profile.stale}<div class="profile-update" role="status"><span>The profile was updated by someone else.</span><Button variant="secondary" disabled={profile.loading || profile.saving} onclick={() => { dirty = false; void service.loadProfile(); }}>Refresh</Button></div>{/if}
    {#if profile.loading}<p role="status">Loading profile…</p>{/if}
    {#if profile.value}
      {#key model.accountKey}
        <ProfilePicture {profile} upload={image => service.uploadProfilePicture(image)} />
      {/key}
      <form onsubmit={save}>
        <label for="profile-name">Display name</label>
        <TextInput id="profile-name" bind:value={name} oninput={()=>dirty=true} required disabled={profile.saving} />
        <label for="profile-handle">Handle</label>
        <TextInput id="profile-handle" bind:value={handle} oninput={()=>dirty=true} pattern="[a-z_][a-z0-9_]*" required disabled={profile.saving} aria-describedby="handle-help" />
        <p id="handle-help">Start with a lowercase letter or underscore. Use lowercase letters, numbers, and underscores.</p>
        <label for="profile-pronoun">Pronouns</label>
        <NativeSelect id="profile-pronoun" bind:value={pronoun} onchange={()=>dirty=true} disabled={profile.saving}>
          <option value="male">He / him</option><option value="female">She / her</option>
          <option value="neutral">They / them</option><option value="robot">It / its</option>
        </NativeSelect>
        {#if $presentation.needsPolicyAgreement}
          <label><input type="checkbox" name="agreedToTerms" required checked={acceptedPolicy===policy}
            onchange={event=>acceptedPolicy=event.currentTarget.checked ? policy : undefined} /> I agree to the <PolicyLinks />.</label>
        {/if}
        <Button type="submit" disabled={!canSave}>{profile.saving ? 'Saving profile…' : 'Save profile'}</Button>
      </form>
      {#if model.accountSettings.value?.canInvite}<p><a href="/admin" onclick={e=>link(e,'/admin')}>Administration</a> · <a href="/admin/users" onclick={event => link(event, '/admin/users')}>Manage users</a> · <a href="/admin/users/invite" onclick={event => link(event, '/admin/users/invite')}>Invite users</a></p>{/if}
    {:else if profile.error}
      <Button variant="secondary" disabled={profile.loading} onclick={() => service.loadProfile()}>Reload profile</Button>
    {/if}
    {#key model.accountKey}<PushSettings {model} /><AccountCredentials verification={verification?.get('account') === model.accountKey ? verification : null}
      clearVerification={() => verification = null} state={model.accountSettings} settings={service.accountSettings} ready={model.status === 'ready'} />
      {#if model.accountSettings.value?.canDeleteOwnAccount}
        <AccountDeletion scheduleDeletion={feedback => service.deleteOwnAccount(feedback)} />
      {/if}
    {/key}
  {/if}
  {#if profile.error}<p class="error" role="alert">{profile.error}</p>{/if}
  {#if profile.notice}<p role="status">{profile.notice}</p>{/if}
</Panel>
<style>
  .profile-update { display:flex; align-items:center; justify-content:space-between; gap:1rem; padding:.75rem; background:var(--ss-brand-subtle); margin-block:1rem; }
  h2 {
    margin: 0 0 var(--ss-space-4);
    font-size: var(--ss-text-title);
    line-height: 1.3;
  }

  a {
    color: var(--ss-brand);
    text-underline-offset: .2em;
  }

  a:focus-visible {
    outline: 3px solid var(--ss-focus);
    outline-offset: 3px;
  }

  p {
    overflow-wrap: anywhere;
  }

  [role=alert] {
    color: var(--ss-danger);
  }

  form {
    display: grid;
    gap: var(--ss-space-3);
    max-width: 32rem;
    margin-top: var(--ss-space-5);
  }

  label {
    font-weight: 600;
    font-size: var(--ss-text-small);
  }

  #handle-help {
    color: var(--ss-muted);
    font-size: var(--ss-text-small);
    margin: 0 0 var(--ss-space-3);
  }
</style>
