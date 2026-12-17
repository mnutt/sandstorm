<script lang="ts">
  import ServerLog from './ServerLog.svelte';
  import {untrack} from 'svelte';
  import type {ShellConnection} from '../lib/connection';
  import {unwrap, applicationErrorMessage} from '../lib/results';
  import { AdminMonitoring, AdminMonitoring_Reporting as Reporting, type AdminMonitoring$Client, type AdminMonitoring_Usage, type AdminMonitoring_Status, type AdminMonitoring_Sample, type AdminMonitoring_App } from '../generated/shell';

  let {section,connection}:{section:string;connection:ShellConnection}=$props();
  const periods=['Daily','Weekly','Monthly','All time'];
  const appMetrics=['owners','sharedUsers','grains'] as const;
  let usage=$state.raw<AdminMonitoring_Usage>();
  let status=$state.raw<AdminMonitoring_Status>();
  let samples=$state.raw<AdminMonitoring_Sample[]>([]);
  let apps=$state.raw<AdminMonitoring_App[]>([]);
  let selected=$state('');
  let more=$state(false);
  let pending=$state(false);
  let error=$state('');
  let appError=$state('');
  let appsLoading=$state(false);
  let notice=$state('');
  let wildcard=$state('');
  let retry=$state(0);
  let active:AbortController;
  let client:AdminMonitoring$Client|undefined;
  function day(timestamp:string){
    return new Date(Date.parse(timestamp)-12*60*60*1000).toLocaleDateString();
  }
  async function getUsage(service:AdminMonitoring$Client,signal:AbortSignal){
    const value=unwrap((await connection.run(service.usage().promise(),'Read usage',{signal})).result);
    if(!signal.aborted) usage=value;
  }
  async function history(service:AdminMonitoring$Client,signal:AbortSignal,beforeId=''){
    const page=unwrap((await connection.run(service.history(p=>p.beforeId=beforeId).promise(),'Read usage history',{signal})).result);
    if(signal.aborted)return;
    samples=beforeId?[...samples,...page.samples]:[...page.samples];
    more=page.hasMore;
    if(!selected)selected=samples[0]?.id??'';
  }
  async function probe(url:string,signal:AbortSignal){
    wildcard='Checking…';
    try {
      const response=await fetch(url,{cache:'no-store',credentials:'omit',redirect:'error',referrerPolicy:'no-referrer',signal:AbortSignal.any([signal,AbortSignal.timeout(30000)])});
      if(response.status!==200 || (await response.text())!=='Self-test OK.')throw new Error();
      if(!signal.aborted)wildcard='Connected';
    }catch{if(!signal.aborted)wildcard='Failed. Check wildcard DNS, TLS and browser connectivity.';}
  }
  $effect(()=>{
    const page=section,conn=connection;
    retry;
    const controller=new AbortController();active=controller;
    const signal=AbortSignal.any([controller.signal,conn.signal]);
    let statusTimer:ReturnType<typeof setTimeout>;
    let service:AdminMonitoring$Client|undefined;
    let checked='';
    untrack(()=>{
      usage=undefined;status=undefined;samples=[];selected='';apps=[];more=false;error='';notice='';wildcard='';pending=false;
      try{service=conn.account.adminMonitoring().getService(AdminMonitoring);client=service;}
      catch{if(page==='stats')error='Sign in as an administrator to view usage.';return;}
      const api=service;
      if(page==='status'){
        async function pollStatus(){
          try{
            const value=unwrap((await conn.run(api.status().promise(),'Read system status',{signal})).result);
            if(signal.aborted)return;
            status=value;error='';
            if(checked!==value.wildcardUrl){checked=value.wildcardUrl;void probe(checked,signal);}
          }catch(e){
            if(signal.aborted)return;
            status=undefined;error=applicationErrorMessage(e,'System diagnostics unavailable.');
          }
          if(!signal.aborted)statusTimer=setTimeout(pollStatus,15000);
        }
        void pollStatus();
      }else{
        void Promise.all([getUsage(api,signal),history(api,signal)]).catch(e=>{
          if(!signal.aborted)error=applicationErrorMessage(e,'Could not load usage statistics.');
        });
      }
    });
    return ()=>{controller.abort();clearTimeout(statusTimer);service?.client.close();client=undefined;};
  });
  $effect(()=>{
    const id=selected;
    apps=[];appError='';appsLoading=false;
    if(!id || !client)return;
    const controller=new AbortController();
    const signal=AbortSignal.any([controller.signal,active.signal,connection.signal]);
    appsLoading=true;
    const request=client.apps(p=>p.sampleId=id);
    void connection.run(request.promise(),'Read application activity',{signal}).then(r=>{
      const value=unwrap(r.result);
      if(!signal.aborted)apps=[...value.rows];
    }).catch(e=>{if(!signal.aborted)appError=applicationErrorMessage(e,'Could not load application activity.');})
    .finally(()=>{if(!signal.aborted)appsLoading=false;});
    return ()=>controller.abort();
  });
  async function change(action:'enable'|'disable'|'rotate'|'more'){
    if(!client||pending)return;
    const signal=AbortSignal.any([active.signal,connection.signal]);
    const api=client;
    pending=true;error='';notice='';
    try{
      if(action==='more'){await history(api,signal,samples.at(-1)?.id);return;}
      const result=action==='rotate'
        ? await connection.run(api.rotateStatsToken().promise(),'Regenerate statistics link',{signal})
        : await connection.run(api.setReporting(p=>p.enabled=action==='enable').promise(),'Update reporting',{signal});
      unwrap(result.result);
      await getUsage(api,signal);
      if(!signal.aborted)notice=action==='rotate'?'Statistics link regenerated.':'Reporting preference saved.';
    }catch(e){if(!signal.aborted)error=applicationErrorMessage(e,'Could not confirm the change. Refresh to check the current state.');}
    finally{if(!signal.aborted)pending=false;}
  }
