<script lang="ts">
  import { presentation } from './lib/shell-configuration';
  import Pagination from './components/ui/Pagination.svelte';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import Grains from './Grains.svelte';
  import { isPlainNavigation } from './lib/navigation';
  import AppIcon from './components/ui/AppIcon.svelte';
  import Button from './components/ui/Button.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  import NativeSelect from './components/ui/NativeSelect.svelte';
  import Panel from './components/ui/Panel.svelte';
  import { onDestroy, tick, untrack } from 'svelte';
  import { rememberRoute, appRoute, installRoute } from './lib/router';
  import { installationError, type InstallCatalog } from './lib/install';
  import type { ShellService, ShellState, AppAction } from './lib/shell';
  let { service, model, appId, navigate, created, checkGrains }: { service: ShellService; model: ShellState; appId?: string;
    navigate: (path: string) => void; created: (id: string) => void; checkGrains: () => void } = $props();
  const status = $derived(model.status);
  const fixture = $derived(model.fixture);
  const appsVersion = $derived(model.appsVersion);
  const creation = $derived(model.creation);
  const appGrains = $derived({ ...model, grains: model.grains.filter(grain => grain.appId === appId) });
  const accountKey = $derived(model.accountKey);
  let catalog = $state<InstallCatalog>();
  let catalogError = $state('');
  let catalogAttempt = $state(0);
  let uploadPercent = $state<number>();
  let uploadError = $state('');
  let uploadInput = $state<HTMLInputElement>();
  let catalogLifetime: AbortController | undefined;
  const marketUrl = $derived.by(() => {
    if (!catalog?.marketUrl) return undefined;
    const target = new URL(catalog.marketUrl);
    target.searchParams.set('host', location.origin);
    return target.href;
  });
  $effect(() => {
    accountKey; catalogAttempt;
    catalog = undefined; catalogError = ''; uploadError = ''; uploadPercent = undefined;
    if (appId || status !== 'ready' || fixture) return;
    const lifetime = new AbortController();
    catalogLifetime = lifetime;
    service.installation.catalog().then(value => {
      if (!lifetime.signal.aborted) catalog = value;
    }).catch(error => {
      if (!lifetime.signal.aborted) catalogError = installationError(error);
    });
    return () => { lifetime.abort(); catalogLifetime = undefined; };
  });
  async function upload(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    input.value = '';
    const signal = catalogLifetime?.signal;
    if (!file || !signal || !catalog?.permissions.canUpload || uploadPercent !== undefined) return;
    uploadError = ''; uploadPercent = 0;
    try {
      const id = await service.installation.upload(file, signal, value => {
        if (!signal.aborted) uploadPercent = value;
      });
      if (!signal.aborted) navigate(installRoute(id));
    } catch (failure) {
      if (!signal.aborted) uploadError = installationError(failure, true);
    } finally {
      if (!signal.aborted) uploadPercent = undefined;
    }
  }
  function openApp(event: MouseEvent, id: string) {
    if (!isPlainNavigation(event)) return;
    event.preventDefault();
    navigate(appRoute(id));
  }
  $effect(() => { appId; selected = ''; page = 0; });
  let actions: AppAction[] = $state([]);
  let tilesPage: AppAction[] = $state([]);
  let popular: AppAction[] = $state([]);
  let total = $state(0);
  let more = $state(false);
  let page = $state(0);
  let displayedPage = $state(0);
  let loading = $state(false);
  let loaded = $state(false);
  const creating = $derived(creation.status === 'pending');
  let error = $state('');
  const uncertain = $derived(creation.status === 'unknown');
  let selected = $state('');
  let title = $state('New grain');
  let search = $state('');
  let createForm = $state<HTMLFormElement>();
  const selectedApp = $derived(actions.find(action => (action.appId || action.key) === appId));
  function choose(app: AppAction) {
    if (creation.status !== 'idle') return;
    selected = app.key;
    title = app.title || 'New grain';
    void tick().then(() => createForm?.querySelector<HTMLInputElement>('input')?.focus());
  }
  let epoch = 0;
  let alive = true;
  async function load() {
    const current = ++epoch;
    loading = true;
    error = '';
    try {
      if (!appId) {
        const result = await service.listApps(page, '', search);
        if (current !== epoch) return;
        if (!result.actions.length && page > 0) { page--; return; }
        displayedPage = page;
        tilesPage = result.actions;
        popular = result.mostUsed;
        total = result.total;
        more = result.limited;
      } else {
        const catalog = new Map<string, AppAction>();
        for (let chunk = 0; ; chunk++) {
          const result = await service.listApps(chunk, appId);
          if (current !== epoch) return;
          for (const action of result.actions) catalog.set(action.key, action);
          if (!result.limited) break;
        }
        actions = [...catalog.values()];
      }
      loaded = true;
    } catch (failure) { if (current === epoch) error = String(failure); }
    finally { if (current === epoch) loading = false; }
  }
  $effect(() => {
    appsVersion;
    appId; page; search;
    if (status === 'ready' && !fixture) untrack(() => { void load(); });
    else { ++epoch; loaded = false; actions = []; tilesPage = []; popular = []; total = 0; more = false; selected = ''; title = 'New grain'; loading = false; }
  });
  onDestroy(() => { alive = false; ++epoch; });
  async function create(event: SubmitEvent) {
    event.preventDefault();
    if (creation.status !== 'idle' || !selected || !title.trim()) return;
    error = '';
    try {
      const id = await service.createGrain(selected, title);
      if (alive) created(id);
    } catch (failure) {
      // The account-scoped service retains the outcome even after this page unmounts.
    }
  }
