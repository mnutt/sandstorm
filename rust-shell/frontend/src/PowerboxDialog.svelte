<script lang="ts">
  import { frameUrl } from './lib/frame-url';
  import { FailureCode } from './generated/shell';
  import { ApplicationError, applicationErrorMessage } from './lib/results';
  import NestedPowerbox from './PowerboxDialog.svelte';
  import { record, powerboxRequest, rpcId } from './lib/protocol';
  import { authorizePopup, signInProviders } from './lib/oauth';
  import { onMount } from 'svelte';
  import Modal from './components/ui/Modal.svelte';
  import Button from './components/ui/Button.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  import NativeSelect from './components/ui/NativeSelect.svelte';
  import Avatar from './components/ui/Avatar.svelte';
  import GrainIcon from './components/ui/GrainIcon.svelte';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import type { PowerboxRequest } from './lib/protocol';
  import type { PowerboxActions, PowerboxCandidate, PowerboxState } from './lib/powerbox-native';
  let { request, actions, title, finish, legacy, onCommitPending }: {request:PowerboxRequest; actions:PowerboxActions; title:string;
    finish:(result:Record<string,unknown>)=>void; legacy?:()=>void; onCommitPending?:(pending:boolean)=>void} = $props();
  let open = $state(true);
  let busy = $state(true);
  let error = $state('');
  let validationError = $state('');
  let sharingPending = $state(false);
  let initial = $state.raw<Extract<PowerboxState,{status:'choices'}>>();
  const seenChoices = new Set<string>();
  let preferredChoices = $state<PowerboxCandidate[]>([]);
  let otherChoices = $state<PowerboxCandidate[]>([]);
  let interruptedShare = false;
  let selected = $state<PowerboxCandidate>();
  let provider = $state<Extract<PowerboxState,{status:'provider'}>>();
  let loaded = $state(false);
  let providerFrame = $state<HTMLIFrameElement>();
  type NestedOwner = {request:PowerboxRequest; source:Window; origin:string; commitPending:boolean};
  let nested = $state.raw<NestedOwner>();
  let waiting = $state(false);
  let waitError = $state('');
  let delivery: Extract<PowerboxState,{status:'complete'}> | undefined;
  const nestedActions: PowerboxActions = {
    async call(request,operation,input={}) {
      const result = await actions.call(id,'select',{mode:'nested',nestedRequest:request,nestedOperation:operation,nestedInput:input});
      if (result.status !== 'nested') throw new Error('Invalid provider response.');
      return result.view;
    },
  };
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
  let search = $state('');
  let pasting = $state(false);
  let webkey = $state('');
  let invoice = $state({sender:'',returnAddress:'',settingsUrl:''});
  let role = $state('all');
  let url = $state('');
  let email = $state('');
  let code = $state('');
  let verifyingEmail = $state(false);
  let limited = $state(false);
  let hasMore = $state(false);
  let paging = $state(false);
  let pageError = $state('');
  let query = $state('');
  let nextPage = $state(1);
  let list = $state<HTMLUListElement>();
  let nearEnd = $state(false);
  const visibleChoices = $derived([...preferredChoices, ...otherChoices]);
  const debouncing = $derived(search.trim() !== query);
  const searching = $derived(debouncing || paging || (hasMore && !pageError && visibleChoices.length < 2));

  function selectChoice(item:PowerboxCandidate) {
    selected = item;
    role = item.roles?.[0]?.key || 'all';
    url = '';
  }
  function selectSoleMatch(event:KeyboardEvent) {
    if (event.key !== 'Enter' || event.isComposing || event.repeat) return;
    event.preventDefault();
    if (!searching && !hasMore && !limited && visibleChoices.length === 1) selectChoice(visibleChoices[0]);
  }
  function focusSearch(node:HTMLElement) {
    node.querySelector('input')?.focus({preventScroll:true});
  }
  function watchEnd(node:HTMLElement) {
    const observer = new IntersectionObserver(([entry]) => {
      nearEnd = entry.isIntersecting;
    }, {root:node.parentElement, rootMargin:'0px 0px 96px'});
    observer.observe(node);
    return {destroy() { observer.disconnect(); nearEnd = false; }};
  }
  $effect(() => {
    const value = search.trim();
    if (value === query) return;
    const timer = setTimeout(() => {
      query = value;
      resetChoices();
    }, value ? 180 : 0);
    return () => clearTimeout(timer);
  });
  $effect(() => {
    if (list && !debouncing && !paging && hasMore && !pageError && (nearEnd || visibleChoices.length < 2)) {
      void moreChoices(query, nextPage);
    }
  });
  let hasLegacy = $state(false);
  const lifetime = new AbortController();
  let alive = true;
  let completed = false;
  let pollTimer: ReturnType<typeof setTimeout>;
  let expires: ReturnType<typeof setTimeout>;
  const id = Array.from(crypto.getRandomValues(new Uint8Array(32)), byte => byte.toString(16).padStart(2,'0')).join('');
  const returnFocus = document.activeElement instanceof HTMLElement ? document.activeElement : undefined;
  function setSharingPending(pending:boolean) {
    sharingPending = pending || interruptedShare;
    onCommitPending?.(sharingPending);
  }
  function selectionFailed(failure:unknown) {
    if (!alive || completed) return;
    if (failure instanceof ApplicationError && (
      failure.code === FailureCode.INVALID_INPUT || failure.code === FailureCode.PERMISSION_DENIED || failure.code === FailureCode.NOT_FOUND
    )) {
      setSharingPending(false);
      validationError = failure.message;
    } else {
      error = applicationErrorMessage(failure, 'Could not confirm the connection. Cancel and check the current status before trying again.');
    }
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
  $effect(() => { if (!open) dismiss(); });
  async function accept(result:PowerboxState) {
    if (!alive) return;
    if (result.status === 'complete') {
      if (typeof result.token !== 'string' ||
        (result.descriptor !== undefined && (typeof result.descriptor !== 'string'))) throw new Error('Invalid Powerbox result.');
      done({token:result.token,descriptor:result.descriptor});
    } else if (result.status === 'provider') {
      try {
        provider = {...result, url:frameUrl(result.url, result.origin).href};
      } catch (error) {
        void actions.call(id, 'cancel').catch(() => {});
        throw error;
      }
      void waitForProvider();
    } else if (result.status === 'email') {
      email = result.address; verifyingEmail = true;
    } else if (result.status === 'choices') {
      initial = result;
      resetChoices();
      limited = result.limited;
      hasLegacy = result.legacy;
    }
  }
  function resetChoices() {
    if (!initial) return;
    nextPage = 1;
    pageError = '';
    seenChoices.clear();
    preferredChoices = [];
    otherChoices = [];
    if (list) list.scrollTop = 0;
    // The initial response also covers older servers with no paging support.
    const words = query.toLowerCase().split(/\s+/);
    addChoices({...initial, candidates:initial.candidates.filter(item => {
      const label = [item.title, item.appTitle, item.detail].join(' ').toLowerCase();
      return words.every(word => label.includes(word));
    })});
  }
  function addChoices(page:Extract<PowerboxState,{status:'choices'}>) {
    for (const item of page.candidates) {
      if (seenChoices.has(item.key)) continue;
      seenChoices.add(item.key);
      (item.preferred ? preferredChoices : otherChoices).push(item);
    }
    hasMore = page.hasMore;
  }
  async function moreChoices(search:string, index:number) {
    if (paging || !hasMore) return;
    paging = true;
    try {
      const page = await actions.call(id,'more',{search,page:index});
      if (!alive || completed || search !== query || index !== nextPage) return;
      if (page.status !== 'choices') throw new Error('Invalid connection options.');
      nextPage++;
      addChoices(page);
    } catch (failure) {
      if (alive && !completed && search === query && index === nextPage) pageError = applicationErrorMessage(failure,'Could not load more options. Reopen the request to try again.');
    } finally {
      paging = false;
    }
  }
  async function waitForProvider() {
    if (!alive || completed || waiting || !provider) return;
    waiting = true;
    waitError = '';
    try {
      if (!delivery) {
        const started = performance.now();
        const result = await actions.call(id,'poll');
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
      await actions.call(id,'acknowledge',{token:delivery.token});
      done({token:delivery.token,descriptor:delivery.descriptor});
    } catch (failure) {
      if (alive && !completed) waitError = applicationErrorMessage(failure,
          delivery ? 'Could not confirm receipt of the provider result.' : 'Could not check the provider result.');
    } finally {
      waiting = false;
    }
  }
  onMount(() => {
    void (async () => {
      try { await accept(await actions.call(id,'begin',{query:request.query || []})); }
      catch (e) { if (alive) error = applicationErrorMessage(e, 'Could not load the connection request. Cancel and try again.'); }
      finally { if (alive) busy = false; }
    })();
    expires = setTimeout(dismiss,300000);
    return () => {
      closeNested();
      alive = false; lifetime.abort(); webkey = ''; code = '';
      clearTimeout(pollTimer); clearTimeout(expires);
      void actions.call(id,'cancel').catch(() => {});
    };
  });
  async function paste(event: SubmitEvent) {
    event.preventDefault();
    if (busy || error || !webkey.trim()) return;
    validationError = '';
    const link = webkey.trim();
    webkey = '';
    busy = true;
    try { await accept(await actions.call(id,'select',{mode:'webkey',url:link})); }
    catch (e) { selectionFailed(e); }
    finally { if (alive) busy = false; }
  }
  async function authorize() {
    if (!selected?.oauthProvider || busy || selected.disabledReason) return;
    const key = selected.key;
    const provider = selected.oauthProvider;
    busy=true;
    try {
      const result = await authorizePopup(async () => {
        const result = await actions.call(id,'select',{key,mode:'oauthStart'});
        if (result.status !== 'oauth') throw new Error('Could not start authorization.');
        return result;
      }, async () => {
        const result = await actions.call(id,'select',{key,mode:'oauthFinish'});
        return result.status === 'waiting' ? null : result;
      }, () => actions.call(id,'cancel'), lifetime.signal, provider);
      await accept(result);
    } catch (failure) { if (alive) error=applicationErrorMessage(failure, 'Could not complete authorization. Cancel and try again.'); }
    finally { if (alive) busy=false; }
  }
  async function connect(mode = selected?.urlInput ? 'url' : 'ref') {
    if (!selected || busy || error || selected.disabledReason) return;
    busy = true;
    validationError = '';
    if (mode === 'identity') setSharingPending(true);
    const submittedCode = code; code = '';
    const submittedUrl = url; url = '';
    try { await accept(await actions.call(id,'select',{key:selected.key,mode,role,url:submittedUrl,email,code:submittedCode,...(selected.paymentAcceptor ? invoice : {})})); }
    catch (e) { selectionFailed(e); }
    finally { if (alive) busy = false; }
  }
</script>

<svelte:window onmessage={providerMessage} />

<Modal bind:open title="Connect an app" description={title + ' is requesting access.'} {returnFocus} wide>
  <div class="powerbox">
    {#if error || validationError}<p role="alert">{error || validationError}</p>{/if}
    {#if provider}
      {#if waitError}
        <p role="alert">{waitError}</p>
        <Button variant="secondary" onclick={waitForProvider}>Retry connection result</Button>
      {/if}
      <p class="provider-title">Choose what to share from <strong>{provider.title}</strong>.</p>
      <div class="provider">
        <iframe bind:this={providerFrame} title={'Choose from ' + provider.title} src={provider.url} referrerpolicy="no-referrer" onload={providerLoaded}></iframe>
        {#if !loaded}<div class="loading"><LoadingStatus label="Loading provider…" /></div>{/if}
      </div>
    {:else if busy}<LoadingStatus label="Loading connection options…" />
    {:else if pasting}
      <form onsubmit={paste}>
        <label>API capability link<TextInput type="url" bind:value={webkey} autocomplete="off" spellcheck={false} placeholder="https://api.example.com/#token" disabled={!!error} /></label>
        <p class="hint">Paste an API capability link from this Sandstorm server. This gives the requesting app access through that link.</p>
        <div class="actions"><Button type="submit" disabled={!!error || !webkey.trim()}>Connect using link</Button><Button variant="secondary" disabled={!!error} onclick={() => { pasting = false; webkey = ''; validationError = ''; }}>Back</Button></div>
      </form>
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
        <form onsubmit={event => {event.preventDefault(); void connect('acceptPayments');}}>
          <label>Invoice sender name<TextInput required bind:value={invoice.sender} /></label>
          <label>Invoice return address<TextInput type="email" required bind:value={invoice.returnAddress} /></label>
          <label>Invoice settings URL (optional)<TextInput type="url" bind:value={invoice.settingsUrl} /></label>
          <Button type="submit" disabled={!!error}>Allow app to accept payments</Button>
        </form>
      {/if}
      {#if selected.urlInput}<label>URL<TextInput type="url" bind:value={url} placeholder="https://example.com/" /></label>{/if}
      {#if !selected.paymentAcceptor && !selected.identity && !selected.uiView && !selected.hostedObject}<p class="hint">Allow this app to use {selected.title}?</p>{/if}
      <div class="actions">
        {#if selected.identity}<Button disabled={!!error} onclick={() => connect('identity')}>Share with person</Button>{/if}
        {#if selected.uiView}<Button disabled={!!error} onclick={() => connect('view')}>Connect grain</Button>{/if}
        {#if selected.hostedObject}<Button disabled={!!error} onclick={() => connect('hosted')}>Choose from app</Button>{/if}
        {#if selected.oauthProvider}<Button disabled={!!error || !!selected.disabledReason} onclick={authorize}>Authorize {signInProviders.find(provider => provider.key === selected?.oauthProvider)?.label}</Button>{/if}
        {#if selected.emailInput}<Button disabled={!!error || !!selected.disabledReason || (verifyingEmail ? !code.trim() : !email.includes('@'))} onclick={() => connect(verifyingEmail ? 'verifyEmail' : 'sendEmail')}>{verifyingEmail ? 'Verify and connect' : 'Send verification code'}</Button>{/if}
        {#if !selected.paymentAcceptor && !selected.identity && !selected.uiView && !selected.hostedObject && !selected.emailInput && !selected.oauthProvider}<Button disabled={!!error || (selected.urlInput && !url.trim())} onclick={() => connect()}>Allow connection</Button>{/if}
        <Button variant="secondary" disabled={!!error || verifyingEmail} onclick={() => { selected = undefined; validationError = ''; }}>Back</Button>
      </div>
    {:else if !error}
      <div use:focusSearch>
        <TextInput aria-label="Search connection options" bind:value={search} maxlength={256}
          onkeydown={selectSoleMatch} placeholder="Search apps and capabilities" />
      </div>
      <!-- Size the scroll area from the unfiltered choices. Keep the previous
           rows in place during debounce, but prevent stale selections. -->
      <ul class="candidates" bind:this={list} aria-busy={searching} inert={debouncing}
        style:--rows={initial?.hasMore ? 6 : Math.max(1, initial?.candidates.length ?? 0)}>
        {#each visibleChoices as item (item.key)}
          <li><button class="candidate" onclick={() => selectChoice(item)}>
            {#if item.identity}<Avatar src={item.iconSrc || ''} name={item.title} size={32} />{:else}<GrainIcon src={item.iconSrc || ''} />{/if}<span><strong>{item.title}</strong>{#if item.detail}<small>{item.detail}</small>{/if}</span>
          </button></li>
        {:else}
          {#if !hasMore && !pageError && !limited && (!hasLegacy || query)}<li class="empty">No matching options.</li>{/if}
        {/each}
        {#if hasMore && !pageError}<li class="sentinel" aria-hidden="true" use:watchEnd></li>{/if}
        {#if pageError}<li role="alert">{pageError}</li>
        {:else if searching && !debouncing}<li><LoadingStatus label={query ? 'Searching options…' : 'Loading more options…'} /></li>{/if}
      </ul>
      <div><Button variant="secondary" onclick={() => { pasting = true; }}>Paste capability link</Button></div>
      {#if limited}<p class="hint">Showing the first 64 options.</p>{/if}
      {#if hasLegacy}<p class="hint">Choose a saved payment card or add a new one in the main shell.</p>{/if}
    {/if}
    <div class="footer">
      {#if legacy && hasLegacy && !busy && !provider && !error}<Button variant="secondary" onclick={() => { completed = true; legacy?.(); }}>Choose payment card in main shell</Button>{/if}
      <Button variant="secondary" onclick={dismiss}>{sharingPending ? 'Close request' : 'Cancel request'}</Button>
    </div>
  </div>
</Modal>
{#if nested && provider}
  {@const owner = nested}
  {#key owner}<NestedPowerbox request={owner.request} actions={nestedActions} title={provider.title}
    onCommitPending={pending => { if (nested === owner) { owner.commitPending = pending; setSharingPending(pending); } }}
    finish={result => finishNested(owner,result)} />{/key}
{/if}

<style>
  .powerbox { display: grid; gap: var(--ss-space-3); }
  p { margin: 0; }
  form { display: grid; gap: var(--ss-space-3); }
  label { display: grid; gap: var(--ss-space-1); font-size: var(--ss-text-small); font-weight: 600; }
  .hint, small, .empty { color: var(--ss-muted); font-size: var(--ss-text-small); }
  .candidates { list-style: none; padding: 0; margin: 0; height: min(45dvh, 24rem, calc(var(--rows) * 4rem)); overflow: auto; scrollbar-gutter: stable; }
  .sentinel { height: 1px; }
  li + li:not(.sentinel) { border-top: 1px solid var(--ss-border); }
  .candidate { display: flex; align-items: center; gap: var(--ss-space-3); width: 100%; border: 0; padding: var(--ss-space-3); text-align: left; background: transparent; color: var(--ss-text); cursor: pointer; font: inherit; }
  .candidate:hover { background: var(--ss-canvas); }
  .candidate:focus-visible { outline: 2px solid var(--ss-focus); outline-offset: -2px; }
  .candidate span { min-width: 0; }
  .candidate strong, small { display: block; overflow-wrap: anywhere; }
  .selected, .actions, .footer { display: flex; align-items: center; gap: var(--ss-space-2); flex-wrap: wrap; }
  .footer { justify-content: flex-end; padding-top: var(--ss-space-3); border-top: 1px solid var(--ss-border); }
  .provider { position: relative; height: 50dvh; }
  iframe { color-scheme: light dark; background: Canvas; width: 100%; height: 100%; border: 1px solid var(--ss-border); }
  .loading { position: absolute; inset: 0; display: grid; place-items: center; background: var(--ss-surface); }
  [role=alert] { color: var(--ss-danger); overflow-wrap: anywhere; }
</style>
