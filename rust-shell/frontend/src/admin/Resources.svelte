<script lang="ts">
  import { untrack } from 'svelte';
  import { AdminResources, FailureCode, AdminResources_Kind as Kind, type AdminResources$Client, type AdminResources_App as App, type AdminResources_Grant as Grant } from '../generated/shell';
  import { ApplicationError, applicationErrorMessage, unwrap } from '../lib/results';
  import type { ShellConnection } from '../lib/connection';
  import Avatar from '../components/ui/Avatar.svelte';
  import Button from '../components/ui/Button.svelte';
  import Panel from '../components/ui/Panel.svelte';

  let { section, connection }: { section: string; connection: ShellConnection } = $props();
  const sections = [
    {kind:Kind.OUTBOUND, title:'Outbound network access'},
    {kind:Kind.TLS, title:'Outbound TLS network access'},
    {kind:Kind.INBOUND, title:'Inbound network access'},
  ];
  const suites = ['Productivity suite', 'System suite', 'All apps'];
  const filters = $state(sections.map(() => ({search:'', active:true, revoked:false})));
  type Edit = {id:string; expectedSelected:boolean; expectedPackage:string; select:boolean; packageId:string};
  let edits = $state<Record<string,Edit>>(Object.create(null));
  let apps = $state.raw<App[]>([]);
  let grants = $state.raw<Grant[]>([]);
  let next = $state('');
  let expanded = $state(false);
  let loading = $state(true);
  let authorized = $state(false);
  let downloads = $state<string[]>([]);
  let busy = $state(false);
  let error = $state('');
  let notice = $state('');
  let webkey = $state('');
  let lifetime: AbortController;
  let sequence = 0;
  let timer: ReturnType<typeof setTimeout>;
  let client: AdminResources$Client | undefined;
  const service = () => client ??= connection.account.adminResources().getService(AdminResources);

  function clearData() {
    apps = []; grants = []; next = ''; edits = Object.create(null); webkey = ''; downloads = []; authorized = false;
  }

  async function refresh(append = false) {
    clearTimeout(timer);
    const version = ++sequence;
    const signal = AbortSignal.any([lifetime.signal, connection.signal]);
    try {
      if (section === 'preinstalled-apps') {
        const response = await connection.run(service().apps().promise(), 'Load preinstalled apps', {signal});
        if (version !== sequence || signal.aborted) return;
        apps = [...unwrap(response.result)];
      } else if (section === 'network-capabilities') {
        const response = await connection.run(service().grants(p=>{ p.after = append ? next : ''; }).promise(), 'Load network capabilities', {signal});
        if (version !== sequence || signal.aborted) return;
        const rows = [...unwrap(response.result)];
        grants = append ? [...grants,...rows] : rows;
        next = response.next;
      }
      authorized = true;
      if (downloads.length) {
        const selected = apps.filter(app => app.selected && downloads.includes(app.selectedPackage));
        const pending = selected.filter(app => app.status !== 'ready');
        if (!pending.length) {
          notice = 'Saved changes. Downloading apps is complete.';
          downloads = [];
        } else if (pending.some(app => app.status === 'failed')) {
          notice = 'Saved changes. A package download failed.';
          downloads = [];
        } else if (pending.some(app => app.status === 'notReady')) {
          notice = 'Saved changes. Some apps are pending download.';
        } else {
          const progress = selected.reduce((sum,app) => sum + (['ready','verify','unpack','analyze'].includes(app.status) ? 1 : app.progress <= 1 ? Math.max(0,app.progress) : 0),0);
          notice = 'Downloading apps in the background: '+Math.round(100*progress/selected.length)+'% complete.';
        }
      }
      error = '';
      if (section === 'preinstalled-apps') timer = setTimeout(refresh, section === 'preinstalled-apps' && apps.some(a=>['downloading','download','verify','unpack','analyze'].includes(a.status)) ? 2000 : 15000);
    } catch (e) {
      if (version !== sequence) return;
      if (e instanceof ApplicationError || signal.aborted) clearData();
      error = applicationErrorMessage(e, 'Could not load the administration page.');
    } finally {
      if (version === sequence) loading = false;
    }
  }

  $effect(() => {
    section; connection;
    lifetime = new AbortController();
    clearData(); expanded = false; loading = true; busy = false; notice = ''; error = '';
    filters.forEach(filter => { filter.search = ''; filter.active = true; filter.revoked = false; });
    untrack(refresh);
    return () => {
      lifetime.abort();
      ++sequence;
      clearTimeout(timer);
      client?.client.close();
      client = undefined;
    };
  });

  function checked(app:App) {
    return app.selected && (!!app.selectedPackage || !app.packageId);
  }

  function selectApp(app: App, select: boolean, retry = false) {
    const next:Record<string,Edit> = Object.assign(Object.create(null), edits);
    const updatePackage = select && !!app.packageId && app.selectedPackage !== app.packageId;
    if (select === checked(app) && !retry && !updatePackage) delete next[app.id];
    else next[app.id] = {id:app.id, expectedSelected:app.selected, expectedPackage:app.selectedPackage, select, packageId:app.packageId};
    edits = next;
    notice = ''; downloads = [];
  }

  async function mutate(action: (signal:AbortSignal) => Promise<void>, message:string) {
    if (busy) return;
    clearTimeout(timer);
    const version = ++sequence;
    const page = lifetime;
    const signal = AbortSignal.any([page.signal, connection.signal]);
    busy = true; notice = ''; error = ''; webkey = '';
    try {
      await action(signal);
      if (version !== sequence || signal.aborted) return;
      notice = message;
      await refresh();
    } catch (e) {
      if (version !== sequence) return;
      if (signal.aborted || (e instanceof ApplicationError && (e.code === FailureCode.PERMISSION_DENIED || e.code === FailureCode.SIGN_IN_REQUIRED))) clearData();
      error = applicationErrorMessage(e, 'Could not confirm the change. Reload to check its current state.');
    } finally {
      if (!page.signal.aborted) busy = false;
    }
  }

  function save() {
    const changes = Object.values(edits);
    // Saving the legacy form also retries incomplete selected packages.
    for (const app of apps) {
      if (!edits[app.id] && app.selected && app.selectedPackage === app.packageId && app.packageId
          && ['failed','notReady'].includes(app.status)) {
        changes.push({id:app.id, expectedSelected:true, expectedPackage:app.selectedPackage, select:true, packageId:app.packageId});
      }
    }
    return mutate(async signal => {
      const request = service().saveApps(p => {
        const list = p._initChanges(changes.length);
        changes.forEach((change,i) => Object.assign(list.get(i),change));
      });
      unwrap((await connection.run(request.promise(),'Save preinstalled apps',{signal})).result);
      if (!signal.aborted) {
        edits = Object.create(null);
        downloads = changes.filter(change => change.select && apps.find(app => app.id === change.id)?.status !== 'ready').map(change => change.packageId);
      }
    }, 'Saved changes.');
  }

  function grant(kind:Kind) {
    return mutate(async signal => {
      const response = await connection.run(service().grant(p=>{p.kind=kind;}).promise(),'Grant network capability',{signal});
      const link = unwrap(response.result);
      if (!signal.aborted) webkey = link.url;
    }, 'Network capability granted.');
  }

  function revoke(id:string) {
    return mutate(async signal => {
      unwrap((await connection.run(service().revoke(p=>{p.id=id;}).promise(),'Revoke network capability',{signal})).result);
    }, 'Revoked capability.');
  }

  function matches(row: Grant, filter: typeof filters[number]) {
    if (row.revoked ? !filter.revoked : !filter.active) return false;
    const names = [row.introducer,row.introducerId,row.recipient,row.owner,row.appTitle].map(v=>v.toLowerCase());
    const ids = [row.id,row.grainId,row.appId].map(v=>v.toLowerCase());
    return filter.search.toLowerCase().trim().split(/\s+/).every(term =>
      names.some(v=>v.includes(term)) || ids.some(v=>v.startsWith(term)));
  }
