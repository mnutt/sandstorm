<script lang="ts">
  import { Popover } from 'bits-ui';
  import type { ComponentProps, Snippet } from 'svelte';
  import ShellIcon from './ShellIcon.svelte';
  import { onFrameFocus } from './frame-focus';
  import ToolbarTip from './ToolbarTip.svelte';

  let { label, dialogLabel = label, icon, children, switching, anchor, compact = false, unread = false, open = $bindable(false) }: {
    label: string;
    compact?: boolean;
    switching?: boolean;
    anchor?: HTMLElement;
    unread?: boolean;
    open?: boolean;
    dialogLabel?: string;
    icon: ComponentProps<typeof ShellIcon>['name'];
    children: Snippet<[() => void]>;
  } = $props();
  let panel: HTMLDivElement;

  function handleOutside(event: PointerEvent) {
    // Keep the current panel through pointerdown. The next trigger swaps panels on click.
    if (switching !== undefined && event.target instanceof Element && event.target.closest('[data-toolbar-panel-trigger]')) {
      event.preventDefault();
    }
  }

  function restoreFocus(event: Event) {
    // Switching tools or clicking into the grain already moved focus.
    const target = document.activeElement;
    if (target && target !== document.body && !panel?.contains(target)) {
      event.preventDefault();
    } else if (anchor) {
      event.preventDefault();
      anchor.querySelector('button')?.focus();
    }
  }

  $effect(() => {
    if (open) return onFrameFocus(() => open = false);
  });
</script>

<Popover.Root bind:open>
  <Popover.Trigger data-toolbar-panel-trigger={switching === undefined ? undefined : ''}>
    {#snippet child({ props })}
      <ToolbarTip {...props} expanded={open} {label}>
        <ShellIcon name={icon} toolbar />
        {#if unread}<span class="unread" role="img" aria-label="Unread notifications"></span>{/if}
      </ToolbarTip>
    {/snippet}
  </Popover.Trigger>
  <Popover.Portal>
    <Popover.Content customAnchor={anchor} side="bottom" sideOffset={1} collisionPadding={8} arrowPadding={8} trapFocus={false}
      onInteractOutside={handleOutside} onCloseAutoFocus={restoreFocus}>
      {#snippet child({ props, wrapperProps })}
        <div {...wrapperProps}>
          <div {...props} bind:this={panel} class="panel" class:compact class:switching class:menu={icon === 'menu'} hidden={!open} role="dialog" aria-label={dialogLabel}>
            <Popover.Arrow width={16} height={9} style="color: var(--ss-toolbar-popup); line-height: 0" />
            <div class="body">{@render children(() => open = false)}</div>
          </div>
        </div>
      {/snippet}
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>

<style>
  :global(button.chrome):has(> .unread) { position: relative; }
  .unread {
    position: absolute;
    top: .2rem;
    right: .2rem;
    width: .5rem;
    height: .5rem;
    border-radius: 50%;
    background: #d6a5ff;
    box-shadow: 0 0 0 2px var(--ss-chrome-header);
  }
  .panel {
    z-index: var(--ss-layer-dialog);
    width: min(44rem, 100vw - 1rem);
    --panel-height: min(55dvh + 2.125rem, 32.125rem, var(--bits-popover-content-available-height));
    background: var(--ss-toolbar-popup);
    color: #15151a;
    border-radius: .5rem;
    box-shadow: 0 0 0 1px #14121c14, 0 0 28px 3px #14121c30, 0 14px 48px #14121c38;
    transform-origin: var(--bits-popover-content-transform-origin);
  }
  .panel.compact { width: min(26rem, 100vw - 1rem); }
  .panel.menu {
    width: min(14rem, 100vw - 1rem);
    --ss-toolbar-popup: var(--ss-surface);
  }
  .body {
    display: flex;
    flex-direction: column;
    max-height: var(--panel-height);
    overflow: hidden;
    border-radius: inherit;
    font-size: .8125rem;
  }
  .panel:not(.menu) .body {
    color-scheme: dark;
    --ss-surface: #27272e;
    --ss-canvas: #222228;
    --ss-text: #e5e5eb;
    --ss-muted: #bebec9;
    --ss-border: #ffffff1a;
    --ss-control-border: #ffffff38;
    --ss-control-height: 2.125rem;
    --ss-text-small: .8125rem;
    --ss-brand: #794399;
    --ss-brand-hover: #9257b5;
    --ss-brand-subtle: #373740;
    --ss-focus: var(--ss-chrome-focus);
    color: var(--ss-text);
    background: #19191d;
  }
  .body :global(.button.secondary) { --ss-brand-hover: var(--ss-text); }
  @media (prefers-reduced-motion: no-preference) {
    .panel:not([hidden], .switching) { animation: expand 150ms cubic-bezier(.2, .8, .2, 1); }
    @keyframes expand { from { opacity: .4; transform: scale(.86, .72); } }
  }
</style>
