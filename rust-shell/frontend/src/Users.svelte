<script lang="ts">
  import { AccountStateChange, DirectAccess, FailureCode, UserDirectory_Sort as Sort } from './generated/shell';
  import type { AccountService, DirectoryOptions, UserRow } from './lib/account';
  import { ApplicationError, applicationErrorMessage } from './lib/results';
  import { rememberRoute } from './lib/router';
  import Avatar from './components/ui/Avatar.svelte';
  import Button from './components/ui/Button.svelte';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import Panel from './components/ui/Panel.svelte';
  import TextInput from './components/ui/TextInput.svelte';

  let { id, settings, ready, signedOut, link }: {id?:string; settings:AccountService; ready:boolean; signedOut:boolean; link:(event:MouseEvent,path:string)=>void} = $props();
  const roles = { [DirectAccess.NONE]:'No direct grant', [DirectAccess.MEMBER]:'Member', [DirectAccess.ADMINISTRATOR]:'Administrator' };
  let draft = $state('');
  let search = $state('');
  let cursors = $state(['']);
  let next = $state('');
  let rows = $state<UserRow[]>([]);
  let user = $state<UserRow>();
  let access = $state<DirectAccess>(DirectAccess.NONE);
  const classes = { [DirectAccess.NONE]:'Visitor', [DirectAccess.MEMBER]:'Member', [DirectAccess.ADMINISTRATOR]:'Administrator' };
  let options = $state<DirectoryOptions>({sort:Sort.CREATED,descending:false,admins:true,members:true,visitors:false});
  let counts = $state({admins:0,members:0,visitors:0});
  const filters = [['admins','Administrators'],['members','Members'],['visitors','Visitors']] as const;
  function changeSort(sort:Sort) {
    options={...options,sort,descending:sort===options.sort ? !options.descending : sort===Sort.LAST_ACTIVE};
    cursors=[''];
  }
  function formattedDate(value:string) { return value ? new Date(value).toLocaleString() : 'Unknown'; }
  let loading = $state(true);
  let saving = $state(false);
  let error = $state('');
  let notice = $state('');
  let revision = $state(0);
  let denied = $state(false);
  function showError(e: unknown, fallback: string) {
    error = applicationErrorMessage(e, fallback);
    if (e instanceof ApplicationError && (e.code === FailureCode.PERMISSION_DENIED || e.code === FailureCode.SIGN_IN_REQUIRED)) {
      denied = true;
      user = undefined;
      rows = [];
    }
  }

  $effect(() => {
    const controller = new AbortController();
    const cursor = cursors[cursors.length - 1];
    const term = search;
    revision;
    user = undefined; rows = []; next = ''; error = ''; notice = ''; denied = false; loading = true;
    if (ready) {
      const query = id ? settings.readUser(id, controller.signal).then(value => {
        if (!controller.signal.aborted) { user = value; access = value.access; }
      }) : settings.listUsers(term, cursor, {...options}, controller.signal).then(value => {
        if (!controller.signal.aborted) { rows = value.users; next = value.next; counts=value.counts; }
      });
      void query.catch(e => {
        if (!controller.signal.aborted) showError(e, 'Could not load accounts.');
      }).finally(() => { if (!controller.signal.aborted) loading = false; });
    }
    return () => controller.abort();
  });

  async function changeState(change:AccountStateChange) {
    if (!user || saving) return;
    if(change!==AccountStateChange.ACTIVATE && !confirm(change===AccountStateChange.SCHEDULE_DELETION
      ? `Permanently delete ${user.name} and their grains in seven days? You can cancel by reactivating the account during those seven days.` : 'Suspend this account and revoke its active logins?')) return;
    saving=true; error=''; notice='';
    try {user=await settings.changeUserState(user,change);access=user.access;notice='Account state updated.';}
    catch(e){showError(e,'Could not confirm the change. Reload to check the account.');} finally {saving=false;}
  }
  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (!user || saving) return;
    saving = true; error = ''; notice = '';
    try {
      user = await settings.setUserAccess(user, access);
      access = user.access;
      notice = 'Access updated.';
    } catch (e) { showError(e, 'Could not confirm the change. Reload the account to check its access.'); }
    finally { saving = false; }
  }
