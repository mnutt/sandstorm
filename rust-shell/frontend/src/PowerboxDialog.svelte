<script lang="ts">
  import { frameUrl } from './lib/frame-url';
  import { FailureCode } from './generated/shell';
  import { ApplicationError, applicationErrorMessage } from './lib/results';
  import PowerboxCandidates from './PowerboxCandidates.svelte';
  import NestedPowerbox from './PowerboxDialog.svelte';
  import { record, powerboxRequest, rpcId } from './lib/protocol';
  import { authorizePopup, signInProviders, PopupBlocked, AuthorizationCanceled } from './lib/oauth';
  import { onMount } from 'svelte';
  import PowerboxModal from './PowerboxModal.svelte';
  import Button from './components/ui/Button.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  import NativeSelect from './components/ui/NativeSelect.svelte';
  import Avatar from './components/ui/Avatar.svelte';
  import GrainIcon from './components/ui/GrainIcon.svelte';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import type { PowerboxRequest } from './lib/protocol';
  import type { PowerboxActions, PowerboxCandidate, PowerboxState, PowerboxSelection } from './lib/powerbox-native';
  let { request, actions, parent, finish, legacy, onCommitPending }: {request:PowerboxRequest; actions:PowerboxActions; parent?:string;
    finish:(result:Record<string,unknown>)=>void; legacy?:()=>void; onCommitPending?:(pending:boolean)=>void} = $props();

  type Provider = Extract<PowerboxState, {status:'provider'}>;
  type Step =
    | {kind:'loading' | 'choosing'}
    | {kind:'configure'; candidate:PowerboxCandidate}
    | {kind:'opening'; title:string}
    | {kind:'provider'; provider:Provider}
    | {kind:'failed'; message:string};
  let step = $state.raw<Step>({kind:'loading'});
  const selected = $derived(step.kind === 'configure' ? step.candidate : undefined);
  const provider = $derived(step.kind === 'provider' ? step.provider : undefined);
  let validationError = $state('');
  let sharingPending = $state(false);
  let initial = $state.raw<Extract<PowerboxState,{status:'choices'}>>();
  let interruptedShare = false;
  let loaded = $state(false);
  let providerFrame = $state<HTMLIFrameElement>();
  type NestedOwner = {request:PowerboxRequest; source:Window; origin:string; commitPending:boolean};
  let nested = $state.raw<NestedOwner>();
  let waiting = $state(false);
  let waitError = $state('');
  let delivery: Extract<PowerboxState,{status:'complete'}> | undefined;
  function providerMessage(event:MessageEvent) {
    if (!provider || event.origin !== provider.origin || event.source !== providerFrame?.contentWindow) return;
    const data=record(event.data);
    const call=record(data?.powerboxRequest);
    if (!call || !rpcId(call.rpcId)) return;
    const request=powerboxRequest(call);
    if (!request || nested || completed || delivery) {
      providerFrame?.contentWindow?.postMessage({rpcId:call.rpcId,error:'Invalid or concurrent connection request.'},provider.origin);
      return;
    }
    nested = {request, source:event.source as Window, origin:event.origin, commitPending:false};
  }
  function finishNested(owner:NestedOwner,result:Record<string,unknown>) {
    if (nested !== owner) return;
    nested = undefined;
    if (providerFrame?.isConnected && providerFrame.contentWindow === owner.source) {
      owner.source.postMessage(result,owner.origin);
    }
  }
  function closeNested() {
    const owner = nested;
    if (owner) finishNested(owner,owner.commitPending
      ? {rpcId:owner.request.rpcId,error:'Could not confirm whether access was shared. Check who has access before trying again.'}
      : {rpcId:owner.request.rpcId,canceled:true});
  }
  function providerLoaded() {
    if (loaded && nested) {
      interruptedShare ||= nested.commitPending;
      nested = undefined;
      setSharingPending(interruptedShare);
    }
    loaded = true;
  }
  let invoice = $state({sender:'',returnAddress:'',settingsUrl:''});
  let role = $state('all');
  let url = $state('');
  let email = $state('');
  let code = $state('');
  let verifyingEmail = $state(false);

  function selectChoice(item:PowerboxCandidate) {
    validationError = '';
    step = {kind:'configure', candidate:item};
    role = item.roles?.[0]?.key || 'all';
    url = '';
    if (item.hostedObject && !item.uiView) void connect({mode:'hosted'});
  }
  const lifetime = new AbortController();
  let alive = true;
  let completed = false;
  let pollTimer: ReturnType<typeof setTimeout>;
  let expires: ReturnType<typeof setTimeout>;
  const id = Array.from(crypto.getRandomValues(new Uint8Array(32)), byte => byte.toString(16).padStart(2,'0')).join('');
  function setSharingPending(pending:boolean) {
    sharingPending = pending || interruptedShare;
    onCommitPending?.(sharingPending);
  }

  async function begin() {
    step = {kind:'loading'};
    try {
      const result = await actions.call(id, {type:'begin', query:request.query ?? [], parent});
      if (!alive || completed) return;
      if (result.status !== 'choices') throw new Error('Invalid connection options.');
      initial = result;
      step = {kind:'choosing'};
    } catch (failure) {
      if (alive) {
        validationError = '';
        step = {kind:'failed', message:applicationErrorMessage(failure, 'Could not load the connection request. Cancel and try again.')};
      }
    }
  }
  async function refresh(message:string, cancellation = actions.call(id, {type:'cancel'})) {
    // The server binds candidate keys and their revisions to a single request.
    step = {kind:'loading'};
    initial = undefined;
    validationError = message;
    await cancellation.catch(() => {});
    if (alive && !completed) await begin();
  }
  function dismiss() {
    done(sharingPending
      ? {error:'Could not confirm whether access was shared. Check who has access before trying again.'}
      : {canceled:true});
  }
  function done(result:Record<string,unknown>) {
    if (completed || !alive) return;
    completed = true;
    closeNested();
    interruptedShare = false;
    setSharingPending(false);
    finish({rpcId:request.rpcId,...result});
  }

  function accept(result:PowerboxState, candidate:PowerboxCandidate) {
    if (!alive || completed) return;
    switch (result.status) {
      case 'complete':
        if (!result.token) throw new Error('Invalid connection result.');
        done({token:result.token, descriptor:result.descriptor});
        break;
      case 'provider':
        step = {kind:'provider', provider:{...result, url:frameUrl(result.url, result.origin).href}};
        void waitForProvider();
        break;
      case 'email':
        email = result.address;
        verifyingEmail = true;
        step = {kind:'configure', candidate};
        break;
      default:
        throw new Error('Unexpected selection response.');
    }
  }
  async function waitForProvider() {
    if (!alive || completed || waiting || !provider) return;
    waiting = true;
    waitError = '';
    try {
      if (!delivery) {
        const started = performance.now();
        const result = await actions.call(id, {type:'poll'});
        if (!alive || completed) return;
        if (result.status === 'waiting') {
          // Native poll waits at the server. Older bridges can reply immediately.
          pollTimer = setTimeout(waitForProvider, Math.max(0, 1000 - (performance.now() - started)));
          return;
        }
        if (result.status !== 'complete' || !result.token ||
            (result.descriptor !== undefined && typeof result.descriptor !== 'string')) {
          throw new Error('Invalid provider result.');
        }
        delivery = result;
      }
      await actions.call(id, {type:'acknowledge', token:delivery.token});
      done({token:delivery.token,descriptor:delivery.descriptor});
    } catch (failure) {
      if (alive && !completed) waitError = applicationErrorMessage(failure,
          delivery ? 'Could not confirm receipt of the provider result.' : 'Could not check the provider result.');
    } finally {
      waiting = false;
    }
  }
  onMount(() => {
    void begin();
    expires = setTimeout(dismiss,300000);
    return () => {
      closeNested();
      alive = false; lifetime.abort(); code = '';
      clearTimeout(pollTimer); clearTimeout(expires);
      void actions.call(id, {type:'cancel'}).catch(() => {});
    };
  });

  async function authorize() {
    const candidate = selected;
    if (!candidate?.oauthProvider || candidate.disabledReason) return;
    const {key, oauthProvider} = candidate;
    step = {kind:'loading'};
    validationError = '';
    let cancellation: Promise<PowerboxState> | undefined;
    try {
      const result = await authorizePopup(async () => {
        const result = await actions.call(id, {type:'select', key, selection:{mode:'oauthStart'}});
        if (result.status !== 'oauth') throw new Error('Could not start authorization.');
        return result;
      }, async () => {
        const result = await actions.call(id, {type:'select', key, selection:{mode:'oauthFinish'}});
        return result.status === 'waiting' ? null : result;
      }, () => cancellation = actions.call(id, {type:'cancel'}), lifetime.signal, oauthProvider);
      accept(result, candidate);
    } catch (failure) {
      if (!alive || completed) return;
      if (failure instanceof PopupBlocked) {
        validationError = failure.message;
        step = {kind:'configure', candidate};
      } else if (failure instanceof AuthorizationCanceled) {
        await refresh(failure.message, cancellation);
      } else {
        step = {kind:'failed', message:applicationErrorMessage(failure, 'Could not complete authorization. Cancel and try again.')};
      }
    }
  }

  async function connect(selection:PowerboxSelection) {
    const candidate = selected;
    if (!candidate || candidate.disabledReason) return;
    step = selection.mode === 'hosted' ? {kind:'opening', title:candidate.title} : {kind:'loading'};
    validationError = '';
    code = '';
    if (selection.mode === 'identity') setSharingPending(true);
    try {
      accept(await actions.call(id, {type:'select', key:candidate.key, selection}), candidate);
    } catch (failure) {
      if (!alive || completed) return;
      if (failure instanceof ApplicationError && (
        failure.code === FailureCode.INVALID_INPUT || failure.code === FailureCode.PERMISSION_DENIED || failure.code === FailureCode.NOT_FOUND
      )) {
        setSharingPending(false);
        if (candidate.uiView || candidate.hostedObject) {
          await refresh(failure.message);
        } else {
          validationError = failure.message;
          step = {kind:'configure', candidate};
        }
      } else {
        step = {kind:'failed', message:applicationErrorMessage(failure, 'Could not confirm the connection. Cancel and check the current status before trying again.')};
      }
    }
  }
