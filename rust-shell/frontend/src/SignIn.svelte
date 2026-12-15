<script lang="ts">
  import sandstormLogo from './sandstorm-logo.svg?no-inline';
  import { presentation } from './lib/shell-configuration';
  import { authorizePopup, providerRequest, signInProviders, type SignInProviderName } from './lib/oauth';
  import { refreshLoginFlow, nativeLogin, type LoginOptions } from './lib/native-auth';
  import { onMount } from 'svelte';
  import PolicyLinks from './components/configuration/PolicyLinks.svelte';
  import Panel from './components/ui/Panel.svelte';
  import Button from './components/ui/Button.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import { rememberRoute } from './lib/router';
  import { installedWindow } from './lib/pwa';

  let { grain = false }: { grain?: boolean } = $props();
  let options = $state<LoginOptions>();
  let pending = $state(false);
  let error = $state('');
  let email = $state('');
  let code = $state('');
  let sent = $state(false);
  let username = $state('');
  let password = $state('');
  const lifetime = new AbortController();
  function consumeEmailLink() {
    // Grain queries and fragments belong to the embedded app.
    if (grain) return;
    const link = new URLSearchParams(location.hash.slice(1));
    if (!link.has('email') || !link.has('code')) return;
    history.replaceState(history.state, '', location.pathname + location.search);
    email = link.get('email') || ''; code = link.get('code') || ''; sent = true;
  }
  onMount(() => {
    consumeEmailLink();
    void (async () => {
      try {
        options = await refreshLoginFlow(lifetime.signal);
      } catch (failure) { if (!lifetime.signal.aborted) error = String(failure); }
    })();
    return () => { lifetime.abort(); password = ''; code = ''; };
  });
  function standaloneAttempt() {
    if (grain) return null;
    const id = new URLSearchParams(location.search).get('standalone');
    return id && /^[0-9a-f]{64}$/.test(id) ? id : null;
  }
  function loginDestination() {
    const query = new URLSearchParams(location.search);
    if (!grain && query.get('setup') === '1') return {query:'?setup=1', path:'/setup'};
    const attempt = standaloneAttempt();
    if (attempt) {
      return {query:'?standalone='+attempt, path:'/_sandstorm/standalone/authorize?id='+attempt};
    }
    return {query:'', path:'/grains'};
  }
  function finishLogin() {
    if (grain) location.reload();
    else location.assign(loginDestination().path);
  }
  async function oauth(provider:SignInProviderName) {
    if (pending) return;
    pending = true;
    const call = (stage:'Start' | 'Finish' | 'Cancel', signal:AbortSignal, request?:string) => {
      const {operation,data} = providerRequest(provider,stage,request);
      return nativeLogin(operation,data,signal,stage === 'Cancel');
    };
    try {
      await authorizePopup(async signal => {
        await refreshLoginFlow(signal);
        return call('Start',signal);
      }, async (request,signal) => {
        const result = await call('Finish',signal,request);
        return result.pending ? null : result;
      }, (request,signal) => call('Cancel',signal,request), lifetime.signal, provider);
      finishLogin();
    } catch (failure) {
      if (!lifetime.signal.aborted) { error = String(failure); pending = false; }
    }
  }
  async function signIn(operation: string, data: Record<string,string>) {
    if (pending) return;
    pending = true; password = ''; code = '';
    try {
      const signal = AbortSignal.any([lifetime.signal,AbortSignal.timeout(25000)]);
      await refreshLoginFlow(signal);
      const attempt = standaloneAttempt();
      if (operation === 'sendEmail' && attempt) data.standalone = attempt;
      const result = await nativeLogin(operation,data,signal);
      if (result.signedIn) return finishLogin();
      if (result.sent) sent = true;
      error = '';
      pending = false;
    } catch (failure) {
      if (!lifetime.signal.aborted) { error = String(failure); pending = false; }
    }
  }
