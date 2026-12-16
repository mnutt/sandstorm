<script lang="ts">
  let { name, toolbar = false }: { toolbar?: boolean; name: 'copy' | 'pin' | 'menu' | 'account' | 'shield' | 'logout' | 'terminal' | 'calendar-clock' | 'download' | 'restart' | 'trash' | 'apps' | 'folder' | 'grains' | 'external' | 'sidebar' | 'pencil' | 'close' | 'share' | 'users' | 'bell' } = $props();
</script>
<svg aria-hidden="true" width={toolbar ? 18 : 20} height={toolbar ? 18 : 20} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width={toolbar ? 1.8 : 1.6} stroke-linecap={toolbar ? 'round' : 'square'} stroke-linejoin={toolbar ? 'round' : 'miter'}>
  {#if name === 'apps'}
    <path d="M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z" />
  {:else if name === 'copy'}
    <rect x="8" y="8" width="13" height="13" rx="2" /><path d="M15 5V4a1 1 0 0 0-1-1H4a1 1 0 0 0-1 1v10a1 1 0 0 0 1 1h1" />
  {:else if name === 'pin'}
    <path d="M14 3l7 7-3 1-4 5-1 4-9-9 4-1 5-4zM8.5 15.5 3 21" />
  {:else if name === 'menu'}
    <path d="M3 5h18M3 12h18M3 19h18" />
  {:else if name === 'account'}
    <circle cx="12" cy="7" r="4" /><path d="M4 21v-1a7 6 0 0 1 7-6h2a7 6 0 0 1 7 6v1" />
  {:else if name === 'shield'}
    <path d="M12 2 4 5v6c0 5 3 8 8 11 5-3 8-6 8-11V5zM9 12l2 2 4-5" />
  {:else if name === 'logout'}
    <path d="M10 4H4v16h6m0-8h11m-5-5 5 5-5 5" />
  {:else if name === 'folder'}
    <path d="M3 5h6l2 3h10v12H3z" />
  {:else if name === 'grains'}
    <path d="M5 3h10l4 4v14H5zM14 3v5h5M8 12h8M8 16h6" />
  {:else if name === 'download'}
    <path d="M12 3v12M7 10l5 5 5-5M4 16v5h16v-5" />
  {:else if name === 'terminal'}
    <path d="M3 4h18v16H3zM6 9l3 3-3 3m6 0h5" />
  {:else if name === 'calendar-clock'}
    <path d="M9 20H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h13a2 2 0 0 1 2 2v3M7 2v4m9-4v4M3 9h12" />
    <circle cx="17" cy="17" r="5" />
    <path d="M17 14.5V17l1.75 1" />
  {:else if name === 'restart'}
    <path d="M20 7v5h-5M20 12a8 8 0 1 0-2.3 5.7M20 12l-4-4" />
  {:else if name === 'trash'}
    <path d="M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7M14 10v7" />
  {:else if name === 'external'}
    <path d="M14 3h7v7M21 3l-11 11M10 5H3v16h16v-7" />
  {:else if name === 'pencil'}
    <path d="m15 4 5 5M4 20l5-1L21 7l-5-5L4 14z" />
  {:else if name === 'close'}
    <path d="m6 6 12 12M18 6 6 18" />
  {:else if name === 'share'}
    <circle cx="18" cy="5" r="3" /><circle cx="6" cy="12" r="3" /><circle cx="18" cy="19" r="3" /><path d="m9 10 6-3M9 14l6 3" />
  {:else if name === 'bell'}
    <path d="M18 8a6 6 0 0 0-12 0c0 7-3 7-3 9h18c0-2-3-2-3-9M10 21h4" />
  {:else if name === 'users'}
    <circle cx="9" cy="7" r="3" /><path d="M3 21v-3a6 6 0 0 1 12 0v3M16 4a3 3 0 0 1 0 6M18 13a5 5 0 0 1 3 5v3" />
  {:else}
    <path d="M3 4h18v16H3zM9 4v16" />
  {/if}
</svg>
<style>
  svg { flex: none; }
</style>
