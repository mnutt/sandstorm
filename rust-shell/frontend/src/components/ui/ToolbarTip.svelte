<script lang="ts">
  import { Tooltip } from 'bits-ui';
  import Button from './Button.svelte';

  let { label, expanded = false, children, child, ...trigger }:
    Tooltip.TriggerProps & { label: string; expanded?: boolean } = $props();
</script>

<Tooltip.Root disabled={expanded} ignoreNonKeyboardFocus>
  <Tooltip.Trigger {...trigger} aria-label={label}>
    {#snippet child({ props })}
      {#if child}
        {@render child({ props })}
      {:else}
        <Button {...props} variant="chrome">{@render children?.()}</Button>
      {/if}
    {/snippet}
  </Tooltip.Trigger>
  <Tooltip.Portal>
    <!-- Let the open menu or panel handle outside clicks while a tooltip is visible. -->
    <Tooltip.Content side="bottom" sideOffset={1} collisionPadding={8} interactOutsideBehavior="defer-otherwise-close">
      {#snippet child({ props, wrapperProps })}
        <div {...wrapperProps}>
          <div {...props} class="tip" role="tooltip">
            <Tooltip.Arrow width={16} height={9} style="color: var(--ss-toolbar-popup); line-height: 0" />
            {label}
          </div>
        </div>
      {/snippet}
    </Tooltip.Content>
  </Tooltip.Portal>
</Tooltip.Root>

<style>
  .tip {
    z-index: var(--ss-layer-tooltip);
    padding: .375rem .6875rem;
    border-radius: .5rem;
    color: #111115;
    background: var(--ss-toolbar-popup);
    font: 550 .8125rem/1.4 var(--ss-font);
    filter: drop-shadow(0 1px 2px #15121d30) drop-shadow(0 4px 8px #15121d20);
    transform-origin: var(--bits-tooltip-content-transform-origin);
  }
  @media (prefers-reduced-motion: no-preference) {
    .tip[data-state="closed"] { display: none; }
    .tip:not([data-state="closed"]) { animation: appear 100ms ease-out; }
    @keyframes appear { from { opacity: 0; transform: scale(.96); } }
  }
</style>