</script>
<Panel>
  {#if signedOut}<a href="/login" onclick={rememberRoute}>Sign in to manage users</a>
  {:else if !ready}<p>Account administration requires a connected Sandstorm account.</p>
  {:else if denied}<p role="alert">{error}</p>
  {:else}
    {#if id}<a href="/admin/users" onclick={e=>link(e,'/admin/users')}>All users</a>
    {:else}
      <div class="controls">
        <form onsubmit={event=>{event.preventDefault(); search=draft.trim(); cursors=[''];}}>
          <TextInput aria-label="Search users" placeholder="Name, email, provider, handle, or ID" bind:value={draft} />
          <Button type="submit" variant="secondary">Search</Button>
        </form>
        <a href="/admin/users/invite" onclick={e=>link(e,'/admin/users/invite')}>Invite users</a>
      </div>
      <fieldset><legend>Account classes</legend>
        {#each filters as [key,label]}
          <label><input type="checkbox" checked={options[key]} onchange={e=>{options={...options,[key]:e.currentTarget.checked};cursors=[''];}} /> {label} ({counts[key]})</label>
        {/each}
      </fieldset>
    {/if}
    {#if error}<p role="alert">{error}</p><Button variant="secondary" onclick={()=>revision++}>Reload</Button>{/if}
    {#if loading}<LoadingStatus label="Loading accounts…" />
    {:else if user}
      <h2><Avatar name={user.name} src={user.picture} /> {user.name || user.id}</h2>
      <p>{user.handle ? '@'+user.handle+' · ' : ''}{user.id}</p>
      <p>{classes[user.effectiveAccess]} · Created {formattedDate(user.createdAt)} · Last active {formattedDate(user.lastActive)}</p>
      <h3>Credentials</h3>
      {#if user.credentials.length}
        <table><thead><tr><th>Identity</th><th>Email addresses</th><th>Created</th><th>Last active</th><th>Properties</th></tr></thead>
          <tbody>{#each user.credentials as credential}
            <tr><td>{credential.service || 'Unknown provider'} · {credential.name || credential.id}</td>
            <td>{#each credential.emails as email}
              <div><a href={'mailto:'+email.email}>{email.email}</a> · {email.verified?'Verified':'Unverified'}{email.primary?' · Primary':''}</div>
            {:else}None{/each}</td>
            <td>{formattedDate(credential.createdAt)}</td><td>{formattedDate(credential.lastActive)}</td>
            <td>{credential.login?'Login credential':'Non-login credential'}{credential.organizationMember?' · Organization member':''}</td></tr>
          {/each}</tbody></table>
      {:else}<p>No linked credentials.</p>{/if}
      {#if user.own || user.demo || user.suspended}<p>Direct access: {roles[user.access]}{user.suspended ? ' (suspended)' : user.demo ? ' (demo)' : ' (your account)'}</p>
      {:else}
        <form onsubmit={save}>
          <label for="server-role">Direct access</label>
          <select id="server-role" bind:value={access} disabled={saving}>
            {#each [DirectAccess.NONE,DirectAccess.MEMBER,DirectAccess.ADMINISTRATOR] as role}<option value={role}>{roles[role]}</option>{/each}
          </select>
          <Button type="submit" disabled={saving || access===user.access}>Save access</Button>
        </form>
        <p>Server-wide and organization membership settings can also grant access.</p>
      {/if}
      {#if user.suspended && user.suspensionInitiator}
        <p>{user.deletionPending ? 'Deletion requested by' : 'Suspended by'}
          {#if user.suspensionInitiator === user.id}this account{:else}
            <a href={'/admin/users/'+user.suspensionInitiator} onclick={e=>link(e,'/admin/users/'+user!.suspensionInitiator)}>{user.suspensionInitiator}</a>{/if}.
        </p>
      {/if}
      {#if user.purging}
        <p>Deletion is in progress.</p>
      {:else if user.deletionPending && user.deletionEligibleAt}
        <p>Eligible for deletion after <time datetime={user.deletionEligibleAt}>{new Date(user.deletionEligibleAt).toLocaleString()}</time>.</p>
      {/if}
      {#if !user.own && !user.purging}
        <div class="controls">
          {#if user.suspended}<Button disabled={saving} onclick={()=>changeState(AccountStateChange.ACTIVATE)}>{user.deletionPending?'Cancel deletion and reactivate':'Reactivate account'}</Button>
          {:else}<Button disabled={saving} variant="secondary" onclick={()=>changeState(AccountStateChange.SUSPEND)}>Suspend account</Button>{/if}
          {#if !user.deletionPending}<Button disabled={saving} variant="danger" onclick={()=>changeState(AccountStateChange.SCHEDULE_DELETION)}>Schedule account deletion</Button>{/if}
        </div>
      {/if}
      {#if notice}<p role="status">{notice}</p>{/if}
    {:else if !id && !error}
      <table><thead><tr><th>Account</th><th>Credentials</th><th>Account class</th><th>Direct access</th>
        {#each [[Sort.CREATED,'Created'],[Sort.LAST_ACTIVE,'Last active']] as [field,label]}
          <th aria-sort={options.sort===field ? options.descending?'descending':'ascending' : undefined}>
            <button type="button" onclick={()=>changeSort(field as Sort)}>{label}</button>
          </th>
        {/each}
        <th>Status</th></tr></thead>
      <tbody>{#each rows as row (row.id)}<tr><td><a href={'/admin/users/'+row.id} onclick={e=>link(e,'/admin/users/'+row.id)}><Avatar name={row.name} src={row.picture} /> {row.name || row.id}</a>{#if row.handle} <small>@{row.handle}</small>{/if}</td>
        <td>{#each row.credentials as c}<div>{c.service || 'Unknown provider'} · {c.name || c.id}</div>{/each}</td>
        <td>{classes[row.effectiveAccess]}</td><td>{roles[row.access]}</td><td>{formattedDate(row.createdAt)}</td><td>{formattedDate(row.lastActive)}</td><td>{row.purging ? 'Deletion in progress' : row.deletionPending ? 'Pending deletion' : row.suspended ? 'Suspended' : row.demo ? 'Demo' : 'Active'}</td></tr>{/each}</tbody></table>
      {#if !rows.length}<p>No matching accounts.</p>{/if}
      {#if cursors.length>1}<Button variant="secondary" onclick={()=>cursors=cursors.slice(0,-1)}>Previous</Button>{/if}
      {#if next}<Button variant="secondary" onclick={()=>cursors=[...cursors,next]}>Next</Button>{/if}
    {/if}
  {/if}
</Panel>
<style>
  fieldset label {margin-inline-end:1rem}
  .controls, form {display:flex; align-items:center; gap:.5rem; flex-wrap:wrap}
  .controls {justify-content:space-between}
  table {width:100%; border-collapse:collapse; margin:1rem 0}
  th, td {padding:.35rem .5rem; text-align:left; border-bottom:1px solid var(--ss-border)}
  td a, h2 {display:inline-flex; align-items:center; gap:.4rem}
  small {color:var(--ss-muted)}
</style>
