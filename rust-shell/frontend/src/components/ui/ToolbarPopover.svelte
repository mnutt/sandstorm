<script lang="ts">
  import { Popover } from 'bits-ui';
  import type { ComponentProps, Snippet } from 'svelte';
  import ShellIcon from './ShellIcon.svelte';
  import ToolbarTip from './ToolbarTip.svelte';

  let { label, dialogLabel = label, icon, children, switching, compact = false, open = $bindable() }: {
    label: string;
    compact?: boolean;
    switching: boolean;
    open: boolean;
    dialogLabel?: string;
    icon: ComponentProps<typeof ShellIcon>['name'];
    children: Snippet<[() => void]>;
  } = $props();
  let panel: HTMLDivElement;

  function handleOutside(event: PointerEvent) {
    // Keep the current panel through pointerdown. The next trigger swaps panels on click.
    if (event.target instanceof Element && event.target.closest('[data-toolbar-panel-trigger]')) {
      event.preventDefault();
    }
  }

  function restoreFocus(event: Event) {
    // Switching tools or clicking into the grain already moved focus.
    const target = document.activeElement;
    if (target && target !== document.body && !panel?.contains(target)) event.preventDefault();
  }

  // Clicks inside the grain iframe don't bubble to the shell.
  function checkFrameFocus() {
    if (open) requestAnimationFrame(() => {
      if (document.activeElement instanceof HTMLIFrameElement) open = false;
    });
  }
</script>

<svelte:window onblur={checkFrameFocus} />
<Popover.Root bind:open>
  <Popover.Trigger data-toolbar-panel-trigger="">
    {#snippet child({ props })}
      <ToolbarTip {...props} expanded={open} {label}><ShellIcon name={icon} toolbar /></ToolbarTip>
    {/snippet}
  </Popover.Trigger>
  <Popover.Portal>
    <Popover.Content side="bottom" sideOffset={1} collisionPadding={8} arrowPadding={8} trapFocus={false}
      onInteractOutside={handleOutside} onCloseAutoFocus={restoreFocus}>
      {#snippet child({ props, wrapperProps })}
        <div {...wrapperProps}>
          <div {...props} bind:this={panel} class="panel" class:compact class:switching hidden={!open} role="dialog" aria-label={dialogLabel}>
            <Popover.Arrow width={16} height={9} style="color: var(--ss-toolbar-popup); line-height: 0" />
            <div class="body">{@render children(() => open = false)}</div>
          </div>
        </div>
      {/snippet}
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>

<style>
  .panel {
    z-index: var(--ss-layer-dialog);
    width: min(44rem, 100vw - 1rem);
    --panel-height: min(55dvh + 2.125rem, 32.125rem, var(--bits-popover-content-available-height));
    background: var(--ss-toolbar-popup);
    color: #15151a;
    border-radius: .5rem;
    box-shadow: 0 0 0 1px #14121c14, 0 4px 10px #14121c24, 0 18px 48px #14121c33;
    transform-origin: var(--bits-popover-content-transform-origin);
  }
  .panel.compact { width: min(26rem, 100vw - 1rem); }
  .body {
    display: flex;
    flex-direction: column;
    max-height: var(--panel-height);
    overflow: hidden;
    border-radius: inherit;
    color-scheme: dark;
    --ss-surface: #27272e;
    --ss-canvas: #222228;
    --ss-text: #e5e5eb;
    --ss-muted: #bebec9;
    --ss-border: #ffffff1a;
    --ss-control-border: #ffffff38;
    --ss-control-height: 2.125rem;
    --ss-radius-control: .375rem;
    --ss-text-small: .8125rem;
    --ss-brand: #794399;
    --ss-brand-hover: #9257b5;
    --ss-brand-subtle: #373740;
    --ss-focus: var(--ss-chrome-focus);
    color: var(--ss-text);
    background: #19191d;
    font-size: var(--ss-text-small);
  }
  .body :global(.button.secondary) { --ss-brand-hover: var(--ss-text); }
  @media (prefers-reduced-motion: no-preference) {
    .panel:not([hidden], .switching) { animation: expand 150ms cubic-bezier(.2, .8, .2, 1); }
    @keyframes expand { from { opacity: .4; transform: scale(.86, .72); } }
  }
</style>