</script>

<svelte:window onmessage={providerMessage} />

<div class="powerbox" class:loading-options={step.kind === 'loading'}>
  {#if validationError}<p role="alert">{validationError}</p>{/if}
  {#if initial}
    {#key initial}
      <PowerboxCandidates {initial} active={step.kind === 'choosing'} {selectChoice}
        more={(search,page) => actions.call(id, {type:'more',search,page})} />
    {/key}
  {/if}
  {#if step.kind === 'failed'}
    <p role="alert">{step.message}</p>
  {:else if step.kind === 'provider' || step.kind === 'opening'}
    {#if waitError}
      <p role="alert">{waitError}</p>
      <Button variant="secondary" onclick={waitForProvider}>Retry connection result</Button>
    {/if}
    <p class="provider-title">Choose what to share from <strong>{step.kind === 'opening' ? step.title : step.provider.title}</strong>.</p>
    <div class="provider">
      {#if provider}
        <iframe bind:this={providerFrame} title={'Choose from ' + provider.title} src={provider.url} referrerpolicy="no-referrer" onload={providerLoaded}></iframe>
      {/if}
      {#if !loaded}<div class="loading"><LoadingStatus label="Loading provider…" /></div>{/if}
    </div>
  {:else if step.kind === 'loading'}<LoadingStatus label="Loading connection options…" />
  {:else if selected}
    <div class="selected">{#if selected.identity}<Avatar src={selected.iconSrc || ''} name={selected.title} size={32} />{:else}<GrainIcon src={selected.iconSrc || ''} />{/if}<strong>{selected.title}</strong></div>
    {#if selected.uiView || selected.identity}
      <label>Permissions<NativeSelect aria-label="Connection permissions" bind:value={role}>
        {#each selected.roles || [] as item}<option value={item.key}>{item.title}</option>{/each}
        {#if !selected.identity}<option value="all">All my permissions</option>{/if}
      </NativeSelect></label>
      <p class="hint">{selected.identity ? "This person will receive access to this grain, and the app will receive their identity." : "This app will receive access to the selected grain."} You can only grant permissions you have.</p>
    {/if}
    {#if selected.disabledReason}<p role="status">{selected.disabledReason}</p>{/if}
    {#if selected.emailInput}
      {#if verifyingEmail}<label>Verification code for {email}<TextInput bind:value={code} autocomplete="one-time-code" /></label>
      {:else}<label>Email address<TextInput type="email" bind:value={email} /></label>{/if}
      <p class="hint">Verify an email address to share it with this app. This does not enable email login.</p>
    {/if}
    {#if selected.paymentAcceptor}
      <form onsubmit={event => {event.preventDefault(); void connect({mode:'acceptPayments', ...invoice});}}>
        <label>Invoice sender name<TextInput required bind:value={invoice.sender} /></label>
        <label>Invoice return address<TextInput type="email" required bind:value={invoice.returnAddress} /></label>
        <label>Invoice settings URL (optional)<TextInput type="url" bind:value={invoice.settingsUrl} /></label>
        <Button type="submit">Allow app to accept payments</Button>
      </form>
    {/if}
    {#if selected.urlInput}<label>URL<TextInput type="url" bind:value={url} placeholder="https://example.com/" /></label>{/if}
    {#if !selected.paymentAcceptor && !selected.identity && !selected.uiView && !selected.hostedObject}<p class="hint">Allow this app to use {selected.title}?</p>{/if}
    <div class="actions">
      {#if selected.identity}<Button onclick={() => connect({mode:'identity',role})}>Share with person</Button>{/if}
      {#if selected.uiView}<Button onclick={() => connect({mode:'view',role})}>Connect grain</Button>{/if}
      {#if selected.hostedObject}<Button onclick={() => connect({mode:'hosted'})}>Choose from app</Button>{/if}
      {#if selected.oauthProvider}<Button disabled={!!selected.disabledReason} onclick={authorize}>Authorize {signInProviders.find(provider => provider.key === selected?.oauthProvider)?.label}</Button>{/if}
      {#if selected.emailInput}<Button disabled={!!selected.disabledReason || (verifyingEmail ? !code.trim() : !email.includes('@'))} onclick={() => connect(verifyingEmail ? {mode:'verifyEmail',code} : {mode:'sendEmail',email})}>{verifyingEmail ? 'Verify and connect' : 'Send verification code'}</Button>{/if}
      {#if !selected.paymentAcceptor && !selected.identity && !selected.uiView && !selected.hostedObject && !selected.emailInput && !selected.oauthProvider}<Button disabled={(selected.urlInput && !url.trim())} onclick={() => connect(selected?.urlInput ? {mode:'url',url} : {mode:'direct'})}>Allow connection</Button>{/if}
      <Button variant="secondary" disabled={verifyingEmail} onclick={() => { step = {kind:'choosing'}; url = ''; validationError = ''; }}>Back</Button>
    </div>
  {:else if step.kind === 'choosing' && initial?.legacy}
    {#if legacy}
      <p class="hint">Choose a saved payment card or add a new one in the main shell.</p>
      <div class="footer">
        <Button variant="secondary" onclick={() => { completed = true; legacy?.(); }}>Choose payment card in main shell</Button>
      </div>
    {:else}
      <p class="hint">Payment cards are unavailable inside another app’s picker.</p>
    {/if}
  {/if}
</div>
{#if nested && provider}
  {@const owner = nested}
  {#key owner}
    <PowerboxModal title={provider.title} dismiss={() => { closeNested(); setSharingPending(false); }}>
      <NestedPowerbox request={owner.request} {actions} parent={id}
        onCommitPending={pending => { if (nested === owner) { owner.commitPending = pending; setSharingPending(pending); } }}
        finish={result => finishNested(owner,result)} />
    </PowerboxModal>
  {/key}
{/if}

<style>
  .powerbox {
    place-self: stretch;
    display: flex;
    flex-direction: column;
    gap: var(--ss-space-3);
  }
  .loading-options { align-items: center; justify-content: center; }
  p { margin: 0; }
  form { display: grid; gap: var(--ss-space-3); }
  label { display: grid; gap: var(--ss-space-1); font-size: var(--ss-text-small); font-weight: 600; }
  .hint { color: var(--ss-muted); font-size: var(--ss-text-small); }
  .selected, .actions, .footer { display: flex; align-items: center; gap: var(--ss-space-2); flex-wrap: wrap; }
  .footer { justify-content: flex-end; }
  .provider { position: relative; flex: 1 0 8rem; }
  iframe { color-scheme: light dark; background: Canvas; width: 100%; height: 100%; border: 1px solid var(--ss-border); }
  .loading { position: absolute; inset: 0; display: grid; place-items: center; background: var(--ss-surface); }
  [role=alert] { color: var(--ss-danger); overflow-wrap: anywhere; }
</style>
