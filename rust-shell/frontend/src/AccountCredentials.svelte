<script lang="ts">
  import { onDestroy } from 'svelte';
  import { authorizePopup, signInProviders, type SignInProviderName } from './lib/oauth';
  import type { AccountService, AccountState } from './lib/account';
  import { applicationErrorMessage } from './lib/results';
  import Avatar from './components/ui/Avatar.svelte';
  import Button from './components/ui/Button.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  let {state: model, settings, ready, verification, clearVerification}: {
    state:AccountState; settings:AccountService; ready:boolean; verification:URLSearchParams | null; clearVerification:()=>void;
  } = $props();
  let email = $state('');
  let code = $state('');
  let allowLogin = $state(true);
  let verifying = $state(false);
  let removing = $state('');
  $effect(() => {
    if (verification) {
      email = verification.get('email') || ''; code = verification.get('code') || '';
      allowLogin = verification.get('allowLogin') === 'true'; verifying = true;
      return () => { email = ''; code = ''; verifying = false; };
    }
  });
  const loginCount = $derived(model.value?.credentials.filter(item => item.login).length || 0);
  $effect(() => { if (ready) void settings.call(); });
  const lifetime = new AbortController();
  onDestroy(() => lifetime.abort());
  let logoutPending = $state(false);
  let logoutError = $state('');
  let logoutNotice = $state('');
  async function logoutOtherSessions() {
    if (!ready || logoutPending) return;
    logoutPending = true;
    logoutError = '';
    logoutNotice = '';
    try {
      await settings.logoutOtherSessions();
      if (!lifetime.signal.aborted) logoutNotice = 'Logged out all other sessions.';
    } catch (error) {
      if (!lifetime.signal.aborted) {
        logoutError = applicationErrorMessage(error, 'Could not confirm whether other sessions were logged out.');
      }
    } finally {
      logoutPending = false;
    }
  }
  let oauthPending = $state<SignInProviderName | null>(null);
  let oauthError = $state('');
  async function oauth(provider:SignInProviderName) {
    if (oauthPending) return;
    oauthPending=provider; oauthError='';
    try {
      await authorizePopup(() => settings.beginLink(provider),
        (request,signal) => settings.pollLink(provider,request,signal),
        (request,signal) => settings.cancelLink(provider,request,signal), lifetime.signal, provider);
    } catch (failure) {
      if (!lifetime.signal.aborted) oauthError = failure instanceof Error ? failure.message : String(failure);
    }
    finally { if (!lifetime.signal.aborted) oauthPending=null; }
  }
  let username = $state('');
  let password = $state('');
  async function linkDirectory(event: SubmitEvent) {
    event.preventDefault();
    const submitted = password;
    password = '';
    if (await settings.call('linkLdap',{username,password:submitted})) username = '';
  }
  async function send(event: SubmitEvent) {
    event.preventDefault();
    if (await settings.call('sendEmail', {email, allowLogin})) verifying = true;
  }
  async function verify(event: SubmitEvent) {
    event.preventDefault();
    const submittedCode = code; code = '';
    if (await settings.call('verifyEmail', {email, code:submittedCode, allowLogin})) { clearVerification(); verifying = false; email = ''; }
  }
</script>


