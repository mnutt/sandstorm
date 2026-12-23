<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { ShellService, ShellState } from './lib/shell';
  import { installationError, type InstallState, type InstallCatalog, type InstallationView } from './lib/install';
  import { installRoute, appRoute, rememberRoute } from './lib/router';
  import Panel from './components/ui/Panel.svelte';
  import Button from './components/ui/Button.svelte';
  import AppIcon from './components/ui/AppIcon.svelte';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  let {service, model, packageId, url, navigate}: {service:ShellService;model:ShellState;packageId?:string;url:string;navigate:(path:string)=>void} = $props();
  let installation = $state<InstallationView>();
  let pkg = $state<InstallState>();
  let catalog = $state<InstallCatalog>();
  let loading = $state(true);
  let pending = $state('');
  const busy = $derived(!!pending);
  let error = $state('');
  let readError = $state('');
  let readAttempt = $state(0);
  let alive = true;
  const stages: Record<string,string> = {download:'Downloading app…',verify:'Verifying package…',unpack:'Unpacking app…',analyze:'Analyzing app…',delete:'Removing package…'};
  $effect(() => {
    readAttempt;
    if (model.status !== 'ready' || model.fixture) return;
    let current = true;
    loading = true;
    readError = '';
    pkg = undefined;
    catalog = undefined;
    function failed(failure: unknown) {
      if (!current) return;
      pkg = undefined;
      readError = installationError(failure);
      loading = false;
    }
    if (packageId) {
      const view = service.installation.open(packageId, url);
      installation = view;
      view.watch(value => {
        if (!current) return;
        pkg = value;
        loading = false;
      }, failed);
      return () => {
        current = false;
        installation = undefined;
        view.close();
      };
    }
    void service.installation.catalog().then(value => {
      if (!current) return;
      catalog = value;
      loading = false;
    }).catch(failed);
    return () => { current = false; };
  });
  onDestroy(() => { alive = false; });
  async function act(operation: string) {
    const view = installation;
    if (!view || !pkg || busy) return;
    if (operation === 'downgradeGrains' && !confirm(
      'Restart all your newer grains with this older version? The app may fail to open or damage their data. Back up important grains first.'
    )) return;
    pending = operation; error = '';
    try {
      await view.act(operation);
      // Refresh from a watch opened after the write. A delayed action reply can
      // describe an older package state than one the observer already received.
      if (alive && installation === view && !readError) readAttempt++;
    } catch (failure) { if (alive) error = installationError(failure, true); }
    finally { if (alive) pending = ''; }
  }