</script>

{#if section==='status'}
  <h2>System status</h2>
  {#if status}
    <p>Shell WebSocket connected. {status.active.users} users and {status.active.grains} grains have open sessions.</p>
    <p>Wildcard connection · {wildcard} <button onclick={()=>retry++}>Check again</button></p>
  {/if}
  {#if error}<p role="status">{error}</p>{/if}
  <ServerLog />
{:else}
  <h2>Usage statistics</h2>
  {#if error}<p role="alert">{error}</p><button onclick={()=>retry++}>Reload</button>{/if}
  {#if notice}<p role="status">{notice}</p>{/if}
  {#if usage}
    <h3>Usage reporting</h3>
    <p>Daily reports to the Sandstorm team include aggregate user, grain and application activity. Reporting is {usage.reporting===Reporting.ENABLED?'enabled':usage.reporting===Reporting.DISABLED?'disabled':'undecided'}.</p>
    {#if usage.reporting!==Reporting.ENABLED}<button name="enable-stats" disabled={pending} onclick={()=>change('enable')}>Enable reporting</button>{/if}
    {#if usage.reporting!==Reporting.DISABLED}<button name="disable-stats" disabled={pending} onclick={()=>change('disable')}>Disable reporting</button>{/if}
    <h3>JSON statistics</h3>
    {#if usage.statsToken}<label>Private statistics URL <input readonly value={location.origin+'/fetchStats/'+encodeURIComponent(usage.statsToken)} onclick={e=>e.currentTarget.select()} /></label>{/if}
    <p>Anyone with this link can read the usage history. Regenerating it revokes the previous link.</p>
    <button name="regenerate-stats-token" disabled={pending} onclick={()=>change('rotate')}>{usage.statsToken?'Regenerate link':'Create link'}</button>
    <h3>User and grain activity</h3>
    <p>Last five minutes · {usage.recent.users} users, {usage.recent.grains} grains</p>
    <p>Since the last sample · {usage.today.users} users, {usage.today.grains} grains</p>
  {:else if !error}<p>Loading statistics…</p>{/if}
  {#if samples.length}
    <div class="table-scroll"><table><caption>Activity history</caption>
      <thead><tr><th rowspan="2">Date</th><th colspan="4">Users</th><th colspan="4">Grains</th></tr>
      <tr>{#each [...periods,...periods] as period}<th>{period}</th>{/each}</tr></thead>
      <tbody>{#each samples as row (row.id)}<tr><th>{day(row.timestamp)}</th>
        {#each row.periods as count}<td>{count.users}</td>{/each}
        {#each row.periods as count}<td>{count.grains}</td>{/each}
      </tr>{/each}</tbody></table></div>
    {#if more}<button disabled={pending} onclick={()=>change('more')}>Load older samples</button>{/if}
    <h3>Application activity</h3>
    <label>Sample date <select bind:value={selected}>{#each samples as row}<option value={row.id}>{day(row.timestamp)}</option>{/each}</select></label>
    {#if appError}<p role="alert">{appError}</p>{:else if appsLoading}<p>Loading applications…</p>
    {:else if apps.length}
      <div class="table-scroll"><table><thead><tr><th rowspan="2">Application</th>{#each ['Owners','Shared users','Grains'] as group}<th colspan="4">{group}</th>{/each}</tr>
      <tr>{#each [...periods,...periods,...periods] as period}<th>{period}</th>{/each}</tr></thead>
      <tbody>{#each apps as app}<tr><th title={app.id}>{app.title}</th>
        {#each appMetrics as metric}{#each app.periods as count}<td>{count[metric]}</td>{/each}{/each}
      </tr>{/each}</tbody></table></div>
    {:else}<p>No application activity in this sample.</p>{/if}
  {:else if usage && !error}<p>No usage samples recorded yet.</p>{/if}
{/if}
<style>

  .table-scroll { overflow-x:auto; }
  th,td { padding:.35rem .6rem; text-align:right; }
  th:first-child { text-align:left; }
  caption { text-align:left; font-weight:600; }
  input { width:min(100%,32rem); }
</style>
