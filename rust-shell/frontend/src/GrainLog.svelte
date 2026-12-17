<script lang="ts">
  import { tick, untrack } from 'svelte';
  import { LogText } from './lib/grain-log';
  import ToolbarHeading from './components/ui/ToolbarHeading.svelte';
  import { grainLogRoute } from './lib/router';

  let { grainId, title, windowTitle, connectionRevision = 0, onclose }: {
    grainId: string;
    title?: string;
    windowTitle?: string;
    connectionRevision?: number;
    onclose?: () => void;
  } = $props();
  let streamTitle = $state('');
  const grainName = $derived(title || streamTitle || grainId);
  let viewer: HTMLDivElement;
  let blocked = $state(false);

  function popOut() {
    const features = `popup,width=${viewer.offsetWidth},height=${viewer.offsetHeight}`;
    const popup = window.open(grainLogRoute(grainId), '_blank', features);
    if (!popup) {
      blocked = true;
      return;
    }
    popup.opener = null;
    onclose?.();
  }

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
      // A newly visible trimming notice changes the available height.
      if (follow) void tick().then(() => {
        if (!signal.aborted) viewport.scrollTop = viewport.scrollHeight;
      });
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
      const encodedTitle = response.headers.get('Sandstorm-Grain-Title');
      if (encodedTitle) {
        try { streamTitle = decodeURIComponent(encodedTitle); }
        catch { /* A malformed title must not interrupt the stream. */ }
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

  // The log uses its own HTTP stream. Only retry on shell recovery if it ended.
  $effect(() => {
    connectionRevision;
    untrack(() => { if (ended) attempt++; });
  });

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

<svelte:head>
  {#if windowTitle}<title>{grainName} · {windowTitle}</title>{/if}
</svelte:head>

<div class="viewer" class:inline={!!onclose} bind:this={viewer}>
  <ToolbarHeading icon="terminal" label="Debug log" grainName={onclose ? undefined : grainName} {onclose}
    closeLabel="Close debug log" onpopout={onclose ? popOut : undefined} />
  {#if blocked}<p role="alert">Allow pop-ups to open the log in a new window.</p>{/if}
  {#if ended}
    <div class="notice">
      {#if error}<p role="alert">{error}</p>{:else}<p role="status">{status}</p>{/if}
      <button onclick={() => attempt++}>Reconnect to log</button>
    </div>
  {:else}
    <p role="status" class="sr-only">{status}</p>
  {/if}
  {#if truncated}<p>Earlier log output has been trimmed.</p>{/if}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex (Keyboard users can scroll through the log.) -->
  <pre bind:this={pane} tabindex="0" role="region" aria-label="Grain debug log"></pre>
</div>

<style>
  .viewer {
    display: flex;
    flex-direction: column;
    height: 100dvh;
    color-scheme: dark;
    background: #19191d;
    color: #e5e5eb;
    --ss-focus: var(--ss-chrome-focus);
  }
  .inline {
    height: var(--panel-height);
    border-radius: inherit;
    overflow: hidden;
  }
  pre {
    flex: 1;
    margin: 0;
    overflow: auto;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    padding: 1rem;
    font: .8125rem/1.6 ui-monospace, monospace;
    scrollbar-width: thin;
    outline-offset: -3px;
  }
  .notice { display: flex; align-items: center; gap: .75rem; padding: .5rem 1rem 0; }
  .notice p, .viewer > p:not(.sr-only) { margin: 0; color: #bebec9; font-size: .75rem; }
  .viewer > p:not(.sr-only) { padding: .5rem 1rem 0; }
  .viewer p[role="alert"]:not(.sr-only) { color: #ffbdb7; }
  .notice button {
    flex: none;
    padding: .25rem .5rem;
    border: 1px solid #ffffff24;
    border-radius: .375rem;
    background: #ffffff08;
    font: 500 .75rem var(--ss-font);
    color: inherit;
  }
  .notice button:hover { background: #ffffff18; }
</style>
