<script lang="ts">
  let { count }: { count: number } = $props();
</script>

<svg width="24" height="24" viewBox="0 0 24 24" aria-hidden="true">
  <g fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round">
    <path d="M2 16V5a3 3 0 0 1 3-3h11"/>
    <rect x="5.5" y="5.5" width="17" height="17" rx="3"/>
  </g>
  <text x="14" y="14.5" dominant-baseline="central" text-anchor="middle" fill="currentColor"
    font-size={count < 10 ? 12 : count < 100 ? 10 : 7}>{count}</text>
</svg>
