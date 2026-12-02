<script lang="ts">
  import ServerLog from './admin/ServerLog.svelte';
  import { onMount } from 'svelte';
  import Button from './components/ui/Button.svelte';
  import Panel from './components/ui/Panel.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import './styles.css';

  type Field = { name:string; label:string; type?:'password'|'email'|'number'|'textarea'|'smtp-mode'; optional?:boolean; initial?:string };
  const clients: Field[] = [{name:'client_id',label:'Client ID'},{name:'secret',label:'Client secret',type:'password'}];
  const methods: Record<string,{label:string;fields:Field[]}> = {
    github: {label:'GitHub',fields:clients}, google:{label:'Google',fields:clients},
    oidc:{label:'OpenID Connect',fields:[...clients,{name:'metadata',label:'Provider discovery document (JSON)',type:'textarea'}]},
    email:{label:'Email',fields:[{name:'hostname',label:'SMTP hostname'},{name:'port',label:'SMTP port',type:'number',initial:'587'},
      {name:'secure',label:'SMTP connection security',type:'smtp-mode'},
      {name:'ca_pem',label:'Additional trusted CA certificates (PEM)',type:'textarea',optional:true},
      {name:'sender',label:'Sender email address',type:'email'},{name:'username',label:'SMTP username',optional:true},{name:'password',label:'SMTP password',type:'password',optional:true}]},
    ldap:{label:'LDAP',fields:[{name:'url',label:'Directory URL (ldaps://)'},{name:'base',label:'Search base DN'},{name:'attribute',label:'Username attribute',initial:'uid'},
      {name:'bind_dn',label:'Search account DN'},{name:'password',label:'Search account password',type:'password'},{name:'ca',label:'Private CA certificate (PEM)',type:'textarea',optional:true}]},
    saml:{label:'SAML',fields:[{name:'endpoint',label:'Identity provider sign-in URL'},{name:'certificate',label:'Identity provider signing certificate (PEM)',type:'textarea'},
      {name:'entity_id',label:'Sandstorm entity ID',optional:true}]},
  };
  type SetupState = {account:{name:string;id:string;picture:string}|null;providers:Record<string,boolean>};
  let setup = $state<SetupState>();
  let token = $state('');
  let provider = $state('github');
  let busy = $state(true);
  let showLog = $state(false);
  let message = $state('');
  let problem = $state('');
  let enabled = $derived(Object.entries(setup?.providers || {}).filter(([,on])=>on).map(([key])=>methods[key]?.label || (key==='dev'?'Development accounts':key)));

  async function request(path:string,body:unknown={}) {
    const res=await fetch('/setup/'+path,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body),cache:'no-store'});
    if(!res.ok) {
      if(res.status===401) throw new Error('Setup access has expired or the link has already been used. Generate a new link with sandstorm admin-token.');
      const error=await res.json().catch(()=>null);
      throw new Error(error?.error || 'Setup request failed. Check the current setup state and try again.');
    }
    return res.status===204?undefined:await res.json();
  }
  async function run(work:()=>Promise<void>) {
    busy=true; problem=''; message='';
    try {await work();} catch(e) {problem=e instanceof Error?e.message:String(e);} finally {busy=false;}
  }
  onMount(()=>{
    token=location.pathname.match(/^\/setup\/token\/([0-9a-f]{40})$/)?.[1] || '';
    history.replaceState(null,'','/setup');
    if(token) busy=false;
    else void run(async()=>{setup=await request('status');});
  });
  function activate() {
    return run(async()=>{await request('redeem',{token});token='';setup=await request('status');});
  }
  function save(form:HTMLFormElement) {
    const fields:Record<string,unknown>=Object.fromEntries(new FormData(form));
    if(provider==='email') {
      fields.port=Number(fields.port);
      if(fields.secure==='') delete fields.secure;
      else fields.secure=fields.secure==='implicit';
    }
    void run(async()=>{
      await request('provider',{...fields,provider});
      form.reset();
      setup=await request('status');
      message=methods[provider].label+' sign-in enabled.';
    });
  }
  function claim() {
    const account=setup?.account;
    if(account) void run(async()=>{await request('claim',{account:account.id}); location.replace('/account');});
  }
