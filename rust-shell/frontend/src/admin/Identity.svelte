<script lang="ts">
  import { untrack } from 'svelte';
  import Modal from '../components/ui/Modal.svelte';
  import Button from '../components/ui/Button.svelte';
  import Panel from '../components/ui/Panel.svelte';
  import LoadingStatus from '../components/ui/LoadingStatus.svelte';
  import { AdminIdentity, AdminIdentity_Kind as Kind, type AdminIdentity_Edit, type AdminIdentity_Saved, type AdminIdentity$Client } from '../generated/shell';
  import type { ShellConnection } from '../lib/connection';
  import { unwrap, applicationErrorMessage } from '../lib/results';

  let { section, connection }: {section:string; connection:ShellConnection} = $props();
  const labels = {
    clientId:'Client ID', serverUrl:'Issuer URL', clientAuthMethod:'Client authentication',
    ldapNamespace:'Directory identity namespace', ldapUrl:'Directory URL (ldaps://)', ldapBase:'Search base DN', ldapSearchUsername:'Username attribute',
    ldapFilter:'Search filter', ldapNameField:'Name attribute', ldapEmailField:'Email attribute',
    ldapSearchBindDn:'Search account bind DN', ldapCaCert:'CA certificates (PEM)',
    samlEntryPoint:'Sign-in URL', samlLogout:'Logout URL', samlEntityId:'Service provider entity ID',
    samlPublicCert:'Identity provider signing certificate (PEM)', hostname:'SMTP hostname',
    smtpTlsMode:'SMTP connection security', smtpCaPem:'Additional trusted CA certificates (PEM)',
    username:'SMTP username', returnAddress:'Return email address'
  };
  type Key = keyof typeof labels;
  const keys = Object.keys(labels) as Key[];
  const titles = {
    [Kind.EMAIL_TOKEN]:'Passwordless email', [Kind.GOOGLE]:'Google', [Kind.GITHUB]:'GitHub',
    [Kind.LDAP]:'LDAP', [Kind.OIDC]:'OpenID Connect', [Kind.SAML]:'SAML', [Kind.SMTP]:'Outgoing email'
  };
  const fields:Record<Kind,Key[]> = {
    [Kind.EMAIL_TOKEN]:[], [Kind.GOOGLE]:['clientId'], [Kind.GITHUB]:['clientId'],
    [Kind.OIDC]:['serverUrl','clientId','clientAuthMethod'],
    [Kind.LDAP]:['ldapNamespace','ldapUrl','ldapSearchBindDn','ldapBase','ldapSearchUsername','ldapNameField','ldapEmailField','ldapFilter','ldapCaCert'],
    [Kind.SAML]:['samlEntityId','samlEntryPoint','samlLogout','samlPublicCert'],
    [Kind.SMTP]:['hostname','smtpTlsMode','smtpCaPem','username','returnAddress']
  };
  function row(saved: AdminIdentity_Saved) {
    const config = saved.config;
    const values = {} as Record<Key,string>;
    for (const key of keys) values[key] = config[key];
    if (config.kind === Kind.SMTP && !values.returnAddress) values.returnAddress = 'support@' + location.hostname;
    return {kind:config.kind, values, port:config.port, enabled:saved.enabled, hasSecret:saved.hasSecret, resetFrom:saved.resetFrom};
  }
  type Row = ReturnType<typeof row>;
  let rows = $state<Row[]>([]);
  let draft = $state<Row|null>(null);
  let mainUrl = $state('');
  let secret = $state('');
  let clearSecret = $state(false);
  let refreshDiscovery = $state(false);
  let recipient = $state('');
  let pending = $state(false);
  let signOutKind = $state<Kind>();
  let signOutTrigger = $state<HTMLElement>();
  let loading = $state(true);
  let error = $state('');
  let notice = $state('');
  let reload = $state(0);
  let form = $state<HTMLFormElement>();
  let service: AdminIdentity$Client | undefined;
  let generation = 0;
  function select(item:Row) {
    draft = {...item, values:{...item.values}};
    secret = ''; clearSecret = false; refreshDiscovery=false; recipient = ''; error = ''; notice = '';
  }
  async function read(client:AdminIdentity$Client, conn:ShellConnection, version:number, kind?:Kind) {
    const reply = await conn.run(client.read().promise(), 'Read identity configuration');
    const state = unwrap(reply.result);
    if (version !== generation) return;
    rows = [...state.entries].map(row);
    mainUrl = state.mainUrl;
    const selected = rows.find(r=>r.kind===kind);
    if (selected) select(selected);
  }
  $effect(()=>{
    const page = section, conn = connection;
    reload;
    const version = ++generation;
    let client:AdminIdentity$Client | undefined;
    untrack(()=>{
      signOutKind=undefined; draft=null; rows=[]; secret=''; recipient=''; loading=true; pending=false; notice=''; error='';
      void (async()=>{
        try {
          client = service = conn.account.adminIdentity().getService(AdminIdentity);
          await read(client, conn, version, page==='email' ? Kind.SMTP : undefined);
        } catch(e) {
          if (generation===version) error=applicationErrorMessage(e,'Could not load identity configuration.');
        } finally { if (generation===version) loading=false; }
      })();
    });
    return ()=>{ ++generation; client?.client.close(); service=undefined; };
  });
  function encode(out:AdminIdentity_Edit, item:Row) {
    const config=out._initConfig();
    config.kind=item.kind;
    out.refreshDiscovery=item.kind===Kind.OIDC && refreshDiscovery;
    config.port=item.port || 0;
    const saved = rows.find(row=>row.kind===item.kind);
    for (const key of fields[item.kind]) {
      if ((key==='smtpTlsMode' || key==='smtpCaPem') && item.values[key]===saved?.values[key]) continue;
      config[key]=item.values[key];
    }
    if (clearSecret || secret) out.replaceSecret=clearSecret?'':secret;
    else out.keepSecret=true;
  }
  async function signOutProvider() {
    const kind = signOutKind, client = service, version = generation;
    if (kind === undefined || !client || pending) return;
    pending = true;
    notice = ''; error = '';
    try {
      const request = client.signOutProvider(p => { p.kind = kind; });
      unwrap((await connection.run(request.promise(), 'Sign out users', {timeoutMs:null})).result);
      if (version === generation) notice = 'Signed out all accounts that can sign in with ' + titles[kind] + '.';
    } catch (e) {
      if (version === generation) error = applicationErrorMessage(e, 'Could not confirm whether users were signed out.');
    } finally {
      if (version === generation) { pending = false; signOutKind = undefined; }
    }
  }
  async function submit(action:'save'|'disable'|'test') {
    const item=draft, client=service, version=generation;
    if (!item || !client || pending) return;
    if (action==='test' && !form?.reportValidity()) return;
    if (action==='disable' && item.kind===Kind.SMTP &&
        !window.confirm('Disable outgoing SMTP? This affects sign-in emails, invitations, and mail from apps.')) return;
    pending=true; notice=''; error='';
    try {
      const request=action==='disable' ? client.disable(p=>{p.kind=item.kind;})
        : action==='test' ? client.testSend(p=>{encode(p._initEdit(),item);p.recipient=recipient.trim();})
        : client.save(p=>encode(p._initEdit(),item));
      unwrap((await connection.run(request.promise(),'Update identity configuration',{timeoutMs:null})).result);
      if(version!==generation) return;
      if(action==='test') { notice='The relay accepted the test email for '+recipient.trim()+'.'; return; }
      secret=''; clearSecret=false;
      await read(client,connection,version,item.kind);
      if(version===generation) notice=action==='disable'?'Disabled.':'Configuration saved.';
    } catch(e) {
      if(version===generation) error=applicationErrorMessage(e,action==='test'?'Delivery could not be confirmed. Check the relay before trying again.':'Could not confirm the change. Reload to check the saved configuration.');
    } finally {if(version===generation) pending=false;}
  }
  const secretLabel=$derived(draft?.kind===Kind.SMTP?'SMTP password':draft?.kind===Kind.LDAP?'Search account password':'Client secret');
  const needsSecret=$derived(draft && [Kind.SMTP,Kind.LDAP,Kind.GOOGLE,Kind.GITHUB,Kind.OIDC].some(k=>k===draft?.kind)
    && !(draft.kind===Kind.OIDC && draft.values.clientAuthMethod==='none'));
