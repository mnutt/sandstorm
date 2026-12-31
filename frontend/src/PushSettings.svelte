<script lang="ts">
  import { onMount } from 'svelte';
  import Button from './components/ui/Button.svelte';
  import type { ShellState } from './lib/shell';
  import { pinned } from './lib/pwa';
  import { desktopKey, disable, enable, pushState, pushRequest } from './lib/push';

  let { model, bell = false }: {model:ShellState; bell?:boolean} = $props();
  const account = $derived(model.accountKey!);
  const prompt = $derived('sandstorm.pushPrompt.' + account + '.' + (pinned || 'shell'));
  const grain = $derived(model.activeGrain?.title || 'this grain');
  const stateStore = $derived(pushState(account));
  const info = $derived($stateStore.info);
  const busy = $derived($stateStore.busy);
  const problem = $derived($stateStore.problem);
  const desktop = $derived($stateStore.desktop);
  let notice = $state('');
  let dismissed = $state(false);
  let preview = $derived(info?.preview || 'full');
  const registered = $derived(info?.registered && info.matches);
  const active = $derived(registered && info?.enabled);

  function dismiss() {
    dismissed = true;
    try { localStorage.setItem(prompt, 'dismissed'); } catch { /* This window only. */ }
  }
  async function run(action?:()=>Promise<void>) {
    notice = '';
    const error = await stateStore.run(action);
    if (error) notice = error;
  }
  onMount(()=>{
    try { dismissed = localStorage.getItem(prompt)==='dismissed'; } catch { /* Storage is optional. */ }
  });
  function update(enabled:boolean, scope=info?.scope || 'remaining') {
    return run(async()=>{
      const current = registered ? info! : await enable(account,info!);
      await pushRequest(account,'update',{revision:current.revision,enabled,scope,preview});
      if (bell && !enabled) dismiss();
    });
  }
  function test(all:boolean) {
    return run(async()=>{
      const result=await pushRequest<{accepted:number;total:number}>(account,all?'testAll':'test');
      notice=result.total ? 'Push service accepted '+result.accepted+' of '+result.total+' tests.' : 'No registered devices.';
    });
  }
</script>

{#snippet privacy()}
  <label>Lock screen preview
    <select disabled={busy} value={preview} onchange={e=>{
      preview=e.currentTarget.value;
      if (registered && (!bell || active)) void update(!!info?.enabled);
    }}>
      <option value="full">Full — include message text</option>
      <option value="summary">Summary — name, action and grain</option>
      <option value="private">Private — hide details</option>
    </select>
  </label>
{/snippet}
{#snippet offer()}
  <p>{pinned ? 'Get push alerts for '+grain+' only.' : 'Get push alerts for grains without their own pinned alerts, even when Sandstorm is closed.'}</p>
  {@render privacy()}
  <Button disabled={busy} onclick={()=>update(true,'remaining')}>Enable Push</Button>
  {#if !dismissed}<Button variant="secondary" disabled={busy} onclick={dismiss}>Don’t ask me again</Button>{/if}
{/snippet}

<section class:bell aria-label="Push notifications">
  {#if !bell}<h3>Push notifications</h3>{/if}
  {#if problem}
    <p>{problem}</p>
    {#if info?.disabled && info.registered && !bell}
      <Button variant="secondary" disabled={busy} onclick={()=>run(()=>disable(account,info!))}>Unregister this browser and its pins</Button>
    {/if}
    {#if !info?.disabled}<Button variant="secondary" disabled={busy} onclick={()=>run()}>Retry</Button>{/if}
  {:else if info}
    {#if bell}
      {#if active}
        <p>{pinned ? 'Push is on for '+grain+' only.' : info.scope==='all' ? 'Push is on for all grains.' : info.scope==='remaining' ? 'Push is on for grains without pinned alerts.' : 'Push is on for one selected grain.'}</p>
        {@render privacy()}
        {#if !pinned && info.scope!=='remaining'}<Button disabled={busy} onclick={()=>update(true,'remaining')}>Skip pinned alerts</Button>{/if}
        <Button variant="secondary" disabled={busy} onclick={()=>update(false)}>Turn off alerts</Button>
      {:else if dismissed}
        <details><summary>Push notifications</summary>{@render offer()}</details>
      {:else}
        {@render offer()}
      {/if}
    {:else}
      {#if registered}
        <label><input type="checkbox" disabled={busy} checked={info.enabled} onchange={e=>update(e.currentTarget.checked)} /> Receive grain activity even when Sandstorm is closed</label>
        <label>Receive activity from
          <select disabled={busy} value={info.scope} onchange={e=>update(!!info?.enabled,e.currentTarget.value)}>
            <option value="remaining">All grains except active pins</option>
            <option value="all">All grains</option>
            {#each model.grains as item}<option value={'grain:'+item.key}>{item.title}</option>{/each}
          </select>
        </label>
        {#if info.scope==='remaining'}<p>Skip grains with push enabled in a signed-in pinned app on this account, even on another device.</p>{/if}
        {@render privacy()}
        <Button variant="secondary" disabled={busy} onclick={()=>run(()=>disable(account,info!))}>{info.hasPins?'Disable push for Sandstorm and all pins in this browser':'Unregister this browser'}</Button>
      {:else}
        <p>Register this browser, then choose which activity to receive.</p>
        <Button disabled={busy} onclick={()=>run(async()=>{await enable(account,info!);})}>Register for push</Button>
      {/if}
      <details>
        <summary>Advanced push tests</summary>
        {#if registered}<Button variant="secondary" disabled={busy} onclick={()=>test(false)}>Test this device</Button>{/if}
        <Button variant="secondary" disabled={busy} onclick={()=>test(true)}>Test all my devices</Button>
      </details>
    {/if}
  {:else}
    <p>Checking notification settings…</p>
  {/if}
  {#if !bell && typeof Notification !== 'undefined'}
    <label><input type="checkbox" checked={desktop} disabled={busy} onchange={e=>{
      const input=e.currentTarget;
      void run(async()=>{
        if (input.checked && await Notification.requestPermission()!=='granted') input.checked=false;
        localStorage.setItem(desktopKey(account),input.checked?'on':'off');
      });
    }} /> Show private desktop alerts while Sandstorm is open when push isn’t used</label>
  {/if}
  {#if notice}<p role="status">{notice}</p>{/if}
</section>
<style>
  section { padding-block: 1rem; border-top: 1px solid #8885; }
  .bell { padding: .75rem; font-size: .9rem; }
  p, label, details { display:block; margin: .55rem 0; }
  select { display:block; width:100%; max-width:26rem; margin-top:.3rem; padding:.35rem; font:inherit; }
  summary { cursor:pointer; padding:.4rem 0; }
</style>
