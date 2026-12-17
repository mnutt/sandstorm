<script lang="ts">
  import type { Snippet } from 'svelte';
  import Modal from './components/ui/Modal.svelte';
  import ShellIcon from './components/ui/ShellIcon.svelte';

  let { title, dismiss, children }: { title:string; dismiss:()=>void; children:Snippet } = $props();
  const returnFocus = document.activeElement instanceof HTMLElement ? document.activeElement : undefined;
  let open = $state(true);
  $effect(() => { if (!open) dismiss(); });
</script>

<Modal bind:open title="Capability request" description={title + ' is requesting access.'} {returnFocus} wide compact>
  <div class="body">
    {@render children()}
  </div>
  <button type="button" class="close-request" aria-label="Close request" onclick={dismiss}>
    <ShellIcon name="close" />
  </button>
</Modal>

<style>
  .body {
    height: min(55dvh, 30rem);
    display: grid;
    grid-template: minmax(0, 1fr) / minmax(0, 1fr);
    place-items: center;
    overflow: auto;
  }
  .close-request {
    position: absolute;
    top: var(--ss-space-1);
    right: var(--ss-space-1);
    display: grid;
    place-items: center;
    width: 2.5rem;
    height: 2.5rem;
    border: 0;
    border-radius: var(--ss-radius-panel);
    background: transparent;
    color: var(--ss-muted);
    cursor: pointer;
  }
  .close-request:hover { color: var(--ss-text); background: var(--ss-canvas); }
  .close-request:focus-visible { outline: 2px solid var(--ss-focus); }
</style>
