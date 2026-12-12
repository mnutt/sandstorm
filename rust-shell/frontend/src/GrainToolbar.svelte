<script lang="ts">
  import ToolbarTip from './components/ui/ToolbarTip.svelte';
  import ToolbarPopover from './components/ui/ToolbarPopover.svelte';
  import LazyPage from './components/LazyPage.svelte';
  import GrainBackup from './components/GrainBackup.svelte';
  import ShellIcon from './components/ui/ShellIcon.svelte';
  import ScheduledTasks from './ScheduledTasks.svelte';
  import type { listScheduledTasks } from './lib/grain-management';
  import SharingDialog from './SharingDialog.svelte';
  import { sharingRequest, type SharingRequest, type SharingActions } from './lib/sharing';
  import type { ActiveGrain } from './lib/shell';

  let { grain, scheduledTasks, prepareBackup, restart, restartDisabled, sharingActions }: {
    grain: ActiveGrain;
    scheduledTasks?: (after: string) => ReturnType<typeof listScheduledTasks>;
    prepareBackup?: () => Promise<string>;
    restart?: () => void;
    restartDisabled: boolean;
    sharingActions?: SharingActions;
  } = $props();

  type Tool = SharingRequest | { mode: 'log' | 'tasks' | 'backup' };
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

<div class="grain-actions">
  {#if grain.owned}
    <ToolbarPopover {switching} label="Open debug log" dialogLabel="Grain debug log" icon="terminal"
      bind:open={() => panel?.mode === 'log', open => togglePanel('log', open)}>
      {#snippet children(onclose)}
        <LazyPage module={import('./GrainLog.svelte')}>
          {#snippet children(GrainLog)}<GrainLog grainId={grain.grainId} {onclose} />{/snippet}
        </LazyPage>
      {/snippet}
    </ToolbarPopover>
    {#if scheduledTasks}
      <ToolbarPopover {switching} label="Scheduled tasks" icon="calendar-clock"
        bind:open={() => panel?.mode === 'tasks', open => togglePanel('tasks', open)}>
        {#snippet children(onclose)}<ScheduledTasks load={scheduledTasks} {onclose} />{/snippet}
      </ToolbarPopover>
    {/if}
  {/if}
  {#if grain.owned && prepareBackup}
    <ToolbarPopover {switching} label="Download backup" icon="download" compact
      bind:open={() => panel?.mode === 'backup', open => togglePanel('backup', open)}>
      {#snippet children(onclose)}<GrainBackup warning={grain.backupWarning} prepare={prepareBackup} {onclose} />{/snippet}
    </ToolbarPopover>
  {/if}
  {#if grain.owned && restart}
    <ToolbarTip label="Restart app"
      disabled={restartDisabled} onclick={restart}><ShellIcon name="restart" toolbar /></ToolbarTip>
  {/if}
  {#if sharingActions}
    {#each (['share', 'access'] as const) as mode}
      <ToolbarPopover {switching} label={mode === 'share' ? 'Share' : 'Who has access'} dialogLabel="Sharing"
        icon={mode === 'share' ? 'share' : 'users'}
        bind:open={() => panel?.mode === mode, open => togglePanel(mode, open)}>
        {#snippet children(onclose)}
          {#if panel?.mode === mode}
            <SharingDialog request={panel} actions={sharingActions} bind:busy={panel.busy} {onclose} />
          {/if}
        {/snippet}
      </ToolbarPopover>
    {/each}
  {/if}
</div>

<style>
  .grain-actions {
    margin-left: auto;
    display: flex;
    flex: none;
    align-items: center;
    gap: var(--ss-space-1);
  }
</style>
