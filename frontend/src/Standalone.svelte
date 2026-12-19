<script lang="ts">
  import SharedGrain from './SharedGrain.svelte';
  import { openStandaloneOffer } from './lib/view-offers';
  import { appPath } from './lib/router';
  let toolbar = $state<HTMLElement>();
  let signedIn = $state(false);
  const path = appPath(location.pathname + location.search + location.hash) ?? '/';
  let currentPath = $state(path);
  function pathChanged(next: string) {
    history.replaceState(null, '', next);
    currentPath = next;
  }
  function metadataChanged(title: string) { document.title = title; }
</script>

<div bind:this={toolbar} hidden></div>
<main>
  <nav aria-label="Grain account">
    {#if signedIn}<form method="post" action="/_sandstorm/viewer/logout"><button>Sign out</button></form>
    {:else}<a href={'/_sandstorm/viewer/login?path='+encodeURIComponent(currentPath)}>Sign in</a>{/if}
  </nav>
  {#if toolbar}
    <SharedGrain webkey="" openOffer={openStandaloneOffer} {path} active toolbarTarget={toolbar} accountKey={null}
    {pathChanged} {metadataChanged} accountChanged={value => signedIn=value} standalone />
  {/if}
</main>

<style>
  main { height: 100dvh; display: flex; flex-direction: column; }
  nav { display: flex; justify-content: end; padding: .25rem .75rem; background: var(--ss-chrome); color: var(--ss-chrome-text); }
  nav a, nav button { font: inherit; color: inherit; background: transparent; border: 0; cursor: pointer; }
  main > :global(.shared-view) { flex: 1; min-height: 0; }
</style>