</script>
<Panel aria-label="App installation">
  {#if model.status === 'signed-out'}<p><a href="/login" onclick={rememberRoute}>Sign in with Sandstorm</a> to install apps.</p>
  {:else if model.status !== 'ready'}<LoadingStatus label="Connecting to Sandstorm…" />
  {:else if model.fixture}<p>App installation requires an installed Sandstorm server.</p>
  {:else if loading}<LoadingStatus label="Loading app details…" />
  {:else if readError}
    <p role="alert">{readError}</p>
    <Button variant="secondary" onclick={() => readAttempt++}>Retry loading app details</Button>
  {:else if !packageId}
    <h2>Available updates</h2>
    {#if catalog?.updates.length}<ul>{#each catalog.updates as update (update.packageId)}<li><div><strong>{update.title}</strong><small>{update.version}</small></div><Button variant="secondary" disabled={busy} onclick={() => navigate(installRoute(update.packageId,update.url))}>Review update</Button></li>{/each}</ul>
    {:else}<p>No updates listed by this server’s app index.</p>{/if}
  {:else if pkg}
    {#if pkg.title}<div class="summary"><AppIcon src={pkg.iconSrc} /><div><h2>{pkg.title}</h2><p>{pkg.description}</p><small>Version {pkg.version}</small></div></div>{/if}
    {#if !pkg.permissions.canInstall}<p>{pkg.permissions.installReason}</p>{/if}
    {#if pkg.status === 'ready'}
      {#if pkg.fingerprint}<p class="fingerprint">Author signing key: {pkg.fingerprint}</p>{/if}
      {#if pkg.newerInstalled}
        <p role="alert">A newer version is already installed. New grains will use this older version. Existing grains keep their current version unless you choose to change them after installation.</p>
        <Button disabled={busy || !pkg.permissions.canInstall} onclick={() => act('downgrade')}>{busy ? 'Installing…' : 'Install older version'}</Button>
      {:else if !pkg.installed}<p>Install this app for your account? Existing grains keep their current version until you choose to upgrade them.</p><Button disabled={busy || !pkg.permissions.canInstall} onclick={() => act('confirm')}>{busy ? 'Installing…' : 'Install app'}</Button>
      {:else}<p>Installed for your account.</p><div class="actions"><Button disabled={busy} onclick={() => navigate(appRoute(pkg!.appId))}>Open app</Button>
        {#if pkg.olderGrains}<Button variant="secondary" disabled={busy || !pkg.permissions.canInstall} onclick={() => act('upgrade')}>{pending === 'upgrade' ? 'Upgrading…' : `Upgrade ${pkg.olderGrains} existing ${pkg.olderGrains === 1 ? 'grain' : 'grains'}`}</Button>{/if}</div>
        {#if pkg.olderGrains}<p class="hint">Upgrading restarts your grains using this version. Newer grains are left unchanged.</p>{/if}
        {#if pkg.newerGrains}
          <p role="alert">Downgrading restarts your newer grains with this version. It may be unable to read their data or may damage it. Back up important grains first.</p>
          <Button variant="danger" disabled={busy || !pkg.permissions.canInstall} onclick={() => act('downgradeGrains')}>
            {pending === 'downgradeGrains' ? 'Downgrading…' : `Downgrade ${pkg.newerGrains} existing ${pkg.newerGrains === 1 ? 'grain' : 'grains'}`}
          </Button>
        {/if}
      {/if}
    {:else if pkg.status === 'failed'}<p role="alert">{pkg.error || 'Package installation failed.'}</p><Button disabled={busy || !url || !pkg.permissions.canInstall} onclick={() => act('retry')}>Retry download</Button>
    {:else if pkg.status === 'missing'}<p>Download and verify this package before installing it.</p><p class="source">{url || 'No download URL supplied. Upload the SPK or open a link from the app market.'}</p><Button disabled={busy || !url || !pkg.permissions.canInstall} onclick={() => act('download')}>{busy ? 'Starting…' : 'Download app'}</Button>
    {:else}<LoadingStatus label={stages[pkg.status] || 'Preparing app…'} />{#if pkg.progress > 0 && pkg.progress <= 1}<progress max="1" value={pkg.progress}></progress>{:else if pkg.progress > 1}<p>{Math.round(pkg.progress / 1024)} KiB downloaded</p>{/if}{/if}
    <div class="back"><Button variant="secondary" disabled={busy} onclick={() => navigate('/apps')}>Back to apps</Button></div>
  {/if}
  {#if error}<p role="alert">{error}</p>{/if}
</Panel>
<style>
  h2 { font-size: 1rem; margin: var(--ss-space-4) 0 var(--ss-space-2); }
  p { overflow-wrap: anywhere; }
  .actions,.summary { display:flex; align-items:center; gap:var(--ss-space-3); flex-wrap:wrap; }
  .summary h2 { margin-top:0; }
  .summary p { margin:.35rem 0; }
  ul { padding:0; margin:0; list-style:none; }
  li { display:flex; align-items:center; justify-content:space-between; gap:var(--ss-space-3); padding:var(--ss-space-3) 0; border-bottom:1px solid var(--ss-border); }
  small { display:block; color:var(--ss-muted); }
  .hint,.fingerprint,.source { color:var(--ss-muted); font-size:var(--ss-text-small); }
  .back { margin-top:var(--ss-space-4); }
  [role=alert] { color:var(--ss-danger); }
  progress { width:100%; max-width:32rem; accent-color:var(--ss-brand); }
</style>
