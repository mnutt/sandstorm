<script lang="ts">
  import sandstormLogo from '../sandstorm-logo.svg?no-inline';
  import { AdminConfiguration, type AdminConfiguration_State, type AdminConfiguration$Client } from '../generated/shell';
  import { adminPages, isAdminSection } from '../lib/admin-pages';
  import type { ShellConnection } from '../lib/connection';
  import { applicationErrorMessage, unwrap } from '../lib/results';
  import LoadingStatus from '../components/ui/LoadingStatus.svelte';
  import Panel from '../components/ui/Panel.svelte';
  import Button from '../components/ui/Button.svelte';

  let {section, connection}: {section:string; connection:ShellConnection} = $props();

  // Detach editable fields from the RPC response and its message arena.
  function pick<T, K extends keyof T>(value:T, ...keys:K[]):Pick<T,K> {
    const selected = {} as Pick<T,K>;
    for (const key of keys) selected[key] = value[key];
    return selected;
  }
  function unpack(value:AdminConfiguration_State) {
    return {
      appSources:pick(value.appSources, 'revision', 'appMarketUrl', 'appUpdatesEnabled', 'appIndexUrl'),
      maintenance:pick(value.maintenance, 'revision', 'adminAlert', 'adminAlertTime', 'adminAlertUrl'),
      networking:pick(value.networking, 'revision', 'ipBlacklist'),
      personalization:pick(value.personalization, 'revision', 'serverTitle', 'splashUrl', 'signupDialog', 'termsUrl', 'privacyUrl', 'whitelabelCustomLoginProviderName', 'whitelabelHideSendFeedback', 'whitelabelHideTroubleshooting', 'whiteLabelHideAbout', 'whitelabelUseServerTitleForHomeText'),
      organization:pick(value.organization, 'revision', 'emailEnabled', 'emailDomain', 'googleEnabled', 'googleDomain', 'ldapEnabled', 'samlEnabled', 'oidcEnabled', 'disallowGuests', 'shareContacts'),
      hostingManagement:pick(value.hostingManagement, 'revision', 'quotaEnabled', 'quotaLdapAttribute', 'billingPromptUrl'),
      providers:pick(value.providers, 'emailToken', 'google', 'ldap', 'saml', 'oidc'),
      logoUrl:value.logoUrl, defaultIpBlacklist:value.defaultIpBlacklist,
    };
  }
  let draft = $state<ReturnType<typeof unpack>>();
  let saved = $state('');
  let busy = $state(false);
  let error = $state('');
  let notice = $state('');
  let revision = $state(0);
  let generation = 0;

  function snapshot(value:ReturnType<typeof unpack>) {
    const {logoUrl, ...settings} = value;
    return JSON.stringify(settings);
  }
  let client:AdminConfiguration$Client | undefined;
  $effect(() => {
    section; revision;
    const current = ++generation;
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal,connection.signal]);
    draft=undefined; busy=false; error=''; notice='';
    let handle:AdminConfiguration$Client | undefined;
    void (async () => {
      try {
        handle=client=connection.account.adminConfiguration().getService(AdminConfiguration);
        const data=unwrap((await connection.run(handle.read().promise(),'Read configuration',{signal})).result);
        if (!signal.aborted) { draft=unpack(data); saved=snapshot(draft); }
      } catch(e) { if (generation===current) error=applicationErrorMessage(e,'Could not load the server configuration.'); }
    })();
    return () => { ++generation; controller.abort(); handle?.client.close(); client=undefined; };
  });

  function restore() {
    if (!draft) return;
    if (section==='app-sources') draft.appSources={...draft.appSources,appMarketUrl:'https://apps.sandstorm.io', appIndexUrl:'https://app-index.sandstorm.io', appUpdatesEnabled:true};
    if (section==='networking') draft.networking.ipBlacklist=draft.defaultIpBlacklist;
    if (section==='hosting-management') draft.hostingManagement={...draft.hostingManagement,quotaEnabled:false, quotaLdapAttribute:'quota', billingPromptUrl:''};
    notice=''; error='';
  }

  async function save(event:SubmitEvent) {
    event.preventDefault();
    if (!draft || busy || !client) return;
    const current=generation, value=draft;
    busy=true; notice=''; error='';
    try {
      const api=client;
      let time=value.maintenance.adminAlertTime.trim();
      if (section==='maintenance' && time) {
        let date=new Date(time);
        if (!Number.isFinite(date.getTime())) date=new Date(new Date().toLocaleDateString()+' '+time);
        if (!Number.isFinite(date.getTime())) { error='Enter a date and time, or a local time for today.'; return; }
        time=date.toISOString();
      }
      const request=
        section==='app-sources' ? api.saveAppSources(p=>Object.assign(p._initSettings(), value.appSources)) :
        section==='maintenance' ? api.saveMaintenance(p=>Object.assign(p._initSettings(), {...value.maintenance,adminAlertTime:time})) :
        section==='networking' ? api.saveNetworking(p=>Object.assign(p._initSettings(), value.networking)) :
        section==='personalization' ? api.savePersonalization(p=>Object.assign(p._initSettings(), value.personalization)) :
        section==='organization' ? api.saveOrganization(p=>Object.assign(p._initSettings(), value.organization)) :
        section==='hosting-management' ? api.saveHostingManagement(p=>Object.assign(p._initSettings(), value.hostingManagement)) :
        undefined;
      if (!request) throw new Error('Unknown configuration section');
      unwrap((await connection.run(request.promise(),'Save configuration')).result);
      if (current!==generation) return;
      const latest=unwrap((await connection.run(api.read().promise(),'Read saved configuration')).result);
      if (current!==generation) return;
      draft=unpack(latest); saved=snapshot(draft); notice='Saved changes.';
      window.dispatchEvent(new Event('sandstorm-configuration-changed'));
    } catch(e) {
      if (current===generation) error=applicationErrorMessage(e,'Could not confirm the change. Reload to check the saved settings.');
    } finally { if (current===generation) busy=false; }
  }

  async function changeLogo(file?:File) {
    if (!draft || busy || !client) return;
    const current=generation;
    busy=true; error=''; notice='';
    try {
      const api=client;
      if (file && file.size>65536) { error='Choose a PNG or JPEG up to 64 KiB.'; return; }
      const bytes=file ? await file.arrayBuffer() : undefined;
      if (generation!==current) return;
      const request=bytes ? api.uploadLogo(p=>p._initContent(bytes.byteLength).copyBuffer(bytes)) : api.resetLogo();
      unwrap((await connection.run(request.promise(),'Change sign-in logo')).result);
      window.dispatchEvent(new Event('sandstorm-configuration-changed'));
      const data=unwrap((await connection.run(api.read().promise(),'Read sign-in logo')).result);
      if (generation===current) { draft.logoUrl=data.logoUrl; notice=file?'Uploaded logo.':'Restored default logo.'; }
    } catch(e) {
      if (generation===current) error=applicationErrorMessage(e,'Could not confirm the logo change. Reload to check the saved logo.');
    } finally { if (generation===current) busy=false; }
  }
