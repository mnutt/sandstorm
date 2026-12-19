<script lang="ts" generics="T">
  import type { Snippet } from 'svelte';
  import LoadingStatus from './ui/LoadingStatus.svelte';
  import Button from './ui/Button.svelte';

  let { module, active = true, children }: { active?: boolean; module: Promise<{default: T}>; children: Snippet<[T]> } = $props();
</script>

{#await module}
  {#if active}<LoadingStatus label="Loading page…" />{/if}
{:then loaded}
  {@render children(loaded.default)}
{:catch}
  {#if active}
    <p role="alert">This page could not be loaded.</p>
    <Button onclick={() => location.reload()}>Reload page</Button>
  {/if}
{/await}
