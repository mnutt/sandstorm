<script lang="ts">
  import { onMount } from 'svelte';
  import { AdminCertificates, type AdminCertificates$Client, type AdminCertificates_Status, type Empty, type Failure } from '../generated/shell';
  import type { ShellConnection } from '../lib/connection';
  import { applicationErrorMessage, unwrap } from '../lib/results';
  import Panel from '../components/ui/Panel.svelte';
  import Button from '../components/ui/Button.svelte';

  let { connection }: { section: string; connection: ShellConnection } = $props();
  const providers: Record<string, [string, string]> = {
    cloudflare: ['Cloudflare', '{"token":"…"}'],
    desec: ['deSEC', '{"token":"…"}'],
    digitalocean: ['DigitalOcean', '{"token":"…"}'],
    dnsimple: ['DNSimple', '{"account":"…","token":"…"}'],
    duckdns: ['DuckDNS', '{"token":"…"}'],
    gandi: ['Gandi', '{"token":"…"}'],
    godaddy: ['GoDaddy', '{"key":"…","secret":"…"}'],
    gcp: ['Google Cloud DNS', '{"projectId":"…","credentials":{"client_email":"…","private_key":"…"}}'],
    namecheap: ['Namecheap', '{"apiUser":"…","apiKey":"…","clientIp":"…"}'],
    namedotcom: ['Name.com', '{"username":"…","token":"…"}'],
    powerdns: ['PowerDNS', '{"baseUrl":"https://dns.example/api/v1/servers/localhost","token":"…"}'],
    route53: ['Amazon Route 53', '{"accessKeyId":"…","secretAccessKey":"…"}'],
    vultr: ['Vultr', '{"token":"…"}'],
  };
  let service: AdminCertificates$Client;
  let status = $state.raw<AdminCertificates_Status>();
  let busy = $state('');
  let error = $state('');
  let readError = $state('');
  let notice = $state('');
  let directory = $state('https://acme-v02.api.letsencrypt.org/directory');
  let email = $state('');
  let terms = $state<string | null>(null);
  let provider = $state('cloudflare');
  let options = $state('');
  let keyFiles = $state<FileList>();
  let chainFiles = $state<FileList>();
  let revision = 0;
  let active = false;

  function date(millis: bigint) {
    return millis ? new Date(Number(millis)).toLocaleString() : 'Unavailable';
  }

  async function refresh() {
    if (!active) return;
    const current = ++revision;
    try {
      const response = await connection.run(service.read().promise(), 'Read certificate status');
      const next = unwrap(response.result);
      if (current === revision) {
        status = next;
        readError = '';
      }
    } catch (e) {
      if (current === revision) {
        status = undefined;
        readError = applicationErrorMessage(e, 'Could not read certificate status.');
      }
    }
  }

  onMount(() => {
    active = true;
    service = connection.account.adminCertificates().getService(AdminCertificates);
    void refresh();
    const timer = setInterval(() => { if (!document.hidden) void refresh(); }, 15000);
    return () => { active = false; clearInterval(timer); ++revision; service.client.close(); };
  });

  async function action(label: string, work: () => Promise<void>, success = '') {
    if (busy) return;
    busy = label;
    error = notice = '';
    try {
      await work();
      notice = success;
    } catch (e) {
      error = applicationErrorMessage(e, 'The request could not be confirmed. Check the current status before trying again.');
    } finally {
      await refresh();
      busy = '';
    }
  }

  type EmptyResponse = { result: { _isValue: boolean; _isFailure: boolean; value: Empty; failure: Failure } };
  async function save(request: Promise<EmptyResponse>) {
    unwrap((await connection.run(request, busy, {timeoutMs:null})).result);
  }
  async function reviewTerms() {
    const response = await connection.run(service.terms(p => { p.directory = directory; }).promise(),
      'Read ACME terms', {timeoutMs:35000});
    terms = unwrap(response.result).url;
  }
  async function create() {
    await save(service.createAccount(p => {
      p.directory = directory;
      p.email = email;
      p.agreeToTerms = true;
    }).promise());
    terms = null;
    email = '';
  }
  async function configure() {
    await save(service.configureProvider(p => { p.provider = provider; p.options = options; }).promise());
    options = '';
  }
  async function upload(form: HTMLFormElement) {
    const [key, chain] = await Promise.all([keyFiles![0].text(), chainFiles![0].text()]);
    await save(service.upload(p => { p.chain = chain; p.key = key; }).promise());
    form.reset();
  }
</script>

