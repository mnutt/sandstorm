<script lang="ts">
  import { checkResume, frameUrl, resumeLease } from './lib/frame-url';
  import Avatar from './components/ui/Avatar.svelte';
  import { onMount, untrack } from 'svelte';
  import { Conn } from 'capnp-es';
  import { SharedShell, type SharedShell$Client, type SharedSession$Client } from './generated/shell';
  import { pipelined, WebSocketTransport } from './lib/transport';
  import { ViewOffers } from './lib/view-offers';
  import { runOperation } from './lib/operations';
  import { ApplicationError, unwrap, applicationErrorMessage } from './lib/results';
  import type { ActiveGrain } from './lib/model';
  import { rememberRoute } from './lib/router';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import GrainFrame from './GrainFrame.svelte';
  import Panel from './components/ui/Panel.svelte';
  import Button from './components/ui/Button.svelte';
  let { saveLink, openOffer, unreadFor, accountChanged, standalone = false, webkey, path, active, toolbarTarget, accountKey, pathChanged, metadataChanged }:
    {saveLink?:()=>Promise<void>;unreadFor?:(id:string)=>boolean|undefined;openOffer:(path:string,mainHref:string)=>string|void;accountChanged?:(signedIn:boolean)=>void;standalone?:boolean;webkey:string;path:string;active:boolean;toolbarTarget:HTMLElement;accountKey:string|null;
      pathChanged:(path:string)=>void;metadataChanged:(title:string,iconSrc:string)=>void} = $props();
  let phase = $state<'loading'|'choice'|'opening'|'open'|'error'>('loading');
  let info = $state({title:'Shared grain',saved:false,canSave:false,signedIn:false,guestsAllowed:false,accountName:'',accountPictureUrl:''});
  let grain = $state<ActiveGrain|null>(null);
  let error = $state('');
  let connection: Conn | undefined;
  let socket: WebSocket | undefined;
  let client: SharedShell$Client | undefined;
  let viewOffers = $state.raw<ViewOffers>();
  let session: SharedSession$Client | undefined;
  let lifetime = new AbortController();
  let generation = 0;
  let selectedAccount = untrack(() => accountKey);
  $effect(() => {
    if (accountKey !== selectedAccount) {
      selectedAccount = accountKey;
      fail('The signed-in account changed. Reopen this sharing link to choose how to view it.');
    }
  });
  let frameRevision = $state(0);
  let initialDocument = true;
  $effect(() => {
    const destination = path;
    if (standalone) return;
    untrack(() => {
      if (!grain || grain.path === destination) return;
      const url = new URL(grain.url);
      url.searchParams.set('path',destination);
      grain = {...grain,path:destination,url:url.href,ready:false};
      // The app may have moved away from the iframe's original src using its own router.
      initialDocument = false;
      ++frameRevision;
    });
  });
  function appPathChanged(next: string) {
    if (grain) grain.path = next;
    pathChanged(next);
  }
  let resumeKey = '';
  let resumeGeneration = 0;
  let recoveryMs = 0;
  let retryDelay = 1000;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let retryUntil = 0;
  function clear(retain = false) {
    clearTimeout(retry);
    ++generation;
    lifetime.abort();
    lifetime = new AbortController();
    viewOffers?.close();
    viewOffers = undefined;
    if (!retain) { grain = null; resumeKey = ''; resumeGeneration = 0; retryUntil = 0; }
    const oldSession = session, oldConnection = connection, oldSocket = socket;
    session = undefined; client = undefined; connection = undefined; socket = undefined;
    const shutdown = () => {
      oldConnection?.shutdown();
      oldSocket?.close();
    };
    // Let the old connection deliver explicit close before tearing it down.
    if (!retain && oldSession && oldSocket?.readyState === WebSocket.OPEN) {
      void runOperation(Promise.resolve().then(() => oldSession.close().promise()), 'Close shared grain')
        .then(shutdown, shutdown);
    } else shutdown();
  }
  function fail(message: string) { clear(); error = message; phase = 'error'; }
  function disconnected() {
    if (!retryUntil) retryUntil = Date.now() + recoveryMs;
    if (!grain || !resumeKey || Date.now() >= retryUntil) {
      fail('Shared session ended or access was revoked. Reopen to check access again.');
      return;
    }
    clear(true);
    phase = 'loading';
    // The browser may go offline during backoff. Wake immediately on
    // connectivity changes and stop listening when this attempt is cleared.
    const retryNow = () => {
      clearTimeout(retry);
      const remaining = retryUntil - Date.now();
      if (remaining <= 0) return fail('Shared session expired. Reopen to check access again.');
      if (!navigator.onLine) {
        retry = setTimeout(retryNow, remaining);
        return;
      }
      void start();
    };
    window.addEventListener('online', retryNow, {signal:lifetime.signal});
    retry = setTimeout(retryNow, Math.min(retryDelay, retryUntil - Date.now()));
    retryDelay = Math.min(120_000, retryDelay * 2);
  }
  async function start() {
    clear(!!grain); phase = 'loading'; error = '';
    const current = generation;
    const url = new URL(standalone ? '/_sandstorm/viewer/rpc' : '/shared-rpc',location.href); url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const ws = socket = new WebSocket(url);
    const failed = () => { if (generation === current) disconnected(); };
    ws.onerror = ws.onclose = failed;
    try {
      await runOperation(new Promise<void>((resolve,reject) => {
        ws.onopen = () => resolve();
        ws.onerror = () => reject(new Error('Unable to connect to the shared viewer.'));
      }), 'Connect shared viewer', {signal:lifetime.signal});
      if (current !== generation) return;
      connection = new Conn(new WebSocketTransport(ws,failed));
      connection.onError = failed;
      client = pipelined(connection.bootstrap(SharedShell));
      if (grain) {
        // Revalidate the same anonymous or identified session, never make a new choice.
        phase = 'choice';
        await open(revealedIdentity);
        return;
      }
      const response = await runOperation(client.inspect(params => {params.webkey=webkey;}).promise(), 'Check sharing link', {signal:lifetime.signal});
      if (current !== generation) return;
      const result = unwrap(response.result);
      info = {title:result.title,saved:result.saved,canSave:result.canSave,signedIn:result.signedIn,guestsAllowed:result.guestsAllowed,accountName:result.accountName,accountPictureUrl:result.accountPictureUrl};
      accountChanged?.(info.signedIn);
      metadataChanged(info.title, '');
      phase = 'choice';
    } catch (err) {
      if (current !== generation) return;
      if (grain) disconnected();
      else fail(applicationErrorMessage(err, 'Could not load this sharing link. Reopen it to check access again.'));
    }
  }
  $effect(() => {
    if (!active || phase !== 'choice') return;
    if ((standalone || info.saved) && info.signedIn) void open(true);
    else if (!info.signedIn && info.guestsAllowed) void open(false);
  });
  function chooseIdentity() {
    clear();
    initialDocument = true;
    void start();
  }
  let saving = $state(false);
  let saveError = $state('');
  async function save() {
    if (!saveLink || saving || !revealedIdentity) return;
    saving = true;
    saveError = '';
    try { await saveLink(); }
    catch (err) { saveError = applicationErrorMessage(err, 'Could not save this grain.'); }
    finally { saving = false; }
  }
  let revealedIdentity = $state(false);
  async function open(revealIdentity:boolean) {
    if (phase !== 'choice' || !client) return;
    phase = 'opening';
    const current = generation;
    try {
      const response = await runOperation(client.open(params => {
        params.webkey = webkey;
        params.revealIdentity = revealIdentity;
        const resume = params._initResume();
        if (grain) {
          resume.lease = resumeLease(grain.url);
          resume.key = resumeKey;
          resume.generation = ++resumeGeneration;
        }
      }).promise(),
        'Open shared grain', {signal:lifetime.signal,onLateResult:response => {if (response.result._isValue) response.result.value.session.client.close();}});
      const result = unwrap(response.result);
      if (current !== generation) {result.session.client.close();return;}
      session = result.session;
      revealedIdentity = revealIdentity;
      viewOffers = new ViewOffers(session);
      const url = frameUrl(result.view.url, result.view.origin);
      if (grain) checkResume(grain.url, url, result.resumeKey);
      else initialDocument = true;
      const resumed = !!grain;
      resumeKey = result.resumeKey;
      recoveryMs = result.recoverySeconds * 1000;
      retryDelay = 1000;
      retryUntil = 0;
      url.searchParams.set('path',path);
      grain = {ready:resumed,grainId:result.view.grainId,path,url:grain?.url ?? url.href,origin:result.view.origin,title:result.view.title || info.title,
        backupWarning:'',owned:false,ownerTitle:result.view.ownerTitle,iconSrc:result.view.iconSrc,mainHref:result.view.mainHref};
      metadataChanged(grain.title, grain.iconSrc);
      phase = 'open';
      if (!resumed) void session.whenReady().promise().then(response => {
        unwrap(response.result);
        if (current === generation && grain && initialDocument) grain = {...grain, ready:true};
      }).catch(err => {
        if (current === generation && initialDocument && err instanceof ApplicationError) fail(err.message);
      });
    } catch (err) {if (current === generation) fail(applicationErrorMessage(err, 'Could not load this sharing link. Reopen it to check access again.'));}
  }
  onMount(() => {void start();return () => clear();});