<section aria-labelledby="login-methods-title">
  <h3 id="login-methods-title">Login methods</h3>
  {#if model.pending && !model.value}<p role="status">Loading login methods…</p>{/if}
  {#if model.value}
    <ul>
      {#each model.value.credentials as credential (credential.id)}
        <li>
          <Avatar src={credential.pictureUrl} name={credential.name} size={28} />
          <div class="identity"><strong>{credential.name}</strong><span>{credential.service}</span></div>
          <label><input type="checkbox" checked={credential.login} disabled={model.pending || credential.login && loginCount < 2}
            onchange={event => { const allowLogin = event.currentTarget.checked; event.currentTarget.checked = credential.login; void settings.call('allowLogin',{id:credential.id,allowLogin}); }} /> Allow login</label>
          {#if removing === credential.id}
            <Button variant="danger" disabled={model.pending} onclick={async () => { if (await settings.call('unlink',{id:credential.id})) removing = ''; }}>Confirm removal</Button>
            <Button variant="secondary" disabled={model.pending} onclick={() => removing = ''}>Cancel</Button>
          {:else}
            <Button variant="secondary" disabled={model.pending || credential.login && loginCount < 2} onclick={() => removing = credential.id}>Remove</Button>
          {/if}
        </li>
      {/each}
    </ul>
    {#each signInProviders as provider}
      {#if model.value[provider.key + 'Enabled' as 'githubEnabled' | 'googleEnabled' | 'oidcEnabled' | 'samlEnabled']}<Button variant="secondary" disabled={model.pending || !!oauthPending} onclick={() => oauth(provider.key)}>Link {provider.label} account</Button>{/if}
    {/each}
    {#if model.value.ldapEnabled}
      <form onsubmit={linkDirectory}>
        <h3>Link a directory account</h3>
        <label for="link-directory-name">Directory username</label>
        <TextInput id="link-directory-name" bind:value={username} autocomplete="username" required disabled={model.pending} />
        <label for="link-directory-password">Directory password</label>
        <TextInput id="link-directory-password" type="password" bind:value={password} autocomplete="current-password" required disabled={model.pending} />
        <Button type="submit" disabled={model.pending || !username.trim() || !password}>Link directory account</Button>
      </form>
    {/if}
    {#if oauthPending}<p role="status">Waiting for {signInProviders.find(provider => provider.key === oauthPending)?.label} authorization…</p>{/if}
    {#if oauthError}<p role="alert">{oauthError}</p>{/if}
    <p class="hint">Keep at least one login method so you can sign in again.</p>
    <h3>Email addresses</h3>
    <ul>
      {#each model.value.emails as item (item.email)}
        <li><span class="identity"><span>{item.email}</span><small>{item.verified ? 'Verified' : 'Unverified'}</small></span>
          {#if item.primary}<span>Primary</span>{:else if item.verified}<Button variant="secondary" disabled={model.pending} onclick={() => settings.call('primary',{email:item.email})}>Make primary</Button>{/if}
        </li>
      {:else}<li>No email addresses linked.</li>{/each}
    </ul>
    {#if model.value.emailEnabled}
      {#if verifying}
        <form onsubmit={verify}>
          <label for="verification-code">Verification code for {email}</label>
          <TextInput id="verification-code" bind:value={code} autocomplete="one-time-code" required disabled={model.pending} />
          <p>{allowLogin ? 'This email can be used to sign in.' : 'This email will be linked without allowing sign-in.'}</p>
          <div class="actions"><Button type="submit" disabled={model.pending || !code.trim()}>Verify email</Button><Button variant="secondary" disabled={model.pending} onclick={() => { clearVerification(); verifying = false; code = ''; }}>Cancel</Button></div>
        </form>
      {:else}
        <form onsubmit={send}>
          <label for="account-email">Add an email address</label>
          <TextInput id="account-email" type="email" bind:value={email} required disabled={model.pending} />
          <label><input type="checkbox" bind:checked={allowLogin} disabled={model.pending} /> Allow this email to log in</label>
          <Button type="submit" disabled={model.pending || !email.trim()}>Send verification code</Button>
        </form>
      {/if}
    {/if}
  {/if}
  {#if model.error}<div role="alert">{model.error} <Button variant="secondary" disabled={model.pending} onclick={() => settings.call()}>Reload settings</Button></div>{/if}
  {#if model.notice}<p role="status">{model.notice}</p>{/if}
</section>
<section aria-labelledby="account-sessions-title">
  <h3 id="account-sessions-title">Sessions</h3>
  <Button variant="secondary" disabled={!ready || logoutPending} onclick={logoutOtherSessions}>
    {logoutPending ? 'Logging out other sessions…' : 'Log out all other sessions'}
  </Button>
  {#if logoutError}<p role="alert">{logoutError}</p>{/if}
  {#if logoutNotice}<p role="status">{logoutNotice}</p>{/if}
</section>
<style>
  section { margin-top: 1.5rem; }
  h3 { font-size: var(--ss-text-small); margin: 1rem 0 .5rem; }
  ul { list-style: none; padding: 0; margin: 0; }
  li { display: flex; align-items: center; gap: .75rem; padding: .5rem 0; border-bottom: 1px solid var(--ss-control-border); flex-wrap: wrap; }
  .identity { flex: 1; min-width: 8rem; overflow-wrap: anywhere; display: grid; }
  .identity span, small, .hint { color: var(--ss-muted); font-size: var(--ss-text-small); }
  form { display: grid; gap: .5rem; max-width: 28rem; margin-top: 1rem; }
  .actions { display: flex; gap: .5rem; }
  [role=alert] { color: var(--ss-danger); margin-top: .75rem; }
</style>