</script>
<svelte:head><title>Set up Sandstorm</title></svelte:head>
<main>
  <h1>Set up Sandstorm</h1>
  {#if problem}<p class="error" role="alert">{problem}</p>{/if}
  {#if message}<p role="status">{message}</p>{/if}
  {#if token}
    <Panel><p>Use this one-time link to configure sign-in and choose the administrator account.</p>
      <Button onclick={activate} disabled={busy}>Begin setup</Button></Panel>
  {:else if setup}
    <Panel><h2>Administrator account</h2>
      {#if setup.account}
        <p>{#if setup.account.picture}<img src={setup.account.picture} alt="" />{/if}<strong>{setup.account.name}</strong><br/><small>{setup.account.id}</small></p>
        <Button disabled={busy} onclick={claim}>Grant administrator access to {setup.account.name}</Button>
      {:else if enabled.length}
        <p>Sign in with the account that should administer this installation.</p><a href="/login?setup=1">Sign in to Sandstorm</a>
      {:else}<p>Configure a sign-in method below to create your administrator account.</p>{/if}
    </Panel>
    <Panel><h2>Sign-in methods</h2>
      {#if enabled.length}<p>Enabled: {enabled.join(', ')}</p>{/if}
      <label for="setup-provider">Configure provider</label>
      <select id="setup-provider" bind:value={provider} disabled={busy}>{#each Object.entries(methods) as [id,m]}<option value={id}>{m.label}</option>{/each}</select>
      {#key provider}
      <form onsubmit={e=>{e.preventDefault();save(e.currentTarget);}}>
        {#if ['github','google','oidc'].includes(provider)}<p>Callback URL <code>{location.origin}/_oauth/{provider}</code></p>{/if}
        {#if provider==='saml'}<p><a href="/auth/saml/metadata" target="_blank" rel="noreferrer">Sandstorm service provider metadata</a></p>{/if}
        {#each methods[provider].fields as field}
          <label for={'setup-'+field.name}>{field.label}{field.optional?' (optional)':''}</label>
          {#if field.type==='textarea'}<textarea name={field.name} id={'setup-'+field.name} required={!field.optional} disabled={busy} rows="4"></textarea>
          {:else if field.type==='smtp-mode'}
            <select name={field.name} id={'setup-'+field.name} disabled={busy}>
              <option value="">Automatic (legacy configuration)</option>
              <option value="implicit">Implicit TLS</option>
              <option value="starttls">STARTTLS</option>
            </select>
            <small>In STARTTLS mode, credentials or additional CA certificates require a TLS upgrade. Anonymous connections without an additional CA upgrade when the relay offers STARTTLS.</small>
          {:else}<TextInput id={'setup-'+field.name} name={field.name} type={field.type || 'text'} required={!field.optional} disabled={busy} value={field.initial || ''} autocomplete={field.type==='password'?'new-password':'off'} />{/if}
        {/each}
        <Button type="submit" disabled={busy}>Enable {methods[provider].label} sign-in</Button>
      </form>{/key}
    </Panel>
  {:else if busy}<LoadingStatus label="Loading setup…" />{/if}
  <details bind:open={showLog}>
    <summary>Setup diagnostics</summary>
    {#if showLog}<ServerLog {token}/>{/if}
  </details>
</main>
<style>
  main {max-width:38rem;margin:2rem auto;padding:0 1rem;display:grid;gap:1rem}
  h1,h2 {margin:0} h2{font-size:1.15rem} p{margin:.65rem 0} label{display:block;margin:.6rem 0 .2rem}
  small,code{overflow-wrap:anywhere;color:var(--ss-muted)}
  img{width:1.5rem;height:1.5rem;border-radius:2px;vertical-align:middle;margin-right:.4rem}
  select,textarea{width:100%;padding:.5rem;font:inherit;border:1px solid var(--ss-control-border);border-radius:var(--ss-radius-control)}
  form :global(.scope){margin-top:1rem} .error{color:var(--ss-danger)}
</style>