<Panel>
  <h1>Certificates</h1>
  {#if readError}<p role="alert">{readError}</p><Button onclick={refresh}>Refresh status</Button>{/if}
  {#if error}<p role="alert">{error}</p>{/if}
  {#if busy || notice}<p role="status">{busy || notice}</p>{/if}
  {#if status}
    <h2>Current certificate</h2>
    <dl>
      <dt>Expires</dt><dd>{date(status.expiresMillis)}</dd>
      <dt>Next renewal attempt</dt><dd>{date(status.renewAtMillis)}</dd>
      <dt>Renewal status</dt><dd>{status.currentlyRenewing || busy === 'Renewing certificate…' ? 'Renewal in progress' : 'Idle'}</dd>
    </dl>
    <h2>Automatic renewal</h2>
    <h3>ACME account</h3>
    {#if status.hasAccount}
      <dl><dt>Directory URL</dt><dd>{status.directory}</dd><dt>Contact email</dt><dd>{status.email}</dd></dl>
      <Button variant="danger" disabled={!!busy} onclick={() => action('Forgetting account…', () => save(service.forgetAccount().promise()), 'ACME account forgotten.')}>Forget ACME account</Button>
    {:else}
      <p>No ACME account configured.</p>
      <form onsubmit={e => {e.preventDefault(); void action('Reading provider terms…', reviewTerms);}}>
        <label>ACME directory URL <input type="url" required disabled={!!busy || terms !== null} bind:value={directory} /></label>
        <label>Contact email <input type="email" required disabled={!!busy || terms !== null} bind:value={email} /></label>
        {#if terms === null}
          <Button type="submit" disabled={!!busy}>Review provider terms</Button>
        {:else}
          <p>Do you accept the provider’s {#if terms}<a href={terms} target="_blank" rel="noreferrer">terms of service</a>{:else}terms of service{/if}?</p>
          <Button disabled={!!busy} onclick={() => action('Creating ACME account…', create, 'ACME account created.')}>Agree and create account</Button>
          <Button disabled={!!busy} onclick={() => { terms = null; }}>Back</Button>
        {/if}
      </form>
    {/if}

    <h3>DNS provider</h3>
    {#if status.managedDomain}
      <p>DNS is managed by Sandcats ({status.managedDomain}).</p>
    {:else if status.provider}
      <p>Configured provider: {providers[status.provider]?.[0] ?? status.provider}</p>
      <Button variant="danger" disabled={!!busy} onclick={() => action('Forgetting DNS provider…', () => save(service.forgetProvider().promise()), 'DNS provider forgotten.')}>Forget DNS provider</Button>
    {:else}
      <p>Configure DNS access so your ACME provider can verify the wildcard hostname.</p>
      <form onsubmit={e => {e.preventDefault(); void action('Saving DNS provider…', configure, 'DNS provider configured.');}}>
        <label for="certificate-provider">Provider</label>
        <select id="certificate-provider" bind:value={provider} disabled={!!busy} onchange={() => { options = ''; }}>
          {#each Object.entries(providers) as [name, [title]]}<option value={name}>{title}</option>{/each}
        </select>
        <label>Provider options (JSON)
          <textarea required rows="4" disabled={!!busy} autocomplete="off" spellcheck="false" bind:value={options} placeholder={providers[provider][1]}></textarea>
        </label>
        <Button type="submit" disabled={!!busy}>Configure DNS provider</Button>
      </form>
    {/if}
    {#if status.hasAccount && (status.provider || status.managedDomain)}
      <h3>Renew now</h3>
      <p>Fetching a certificate can take several minutes. <a href="/admin/status">View system status</a></p>
      <Button disabled={!!busy || status.currentlyRenewing} onclick={() => action('Renewing certificate…', () => save(service.renew().promise()), 'Certificate renewed.')}>Fetch certificate now</Button>
    {/if}

    <h2>Manual certificate upload</h2>
    <form onsubmit={e => {e.preventDefault(); const form = e.currentTarget; void action('Installing certificate…', () => upload(form), 'Certificate updated.');}}>
      <label>Certificate chain (PEM) <input type="file" required disabled={!!busy} bind:files={chainFiles} /></label>
      <label>Matching private key (PEM) <input type="file" required disabled={!!busy} bind:files={keyFiles} /></label>
      <Button type="submit" disabled={!!busy}>Upload certificate</Button>
    </form>
  {:else if !readError}
    <p role="status">Loading certificate status…</p>
  {/if}
</Panel>

<style>
  form { max-width: 44rem; }
  label { display: grid; gap: .3rem; margin-bottom: .8rem; }
  input, select, textarea { font: inherit; max-width: 100%; }
  input:not([type=file]), textarea, select {
    border: 1px solid var(--ss-control-border);
    border-radius: var(--ss-radius-control);
    padding: var(--ss-space-2);
  }
  dl { display: grid; grid-template-columns: max-content 1fr; gap: .4rem 1rem; }
  dd { margin: 0; overflow-wrap: anywhere; }
</style>
