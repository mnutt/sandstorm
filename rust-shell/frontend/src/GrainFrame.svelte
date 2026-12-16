<script lang="ts">
  import GrainToolbar from './GrainToolbar.svelte';
  import type { SharingActions } from './lib/sharing';
  import { applicationErrorMessage } from './lib/results';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import { portal } from './lib/portal';
  import GrainIcon from './components/ui/GrainIcon.svelte';
  import ShellIcon from './components/ui/ShellIcon.svelte';
  import Modal from './components/ui/Modal.svelte';
  import Button from './components/ui/Button.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  import { appPath } from './lib/router';
  import type { listScheduledTasks } from './lib/grain-management';
  import type { ViewOffers } from './lib/view-offers';
  import { getContext, onMount, untrack } from 'svelte';
  import { PowerboxChooser } from './lib/powerbox';
  import type { PowerboxActions } from './lib/powerbox-native';
  import { powerboxRequest, rpcId, type PowerboxRequest } from './lib/protocol';
  import { record, GrainTitleSubscriptions } from './lib/protocol';
  import type { ActiveGrain } from './lib/shell';
  let { grain, active, trash, unread, suspended = false, activityReady = true, acknowledgeActivity, toolbarTarget, viewOffers, openOffer, canManage = true, sharingActions, powerboxActions, renderTemplate, pathChanged, rename, restart, onFrameReload, prepareBackup, scheduledTasks }: { grain: ActiveGrain; active: boolean; trash?: () => Promise<void>; suspended?:boolean; unread?:boolean; activityReady?:boolean; acknowledgeActivity?:()=>Promise<void>; toolbarTarget: HTMLElement; canManage?:boolean; viewOffers?:ViewOffers; openOffer?:(path:string,mainHref:string)=>string|void; restart?: () => Promise<void>; onFrameReload?: () => void; prepareBackup?: () => Promise<string>; scheduledTasks?: (after:string) => ReturnType<typeof listScheduledTasks>; sharingActions?: SharingActions; powerboxActions?: PowerboxActions; renderTemplate: (input: unknown, document: AbortSignal) => Promise<string>; pathChanged: (path: string) => void; rename: (title: string) => Promise<void> } = $props();
  let visible = $state(document.visibilityState === 'visible');
  let offerLink = $state('');
  let offerFailed = $state(false);
  let capabilityLink = $state('');
  let copyStatus = $state('');
  async function copyCapability(link: string) {
    try {
      await navigator.clipboard.writeText(link);
      if (link === capabilityLink) copyStatus = 'Link copied.';
    } catch {
      if (link === capabilityLink) copyStatus = 'Select the link and copy it manually.';
    }
  }
  $effect(() => {
    if (!active || suspended || !viewOffers) capabilityLink = '';
  });
  $effect(() => {
    const watcher = viewOffers;
    offerLink = '';
    offerFailed = false;
    if (suspended || !watcher || !active || !visible || !openOffer) return;
    return watcher.follow(path => {
      if (active && watcher === viewOffers && document.visibilityState === 'visible') {
        offerLink = openOffer?.(path, grain.mainHref) || '';
      }
    }, failed => { offerFailed = failed; }, link => {
      if (active && watcher === viewOffers && document.visibilityState === 'visible') {
        copyStatus = '';
        capabilityLink = link;
      }
    });
  });
  let frame = $state<HTMLIFrameElement>();
  let restarting = $state(false);
  let restartError = $state('');
  let reloadDocument = $state.raw<{url: string; restarted: boolean} | null>(null);
  let reloadState = $state<'idle' | 'loading' | 'timed-out'>('idle');
  function reloadFrame(restarted: boolean) {
    retireDocument();
    cancelPowerbox();
    onFrameReload?.();
    const url = new URL(grain.url);
    url.searchParams.set('path', path);
    frameLoaded = false;
    showFrame = false;
    reloadState = 'loading';
    // A new iframe distinguishes this load from late events for the previous document.
    reloadDocument = {url: url.href, restarted};
  }
  async function restartApp() {
    if (!restart || restarting) return;
    restarting = true;
    restartError = '';
    try {
      await restart();
      if (frame?.isConnected) reloadFrame(true);
    } catch (error) {
      restartError = applicationErrorMessage(error, 'Could not confirm restart. Check the app before trying again.');
    } finally {
      restarting = false;
    }
  }

  // Only the foreground frame controls the browser title. Keep an explicit
  // empty title distinct from a document that hasn't sent setTitle.
  const activeFrameTitle = getContext<((title: string) => () => void) | undefined>('activeFrameTitle');
  let frameTitle = $state<string>();
  $effect(() => {
    if (active && frameTitle !== undefined) return activeFrameTitle?.(frameTitle);
  });
  const frameUrl = $derived(reloadDocument?.url ?? grain.url);
  let frameLoaded = $state(false);
  let focused = $state(document.hasFocus());
  const shouldAcknowledge = $derived(activityReady && active && visible && focused && frameLoaded && unread !== false);
  $effect(() => {
    if (shouldAcknowledge) untrack(() => {
      // The marker stays unread on failure. A later foreground transition can retry.
      void acknowledgeActivity?.().catch(() => {});
    });
  });
  let slow = $state(false);
  let showFrame = $state(false);
  const loading = $derived(reloadState === 'loading' || (!reloadDocument && !grain.ready && !frameLoaded));
  $effect(() => {
    frameUrl;
    frameLoaded = false;
    showFrame = false;
  });
  $effect(() => {
    slow = false;
    if (!loading) return;
    const attempt = reloadDocument;
    const timer = setTimeout(() => {
      if (!attempt) slow = true;
      else if (attempt === reloadDocument) reloadState = 'timed-out';
    }, 15000);
    return () => clearTimeout(timer);
  });
  let path = $state(untrack(() => grain.path));
  let toolbar = $state<ReturnType<typeof GrainToolbar>>();
  // The RPC outlives the pop-down. Share only in-flight work, never a consumed download URL.
  let pendingBackup: Promise<string> | undefined;
  function prepareOnce() {
    return pendingBackup ??= prepareBackup!().finally(() => { pendingBackup = undefined; });
  }

  const titles = new GrainTitleSubscriptions(untrack(() => grain.ownerTitle),
    result => frame?.contentWindow?.postMessage(result, grain.origin));
  $effect(() => titles.update(grain.ownerTitle));
  let editing = $state(false);
  $effect(() => { if (!active || suspended) editing = false; });
  let draftTitle = $state('');
  let renaming = $state(false);
  let renameError = $state('');
  async function saveTitle(event: SubmitEvent) {
    event.preventDefault();
    if (renaming || !draftTitle.trim()) return;
    renaming = true;
    renameError = '';
    try { await rename(draftTitle.trim()); editing = false; }
    catch (error) { renameError = error instanceof Error ? error.message : 'Could not confirm rename. Check the current title before trying again.'; }
    finally { renaming = false; }
  }
  type PendingRequest = {
    request: PowerboxRequest;
    source: Window;
    origin: string;
    commitPending: boolean;
    chooser?: PowerboxChooser;
  };
  let pending = $state.raw<PendingRequest>();
  let choosing = $state(false);
  function finishPowerbox(owner: PendingRequest, result: Record<string, unknown>) {
    if (pending !== owner) return;
    pending = undefined;
    choosing = false;
    owner.source.postMessage(result, owner.origin);
  }
  async function loadPowerbox(owner: PendingRequest) {
    try {
      return (await import('./PowerboxDialog.svelte')).default;
    } catch {
      finishPowerbox(owner, { rpcId: owner.request.rpcId, error: 'Could not load the Powerbox dialog.' });
    }
  }
  function cancelPowerbox(documentChanged = false) {
    const owner = pending;
    if (!owner) return;
    // A navigation inside the iframe keeps its WindowProxy. Once the new
    // document has loaded, even a cancellation belongs to the old document.
    if (documentChanged) { pending = undefined; choosing = false; }
    if (owner.chooser) owner.chooser.cancel();
    else finishPowerbox(owner, owner.commitPending
      ? {rpcId:owner.request.rpcId, error:'Could not confirm whether access was shared. Check who has access before trying again.'}
      : {rpcId:owner.request.rpcId, canceled:true});
  }
  function startLegacy(owner: PendingRequest, open = false) {
    if (pending !== owner) return;
    owner.chooser = new PowerboxChooser(new URL(grain.mainHref).origin, new URL(grain.url).searchParams.get('sessionid') || '',
      result => finishPowerbox(owner, result), value => { if (pending === owner) choosing = value; });
    owner.chooser.request(owner.request);
    if (open) owner.chooser.open();
  }
  const reconnectError = 'Sandstorm is reconnecting. Please try again.';
  function requestPowerbox(value: unknown, source: Window, origin: string) {
    const data = record(value);
    if (!data || !rpcId(data.rpcId)) return;
    const reply = (result: Record<string, unknown>) => source.postMessage({rpcId:data.rpcId,...result}, origin);
    if (suspended) { reply({error:reconnectError}); return; }
    if (!canManage) { reply({error:'Powerbox requests are unavailable in shared-link views.'}); return; }
    if (!active) { reply({canceled:true}); return; }
    if (pending) { reply({error:'A Powerbox request is already open.'}); return; }
    const request = powerboxRequest(value);
    if (!request) { reply({error:'Invalid Powerbox request.'}); return; }
    const owner = {request, source, origin, commitPending:false};
    pending = owner;
    if (!powerboxActions) startLegacy(owner);
  }
  $effect(() => { if (!active || suspended) cancelPowerbox(); });
  let documentLifetime = new AbortController();
  function retireDocument() {
    capabilityLink = '';
    documentLifetime.abort();
    documentLifetime = new AbortController();
    titles.clear();
    frameTitle = undefined;
  }
  onMount(() => () => { retireDocument(); cancelPowerbox(); });
  function message(event: MessageEvent) {
    if (active && !suspended) pending?.chooser?.message(event);
    if (event.origin !== grain.origin || event.source !== frame?.contentWindow) return;
    const data = record(event.data);
    if (!data) return;
    if (typeof data.setTitle === 'string') frameTitle = data.setTitle.slice(0, 160);
    if (typeof data.setPath === 'string') {
      const next = appPath(data.setPath || '/');
      if (next) { path = next; pathChanged(path); }
    }
    if (data.getGrainTitle) titles.request(data.rpcId, data.getGrainTitle, data.subscribe);
    if (data.powerboxRequest) requestPowerbox(data.powerboxRequest, event.source as Window, event.origin);
    const template = record(data.renderTemplate);
    if (template && typeof template.rpcId === 'string') {
      const source = event.source as Window;
      const rpcId = template.rpcId;
      const origin = grain.origin;
      const lifetime = documentLifetime.signal;
      const reply = (result: {uri: string} | {error: string}) => {
        if (!lifetime.aborted && source === frame?.contentWindow) {
          source.postMessage({ rpcId, ...result }, origin);
        }
      };
      if (suspended) reply({error:reconnectError});
      else renderTemplate(template, lifetime).then(uri => reply({uri}), error => reply({error: String(error)}));
    }
    if (suspended) return;
    if (data.startSharing) toolbar?.showSharing('share', data.startSharing);
    if (data.showConnectionGraph) toolbar?.showSharing('access');
  }