</script>
<Panel>
  {#if loading}<LoadingStatus label="Loading configuration…" />
  {:else if !rows.length}
    <Button variant="secondary" onclick={()=>reload++}>Retry</Button>
  {:else}
    {#if section!=='email'}
      <h1>Sign-in methods</h1>
      <ul aria-label="Login providers">
        {#each rows.filter(r=>r.kind!==Kind.SMTP) as item (item.kind)}
          <li><div><strong>{titles[item.kind]}</strong><small>{item.enabled?'Enabled':'Disabled'}</small></div>
            <div class="actions">
              <Button variant="secondary" disabled={pending} aria-label={'Configure '+titles[item.kind]} onclick={()=>select(item)}>Configure</Button>
              <Button variant="secondary" disabled={pending} aria-label={'Sign out '+titles[item.kind]+' users'}
                onclick={event => { signOutTrigger = event.currentTarget; signOutKind = item.kind; }}>Sign out users…</Button>
            </div>
          </li>
        {/each}
      </ul>
      {#if signOutKind !== undefined}
        {@const provider = titles[signOutKind]}
        <Modal bind:open={() => signOutKind !== undefined, open => { if (!open) signOutKind = undefined; }}
          title={'Sign out ' + provider + ' users?'} returnFocus={signOutTrigger} busy={pending}
          description={'This ends all Sandstorm sessions for accounts that have ' + provider + ' as a sign-in method, even if they signed in another way. This includes your account if you use this method. Users can sign in again.'}>
          <Button variant="secondary" disabled={pending} onclick={() => signOutKind = undefined}>Cancel</Button>
          <Button variant="danger" disabled={pending} onclick={signOutProvider}>Sign out users</Button>
        </Modal>
      {/if}
    {/if}
    {#if draft}
      <form bind:this={form} onsubmit={e=>{e.preventDefault();void submit('save');}}>
        <fieldset disabled={pending}>
          <legend>{titles[draft.kind]}</legend>
          {#if draft.resetFrom}<p>Sign-in was disabled when the server moved from {draft.resetFrom}. Update the registered callback before enabling it.</p>{/if}
          {#if draft.kind===Kind.EMAIL_TOKEN}
            <p>Send a one-time sign-in code to the user’s email address.</p>
            {#if !rows.find(r=>r.kind===Kind.SMTP)?.enabled}<p>Configure <a href="/admin/email">outgoing email</a> to deliver sign-in codes.</p>{/if}
          {:else if draft.kind===Kind.SMTP}
            <p>{draft.enabled?'A relay is saved for outgoing mail.':'No outgoing SMTP relay is saved.'}</p>
          {:else if draft.kind===Kind.SAML}
            <p><a href="/auth/saml/metadata">Service provider metadata</a></p>
            <dl>
              <dt>Assertion consumer URL</dt><dd><code>{location.origin}/auth/saml/callback</code></dd>
              <dt>Single logout URL</dt><dd><code>{location.origin}/auth/saml/logout</code></dd>
            </dl>
          {:else if draft.kind===Kind.LDAP}
            <p>Keep the same namespace when moving this directory. Choose a new namespace when replacing it with a different directory.</p>
          {:else}
            {#if draft.kind===Kind.GOOGLE}<p>Authorized JavaScript origin <code>{mainUrl}</code></p>{/if}
            <p>Register this callback URL with the provider <code>{mainUrl}/_oauth/{draft.kind===Kind.GOOGLE?'google':draft.kind===Kind.GITHUB?'github':'oidc'}</code></p>
          {/if}
          {#each fields[draft.kind] as key (key)}
            <label>{labels[key]}
              {#if key==='clientAuthMethod'}
                <select bind:value={draft.values[key]}>
                  <option value="client_secret_basic">Client secret (HTTP Basic)</option>
                  <option value="client_secret_post">Client secret (POST body)</option>
                  <option value="none">None (public client)</option>
                </select>
              {:else if key==='smtpTlsMode'}
                <select bind:value={draft.values[key]}>
                  <option value="">Automatic (legacy configuration)</option>
                  <option value="implicit">Implicit TLS</option>
                  <option value="starttls">STARTTLS</option>
                </select>
              {:else if key==='smtpCaPem' || key==='ldapCaCert' || key==='samlPublicCert'}
                <textarea required={key==='samlPublicCert'} rows="5" spellcheck="false" bind:value={draft.values[key]}></textarea>
              {:else}
                <input type={key==='returnAddress'?'email':'text'} required={!['username','ldapNamespace','ldapFilter','samlLogout'].includes(key)} bind:value={draft.values[key]} />
              {/if}
            </label>
            {#if key==='smtpTlsMode'}<small>In STARTTLS mode, credentials or additional CA certificates require a TLS upgrade. Anonymous connections without an additional CA upgrade when the relay offers STARTTLS.</small>{/if}
            {#if key==='hostname'}<label>SMTP port<input type="number" min="1" max="65535" required bind:value={draft.port} /></label>{/if}
          {/each}
          {#if draft.kind===Kind.OIDC}
            <label class="check"><input type="checkbox" bind:checked={refreshDiscovery} /> Refresh provider metadata from the issuer</label>
          {/if}
          {#if needsSecret}
            <label>{secretLabel}<input type="password" autocomplete="new-password" bind:value={secret} disabled={clearSecret}
                placeholder={draft.hasSecret?'Leave blank to keep the saved credential':''} /></label>
            {#if draft.kind===Kind.SMTP && draft.hasSecret}
              <label class="check"><input type="checkbox" bind:checked={clearSecret} /> Remove saved password</label>
            {/if}
          {/if}
          <div class="actions">
            <Button type="submit">{draft.enabled || draft.kind===Kind.SMTP?'Save configuration':'Enable '+titles[draft.kind]}</Button>
            {#if draft.enabled}<Button variant="danger" onclick={()=>submit('disable')}>Disable {titles[draft.kind]}</Button>{/if}
          </div>
        </fieldset>
      </form>
      {#if draft.kind===Kind.SMTP}
        <form onsubmit={e=>{e.preventDefault();void submit('test');}}>
          <fieldset disabled={pending}><legend>Test outgoing email</legend>
            <label>Test recipient<input type="email" required bind:value={recipient} /></label>
            <Button type="submit" variant="secondary">Send test email</Button>
            <small>The test uses the form values without saving them.</small>
          </fieldset>
        </form>
      {/if}
    {/if}
  {/if}
  {#if error}<p role="alert">{error}</p>{/if}
  {#if notice}<p role="status">{notice}</p>{/if}
</Panel>
<style>
  ul {padding:0; margin:0; list-style:none;}
  li {display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:1rem;padding:.5rem 0;border-bottom:1px solid var(--ss-control-border);}
  small {display:block;margin-top:.2rem;}
  form {max-width:42rem; margin:1rem 0;}
  fieldset {padding:0;border:0;min-width:0;}
  legend {font-weight:650;font-size:var(--ss-text-title);}
  label {display:grid;gap:.25rem;margin:.75rem 0;}
  input, textarea, select {font:inherit;color:inherit;background:var(--ss-surface);padding:.45rem;border:1px solid var(--ss-control-border);border-radius:var(--ss-radius-control);min-width:0;}
  .check, .actions {display:flex;align-items:center;gap:.5rem;flex-wrap:wrap;}
  dd { margin: .2rem 0 .7rem; }
  code {overflow-wrap:anywhere;}
</style>
