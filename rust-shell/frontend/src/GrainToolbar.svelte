<script lang="ts">
  import ToolbarTip from './components/ui/ToolbarTip.svelte';
  import ToolbarPopover from './components/ui/ToolbarPopover.svelte';
  import LazyPage from './components/LazyPage.svelte';
  import Button from './components/ui/Button.svelte';
  import { applicationErrorMessage } from './lib/results';
  import Modal from './components/ui/Modal.svelte';
  import { installedWindow } from './lib/pwa';
  import { prepareGrainPin } from './lib/grain-pin';
  import GrainBackup from './components/GrainBackup.svelte';
  import ShellIcon from './components/ui/ShellIcon.svelte';
  import ScheduledTasks from './ScheduledTasks.svelte';
  import type { listScheduledTasks } from './lib/grain-management';
  import { sharingRequest, type SharingRequest, type SharingActions } from './lib/sharing';
  import type { ActiveGrain } from './lib/shell';

  let { grain, clone, trash, scheduledTasks, prepareBackup, restart, restartDisabled, sharingActions }: {
    grain: ActiveGrain;
    clone?: () => Promise<void>;
    trash?: () => Promise<void>;
    scheduledTasks?: (after: string) => ReturnType<typeof listScheduledTasks>;
    prepareBackup?: () => Promise<string>;
    restart?: () => void;
    restartDisabled: boolean;
    sharingActions?: SharingActions;
  } = $props();

  type Tool = SharingRequest | { mode: 'log' | 'tasks' | 'backup' | 'menu' };
  let pinning = $state(false);
  let cloning = $state(false);
  let cloneError = $state('');
  async function copy() {
    if (!clone || cloning) return;
    cloning = true;
    try { await clone(); }
    catch (error) { cloneError = applicationErrorMessage(error, 'Could not confirm the copy. Check your grain list before trying again.'); }
    finally { cloning = false; }
  }
  let trashPending = $state(false);
  const available = $derived(([
    {mode: 'log', label: 'Open debug log', icon: 'terminal', enabled: grain.owned},
    {mode: 'tasks', label: 'Scheduled tasks', icon: 'calendar-clock', enabled: grain.owned && scheduledTasks},
    {mode: 'clone', label: cloning ? 'Cloning grain…' : 'Clone grain', icon: 'copy', enabled: grain.owned && clone, run: copy, disabled: cloning},
    {mode: 'backup', label: 'Download backup', icon: 'download', enabled: grain.owned && prepareBackup},
    {mode: 'restart', label: 'Restart app', icon: 'restart', enabled: grain.owned && restart, run: () => restart?.(), disabled: restartDisabled},
    {mode: 'pin', label: 'Pin to home screen', icon: 'pin', enabled: 'serviceWorker' in navigator, run: pin, disabled: pinning},
    {mode: 'share', label: 'Share', icon: 'share', enabled: sharingActions},
    {mode: 'access', label: 'Who has access', icon: 'users', enabled: sharingActions},
    {mode: 'trash', label: 'Move to Trash', icon: 'trash', enabled: trash, run: confirmTrash, disabled: trashPending},
  ] as const).filter(action => action.enabled));
  let confirmingTrash = $state(false);
  let trashError = $state('');
  function confirmTrash() {
    trashError = '';
    confirmingTrash = true;
  }
  async function moveToTrash() {
    if (!trash || trashPending) return;
    trashPending = true;
    try {
      await trash();
      confirmingTrash = false;
    } catch (error) {
      trashError = applicationErrorMessage(error, 'Could not confirm the move. Check your grain list before trying again.');
    } finally {
      trashPending = false;
    }
  }
  let pinHelp = $state('');
  async function pin() {
    if (installedWindow()) {
      pinHelp = 'Open this link in your browser and choose Pin to home screen from the grain menu.';
      return;
    }
    // Open synchronously in the click handler, before rasterizing the icon.
    const tab = window.open('about:blank', '_blank');
    if (!tab) {
      pinHelp = 'Allow pop-ups for this site to open the installation page.';
      return;
    }
    tab.opener = null;
    pinning = true;
    try {
      const url = await prepareGrainPin(grain.grainId, grain.title, grain.iconSrc, grain.pinIconSrc);
      tab.location.replace(url);
    } catch {
      tab.close();
      pinHelp = 'Couldn’t prepare the shortcut. Reload the grain and try again.';
    } finally {
      pinning = false;
    }
  }

  let menu = $state<HTMLDivElement>();
  let menuWidth = $state(0);
  // Keep open tools mounted when the toolbar changes size, including unsaved sharing links.
  const anchor = $derived(menuWidth ? menu : undefined);
  $effect(() => {
    if (!menuWidth && panel?.mode === 'menu') panel = undefined;
  });
  let panel = $state<Tool & { switching: boolean; busy: boolean }>();

  const switching = $derived(!!panel?.switching);

  function togglePanel(mode: Tool['mode'], open: boolean, value: unknown = {}) {
    if (panel?.busy) return;
    if (!open) {
      // A delayed dismissal must not close the replacement panel.
      if (panel?.mode === mode) panel = undefined;
      return;
    }
    const next = mode === 'share' || mode === 'access' ? sharingRequest(mode, value) : { mode };
    if (next) panel = { ...next, switching: !!panel, busy: false };
  }

  // App messages may open sharing, but never displace a user-selected tool.
  export function showSharing(mode: SharingRequest['mode'], value?: unknown) {
    if (sharingActions && !panel) togglePanel(mode, true, value);
  }