</script>
<Panel aria-label="Apps">
  {#if status === 'signed-out'}<p><a href="/login" onclick={rememberRoute}>Sign in with Sandstorm</a> to see your installed apps.</p>
  {:else if status !== 'ready'}<LoadingStatus label="Connecting to Sandstorm…" />
  {:else if fixture}<p>App creation requires an installed Sandstorm server.</p>
  {:else}
    {#if loading && !loaded}<LoadingStatus label="Loading apps…" />
    {:else}
      {#snippet installTile()}
        {#if marketUrl}
          <a class="app-tile" href={marketUrl} aria-label="Install from App Market">
            <span class="install-icon"><svg aria-hidden="true" width="112" height="112" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5"><path d="M12 5v14M5 12h14" /></svg></span>
            <span class="app-name">Install</span><span class="app-hint">from App Market</span>
          </a>
        {/if}
      {/snippet}
      {#snippet tiles(items: AppAction[], install = false)}
        {@const firstInstalled = items.findIndex(app => !app.development)}
        <div class="app-grid">
          {#each items as app, index (app.appId || app.key)}
            {#if install && index === firstInstalled}{@render installTile()}{/if}
            <a class="app-tile" class:dev-background={app.development} href={appRoute(app.appId || app.key)} aria-label={`Open ${app.appTitle}${app.development ? ' (development)' : ''}`} onclick={event => openApp(event, app.appId || app.key)}>
              <AppIcon src={app.iconSrc} /><span class="app-name" title={app.appTitle}>{app.appTitle}</span>
              <span class="app-hint" title={app.shortDescription}>{app.shortDescription}</span>
            </a>
          {/each}
          {#if install && firstInstalled === -1}{@render installTile()}{/if}
        </div>
      {/snippet}
      {#if !appId}
      {#if popular.length}<section aria-labelledby="most-used-apps-title"><h2 id="most-used-apps-title">Most used</h2>{@render tiles(popular)}</section>{/if}
      <section aria-labelledby="installed-apps-title">
        <div class="app-controls"><h2 id="installed-apps-title">All apps <span class="count">{total}</span></h2><div class="search"><label class="sr-only" for="app-search">Search apps</label><TextInput id="app-search" type="search" bind:value={() => search, value => { search = value; page = 0; }} placeholder="Search installed apps" /></div>
          <input hidden bind:this={uploadInput} aria-label="Upload an SPK" type="file" accept=".spk" disabled={!catalog?.permissions.canUpload || uploadPercent !== undefined} onchange={upload} />
          <Button variant="secondary" disabled={!catalog?.permissions.canUpload || uploadPercent !== undefined} onclick={() => uploadInput?.click()}>Upload an SPK</Button>
        </div>
        {#if uploadPercent !== undefined}<LoadingStatus label={uploadPercent < 100 ? 'Uploading package…' : 'Verifying uploaded package…'} /><progress max="100" value={uploadPercent}></progress>{/if}
        {#if uploadError}<p role="alert">{uploadError}</p>{/if}
        {#if catalogError}<p role="alert">{catalogError}</p><Button variant="secondary" onclick={() => catalogAttempt++}>Retry loading installation options</Button>{/if}
        {#if catalog && !catalog.permissions.canUpload}<p>{catalog.permissions.uploadReason || catalog.permissions.installReason}</p>{/if}
        {#if catalog?.updates.length}<a href="/install" onclick={event => { if (isPlainNavigation(event)) { event.preventDefault(); navigate('/install'); } }}>Available updates</a>{/if}
        {@render tiles(tilesPage, true)}
        {#if !tilesPage.length && search.trim()}<p>No apps match your search.</p>{/if}
      </section>
      {:else if selectedApp}
        <div class="app-detail-heading" class:dev-background={selectedApp.development}>
          <div class="app-summary"><AppIcon src={selectedApp.iconSrc} /><div><h2>{selectedApp.appTitle}</h2><p>{selectedApp.shortDescription}</p>
            <small>Version {selectedApp.version || 'unknown'}</small></div></div>
          {#if selectedApp.key}<Button disabled={loading || creation.status !== 'idle'} onclick={() => choose(selectedApp)}>New grain</Button>{/if}
        </div>
      {:else}<p>This app is not in the loaded installed-app list.</p><Button variant="secondary" onclick={() => navigate('/apps')}>Back to apps</Button>{/if}
      {#if appId && (selected || uncertain)}
      <form bind:this={createForm} onsubmit={create} aria-label="Create a grain">
        <h2>{selectedApp ? `Create with ${selectedApp.appTitle}` : 'Create a grain'}</h2>
        <label for="app-action">Installed app action</label>
        <NativeSelect id="app-action" bind:value={selected} disabled={creating || uncertain} required>
          <option value="">Choose an action</option>
          {#each actions as action (action.key)}<option value={action.key}>{action.title}</option>{/each}
        </NativeSelect>
        <label for="new-grain-title">Grain title</label>
        <TextInput id="new-grain-title" bind:value={title} required disabled={creating || uncertain} />
        <div class="form-actions"><Button type="submit" disabled={creation.status !== 'idle' || !selected || !title.trim()}>{creating ? 'Creating grain…' : 'Create grain'}</Button>
        <Button variant="secondary" disabled={creating || uncertain} onclick={() => { selected = ''; }}>Cancel</Button></div>
      </form>
      {/if}
    {/if}
    {#if appId && selectedApp}<div class="app-grains"><Grains model={appGrains} {service} {navigate} {appId} /></div>{/if}
    {#if !appId}<Pagination page={displayedPage} {more} busy={loading} label="Apps" change={next => { if (page === next) void load(); else page = next; }} />{/if}
  {/if}
  {#if error}<p role="alert">{error}</p><Button variant="secondary" onclick={() => void load()}>Retry loading apps</Button>{/if}
  {#if creation.status === 'created'}<p>Grain created.</p><Button onclick={() => created(creation.grainId)}>Open created grain</Button><Button onclick={() => service.acknowledgeCreation()}>Create another grain</Button>{/if}
  {#if creation.status === 'rejected'}<p role="alert">{creation.error}</p>{#if creation.quotaExceeded && $presentation.billingPromptUrl}<a href={$presentation.billingPromptUrl}>Manage hosting quota</a>{/if}<Button onclick={() => service.acknowledgeCreation()}>Dismiss</Button>{/if}
  {#if uncertain}<p role="alert">{creation.status === 'unknown' ? creation.error : ''}</p><p>The request was not retried. Check your grains before creating another.</p><Button onclick={checkGrains}>Check grains</Button><Button onclick={() => service.acknowledgeCreation()}>I checked my grains</Button>{/if}
</Panel>
<style>
  h2 { margin: 0 0 var(--ss-space-3); font-size: .875rem; font-weight: 600; color: var(--ss-muted); }
  a { color: var(--ss-brand); text-underline-offset: .2em; }
  a:focus-visible, .app-tile:focus-visible { outline: 3px solid var(--ss-focus); outline-offset: 3px; }
  p { overflow-wrap: anywhere; }
  [role=alert] { color: var(--ss-danger); }
  .app-controls { display: flex; flex-wrap: wrap; gap: var(--ss-space-3); align-items: center; margin-bottom: var(--ss-space-4); --ss-control-height: 2.375rem; font-size: var(--ss-text-small); }
  .app-controls h2 { margin: 0; flex: none; }
  .search { flex: 1; max-width: 32rem; margin-left: auto; min-width: 0; }
  section + section { border-top: 1px solid var(--ss-border); padding-top: var(--ss-space-3); margin-top: var(--ss-space-3); }
  .count { font-weight: 400; margin-left: .35rem; font-variant-numeric: tabular-nums; }
  .app-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(10rem, 1fr)); gap: var(--ss-space-2); }
  .app-tile { display: flex; flex-direction: column; align-items: center; gap: var(--ss-space-1); padding: var(--ss-space-1); min-width: 0; border: 1px solid transparent; border-radius: var(--ss-radius-panel); background: transparent; color: var(--ss-text); font: inherit; text-decoration: none; cursor: pointer; }
  .app-tile:hover { background: var(--ss-brand-subtle); border-color: var(--ss-border); }
  .app-tile.dev-background, .app-detail-heading.dev-background {
    background: #ccc url('/devmode.png') center / 100% auto;
    color: #222;
  }
  .dev-background .app-hint, .dev-background .app-summary h2, .dev-background .app-summary p { color: inherit; }
  .install-icon { display: grid; place-items: center; width: 128px; max-width: 100%; height: 128px; flex: none; color: var(--ss-brand); }
  .install-icon svg { max-width: 100%; }
  .app-name { font-size: var(--ss-text-small); font-weight: 600; }
  .app-hint { font-size: .75rem; color: var(--ss-muted); min-height: 1.5em; }
  .app-name, .app-hint { display: block; width: 100%; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; text-align: center; }
  .app-detail-heading { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: var(--ss-space-4); margin-bottom: var(--ss-space-4); }
  .app-summary { display: flex; align-items: center; gap: var(--ss-space-4); min-width: 0; flex: 1; }
  .app-summary > div { min-width: 0; }
  .app-summary h2 { color: var(--ss-text); font-size: var(--ss-text-title); overflow-wrap: anywhere; }
  .app-summary p { color: var(--ss-muted); margin: 0; font-size: var(--ss-text-small); }
  .app-grains { margin-top: var(--ss-space-4); }
  form { display: grid; gap: var(--ss-space-2); max-width: 32rem; margin-top: var(--ss-space-5); padding-top: var(--ss-space-4); border-top: 1px solid var(--ss-border); }
  form h2 { color: var(--ss-text); font-size: 1rem; }
  .form-actions { display: flex; flex-wrap: wrap; gap: var(--ss-space-2); margin-top: var(--ss-space-2); }
  label { font-weight: 600; font-size: var(--ss-text-small); }
  @media (max-width: 450px) { .app-grid { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
</style>