</script>
<div class="shared-view" hidden={!active}>
  {#if grain}
    {#key frameRevision}
      {#snippet sharedActions()}
        {#if !standalone && info.signedIn && saveLink}
          {#if revealedIdentity && info.canSave}
            <Button variant="secondary" title="Saved links reopen with your identity" disabled={saving} onclick={save}>{saving ? 'Saving…' : info.saved ? 'Open saved grain' : 'Add to my grains'}</Button>
            {#if saveError}<span role="alert">{saveError}</span>{/if}
          {:else if !revealedIdentity}
            <Button variant="secondary" onclick={chooseIdentity}>Reveal identity</Button>
          {/if}
        {/if}
      {/snippet}
      <GrainFrame {sharedActions} {grain} {active} suspended={phase !== 'open'} activityReady={phase === 'open'} unread={revealedIdentity ? unreadFor?.(grain.grainId) : false}
        acknowledgeActivity={revealedIdentity ? async () => {
          if (session && active) unwrap((await session.acknowledgeActivity().promise()).result);
        } : undefined} {toolbarTarget} pathChanged={appPathChanged} onFrameReload={() => { initialDocument = false; }} canManage={false} {viewOffers}
        openOffer={(target, mainHref) => { if (accountKey === selectedAccount && active) return openOffer(target, mainHref); }}
        rename={async () => {throw new Error('Shared-link views cannot rename grains.');}}
        renderTemplate={async () => {throw new Error('API templates are not available in shared-link views.');}} />
    {/key}
  {:else}
    <div class="shared-message"><Panel>
      <h2>{info.title}</h2>
      {#if phase === 'loading' || phase === 'opening'}<LoadingStatus label={phase === 'loading' ? 'Checking sharing link…' : 'Opening shared grain…'} />
      {:else if phase === 'error'}<p role="alert">{error}</p><Button onclick={start}>Reopen sharing link</Button>
      {:else}
        {#if info.signedIn}
          <p>Choose whether this app can see your Sandstorm identity. Access remains limited to this sharing link.</p>
          <div class="choices"><Button onclick={() => open(true)}><Avatar name={info.accountName} src={info.accountPictureUrl} /> Open as {info.accountName}</Button>
            {#if info.guestsAllowed}<Button variant="secondary" onclick={() => open(false)}>Open anonymously</Button>{/if}</div>
        {:else}<p>This server requires you to sign in before viewing shared grains.</p>{#if !standalone}<a href="/login" onclick={rememberRoute}>Sign in with Sandstorm</a>{/if}{/if}
      {/if}
    </Panel></div>
  {/if}
</div>
<style>
  .shared-view { height:100%; min-height:0; display:flex; flex-direction:column; }
  .shared-view[hidden] {display:none;}
  .shared-view > :global(.grain-view) {flex:1;min-height:0;}
  .shared-message {padding:var(--ss-space-3);}
  .choices {display:flex;gap:var(--ss-space-3);flex-wrap:wrap;}
  h2 {margin:0;font-size:var(--ss-text-title);}
  a {color:var(--ss-brand);}
</style>