</script>
<svelte:window onhashchange={consumeEmailLink} />
<div class="login">
  {#if $presentation.splashUrl}
    <iframe src={$presentation.splashUrl} sandbox="" title="Server welcome page" referrerpolicy="no-referrer"></iframe>
  {/if}
  <div class="dialog">
<Panel aria-labelledby="sign-in-title">
  <div inert={pending} class:pending>
  <img class="login-logo" src={$presentation.logoUrl || sandstormLogo} alt={$presentation.logoUrl ? $presentation.serverTitle || 'Server logo' : ''} />
  <h2 id="sign-in-title">Sign in to {$presentation.serverTitle || 'Sandstorm'}</h2>
  {#if grain}<p>Sign in to open this grain.</p>{/if}
  {#if !options && !error}<LoadingStatus label="Loading sign-in methods…" />{/if}
  <div class="methods">
  {#each signInProviders as provider}
    {#if options?.[provider.key]}<Button disabled={pending} onclick={() => oauth(provider.key)}>{provider.key==='saml' && $presentation.whitelabelCustomLoginProviderName ? 'Sign in '+$presentation.whitelabelCustomLoginProviderName : 'Sign in with '+provider.label}</Button>{/if}
  {/each}
  {#if options?.dev}
    <h3>Development accounts</h3>
    <div class="dev-accounts">{#each ['Alice','Bob','Carol','Dave'] as name}<Button variant="secondary" disabled={pending} onclick={() => signIn('dev',{name})}>{name}{name === 'Alice' ? ' (admin)' : ''}</Button>{/each}</div>
  {/if}
  {#if options?.email}
    <form onsubmit={event => {event.preventDefault(); void signIn(sent ? 'email' : 'sendEmail',sent ? {email,code} : {email});}}>
      <h3>Email</h3>
      <label for="sign-in-email">Email address</label><TextInput id="sign-in-email" type="email" bind:value={email} required disabled={pending || sent} autocomplete="email" />
      {#if sent && installedWindow()}<p>Copy the code from your email and enter it here. The email link may open in a different browser.</p>{/if}
      {#if sent}<label for="sign-in-code">One-time code</label><TextInput id="sign-in-code" bind:value={code} required autocomplete="one-time-code" disabled={pending} />{/if}
      <div class="email-actions"><Button type="submit" disabled={pending}>{sent ? 'Sign in' : 'Send sign-in code'}</Button>{#if sent}<Button variant="secondary" disabled={pending} onclick={() => {sent=false;code='';}}>Change email</Button>{/if}</div>
    </form>
  {/if}
  {#if options?.ldap}
    <form onsubmit={event => {event.preventDefault(); void signIn('ldap',{username,password});}}>
      <h3>Directory account</h3>
      <label for="directory-username">Username</label><TextInput id="directory-username" bind:value={username} required autocomplete="username" disabled={pending} />
      <label for="directory-password">Password</label><TextInput id="directory-password" type="password" bind:value={password} required autocomplete="current-password" disabled={pending} />
      <Button type="submit" disabled={pending}>{$presentation.whitelabelCustomLoginProviderName ? 'Sign in '+$presentation.whitelabelCustomLoginProviderName : 'Sign in with directory account'}</Button>
    </form>
  {/if}
  {#if error}<p role="alert">{error}</p>{/if}
  {#if options?.hasMainShell}<p><a onclick={grain ? rememberRoute : undefined} href={'/auth/start'+loginDestination().query}>Use main shell sign-in</a> to reuse an existing session.</p>{/if}
  </div>
  <nav aria-label="Sign-in help">
    {#if $presentation.status==='ready' && !$presentation.whitelabelHideTroubleshooting}<a href="https://docs.sandstorm.org/en/latest/administering/faq/" target="_blank" rel="noreferrer">Troubleshooting</a>{/if}
    {#if $presentation.status==='ready' && !$presentation.whiteLabelHideAbout}<a href="https://sandstorm.io/" target="_blank" rel="noreferrer">About Sandstorm</a>{/if}
    <PolicyLinks />
  </nav>
  </div>
  {#if pending}
    <div class="progress"><LoadingStatus spinnerOnly label="Signing in…" /></div>
  {/if}
</Panel>
  </div>
</div>
<style>
  .login {
    position: relative;
    flex: 1;
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    place-items: center;
    padding: clamp(1rem, 4vw, 3rem) 1rem;
  }
  iframe { position: absolute; inset: 0; width: 100%; height: 100%; border: 0; }
  .dialog { position: relative; width: min(26rem, 100%); min-width: 0; overflow-wrap: anywhere; }
  .dialog :global(section) {
    padding: clamp(1.25rem, 5vw, 2rem);
    border-radius: .5rem;
    box-shadow: var(--ss-shadow-panel);
  }
  .pending { visibility: hidden; }
  .progress { position: absolute; inset: 0; display: grid; place-items: center; }
  .login-logo { display: block; max-width: 100%; max-height: 4rem; margin: 0 auto 1rem; }
  h2 { text-align: center; font-size: var(--ss-text-title); margin: 0 0 1.5rem; }
  h3 { font-size: var(--ss-text-small); margin: .5rem 0 0; text-align: center; }
  .methods, .dev-accounts, .email-actions, form { display: grid; gap: .625rem; grid-template-columns: minmax(0, 1fr); }
  .dialog .methods :global(button.button) { width: 100%; min-height: 2.625rem; }
  form + form { border-top: 1px solid var(--ss-border); padding-top: .75rem; }
  .methods p { text-align: center; margin: .5rem 0 0; }
  nav { display: flex; justify-content: center; gap: .5rem 1rem; flex-wrap: wrap; margin-top: 1.5rem; font-size: var(--ss-text-small); }
  nav :global(a) { color: var(--ss-brand-hover); }
  [role=alert] { color: var(--ss-danger); }
</style>
