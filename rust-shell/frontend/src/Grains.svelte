<script lang="ts">
  import { onDestroy } from 'svelte';
  import BackupRestore from './BackupRestore.svelte';
  let alive=true;
  onDestroy(()=>{alive=false;});
  import Modal from './components/ui/Modal.svelte';
  import { applicationErrorMessage } from './lib/results';
  import type { GrainOperation } from './lib/grain-management';
  import type { Grain } from './lib/model';
  import Pagination from './components/ui/Pagination.svelte';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import ShellIcon from './components/ui/ShellIcon.svelte';
  import { isPlainNavigation } from './lib/navigation';
  import GrainIcon from './components/ui/GrainIcon.svelte';
  import Button from './components/ui/Button.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  import NativeSelect from './components/ui/NativeSelect.svelte';
  import Panel from './components/ui/Panel.svelte';
  import type { ShellState, ShellService } from './lib/shell';
  import { rememberRoute, grainRoute } from './lib/router';
  let { model: base, service, navigate, appId='', trash=false }: { model: ShellState; service: ShellService; navigate: (path: string) => void; appId?:string; trash?:boolean } = $props();
  let selected = $state<string[]>([]);
  let working = $state(false);
  let actionError = $state('');
  let notice = $state('');
  let confirming = $state(false);
  let deletion = $state<Grain[]>([]);
  let deletionAccount = $state<string | null>(null);
  let deleteTrigger=$state<HTMLElement>();
  function toggle(id:string,checked:boolean) { selected=checked?[...selected,id]:selected.filter(key=>key!==id); }
  async function change(operation:GrainOperation, ids=selected.slice(), account=accountKey) {
    if (working || !ids.length) return;
    working=true;actionError='';notice='';
    let completed=0;
    try {
      for (const id of ids) {
        if (!alive || account !== base.accountKey || base.status !== 'ready') throw new Error('Connection or account changed. Remaining grains were not changed.');
        if (!rows.some(row=>row.key===id)) throw new Error('The grain list changed. Review the list before continuing.');
        await service.manageGrain(id,operation);
        completed++;
        if (account === base.accountKey) selected=selected.filter(key=>key!==id);
      }
    } catch (error) {
      if (account === base.accountKey) actionError=applicationErrorMessage(error,'Could not confirm the action. Check the list before trying again.');
    } finally {
      working=false;confirming=false;
      if (account === base.accountKey && completed) notice=`${completed} ${completed===1?'grain':'grains'} ${operation==='trash'?'moved to Trash':operation==='restore'?'restored':'permanently removed'}.`;
    }
  }
  let search = $state('');
  let sort = $state('recent');
  let ownership = $state('all');
  const accountKey=$derived(base.accountKey);
  const status=$derived(base.status);
  const fixture=$derived(base.fixture);
  let page=$state(0);
  let rows=$state<Grain[]>([]);
  let retry=$state(0);
  let more=$state(false);
  let pending=$state(false);
  let queryError=$state('');
  const model=$derived({...base,grains:rows,grainPage:page,grainsLimited:more,paging:pending});
  $effect(()=>{search;sort;ownership;appId;trash;accountKey;page=0;selected=[];confirming=false;actionError='';notice='';});
  $effect(()=>{
    accountKey; retry;
    rows=[]; more=false; selected=[]; confirming=false; deletion=[]; queryError='';
    pending=status==='ready' && !fixture;
    if(status!=='ready' || fixture) return;
    const query={page,search,appId,trash,sort:sort==='title'?'title' as const:'recent' as const,ownership:ownership==='owned'?'owned' as const:ownership==='shared'?'shared' as const:'all' as const};
    let active=true;
    const stop=service.watchGrains(query,(grains,limited)=>{
      if (!active) return;
      if (query.page > 0 && !grains.length && !limited) {
        page = query.page - 1;
        return;
      }
      rows=grains; more=limited; pending=false;
      const ids=new Set(grains.map(grain=>grain.key));
      selected=selected.filter(id=>ids.has(id));
      if (deletion.some(grain=>!ids.has(grain.key))) {confirming=false; deletion=[];}
    },error=>{
      if (!active) return;
      rows=[]; more=false; pending=false; selected=[]; confirming=false; deletion=[];
      queryError=error instanceof Error ? error.message : 'Could not update the grain list.';
    });
    return ()=>{active=false;stop();};
  });
  const visibleGrains = $derived(model.grains.filter((grain) =>
    (ownership === 'all' || grain.owned === (ownership === 'owned')) &&
    `${grain.title} ${grain.appTitle}`.toLocaleLowerCase().includes(search.trim().toLocaleLowerCase()))
    .sort((a, b) => sort === 'title' ? a.title.localeCompare(b.title) || a.key.localeCompare(b.key)
      : b.lastUsed.localeCompare(a.lastUsed) || a.title.localeCompare(b.title) || a.key.localeCompare(b.key)));
  function openGrain(event: MouseEvent, id: string) {
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    navigate(grainRoute(id));
  }
  const allSelected=$derived(visibleGrains.length>0 && visibleGrains.every(grain=>selected.includes(grain.key)));
  const sizeFormat = new Intl.NumberFormat(undefined, { maximumSignificantDigits: 3 });
  const units = ['B', 'kB', 'MB', 'GB', 'TB', 'PB', 'EB'];
  function formatSize(bytes: bigint) {
    let value = Number(bytes);
    let unit = 0;
    while (value >= 999.5 && unit < units.length - 1) {
      value /= 1000;
      unit++;
    }
    return sizeFormat.format(value) + ' ' + units[unit];
  }
  const dateFormat = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', year: 'numeric' });