</script>

<Panel aria-labelledby="configuration-title">
  <h2 id="configuration-title">{isAdminSection(section) ? adminPages[section][0] : 'Configuration'}</h2>
  {#if error}<p role="alert">{error}</p><Button variant="secondary" disabled={busy} onclick={()=>revision++}>Reload settings</Button>{/if}
  {#if notice}<p role="status">{notice}</p>{/if}
  {#if !draft}
    {#if !error}<LoadingStatus label="Loading configuration…" />{/if}
  {:else}
    <form onsubmit={save}>
      <fieldset disabled={busy} aria-labelledby="configuration-title">
        {#if section==='app-sources'}
          <label>App market URL<input name="appMarketUrl" type="url" bind:value={draft.appSources.appMarketUrl} /></label>
          <label class="check"><input name="appUpdatesEnabled" type="checkbox" bind:checked={draft.appSources.appUpdatesEnabled} /> Enable app update notifications</label>
          {#if draft.appSources.appUpdatesEnabled}
            <label>App index URL<input name="appIndexUrl" type="url" bind:value={draft.appSources.appIndexUrl} /></label>
          {/if}
        {:else if section==='maintenance'}
          <p>Leave the message empty to clear the banner. $TIME and $DATE show the scheduled time in each reader’s timezone. $IN_COUNTDOWN counts down and disappears one hour after maintenance starts.</p>
          <label>Message text<input name="adminAlert" type="text" bind:value={draft.maintenance.adminAlert} /></label>
          <label>Maintenance time<input name="adminAlertTime" type="text" bind:value={draft.maintenance.adminAlertTime} /></label>
          <label>Link URL (optional)<input name="adminAlertUrl" type="text" inputmode="url" bind:value={draft.maintenance.adminAlertUrl} /></label>
        {:else if section==='networking'}
          <p>Enter one IPv4 or IPv6 address or CIDR range per line to block server-side requests to those networks.</p>
          <label>Server-side request IP blacklist<textarea name="ipBlacklist" rows="9" spellcheck="false" bind:value={draft.networking.ipBlacklist}></textarea></label>
        {:else if section==='personalization'}
          <label>Server title<input name="serverTitle" type="text" bind:value={draft.personalization.serverTitle} /></label>
          <p>Host the optional splash page on this server’s wildcard domain.</p>
          <label>Splash URL<input name="splashUrl" type="url" bind:value={draft.personalization.splashUrl} /></label>
          <label>Signup dialog<input name="signupDialog" type="text" bind:value={draft.personalization.signupDialog} /></label>
          <label>Terms of service URL<input name="termsUrl" type="text" inputmode="url" bind:value={draft.personalization.termsUrl} /></label>
          <label>Privacy policy URL<input name="privacyUrl" type="text" inputmode="url" bind:value={draft.personalization.privacyUrl} /></label>
          <label>Custom LDAP and SAML login button text<input name="whitelabelCustomLoginProviderName" type="text" bind:value={draft.personalization.whitelabelCustomLoginProviderName} /></label>
          <label class="check"><input name="whitelabelHideSendFeedback" type="checkbox" bind:checked={draft.personalization.whitelabelHideSendFeedback} /> Hide Send feedback</label>
          <label class="check"><input name="whitelabelHideTroubleshooting" type="checkbox" bind:checked={draft.personalization.whitelabelHideTroubleshooting} /> Hide troubleshooting button</label>
          <label class="check"><input name="whiteLabelHideAbout" type="checkbox" bind:checked={draft.personalization.whiteLabelHideAbout} /> Hide About Sandstorm links</label>
          <label class="check"><input name="whitelabelUseServerTitleForHomeText" type="checkbox" bind:checked={draft.personalization.whitelabelUseServerTitleForHomeText} /> Use server title for the home link</label>
          <h3>Sign-in logo</h3>
          <img class="logo" src={draft.logoUrl || sandstormLogo} alt="Current sign-in logo" />
          <label>Upload a PNG or JPEG (up to 64 KiB)
            <input type="file" accept="image/png,image/jpeg" onchange={e=>{const file=e.currentTarget.files?.[0]; e.currentTarget.value=''; if (file) void changeLogo(file);}} />
          </label>
          <Button variant="secondary" disabled={!draft.logoUrl || busy} onclick={()=>changeLogo()}>Use default logo</Button>
        {:else if section==='organization'}
          <p>Choose which credentials grant organization membership. Enable the corresponding login provider before selecting it here.</p>
          <label class="check"><input name="emailEnabled" type="checkbox" bind:checked={draft.organization.emailEnabled} disabled={!draft.providers.emailToken} /> Email-token organization membership</label>
          <label>Email domain<input name="emailDomain" type="text" disabled={!draft.providers.emailToken} bind:value={draft.organization.emailDomain} /></label>
          <label class="check"><input name="googleEnabled" type="checkbox" bind:checked={draft.organization.googleEnabled} disabled={!draft.providers.google} /> Google organization membership</label>
          <label>Google Workspace domain<input name="googleDomain" type="text" disabled={!draft.providers.google} bind:value={draft.organization.googleDomain} /></label>
          <label class="check"><input name="ldapEnabled" type="checkbox" bind:checked={draft.organization.ldapEnabled} disabled={!draft.providers.ldap} /> LDAP organization membership</label>
          <label class="check"><input name="samlEnabled" type="checkbox" bind:checked={draft.organization.samlEnabled} disabled={!draft.providers.saml} /> SAML organization membership</label>
          <label class="check"><input name="oidcEnabled" type="checkbox" bind:checked={draft.organization.oidcEnabled} disabled={!draft.providers.oidc} /> OpenID Connect organization membership</label>
          <label class="check"><input name="disallowGuests" type="checkbox" bind:checked={draft.organization.disallowGuests} /> Disallow guests</label>
          <label class="check"><input name="shareContacts" type="checkbox" bind:checked={draft.organization.shareContacts} /> Share contacts among organization members</label>
        {:else if section==='hosting-management'}
          <p>LDAP supplies user storage quotas. The prompt URL can direct users to your hosting service when they reach their limit.</p>
          <label class="check"><input name="quotaEnabled" type="checkbox" bind:checked={draft.hostingManagement.quotaEnabled} /> Enable quota for users</label>
          {#if draft.hostingManagement.quotaEnabled}
          <label>LDAP quota attribute<input name="quotaLdapAttribute" type="text" bind:value={draft.hostingManagement.quotaLdapAttribute} /></label>
          <label>Billing prompt URL<input name="billingPromptUrl" type="text" inputmode="url" bind:value={draft.hostingManagement.billingPromptUrl} /></label>
          {/if}
        {/if}
        <div class="buttons">
          <Button type="submit" disabled={busy || snapshot(draft)===saved}>{section==='maintenance'?'Set message':'Save'}</Button>
          {#if ['networking','hosting-management','app-sources'].includes(section)}
            <Button variant="secondary" disabled={busy} onclick={restore}>Restore defaults</Button>
          {/if}
        </div>
      </fieldset>
    </form>
  {/if}
</Panel>

<style>
  fieldset {display:grid; gap:.8rem; max-width:42rem; min-width:0; border:0; padding:0; margin:0}
  h2 {font-size:var(--ss-text-title); font-weight:600; margin:0 0 1rem}
  p, h3 {margin:0}
  label {display:grid; gap:.25rem}
  .check, .buttons {display:flex; align-items:center; gap:.5rem}
  input:not([type=checkbox]), textarea {font:inherit; padding:.45rem; min-width:0; border:1px solid var(--ss-control-border); border-radius:var(--ss-radius-control)}
  textarea {font-family:monospace}
  .logo {max-width:12rem; max-height:5rem}
  [role=alert] {color:var(--ss-danger)}
  [role=status], [role=alert] {margin-bottom:.75rem}
</style>
