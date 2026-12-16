<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import type { ShellState } from './lib/shell';
  import { grainRoute, rememberRoute } from './lib/router';
  import Button from './components/ui/Button.svelte';
  import Panel from './components/ui/Panel.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  import Modal from './components/ui/Modal.svelte';

  type Item = {grain:{_id:string;title:string}; selected:boolean; localId:string|null; error:string|null};
  type State = {id?:string; active?:boolean; revoking?:boolean; revoked?:boolean; destination?:string; source?:string; running?:boolean; current?:string|null; items?:Item[]};
  let {model}:{model:ShellState} = $props();
  let transfer = $state.raw<State>();
  let destination = $state('');
  let confirm = $state(false);
  let link = $state('');
  let busy = $state(false);
  let error = $state('');
  let incoming = $state('');
  let timer: ReturnType<typeof setTimeout>;
  let sequence = 0;
  const lifetime = new AbortController();
  const ready = $derived(model.status === 'ready' && !!model.accountKey);
  const items = $derived(transfer?.items ?? []);
  const remaining = $derived(items.filter(item => !item.localId));
  const selected = $derived(remaining.filter(item => item.selected));
  const pendingKey = 'pendingGrainTransfer';

  $effect(() => {
    if (!ready) { clearTimeout(timer); return; }
    const saved = sessionStorage.getItem(pendingKey);
    sessionStorage.removeItem(pendingKey);
    if (location.hash) incoming = location.hash;
    else if (saved && Number(saved.split('#')[0]) > Date.now()) incoming = saved.slice(saved.indexOf('#'));
    if (location.hash) history.replaceState(null, '', '/transfers');
    untrack(() => void command('status'));
  });
  onDestroy(() => { lifetime.abort(); clearTimeout(timer); });

  function signIn() {
    if (location.hash.startsWith('#initiate:')) sessionStorage.setItem(pendingKey, String(Date.now()+300000)+location.hash);
    rememberRoute();
  }
  async function command(action:string, data:Record<string,unknown> = {}) {
    const request = ++sequence;
    clearTimeout(timer);
    busy = action !== 'status';
    error = '';
    try {
      const response = await fetch('/transfers/control', {
        method:'POST', credentials:'same-origin', redirect:'error', signal:lifetime.signal,
        headers:{'Content-Type':'application/json','X-Sandstorm-Account':model.accountKey ?? ''},
        body:JSON.stringify({action,transferId:transfer?.id,...data}),
      });
      const result = await response.json();
      if (request !== sequence || lifetime.signal.aborted) return;
      if (!response.ok) {
        error = result.error || 'Transfer request failed.';
        return;
      }
      if (transfer?.id !== result.id) link = '';
      if (action === 'offer') link = result.destination + '/transfers#initiate:' + result.token + ':' + location.origin;
      if (!result.destination) link = '';
      if (action === 'accept' || action === 'cancel') incoming = '';
      transfer = result;
      if (result.active || result.destination) timer = setTimeout(() => command('status'), result.active ? 2000 : 10000);
    } catch {
      if (request === sequence && !lifetime.signal.aborted) error = 'Could not confirm transfer status. Refresh before trying again.';
    } finally {
      if (request === sequence) { busy = false; confirm = false; }
    }
  }
  const invitation = $derived(/^#initiate:([a-f0-9]{64}):(https?:\/\/[^/?#]+)$/.exec(incoming));
</script>

<Panel>
  <h1>Transfer grains</h1>
  {#if model.status === 'signed-out'}
    <a href="/login" onclick={signIn}>Sign in to transfer grains</a>
  {:else if !ready}
    <p>Connecting…</p>
  {:else}
    {#if error}<p role="alert">{error}</p><Button variant="secondary" onclick={() => command('status')}>Refresh status</Button>{/if}
    {#if transfer?.destination}
      <p>You authorized <strong>{transfer.destination}</strong> to copy your grains. Keep this account signed in until the transfer finishes. If this server restarts, reopen this page in the same browser.</p>
      <div class="actions">
        {#if link}<a href={link} target="_blank" rel="noreferrer noopener">Continue on destination server</a>
        {:else}<p>To get a new link, revoke access and start again.</p>{/if}
        <Button disabled={busy} variant="danger" onclick={() => command('cancel')}>Revoke access</Button>
      </div>
    {:else if transfer?.source}
      <p>Copying from <strong>{transfer.source}</strong>. Install the corresponding apps here before starting. Originals stay on the source server.</p>
      <p role="status">{items.length - remaining.length} of {items.length} copied. {transfer.current != null && !transfer.running ? 'Pausing. A restore already in progress will finish.' : ''}</p>
      {#if transfer.revoking && !transfer.revoked}
        {#if transfer.active}<p>Revoking access…</p>
        {:else}<p role="alert">Could not confirm revocation. Retry or revoke access on the source server.</p>{/if}
      {:else if remaining.length && !transfer.revoking}
        <div class="actions">
          <Button disabled={busy} variant="secondary" onclick={() => command('select',{selected:selected.length !== remaining.length})}>{selected.length === remaining.length ? 'Deselect all' : 'Select all'}</Button>
          {#if transfer.running}
            <Button disabled={busy} onclick={() => command('pause')}>Pause transfer</Button>
          {:else}
            <Button disabled={busy || transfer.active || !selected.some(i=>!i.error)} onclick={() => command('start')}>Copy selected grains</Button>
            {#if remaining.some(i=>i.error)}<Button disabled={busy} variant="secondary" onclick={() => command('retry')}>Clear errors</Button>{/if}
          {/if}
        </div>
      {/if}
      <ul>
        {#each items as item (item.grain._id)}
          <li>
            {#if item.localId}<a href={grainRoute(item.localId)}>{item.grain.title}</a><span>Copied</span>
            {:else}
              <label><input type="checkbox" checked={item.selected} disabled={busy || transfer.revoking || transfer.current===item.grain._id}
                onchange={event => command('select',{id:item.grain._id, selected:event.currentTarget.checked})} /> {item.grain.title}</label>
              {#if item.error}<span role="alert">{item.error}</span>{:else if transfer.current===item.grain._id}<span>Copying…</span>{/if}
            {/if}
          </li>
        {/each}
      </ul>
      <Button disabled={busy || (transfer.revoking && transfer.active)} variant="secondary" onclick={() => command('cancel')}>
        {transfer.revoking && !transfer.revoked ? 'Retry revocation' : remaining.length ? 'Cancel transfer' : 'Done'}
      </Button>
      {#if !transfer.active && !error}<Button disabled={busy} variant="secondary" onclick={() => command('status')}>Refresh status</Button>{/if}
    {:else if transfer && invitation}
      <p>Review grains offered by <strong>{invitation[2]}</strong> before choosing which to copy to this server.</p>
      <Button disabled={busy} onclick={() => command('accept',{source:invitation?.[2],token:invitation?.[1]})}>Review grains</Button>
    {:else if transfer}
      {#if incoming}<p role="alert">Invalid transfer invitation.</p>{/if}
      <p>Copy grains to another Sandstorm server. Your original grains stay here.</p>
      <form onsubmit={e => {e.preventDefault(); confirm=true;}}>
        <label>Destination server<TextInput type="url" required placeholder="https://sandstorm.example.org" bind:value={destination} /></label>
        <Button type="submit" disabled={busy}>Review transfer</Button>
      </form>
      <Modal bind:open={confirm} title="Authorize transfer?" busy={busy}
        description={'Only continue if you trust '+destination+'. This server will be able to download all your active grains for up to two hours, even if you select only some to copy.'}>
        <Button variant="secondary" disabled={busy} onclick={()=>confirm=false}>Cancel</Button>
        <Button disabled={busy} onclick={() => command('offer',{destination:destination.trim().replace(/\/$/,'')})}>Authorize transfer</Button>
      </Modal>
    {:else if !error}<p>Loading transfers…</p>{/if}
  {/if}
</Panel>

<style>
  form, .actions, li { display:flex; flex-wrap:wrap; align-items:center; gap:.75rem; }
  form { align-items:end; }
  form label { display:grid; gap:.35rem; width:min(100%,26rem); }
  ul { padding:0; }
  li { padding:.75rem 0; justify-content:space-between; border-bottom:1px solid var(--ss-border); }
  li, p { overflow-wrap:anywhere; }
  [role="alert"] { color:var(--ss-danger); }
</style>