</script>
  <Panel aria-label={trash ? "Trash" : "Grains"} padded={model.status !== 'ready' || model.fixture}>

    {#if model.status === 'signed-out'}
      <p><a href="/login" onclick={rememberRoute}>Sign in with Sandstorm</a> to see your grains.</p>
    {:else if model.status !== 'ready'}
      {#if model.status === 'stopped'}<p>Disconnected from Sandstorm.</p>
      {:else}
        <LoadingStatus label={model.status === 'waiting' ? 'Waiting for Sandstorm…' : model.status === 'reconnecting' ? 'Reconnecting…' : 'Loading your grains…'}
          detail={model.status === 'waiting' ? 'Your login and grain list will be checked when the server returns.' : ''} />
        <div class="grain-skeleton" aria-hidden="true">{#each [0, 1, 2, 3, 4] as row}<div class="skeleton-row"><span class="skeleton-icon"></span><span class="skeleton-title" style:width={`${48 - row * 5}%`}></span><span class="skeleton-meta"></span></div>{/each}</div>
      {/if}
      {#if model.status !== 'connecting'}<Button variant="secondary" onclick={() => service.reconnect()}>Reconnect</Button>{/if}
    {:else if model.fixture}
      <p class="empty">Connect to an installed Sandstorm server to see real grains.</p>
    {:else}
      {#if queryError}<p role="alert">{queryError} <Button variant="secondary" onclick={()=>retry++}>Retry grain list</Button></p>{/if}
      <div class="grain-tools">
        <div class="controls-layout">
          <div class="grain-controls">
            <div class="search">
              <label class="sr-only" for="grain-search">Filter shown grains</label>
              <TextInput id="grain-search" type="search" bind:value={search} placeholder="Search by title or app" />
            </div>
            <div><label for="grain-ownership">Show</label><NativeSelect id="grain-ownership" bind:value={ownership}><option value="all">All grains</option><option value="owned">Owned by you</option><option value="shared">Shared with you</option></NativeSelect></div>
            <div><label for="grain-sort">Sort by</label><NativeSelect id="grain-sort" bind:value={sort}><option value="recent">Recent use</option><option value="title">Title</option></NativeSelect></div>
          </div>
          <div class="bulk-actions">
            <span class="selection-count" aria-live="polite">{selected.length} / {visibleGrains.length} <span>selected</span></span>
            {#if trash}
              <Button variant="secondary" disabled={working || !selected.length} onclick={() => change('restore')}>Restore</Button>
              <Button variant="danger" disabled={working || !selected.length} onclick={event => {deleteTrigger=event.currentTarget;deletionAccount=accountKey;deletion=visibleGrains.filter(grain=>selected.includes(grain.key));confirming=true;}}>Delete permanently</Button>
            {:else}<Button variant="secondary" disabled={working || !selected.length} onclick={() => change('trash')}>Move to Trash</Button>{/if}
            {#if !appId && !trash}
              <Button variant="secondary" onclick={() => navigate('/transfers')}>Transfer grains</Button>
              <div class="restore-backup">{#key accountKey}<BackupRestore {service} {navigate} />{/key}</div>
            {/if}
          </div>
          {#if !appId}
            {@const destination = trash ? '/grains' : '/trash'}
            <a class="list-link" href={destination} onclick={event => {
              if (isPlainNavigation(event)) { event.preventDefault(); navigate(destination); }
            }}>
              <ShellIcon name={trash ? 'folder' : 'trash'} toolbar />
              {trash ? 'Back to Grains' : 'Trash'}
            </a>
          {/if}
        </div>
      </div>
      {#if working}<p role="status">Updating grains…</p>{/if}
      {#if actionError}<p role="alert">{actionError}</p>{/if}
      {#if notice}<p role="status">{notice}</p>{/if}
      {#if trash}<p class="trash-help">Deleting owned grains permanently removes their data. Deleting shared grains only forgets your access.</p>{/if}
      {#if pending && !visibleGrains.length}<LoadingStatus label={trash ? 'Loading Trash…' : 'Loading grains…'} />{/if}
      {#if !queryError && !pending && visibleGrains.length === 0}<p class="empty">{search || ownership !== 'all' ? 'No matching grains.' : trash ? 'Trash is empty.' : 'You have no grains to show.'}</p>{/if}
      {#if visibleGrains.length}
      <div class="table-scroll">
        <table aria-label="Grains">
          <thead><tr><th scope="col"><input type="checkbox" aria-label="Select all shown grains" checked={allSelected} disabled={working} onchange={event=>{selected=event.currentTarget.checked?visibleGrains.map(grain=>grain.key):[];}} /></th><th scope="col">Name</th><th scope="col" class="app-name">App</th><th scope="col" class="access-cell">Access</th><th scope="col" class="size">Size</th><th scope="col" class="last-used">Last used</th></tr></thead>
          <tbody>
            {#each visibleGrains as grain (grain.key)}
              <tr class="grain-item">
                <td><input type="checkbox" aria-label={`Select ${grain.title}`} checked={selected.includes(grain.key)} disabled={working} onchange={event=>toggle(grain.key,event.currentTarget.checked)} /></td>
                <td class="name-cell">{#if trash}<span class="grain-name"><GrainIcon loading="lazy" src={grain.iconSrc} /><span>{grain.title}</span></span>{:else}<a class="grain-name" href={grainRoute(grain.key)} onclick={event => openGrain(event, grain.key)} title={grain.title}>
                  <GrainIcon loading="lazy" src={grain.iconSrc} /><span>{grain.title}</span>{#if grain.unread}<small aria-label="Unread activity" title="Unread activity">●</small>{/if}
                </a>{/if}</td>
                <td class="app-name"><span title={grain.appTitle}>{grain.appTitle || 'Unknown app'}</span></td>
                <td class="access-cell"><span class="access" class:shared={!grain.owned}>{grain.owned ? 'Owned by you' : 'Shared with you'}</span></td>
                <td class="size">
                  {#if grain.sizeBytes !== undefined}
                    <span title={grain.sizeBytes.toLocaleString() + ' bytes'}>{formatSize(grain.sizeBytes)}</span>
                  {:else}
                    <span aria-label="Size unavailable">—</span>
                  {/if}
                </td>
                <td class="last-used">{#if grain.lastUsed}<time datetime={grain.lastUsed} title={new Date(grain.lastUsed).toLocaleString()}>{dateFormat.format(new Date(grain.lastUsed))}</time>{:else}<span aria-label="Never used">—</span>{/if}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      {/if}
      {#if !queryError}<Pagination page={model.grainPage} more={model.grainsLimited} busy={model.paging} label="Grains" change={value => page=value} />{/if}
    {/if}
    {#if model.openingGrain}<p role="status">Opening grain…</p>{/if}
  </Panel>
{#if confirming}
  <Modal bind:open={confirming} title="Delete permanently?" description="This cannot be undone. Owned grains and their data will be deleted. Shared grains will be removed from your list; their owner's data is kept." returnFocus={deleteTrigger} busy={working}>
    <ul>{#each deletion as grain (grain.key)}<li>{grain.title} — {grain.owned ? 'Delete data' : 'Forget access'}</li>{/each}</ul>
    <div class="bulk-actions"><Button variant="danger" disabled={working || !deletion.length} onclick={()=>change('remove',deletion.map(grain=>grain.key),deletionAccount)}>Confirm permanent deletion</Button><Button variant="secondary" disabled={working} onclick={()=>confirming=false}>Cancel</Button></div>
  </Modal>
{/if}
<style>
  .selection-count { font-variant-numeric: tabular-nums; white-space: nowrap; }
  .bulk-actions { display:flex; flex-wrap:wrap; align-items:center; gap:var(--ss-space-2); }
  .restore-backup { margin-inline-start: auto; }
  .grain-tools { container-type: inline-size; margin: var(--ss-space-3); }
  .controls-layout {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: center;
    gap: var(--ss-space-3) var(--ss-space-2);
    --ss-control-height: 2.375rem;
    font-size: var(--ss-text-small);
  }
  input[type=checkbox] { accent-color:var(--ss-brand); }
  .trash-help { color:var(--ss-muted); font-size:var(--ss-text-small); }
  .grain-skeleton { margin-bottom: var(--ss-space-4); }
  .skeleton-row { display: flex; align-items: center; gap: var(--ss-space-3); height: 2.875rem; border-top: 1px solid var(--ss-canvas); }
  .skeleton-row span { height: .65rem; background: var(--ss-canvas); border-radius: var(--ss-radius-control); }
  .skeleton-row .skeleton-icon { width: 1.25rem; height: 1.25rem; }
  .skeleton-meta { width: 18%; margin-left: auto; }

  a { color: var(--ss-brand); text-underline-offset: .2em; }
  a:focus-visible { outline: 3px solid var(--ss-focus); outline-offset: 3px; }
  .grain-controls { grid-column: 1 / -1; display: flex; align-items: end; gap: var(--ss-space-3); }
  .list-link { display: inline-flex; align-items: center; gap: var(--ss-space-1); min-height: 2.125rem; padding-inline: var(--ss-space-2); text-decoration: none; white-space: nowrap; }
  .list-link:hover { background: var(--ss-brand-subtle); }
  .search { flex: 1 1 15rem; }
  label:not(.sr-only) { display: block; margin-bottom: var(--ss-space-1); color: var(--ss-muted); font-size: .75rem; font-weight: 600; }
  p { margin-inline: var(--ss-space-3); }
  .empty { color: var(--ss-muted); padding: var(--ss-space-5) 0; }
  /* Keep the heading in the page scroll context, below the shell topbar. */
  .table-scroll { container-type: inline-size; }
  table { width: 100%; border-collapse: collapse; font-size: var(--ss-text-small); }
  @container (width > 34rem) {
    /* Let the other columns take their intrinsic widths before truncating the grain title. */
    .name-cell { width: 100%; max-width: 0; }
    .app-name span { max-width: 14rem; }
  }
  th { position: sticky; top: var(--ss-header-height); z-index: 1; box-shadow: inset 0 1px var(--ss-border), inset 0 -1px var(--ss-border); padding: .5rem .75rem; text-align: left; color: var(--ss-muted); background: var(--ss-canvas); border-block: 1px solid var(--ss-border); font-size: .6875rem; font-weight: 600; letter-spacing: .06em; text-transform: uppercase; }
  td { padding: .7rem .75rem; border-bottom: 1px solid color-mix(in srgb, var(--ss-border) 45%, var(--ss-surface)); vertical-align: middle; }
  tbody tr:last-child td { border-bottom: 0; }
  tbody tr:hover, tbody tr:focus-within { background: var(--ss-brand-subtle); }
  .grain-name { display: flex; align-items: center; gap: .65rem; min-width: 0; color: var(--ss-text); text-decoration: none; font-weight: 600; }
  .grain-name:hover { color: var(--ss-brand); }
  .grain-name:hover span { text-decoration: underline; text-underline-offset: .2em; }
  .grain-name span, .app-name span { display: block; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .app-name { color: var(--ss-muted); }
  .access { display: inline-block; font-size: .75rem; color: var(--ss-muted); white-space: nowrap; }
  .access.shared { color: var(--ss-brand); }
  .size, .last-used { text-align: right; white-space: nowrap; }
  td.size, td.last-used { color: var(--ss-muted); font-size: .75rem; font-variant-numeric: tabular-nums; }
  @container (max-width: 42rem) {
    .controls-layout { grid-template-columns: minmax(0, 1.2fr) minmax(0, 1fr) auto; align-items: end; }
    .grain-controls { display: contents; }
    .search { grid-column: 1 / -1; }
    .list-link { grid-area: 2 / 3; min-height: var(--ss-control-height); }
    .bulk-actions { grid-row: 3; grid-column: 1 / -1; }
    /* Keep the full count announcement for screen readers. */
    .selection-count { word-spacing: -.25em; }
    .selection-count span { position: absolute; clip-path: inset(50%); }
  }
  @container (max-width: 26rem) {
    .controls-layout { column-gap: var(--ss-space-1); --ss-text-small: .8125rem; }
    .controls-layout :global(select), .list-link { padding-inline: var(--ss-space-1); }
    .bulk-actions { align-items: stretch; flex-wrap: nowrap; }
    .selection-count { align-self: center; }
    .restore-backup { display: flex; }
    .bulk-actions :global(button.button) { padding-inline: var(--ss-space-1); }
  }
  @container (max-width: 18rem) {
    .controls-layout { grid-template-columns: minmax(0, 1fr) minmax(0, 1.2fr) auto; }
    .list-link :global(svg) { display: none; }
    .list-link { white-space: normal; max-width: 4rem; line-height: 1.2; }
  }
  @container (max-width: 48rem) {
    .app-name { display: none; }
  }
  @container (max-width: 34rem) {
    /* Keep the checkbox, name and size on the first line of compact rows. */
    table, thead, tbody { display: block; }
    tr { display: grid; grid-template-columns: 2.25rem minmax(0, 1fr) auto; align-items: center; }
    thead { position: sticky; top: var(--ss-header-height); z-index: 1; }
    th { position: static; align-self: stretch; display: flex; align-items: center; }
    th.last-used { justify-content: flex-end; }
    th, td { padding-inline: .5rem; }
    th.access-cell, th.size { position: absolute; clip-path: inset(50%); }
    td { border: 0; padding-block: .125rem; min-width: 0; }
    tbody tr { padding-block: .5rem; border-bottom: 1px solid var(--ss-border); }
    th.last-used, td.size { grid-column: 3; grid-row: 1; }
    td.access-cell { grid-column: 2; grid-row: 2; }
    .access { white-space: normal; }
    td.last-used { grid-column: 3; grid-row: 2; }
  }
</style>
