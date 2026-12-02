<script lang="ts">
  import { LogText } from './lib/grain-log';
  import Button from './components/ui/Button.svelte';
  import Panel from './components/ui/Panel.svelte';

  let { grainId, title }: { grainId: string; title: string } = $props();
  let pane: HTMLPreElement;
  let status = $state('');
  let error = $state('');
  let ended = $state(false);
  let attempt = $state(0);
  let truncated = $state(false);
  const scrollbackLimit = 256 * 1024;
  const maxTextNodes = 1024;
  async function stream(id: string, signal: AbortSignal, viewport: HTMLPreElement) {
    const decoder = new LogText();
    let batch: string[] = [];
    let retained = 0;
    let pending = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    function flush() {
      clearTimeout(timer);
      timer = undefined;
      if (!batch.length || signal.aborted) return;
      const follow = viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop <= 5;
      const previousTop = viewport.scrollTop;
      const text = batch.join('');
      viewport.appendChild(document.createTextNode(text));
      retained += text.length;
      const needsTrimming = () => retained > scrollbackLimit || viewport.childNodes.length > maxTextNodes;
      const heightBeforeTrim = !follow && needsTrimming() ? viewport.scrollHeight : 0;
      while (needsTrimming() && viewport.firstChild) {
        const oldest = viewport.firstChild as Text;
        const remove = viewport.childNodes.length > maxTextNodes
          ? oldest.length : Math.min(oldest.length, retained - scrollbackLimit);
        if (remove === oldest.length) oldest.remove();
        else oldest.deleteData(0, remove);
        retained -= remove;
        truncated = true;
      }
      if (heightBeforeTrim) viewport.scrollTop = previousTop - (heightBeforeTrim - viewport.scrollHeight);
      pending = 0;
      batch = [];
      if (follow) viewport.scrollTop = viewport.scrollHeight;
    }
    function enqueue(text: string) {
      if (!text || signal.aborted) return;
      batch.push(text);
      pending += text.length;
      if (pending >= scrollbackLimit) flush();
      else timer ??= setTimeout(flush, 16);
    }
    try {
      const response = await fetch('/api/grains/' + encodeURIComponent(id) + '/log', {
        headers: {Accept:'text/plain'}, cache:'no-store', redirect:'error', signal,
      });
      if (signal.aborted) return;
      if (!response.ok || !response.body || response.headers.get('content-type')?.split(';')[0].trim().toLowerCase() !== 'text/plain') {
        error = response.status === 403 ? 'Only the grain owner can view this log.'
          : response.status === 401 ? 'Sign in to view this log.'
          : response.status === 404 ? 'Grain log not found.'
          : 'Could not open the grain log.';
        await response.body?.cancel();
        return;
      }
      status = 'Following live output.';
      const reader = response.body.getReader();
      try {
        while (!signal.aborted) {
          const {done, value} = await reader.read();
          if (done) break;
          enqueue(decoder.decode(value));
        }
      } finally {
        reader.releaseLock();
      }
      if (!signal.aborted) status = 'Log stream ended.';
    } catch {
      if (!signal.aborted) error = 'Lost the connection to the grain log.';
    } finally {
      if (!signal.aborted) {
        enqueue(decoder.decode());
        flush();
        ended = true;
      } else {
        clearTimeout(timer);
      }
    }
  }

  $effect(() => {
    const id = grainId;
    attempt;
    const controller = new AbortController();
    pane.replaceChildren();
    truncated = false; error = ''; ended = false; status = 'Connecting to the grain log…';
    void stream(id, controller.signal, pane);
    return () => controller.abort();
  });
</script>

<Panel>
  <h2>Debug log for {title}</h2>
  {#if error}<p role="alert">{error}</p>{:else}<p role="status">{status}</p>{/if}
  {#if truncated}<p>Earlier log output has been trimmed.</p>{/if}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex (Keyboard users can scroll through the log.) -->
  <pre bind:this={pane} tabindex="0" role="region" aria-label="Grain debug log"></pre>
  {#if ended}<Button variant="secondary" onclick={() => attempt++}>Reconnect to log</Button>{/if}
</Panel>

<style>
  pre { height: min(65vh, 40rem); overflow: auto; white-space: pre-wrap; overflow-wrap: anywhere;
    padding: var(--ss-space-3); background: var(--ss-surface); border: 1px solid var(--ss-border); }
</style>