</script>

{#if available.length}
  <div class="grain-actions">
    <div class="menu-trigger" bind:this={menu} bind:clientWidth={menuWidth}>
      <ToolbarPopover {switching} label="Grain actions" icon="menu"
        bind:open={() => panel?.mode === 'menu', open => togglePanel('menu', open)}>
        {#snippet children(onclose)}
          <div class="options">
            {#each available as action (action.mode)}
              {@const {label, icon} = action}
              <button disabled={'run' in action && action.disabled} onclick={() => {
                if ('run' in action) {
                  onclose();
                  void action.run();
                } else {
                  togglePanel(action.mode, true);
                }
              }}><ShellIcon name={icon} toolbar />{label}</button>
            {/each}
          </div>
        {/snippet}
      </ToolbarPopover>
    </div>
    <div class="inline">
      {#each available as action (action.mode)}
        {@const {mode, label, icon} = action}
        {#if 'run' in action}
          <ToolbarTip {label} disabled={action.disabled} onclick={action.run}>
            <ShellIcon name={icon} toolbar />
          </ToolbarTip>
        {:else}
          <ToolbarPopover {switching} {anchor} {label} {icon} compact={mode === 'backup'}
            dialogLabel={mode === 'log' ? 'Grain debug log' : mode === 'share' || mode === 'access' ? 'Sharing' : label}
            bind:open={() => panel?.mode === mode, open => togglePanel(action.mode, open)}>
            {#snippet children(onclose)}
              {#if mode === 'log'}
                <LazyPage module={import('./GrainLog.svelte')}>
                  {#snippet children(GrainLog)}<GrainLog grainId={grain.grainId} {onclose} />{/snippet}
                </LazyPage>
              {:else if mode === 'tasks' && scheduledTasks}
                <ScheduledTasks load={scheduledTasks} {onclose} />
              {:else if mode === 'backup' && prepareBackup}
                <GrainBackup warning={grain.backupWarning} prepare={prepareBackup} {onclose} />
              {:else if sharingActions && (panel?.mode === 'share' || panel?.mode === 'access') && panel.mode === mode}
                {@const request = panel}
                {@const actions = sharingActions}
                <LazyPage module={import('./SharingDialog.svelte')}>
                  {#snippet children(SharingDialog)}
                    <SharingDialog {request} {actions} bind:busy={request.busy} {onclose} />
                  {/snippet}
                </LazyPage>
              {/if}
            {/snippet}
          </ToolbarPopover>
        {/if}
      {/each}
    </div>
  </div>
{/if}

<Modal bind:open={() => !!cloneError, open => { if (!open) cloneError = ''; }} title="Clone grain" description={cloneError}>
  <Button onclick={() => cloneError = ''}>Close</Button>
</Modal>

<Modal bind:open={confirmingTrash} title="Move to Trash?" busy={trashPending}
  description={grain.owned ? `Move “${grain.title}” to Trash? People you shared it with will lose access until you restore it.`
    : `Move “${grain.title}” to your Trash? Other people will keep their access.`}>
  {#if trashError}<p role="alert">{trashError}</p>{/if}
  <Button variant="secondary" disabled={trashPending} onclick={() => confirmingTrash = false}>Cancel</Button>
  <Button variant="danger" disabled={trashPending} onclick={moveToTrash}>Move to Trash</Button>
</Modal>

<Modal bind:open={() => !!pinHelp, open => { if (!open) pinHelp = ''; }} title="Pin to home screen" description={pinHelp}>
  {#if installedWindow()}
    {@const url = location.origin + '/grain/' + encodeURIComponent(grain.grainId) + '/'}
    <a href={url} target="_blank" rel="noopener">{url}</a>
  {/if}
</Modal>

<style>
  .grain-actions { margin-left: auto; flex: none; }
  .inline { display: flex; align-items: center; gap: var(--ss-space-1); }
  .menu-trigger { display: none; }
  @container grain-bar (width < 28rem) {
    .inline { gap: 0; }
  }
  @container grain-bar (width < 24rem) {
    .inline { display: none; }
    .menu-trigger { display: flex; }
  }
  .options { overflow: auto; }
  .options button {
    display: flex;
    align-items: center;
    gap: var(--ss-space-3);
    width: 100%;
    padding: .75rem 1rem;
    border: 0;
    background: transparent;
    color: var(--ss-text);
    font: inherit;
    cursor: pointer;
  }
  .options button:is(:hover, :focus-visible) { background: var(--ss-brand-subtle); }
  .options button:focus-visible { outline: 2px solid var(--ss-focus); outline-offset: -2px; }
  .options button:disabled { opacity: .5; cursor: default; }
</style>
