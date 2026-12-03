<script lang="ts" generics="T">
  import type { Snippet } from 'svelte';
  import LoadingStatus from './ui/LoadingStatus.svelte';
  import Button from './ui/Button.svelte';

  let { module, children }: { module: Promise<{default: T}>; children: Snippet<[T]> } = $props();
</script>

{#await module}
  <LoadingStatus label="Loading page…" />
{:then loaded}
  {@render children(loaded.default)}
{:catch}
  <p role="alert">This page could not be loaded.</p>
  <Button onclick={() => location.reload()}>Reload page</Button>
{/await}
