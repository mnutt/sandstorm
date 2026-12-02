<script lang="ts">
  import { applicationErrorMessage } from './lib/results';
  import GrainBackup from './components/GrainBackup.svelte';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import { portal } from './lib/portal';
  import GrainIcon from './components/ui/GrainIcon.svelte';
  import ShellIcon from './components/ui/ShellIcon.svelte';
  import Modal from './components/ui/Modal.svelte';
  import Button from './components/ui/Button.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  import { appPath, grainLogRoute } from './lib/router';
  import type { ViewOffers } from './lib/view-offers';
  import { onMount, untrack } from 'svelte';
  import { PowerboxChooser } from './lib/powerbox';
  import PowerboxDialog from './PowerboxDialog.svelte';
  import type { PowerboxActions } from './lib/powerbox-native';
  import { powerboxRequest, rpcId, type PowerboxRequest } from './lib/protocol';
  import SharingDialog from './SharingDialog.svelte';
  import { sharingRequest, type SharingRequest, type SharingActions } from './lib/sharing';
  import { record, GrainTitleSubscriptions } from './lib/protocol';
  import type { ActiveGrain } from './lib/shell';
  let { grain, active, toolbarTarget, viewOffers, openOffer, canManage = true, sharingActions, powerboxActions, renderTemplate, pathChanged, rename, restart, onFrameReload, prepareBackup }: { grain: ActiveGrain; active: boolean; toolbarTarget: HTMLElement; canManage?:boolean; viewOffers?:ViewOffers; openOffer?:(path:string,mainHref:string)=>string|void; restart?: () => Promise<void>; onFrameReload?: () => void; prepareBackup?: () => Promise<string>; sharingActions?: SharingActions; powerboxActions?: PowerboxActions; renderTemplate: (input: unknown) => Promise<string>; pathChanged: (path: string) => void; rename: (title: string) => Promise<void> } = $props();
  let visible = $state(document.visibilityState === 'visible');
  let offerLink = $state('');
  let offerFailed = $state(false);
  $effect(() => {
    const watcher = viewOffers;
    offerLink = '';
    offerFailed = false;
    if (!watcher || !active || !visible || !openOffer) return;
    return watcher.follow(path => {
      if (active && watcher === viewOffers && document.visibilityState === 'visible') {
        offerLink = openOffer?.(path, grain.mainHref) || '';
      }
    }, failed => { offerFailed = failed; });
  });
  let frame = $state<HTMLIFrameElement>();
  let restarting = $state(false);
  let restartError = $state('');
  let reloadDocument = $state.raw<{url: string; restarted: boolean} | null>(null);
  let reloadState = $state<'idle' | 'loading' | 'timed-out'>('idle');
  function reloadFrame(restarted: boolean) {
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

  let frameTitle = $state('');
  const frameUrl = $derived(reloadDocument?.url ?? grain.url);
  let frameLoaded = $state(false);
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
  let sharing = $state<SharingRequest>();
  function showSharing(mode: 'share' | 'access', value: unknown = {}) {
    if (active && canManage && sharingActions && !sharing) sharing = sharingRequest(mode, value);
  }
  $effect(() => { if (!active) sharing = undefined; });
  const titles = new GrainTitleSubscriptions(untrack(() => grain.ownerTitle),
    result => frame?.contentWindow?.postMessage(result, grain.origin));
  $effect(() => titles.update(grain.ownerTitle));
  let editing = $state(false);
  $effect(() => { if (!active) editing = false; });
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
  let nativeRequest = $state<PowerboxRequest>();
  function finishPowerbox(result: Record<string, unknown>) {
    nativeRequest = undefined;
    frame?.contentWindow?.postMessage(result, grain.origin);
  }
  function requestPowerbox(value: unknown) {
    const data = record(value);
    if (!data || !rpcId(data.rpcId)) return;
    if (nativeRequest || choosing) { frame?.contentWindow?.postMessage({rpcId:data.rpcId,error:'A Powerbox request is already open.'}, grain.origin); return; }
    const request = powerboxRequest(value);
    if (!request) { frame?.contentWindow?.postMessage({rpcId:data.rpcId,error:'Invalid Powerbox request.'},grain.origin); return; }
    if (!active) { frame?.contentWindow?.postMessage({rpcId:request.rpcId,canceled:true},grain.origin); return; }
    if (powerboxActions) nativeRequest = request;
    else chooser?.request(value);
  }
  $effect(() => { if (!active && nativeRequest) finishPowerbox({rpcId:nativeRequest.rpcId,canceled:true}); });
  let choosing = $state(false);
  let chooser: PowerboxChooser;
  onMount(() => {
    chooser = new PowerboxChooser(new URL(grain.mainHref).origin, new URL(grain.url).searchParams.get('sessionid') || '',
      result => frame?.contentWindow?.postMessage(result, grain.origin), value => { choosing = value; });
    return () => { titles.clear(); chooser.cancel(); };
  });
  function message(event: MessageEvent) {
    chooser?.message(event);
    if (event.origin !== grain.origin || event.source !== frame?.contentWindow) return;
    const data = record(event.data);
    if (!data) return;
    if (typeof data.setTitle === 'string') frameTitle = data.setTitle.slice(0, 160);
    if (typeof data.setPath === 'string') {
      const next = appPath(data.setPath || '/');
      if (next) { path = next; pathChanged(path); }
    }
    if (data.getGrainTitle) titles.request(data.rpcId, data.getGrainTitle, data.subscribe);
    if (data.powerboxRequest && canManage) requestPowerbox(data.powerboxRequest);
    const template = record(data.renderTemplate);
    if (template && typeof template.rpcId === 'string') {
      const source = event.source as Window;
      const rpcId = template.rpcId;
      const origin = grain.origin;
      renderTemplate(template).then(uri => source.postMessage({ rpcId, uri }, origin),
        error => source.postMessage({ rpcId, error: String(error) }, origin));
    }
    if (data.startSharing && canManage) showSharing('share', data.startSharing);
    if (data.showConnectionGraph && canManage) showSharing('access');
  }
</script>

<svelte:document onvisibilitychange={() => { visible = document.visibilityState === 'visible'; }} />
<svelte:window onmessage={message} />
<section class="grain-view" aria-label="Open grain" hidden={!active}>
  <div class="toolbar" use:portal={toolbarTarget} hidden={!active}>
    <div class="grain-title">
      <GrainIcon src={grain.iconSrc} />
      <div class="title-text"><h2 title={frameTitle || grain.title}>{frameTitle || grain.title}</h2>
        {#if frameTitle}<p>{grain.title}</p>{/if}
      </div>
      {#if canManage}<div class="rename-action">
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
    {#if canManage}<div class="grain-actions">
      {#if grain.owned}
        <a class="debug-log" href={grainLogRoute(grain.grainId)} target="_blank" rel="noopener noreferrer"
          aria-label="Open debug log" title="Open debug log in a new tab"><ShellIcon name="terminal" toolbar /></a>
      {/if}
      {#if grain.owned && prepareBackup}<GrainBackup title={grain.title} warning={grain.backupWarning} prepare={prepareBackup} />{/if}
      {#if grain.owned && restart}
        <Button variant="chrome" aria-label="Restart app" title={restarting ? 'Restarting…' : 'Restart app'}
          disabled={restarting || reloadState === 'loading'} onclick={restartApp}><ShellIcon name="restart" toolbar /></Button>
      {/if}
      <Button variant="chrome" aria-label="Share" title="Share" onclick={() => { showSharing('share'); }}><ShellIcon name="share" toolbar /></Button>
      <Button variant="chrome" aria-label="Who has access" title="Who has access" onclick={() => { showSharing('access'); }}><ShellIcon name="users" toolbar /></Button>
    </div>{/if}
  </div>
  {#if sharing && sharingActions}<SharingDialog request={sharing} actions={sharingActions} title={grain.title} onclose={() => { sharing = undefined; }} />{/if}
  {#if nativeRequest && powerboxActions}<PowerboxDialog request={nativeRequest} actions={powerboxActions} title={grain.title} finish={finishPowerbox}
    legacy={() => { const request = nativeRequest; nativeRequest = undefined; chooser.request(request); chooser.open(); }} />{/if}
  {#if choosing}<div role="status"><p>This app wants you to choose a capability.</p>
    <Button onclick={() => chooser.open()}>Choose in Sandstorm</Button>
    <Button onclick={() => chooser.cancel()}>Cancel request</Button></div>{/if}
  {#if offerFailed}
    <div role="alert">Could not open the offered grain.
      <Button variant="secondary" onclick={() => viewOffers?.reconnect()}>Reconnect grain links</Button>
    </div>
  {/if}
  {#if offerLink}
    <p><a href={offerLink} target="_blank" rel="noopener noreferrer">Open offered grain in Sandstorm</a></p>
  {/if}
  {#if restartError}<p role="alert">{restartError}</p>{/if}
  <div class="frame-stage">
    {#key reloadDocument}
      <iframe bind:this={frame} title={grain.title} src={frameUrl} referrerpolicy="no-referrer" aria-busy={loading} onload={event => {
        if (event.currentTarget === frame) { frameLoaded = true; reloadState = 'idle'; }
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
    max-width: calc(100% - 6rem);
  }

  .grain-title p {
    margin: 0;
    color: var(--ss-chrome-muted);
    font-size: .75rem;
  }

  .grain-actions {
    display: flex;
    flex-wrap: nowrap;
    align-items: center;
    gap: var(--ss-space-1);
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
  .rename-action { flex: none; opacity: 0; }
  .grain-title:hover .rename-action, .grain-title:focus-within .rename-action { opacity: 1; }
  .debug-log { display: inline-grid; place-items: center; width: 2.125rem; height: 2.125rem;
    color: var(--ss-chrome-text); border-radius: var(--ss-radius-control); }
  .debug-log:hover { background: var(--ss-chrome-hover); }
  .grain-actions { margin-left: auto; flex: none; }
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
    width: 100%;
    flex: 1;
    min-height: 0;
    border: 0;
    border-radius: 0;
    background: var(--ss-surface);
  }
</style>
