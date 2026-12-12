<script lang="ts">
  import type { ComponentProps } from 'svelte';
  import ShellIcon from './ShellIcon.svelte';

  let { icon, label, grainName, onpopout, onclose, busy = false, closeLabel = 'Close' }: {
    icon: ComponentProps<typeof ShellIcon>['name'];
    label: string;
    grainName?: string;
    onpopout?: () => void;
    onclose?: () => void;
    closeLabel?: string;
    busy?: boolean;
  } = $props();
</script>

<div class="heading">
  <ShellIcon name={icon} toolbar />
  <strong>{label}</strong>
  {#if onpopout}
    <button aria-label="Pop out debug log" onclick={onpopout}><ShellIcon name="external" toolbar /></button>
  {/if}
  {#if grainName}
    <h1 class="grain-name" aria-label={`${label} for ${grainName}`}>{grainName}</h1>
  {/if}
  {#if onclose}
    <button class="close" disabled={busy} aria-label={closeLabel} onclick={onclose}><ShellIcon name="close" toolbar /></button>
  {/if}
</div>

<style>
  .heading {
    display: flex;
    align-items: center;
    gap: .5rem;
    flex: none;
    height: 2.125rem;
    background: var(--ss-toolbar-popup);
    color: #15151a;
    color-scheme: light;
    padding-inline: .5rem;
    font-size: .75rem;
  }
  .heading:has(.close) { padding-inline-end: .125rem; }
  strong { flex: none; font-weight: 600; }
  .grain-name {
    margin: 0;
    font: inherit;
    padding-left: .625rem;
    border-left: 1px solid #c9c9d0;
    color: #595965;
    line-height: 1.2;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .heading button {
    display: grid;
    place-items: center;
    flex: none;
    width: 1.875rem;
    height: 1.875rem;
    padding: 0;
    border: none;
    border-radius: 50%;
    color: #50505c;
    background: transparent;
  }
  .heading button:disabled { opacity: .5; }
  .heading button:hover:not(:disabled) { color: #111; background: #15151a12; }
  .close { margin-left: auto; }
</style>