</script>

<svelte:document onvisibilitychange={() => { visible = document.visibilityState === 'visible'; }} />
<svelte:window onmessage={message} onfocus={() => { focused = true; }} onblur={() => { focused = document.hasFocus(); }} />
<section class="grain-view" aria-label="Open grain" inert={suspended} hidden={!active}>
  <div class="toolbar" use:portal={toolbarTarget} hidden={!active}>
    <div class="grain-title">
      <span class="grain-icon"><GrainIcon src={grain.iconSrc} /></span>
      <div class="title-text"><h2 title={frameTitle || grain.title}>{frameTitle || grain.title}</h2>
        {#if frameTitle}<p>{grain.title}</p>{/if}
      </div>
      {#if canManage && !suspended}<div class="rename-action">
  <Modal bind:open={editing} title="Rename grain" triggerLabel="Rename grain" triggerVariant="chrome"
    description="For a shared grain, this changes only your copy’s name." busy={renaming}
    onTrigger={() => { draftTitle = grain.title; renameError = ''; }}>
    {#snippet triggerContent()}<ShellIcon name="pencil" />{/snippet}
    <form onsubmit={saveTitle}>
      <label for="rename-grain-title">Grain title</label>
      <TextInput id="rename-grain-title" bind:value={draftTitle} required disabled={renaming} />
      <div class="dialog-actions">
      <Button type="submit" disabled={renaming || !draftTitle.trim()}>{renaming ? 'Saving title…' : 'Save title'}</Button>
      <Button variant="secondary" type="button" disabled={renaming} onclick={() => { editing = false; renameError = ''; }}>Cancel rename</Button>
      </div>
    </form>
    {#if renameError}<p role="alert">{renameError}</p>{/if}
  </Modal>
      </div>{/if}
    </div>
    {#if active && canManage && !suspended}
      <GrainToolbar bind:this={toolbar} {grain} {trash} {scheduledTasks} {sharingActions}
        prepareBackup={prepareBackup && prepareOnce}
        restart={restart && restartApp} restartDisabled={restarting || reloadState === 'loading'} />
    {/if}
  </div>
  {#if pending && !choosing && powerboxActions}
    {@const owner = pending}
    {#await loadPowerbox(owner)}
      <LoadingStatus label="Loading Powerbox…" />
    {:then PowerboxDialog}
      {#if PowerboxDialog}
        <PowerboxDialog request={owner.request} actions={powerboxActions} title={grain.title}
          finish={result => finishPowerbox(owner, result)}
          onCommitPending={value => { owner.commitPending = value; }}
          legacy={() => startLegacy(owner, true)} />
      {/if}
    {/await}
  {/if}
  {#if choosing}<div role="status"><p>This app wants you to choose a capability.</p>
    <Button onclick={() => pending?.chooser?.open()}>Choose in Sandstorm</Button>
    <Button onclick={() => cancelPowerbox()}>Cancel request</Button></div>{/if}
  {#if capabilityLink}
    <Modal bind:open={() => !!capabilityLink, open => { if (!open) capabilityLink = ''; }}
      title="Capability link" description={grain.title + ' offered a capability. Anyone with this link can use it. Paste it only into an app you trust.'}>
      <label>API capability link
        <TextInput readonly value={capabilityLink} autocomplete="off" spellcheck={false} onclick={event => event.currentTarget.select()} />
      </label>
      <p role="status">{copyStatus}</p>
      <div class="dialog-actions">
        <Button onclick={() => copyCapability(capabilityLink)}>Copy link</Button>
        <Button variant="secondary" onclick={() => capabilityLink = ''}>Dismiss</Button>
      </div>
    </Modal>
  {/if}
  {#if offerFailed}
    <div role="alert">Could not receive the Powerbox offer.
      <Button variant="secondary" onclick={() => viewOffers?.reconnect()}>Reconnect Powerbox offers</Button>
    </div>
  {/if}
  {#if offerLink}
    <p><a href={offerLink} target="_blank" rel="noopener noreferrer">Open offered grain in Sandstorm</a></p>
  {/if}
  {#if restartError}<p role="alert">{restartError}</p>{/if}
  <div class="frame-stage">
    {#key reloadDocument}
      <iframe bind:this={frame} title={grain.title} src={frameUrl} referrerpolicy="no-referrer" aria-busy={loading} onload={event => {
        if (event.currentTarget === frame) {
          if (frameLoaded) retireDocument();
          cancelPowerbox(true);
          frameLoaded = true;
          reloadState = 'idle';
        }
      }}></iframe>
    {/key}
    {#if reloadState === 'timed-out'}
      <div class="frame-loading">
        <p role="status">{reloadDocument?.restarted ? 'The app restarted, but its page hasn’t finished loading.' : 'The app page hasn’t finished loading.'}</p>
        <Button variant="secondary" onclick={() => reloadFrame(reloadDocument?.restarted ?? false)}>Retry reload</Button>
        <Button variant="secondary" onclick={() => { showFrame = true; reloadState = 'idle'; }}>Show app</Button>
      </div>
    {:else if loading && !showFrame}
      <div class="frame-loading">
        <LoadingStatus label={slow ? 'Still loading this app…' : 'Loading app…'} detail={slow ? 'You can retry loading the page or show what has loaded so far.' : grain.title} />
        {#if slow}
          <Button variant="secondary" onclick={() => reloadFrame(false)}>Retry reload</Button>
          <Button variant="secondary" onclick={() => { showFrame = true; }}>Show app</Button>
        {/if}
      </div>
    {/if}
  </div>
</section>

<style>
  .frame-stage { position: relative; display: flex; flex: 1; min-height: 0; }
  .frame-loading { position: absolute; inset: 0; display: flex; flex-direction: column; align-items: center; justify-content: center; padding: var(--ss-space-5); background: var(--ss-surface); }

  .grain-view {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  .grain-title {
    display: flex;
    align-items: center;
    gap: var(--ss-space-2);
    min-width: 0;
  }

  .grain-icon { display: flex; flex: none; }
  @media (width < 600px) {
    .grain-icon { display: none; }
  }

  .grain-title p {
    margin: 0;
    color: var(--ss-chrome-muted);
    font-size: .75rem;
  }

  h2 {
    margin: 0;
    font-size: .875rem;
    line-height: 1.3;
  }

  p {
    overflow-wrap: anywhere;
  }

  [role=alert] {
    color: var(--ss-danger);
  }

  .toolbar {
    container: grain-bar / inline-size;
    display: flex;
    align-items: center;
    gap: var(--ss-space-3);
    width: 100%;
    min-width: 0;
    color: var(--ss-chrome-text);
  }
  .toolbar[hidden], .grain-view[hidden] { display: none; }
  h2, .grain-title p { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .title-text { min-width: 0; }
  @container grain-bar (width < 16rem) {
    .grain-title { gap: var(--ss-space-1); }
  }
  .rename-action { flex: none; opacity: 0; }
  .grain-title:hover .rename-action, .grain-title:focus-within .rename-action { opacity: 1; }
  @media (hover: none) { .rename-action { opacity: 1; } }

  .dialog-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--ss-space-3);
    justify-content: flex-end;
    margin-top: var(--ss-space-3);
  }

  form {
    display: grid;
    gap: var(--ss-space-3);
  }

  iframe {
    color-scheme: light dark;
    width: 100%;
    flex: 1;
    min-height: 0;
    border: 0;
    border-radius: 0;
    background: Canvas;
  }
</style>