</script>

<Panel>
  {#if error}
    <p role="alert">{error}</p>
    <Button disabled={busy} onclick={()=>{edits=Object.create(null); void refresh();}}>Reload</Button>
  {/if}
  {#if notice}<p role="status">{notice}</p>{/if}
  {#if loading}<p role="status">Loading…</p>
  {:else if authorized && section === 'preinstalled-apps'}
    <p>Selected apps are installed automatically for new users.</p>
    {#each suites as suite}
      {@const group = suite === 'All apps' ? (expanded ? apps : apps.slice(0,10)) : apps.filter(a => a.suite === suite)}
      <fieldset disabled={busy}><legend>{suite}</legend>
        {#each group as app (app.id)}
          <div class="app">
            <label>
              <input type="checkbox" name="installedApp" checked={edits[app.id]?.select ?? checked(app)}
                disabled={!app.packageId && !app.selected} onchange={e=>selectApp(app,e.currentTarget.checked)} />
              <span>{app.name || app.id}</span>
            </label>
            <span>{app.description}</span>
            {#if app.selected}
              <span>{app.status === 'ready' ? 'Downloaded' : app.status === 'failed' ? 'Download failed' : app.status === 'notReady' ? 'Pending' : app.status}</span>
              {#if ['download','verify','unpack','analyze'].includes(app.status)}
                <progress aria-label={'Download progress for '+app.name} max="1" value={app.status==='download' ? (app.progress>=0 && app.progress<=1 ? app.progress : undefined) : 1}></progress>
              {/if}
              {#if app.packageId && ['failed','notReady'].includes(app.status)}
                <button type="button" onclick={()=>selectApp(app,true,true)}>Retry on save</button>
              {/if}
            {/if}
          </div>
        {:else}<p>No apps available.</p>{/each}
        {#if suite === 'All apps' && apps.length > 10}
          <Button variant="secondary" onclick={()=>expanded=!expanded}>{expanded ? 'Show fewer apps' : 'Show '+(apps.length-10)+' more apps'}</Button>
        {/if}
      </fieldset>
    {/each}
    <Button onclick={save} disabled={busy || !Object.keys(edits).length}>Save changes</Button>
  {:else if authorized && section === 'network-capabilities'}
    <p>An administrator can approve network access when a grain requests it, or share a capability link for the grain to redeem in the Powerbox.</p>
    <Button variant="secondary" disabled={busy} onclick={()=>refresh()}>Refresh capabilities</Button>
    {#if next}<p>Filters and counts cover the capabilities loaded so far.</p><Button variant="secondary" disabled={busy} onclick={()=>refresh(true)}>Load more capabilities</Button>{/if}
    {#if webkey}<label>Capability link <input readonly value={webkey} onfocus={e=>e.currentTarget.select()} /></label>{/if}
    {#each sections as group,i}
      {@const rows = grants.filter(row=>row.kind===group.kind)}
      <section aria-labelledby={'network-'+group.kind}>
        <h2 id={'network-'+group.kind}>{group.title}</h2>
        <Button disabled={busy || !!error} onclick={()=>grant(group.kind)}>Grant {group.title.toLowerCase()}</Button>
        <div class="filters">
          <label>Search <input type="search" bind:value={filters[i].search} /></label>
          <label><input type="checkbox" bind:checked={filters[i].active} /> Active ({rows.filter(r=>!r.revoked).length})</label>
          <label><input type="checkbox" bind:checked={filters[i].revoked} /> Revoked ({rows.filter(r=>r.revoked).length})</label>
        </div>
        <div class="scroll"><table>
          <thead><tr><th>Granted by</th><th>Granted to</th><th>Created</th><th>Actions</th></tr></thead>
          <tbody>
            {#each rows.filter(row=>matches(row,filters[i])) as row (row.id)}
              <tr>
                <td>{#if row.introducer}<Avatar name={row.introducer} src={row.introducerPicture} /> {row.introducer}{:else}Unknown grantor{/if}</td>
                <td>{#if row.icon}<img src={row.icon} alt="" width="24" height="24" /> {/if}{row.recipient}
                  {#if row.appTitle}<small>{row.appTitle}</small>{/if}{#if row.owner}<small><Avatar name={row.owner} src={row.ownerPicture} /> {row.owner}</small>{/if}</td>
                <td>{row.created ? new Date(row.created).toLocaleString() : 'Unknown'}</td>
                <td>{#if row.revoked}Revoked{:else}<Button variant="secondary" disabled={busy} onclick={()=>revoke(row.id)}>Revoke</Button>{/if}</td>
              </tr>
            {:else}<tr><td colspan="4">No matching capabilities.</td></tr>{/each}
          </tbody>
        </table></div>
      </section>
    {/each}
  {/if}
</Panel>
<style>
  fieldset,section { margin: 1rem 0; }
  legend,h2 { font-weight: 600; }
  .app,.filters { display:flex; align-items:center; flex-wrap:wrap; gap:.75rem; padding:.5rem 0; }
  .app + .app, td,th { border-top:1px solid var(--ss-border); }
  .scroll { overflow:auto; }
  table { width:100%; border-collapse:collapse; }
  td,th { text-align:left; padding:.5rem; }
  small { display:block; color:var(--ss-muted); }
  img { vertical-align:middle; }
  input[readonly] {width:min(100%,40rem);}
</style>
