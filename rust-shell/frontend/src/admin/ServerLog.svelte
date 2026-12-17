<script lang="ts">
  import { tick } from 'svelte';

  let { token = '' }: { token?: string } = $props();
  let setupToken = $derived(token || sessionStorage.getItem('setup-token') || '');
  let contents = $state<string>();
  let error = $state('');
  let pane = $state<HTMLPreElement>();

  async function readLog(signal: AbortSignal, credential: string) {
    try {
      const response = await fetch('/admin/status/log/tail', {
        method: 'POST',
        body: new URLSearchParams({setup_token: credential}),
        cache: 'no-store',
        signal: AbortSignal.any([signal, AbortSignal.timeout(15000)]),
      });
      if (!response.ok) {
        const denied = response.status === 401 || response.status === 403;
        throw new Error(denied ? 'Administrator or setup access required.' : 'Server log unavailable.');
      }
      const text = await response.text();
      if (signal.aborted) return;
      const follow = !pane || pane.scrollHeight - pane.scrollTop - pane.clientHeight <= 5;
      error = '';
      contents = text;
      await tick();
      if (!signal.aborted && follow && pane) pane.scrollTop = pane.scrollHeight;
    } catch (cause) {
      if (signal.aborted) return;
      contents = undefined;
      error = cause instanceof Error ? cause.message : 'Server log unavailable.';
    }
  }

  $effect(() => {
    const credential = setupToken;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      await readLog(controller.signal, credential);
      if (!controller.signal.aborted) timer = setTimeout(poll, 2500);
    }
    void poll();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  });
</script>

<h3>Server log</h3>
{#if error}
  <p role="alert">{error}</p>
{:else if contents === undefined}
  <p>Loading log…</p>
{:else}
  <form method="post" action="/admin/status/log/download">
    <input type="hidden" name="setup_token" value={setupToken} />
    <button name="download-full-log">Download full log</button>
  </form>
  <pre bind:this={pane} aria-label="Server log">{contents || 'The server log is empty.'}</pre>
{/if}

<style>
  pre {
    max-height: 30rem;
    overflow: auto;
    padding: 1rem;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    background: var(--ss-panel, #f4f5f6);
    color: var(--ss-text, #20252a);
  }
</style>
