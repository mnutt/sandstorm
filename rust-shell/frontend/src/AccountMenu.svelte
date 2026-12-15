<script lang="ts">
  import { presentation } from './lib/shell-configuration';
  import Modal from './components/ui/Modal.svelte';
  import Button from './components/ui/Button.svelte';
  import { installedWindow } from './lib/pwa';
  import { showInstallDialog } from './lib/install-dialog';
  import Avatar from './components/ui/Avatar.svelte';
  import { Popover } from 'bits-ui';
  import { onFrameFocus } from './components/ui/frame-focus';
  import ShellIcon from './components/ui/ShellIcon.svelte';
  import { isPlainNavigation } from './lib/navigation';
  import { rememberRoute } from './lib/router';
  import type { ShellState } from './lib/shell';
  let { model, navigate, signOut }: {
    model: ShellState;
    navigate: (event: MouseEvent, path: string) => void;
    signOut: () => void;
  } = $props();
  let open = $state(false);
  let installHelp = $state(false);
  async function install() {
    open = false;
    try {
      installHelp = !(await showInstallDialog());
    } catch {
      installHelp = true;
    }
  }
  let navigating = false;
  const checking = $derived(!model.account && model.status !== 'ready' && model.status !== 'signed-out');
  const label = $derived(checking ? 'Connecting…' : model.account || (model.fixture ? 'Fixture mode' : 'Account'));

  $effect(() => {
    if (open) return onFrameFocus(() => open = false);
  });
</script>

<Popover.Root bind:open>
  <Popover.Trigger disabled={checking} aria-label={`Account: ${label}`}>
    {#snippet child({ props })}
      <button {...props} class="trigger" class:anonymous={!model.account}><Avatar name={model.account || ''} src={model.accountPictureUrl} /><span class="account-name">{label}</span><span aria-hidden="true">▾</span></button>
    {/snippet}
  </Popover.Trigger>
  <Popover.Portal>
    <Popover.Content align="end" sideOffset={6} trapFocus={false} onCloseAutoFocus={event => {
      if (navigating || document.activeElement instanceof HTMLIFrameElement) event.preventDefault();
      navigating = false;
    }}>
      {#snippet child({ props, wrapperProps })}
      <div {...wrapperProps}>
        <div {...props} class="account-menu" aria-label="Account controls">
          <a href="/account" onclick={event => { navigating = isPlainNavigation(event); navigate(event, '/account'); open = false; }}>
            <ShellIcon name="account" toolbar />Account
          </a>
          {#if model.isAdmin && model.status === 'ready'}
            <a href="/admin" onclick={event => { navigating = isPlainNavigation(event); navigate(event, '/admin'); open = false; }}>
              <ShellIcon name="shield" toolbar />Administration
            </a>
          {/if}
          {#if 'serviceWorker' in navigator && !installedWindow()}
            <button type="button" onclick={install}>
              <ShellIcon name="download" toolbar />Install Sandstorm
            </button>
          {/if}
          {#if $presentation.status === 'ready' && !$presentation.whitelabelHideSendFeedback}
            <a href="https://github.com/sandstorm-io/sandstorm/issues" target="_blank" rel="noreferrer">
              <ShellIcon name="external" toolbar />Send feedback
            </a>
          {/if}
          {#if model.account}
            <button type="button" onclick={() => { open = false; signOut(); }}>
              <ShellIcon name="logout" toolbar />Sign out
            </button>
          {:else if !model.fixture}
            <a href="/login" onclick={rememberRoute}><ShellIcon name="account" toolbar />Sign in with Sandstorm</a>
          {:else}
            <p>Test data, private to this connection.</p>
          {/if}
        </div>
      </div>
      {/snippet}
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>

<Modal bind:open={installHelp} title="Install Sandstorm"
  description="In your browser’s menu, choose Install app or Add to Home Screen. On iPhone or iPad, open the Share menu first.">
  <Button onclick={() => installHelp = false}>Close</Button>
</Modal>

<style>
  .trigger {
    display: flex;
    align-items: center;
    gap: var(--ss-space-2);
    min-height: var(--ss-control-height);
    min-width: 0;
    max-width: 13rem;
    padding: var(--ss-space-1) var(--ss-space-3);
    border: 0;
    background: transparent;
    color: inherit;
    font: inherit;
    font-size: var(--ss-text-small);
    cursor: pointer;
  }

  .account-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .trigger:hover, .trigger[data-state=open] {
    background: #ffffff18;
  }

  button:focus-visible, a:focus-visible {
    outline: 3px solid var(--ss-focus);
    outline-offset: -3px;
  }

  .trigger:focus-visible {
    outline-color: white;
  }

  .account-menu {
    width: min(14rem, calc(100vw - 1rem));
    max-height: var(--bits-popover-content-available-height);
    overflow: auto;
    border: 1px solid var(--ss-border);
    border-radius: .5rem;
    background: var(--ss-surface);
    color: var(--ss-text);
    font-size: var(--ss-text-small);
    box-shadow: 0 2px 5px #2923300d, 0 10px 28px #29233024;
    z-index: var(--ss-layer-dialog);
  }

  .account-menu :is(a, button) {
    display: flex;
    align-items: center;
    gap: var(--ss-space-3);
    width: 100%;
    min-height: 2.375rem;
    padding: var(--ss-space-1) var(--ss-space-4);
    border: 0;
    background: transparent;
    color: inherit;
    font: inherit;
    text-decoration: none;
    cursor: pointer;
  }

  .account-menu :is(a, button):is(:hover, :focus-visible) {
    background: var(--ss-brand-subtle);
    color: var(--ss-brand-hover);
  }

  .account-menu :global(svg) { opacity: .8; }

  p {
    margin: var(--ss-space-2) var(--ss-space-4);
    color: var(--ss-muted);
  }

  @media (pointer: coarse) {
    .account-menu :is(a, button) { min-height: var(--ss-control-height); }
  }

  @media (max-width: 32rem) {
    :global(header.has-grain) .trigger { padding-inline: var(--ss-space-1); gap: var(--ss-space-1); }
    :global(header.has-grain) .account-name { display: none; }
  }

  @media (max-width: 600px) {
    .trigger.anonymous { padding-inline: var(--ss-space-1); }
    .trigger {
      max-width: 7rem;
    }
  }
</style>
