<script lang="ts">
  import PushSettings from './PushSettings.svelte';
  import { installedWindow, pinned } from './lib/pwa';
  import type { Notification } from './lib/model';
  import Pagination from './components/ui/Pagination.svelte';
  import Avatar from './components/ui/Avatar.svelte';
  import NotificationDialog from './NotificationDialog.svelte';
  import Button from './components/ui/Button.svelte';
  import ToolbarHeading from './components/ui/ToolbarHeading.svelte';
  import Panel from './components/ui/Panel.svelte';
  import type { ShellState, ShellService } from './lib/shell';
  import { rememberRoute, notificationDestination } from './lib/router';
  import { isPlainNavigation } from './lib/navigation';
  let { model: base, service, navigate, onclose }: {
    model: ShellState;
    service: ShellService;
    navigate: (path: string) => void;
    onclose?: () => void;
  } = $props();
  const pageSize = 100;
  const unreadOnly = $derived(!!onclose);
  const accountKey = $derived(base.accountKey);
  const status = $derived(base.status);
  const fixture = $derived(base.fixture);
  let page = $state(0);
  let entries = $state<Notification[]>([]);
  let retry = $state(0);
  let total = $state(0);
  let pending = $state(false);
  let queryError = $state('');
  let detail = $state<{ key: string; title: string; returnFocus: HTMLElement }>();
  let viewAll = $state<HTMLAnchorElement>();
  let navigationAttempt = 0;
  async function openFallback(event: MouseEvent, entry: Notification) {
    const attempt = ++navigationAttempt;
    const plain = isPlainNavigation(event);
    if (plain) event.preventDefault();
    const route = window.location.href;
    const account = accountKey;
    const connection = service.connection.signal;
    const href = entry.href;
    await service.readNotification(entry.id);
    if (plain && attempt === navigationAttempt && !connection.aborted && account === accountKey &&
        status === 'ready' && route === window.location.href) window.location.assign(href);
  }
  const visibleRows = $derived(!fixture ? entries :
    unreadOnly ? base.entries.filter(entry => entry.unread) : base.entries);
  const count = $derived(fixture ? visibleRows.length : total);
  let checked = $state<string[]>([]);
  const selection = $derived(visibleRows.filter(row => checked.includes(row.id)));
  const unreadIds = $derived(selection.filter(row => row.unread).map(row => row.id));
  const allChecked = $derived(selection.length > 0 && selection.length === visibleRows.length);

  function notificationLabel(entry: Notification) {
    return entry.body && notificationDestination(entry.nativePath)?.grainPath
      ? `${entry.body} — ${entry.title}` : entry.title;
  }

  // The unread list loses the originating control when a notice is read or dismissed.
  function nextControl(trigger: HTMLElement) {
    const item = trigger.closest('li');
    const neighbor = item?.nextElementSibling ?? item?.previousElementSibling;
    return neighbor?.querySelector<HTMLElement>('h3 a, h3 button') ?? viewAll ?? trigger;
  }

  function openDetail(entry: Notification, trigger: HTMLElement) {
    ++navigationAttempt;
    detail = {key: entry.id, title: entry.title, returnFocus: unreadOnly ? nextControl(trigger) : trigger};
    void service.readNotification(entry.id);
  }

  function dismissRows(rows: Notification[], trigger?: HTMLElement) {
    const ongoing = rows.filter(row => row.ongoing);
    if (ongoing.length && !confirm('Dismissing will stop the following activities:\n\n' +
        ongoing.map(notificationLabel).join('\n') + '\n\nContinue?')) return;
    if (unreadOnly && trigger) nextControl(trigger).focus();
    void service.updateNotifications('dismiss', rows.map(row => row.id));
  }

  // Drop selections that disappear from the live page without selecting replacement rows.
  $effect(() => {
    if (selection.length !== checked.length) checked = selection.map(row => row.id);
  });
  $effect(() => {
    accountKey;
    page = 0;
  });
  $effect(() => {
    accountKey;
    retry;
    entries = [];
    total = 0;
    checked = [];
    detail = undefined;
    queryError = '';
    pending = status === 'ready' && !fixture;
    if (status !== 'ready' || fixture) return;
    let active = true;
    const requestedPage = page;
    const stop = service.watchNotifications({page: requestedPage, unreadOnly, ...(pinned && {grainId:pinned})}, (value, count) => {
      if (!active) return;
      const lastPage = Math.max(0, Math.ceil(count / pageSize) - 1);
      if (requestedPage > lastPage) {
        page = lastPage;
        return;
      }
      entries = value;
      total = count;
      pending = false;
    }, error => {
      if (!active) return;
      entries = [];
      total = 0;
      checked = [];
      detail = undefined;
      pending = false;
      queryError = error instanceof Error ? error.message : 'Could not update notifications.';
    });
    return () => {
      active = false;
      ++navigationAttempt;
      stop();
    };
  });
</script>
{#if onclose}
  <ToolbarHeading icon="bell" label="Unread notifications" {onclose} closeLabel="Close notifications" />
  <div class="preview">
    {@render list()}
  </div>
  {#if installedWindow() && !fixture && status==='ready' && accountKey}
    <PushSettings model={base} bell />
  {/if}
  {#if !pinned}<a bind:this={viewAll} class="all" href="/notifications" onclick={event => {
    if (isPlainNavigation(event)) {
      event.preventDefault();
      onclose();
      navigate('/notifications');
    }
  }}>View all notifications</a>{/if}
{:else}
  <Panel aria-label="Notifications" padded={false}>
    <span class="sr-only" role="status">{status}</span>
    <div class="actions">
      {#if status === 'signed-out'}
        <a href="/login" onclick={rememberRoute}>Sign in with Sandstorm</a>
      {:else}
        <span class="selection-count" aria-live="polite">{selection.length} / {visibleRows.length} selected</span>
        {#if unreadIds.length && !fixture}
          <Button variant="secondary" disabled={base.pending} onclick={() => service.updateNotifications('markRead', unreadIds)}>Mark as read</Button>
        {/if}
        <Button variant="secondary" disabled={!selection.length || base.pending} onclick={() => dismissRows(selection)}>Dismiss</Button>
        {#if fixture}
          <Button onclick={() => service.addFixture()} disabled={status !== 'ready' || base.pending}>Add test notification</Button>
        {/if}
      {/if}
    </div>
    {@render list()}
  </Panel>
{/if}

{#snippet list()}
    {#if queryError}<p role="alert">{queryError} <Button variant="secondary" onclick={()=>retry++}>Retry notifications</Button></p>{/if}
    {#if status === 'signed-out'}
      <p class="empty">Connect your account to load notifications.</p>
    {:else if status !== 'ready'}
      <p class="empty">{status === 'waiting' ? 'Waiting for Sandstorm… Your login will be checked when it returns.' : 'Connecting to the Rust shell…'}</p>
    {:else if pending}
      <p role="status">Loading notifications…</p>
    {:else if visibleRows.length === 0 && !queryError}
      <p class="empty">{unreadOnly ? 'No unread notifications.' : 'You have no notifications.'}</p>
    {:else if visibleRows.length}
      {#if unreadOnly}
        <ul>
          {#each visibleRows as entry (entry.id)}
            <li class="notification-item">
              {@render message(entry)}
              {@render received(entry)}
              {@render dismiss(entry)}
            </li>
          {/each}
        </ul>
      {:else}
        <div class="table-scroll">
          <table aria-label="Notifications">
            <thead>
              <tr>
                <th scope="col" class="select">
                  <input type="checkbox" aria-label="Select all shown notifications" disabled={base.pending}
                    checked={allChecked} indeterminate={selection.length > 0 && !allChecked}
                    onchange={event => checked = event.currentTarget.checked ? visibleRows.map(row => row.id) : []} />
                </th>
                <th scope="col">Notification</th>
                <th scope="col" class="received">Received</th>
                <th scope="col" class="row-action" aria-label="Actions"></th>
              </tr>
            </thead>
            <tbody>
              {#each visibleRows as entry (entry.id)}
                <tr class="notification-item" class:checked={checked.includes(entry.id)}>
                  <td class="select">
                    <input type="checkbox" aria-label={`Select ${notificationLabel(entry)}`} value={entry.id} bind:group={checked} disabled={base.pending} />
                  </td>
                  <td class="message">{@render message(entry)}</td>
                  <td class="received">{@render received(entry)}</td>
                  <td class="row-action">{@render dismiss(entry)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    {/if}
    {#if status === 'ready' && !queryError}
      <Pagination {page} more={(page + 1) * pageSize < count} busy={pending}
        label="Notifications" change={value => page = value} />
    {/if}
{/snippet}
{#snippet notificationLink(entry: Notification, path: string, text: string, label?: string)}
  <a href={path} aria-label={label} title={text} onclick={event => {
    ++navigationAttempt;
    void service.readNotification(entry.id);
    if (isPlainNavigation(event)) {
      event.preventDefault();
      onclose?.();
      navigate(path);
    }
  }} onauxclick={event => { if (event.button === 1) void service.readNotification(entry.id); }}>{text}</a>
{/snippet}

{#snippet message(entry: Notification)}
  {@const destination = notificationDestination(entry.nativePath)}
  {@const grainPath = destination?.grainPath}
  {@const body = grainPath ? '' : entry.body}
  <div class="copy">
    <h3 class="notification-title" class:unread={entry.unread}>
      {#if destination}
        {#if grainPath}
          {@render notificationLink(entry, destination.path, entry.body || 'Grain activity')}
        {:else}
          {@render notificationLink(entry, destination.path, entry.title, destination.label)}
        {/if}
      {:else if entry.nativeAction}
        <button class="title-action" title={entry.title} onclick={event => openDetail(entry, event.currentTarget)}>
          {entry.title}
        </button>
      {:else if entry.href}
        <a href={entry.href} aria-label="Open notification link ↗" title={entry.title}
          onclick={event => openFallback(event, entry)}
          onauxclick={event => { if (event.button === 1) void service.readNotification(entry.id); }}>
          {entry.title} ↗
        </a>
      {:else}
        <span title={entry.title}>{entry.title}</span>
      {/if}
      {#if entry.ongoing && !unreadOnly}<span class="ongoing">Ongoing</span>{/if}
      {#if entry.unread && !unreadOnly}<span class="sr-only" role="img" aria-label="Unread"></span>{/if}
    </h3>
    {#if entry.preview}
      <div dir="auto" style="white-space:pre-wrap;overflow-wrap:anywhere">{entry.preview}</div>
    {/if}
    {#if grainPath || entry.senderName || body}
      <p title={entry.senderName ? 'From ' + entry.senderName + (body ? ': ' + body : '') : body}>
        {#if grainPath}
          {@render notificationLink(entry, grainPath, entry.title)}{entry.senderName ? ' · ' : ''}
        {/if}
        {#if entry.senderName}
          <span><Avatar name={entry.senderName} src={entry.senderPictureUrl} size={16} /> <span>From {entry.senderName}</span></span>{body ? ' · ' : ''}
        {/if}{body}
      </p>
    {/if}
  </div>
{/snippet}

{#snippet received(entry: Notification)}
  <time datetime={entry.timestamp || undefined} title={entry.timestamp ? new Date(entry.timestamp).toLocaleString() : ''}>{#if entry.timestamp}{new Date(entry.timestamp).toLocaleDateString()}<br /> {new Date(entry.timestamp).toLocaleTimeString([], {hour:'numeric',minute:'2-digit'})}{/if}</time>
{/snippet}

{#snippet dismiss(entry: Notification)}
  <Button variant="secondary" disabled={base.pending} aria-label={`${entry.ongoing ? 'Cancel activity for' : 'Dismiss'} ${notificationLabel(entry)}`}
    onclick={event => dismissRows([entry], event.currentTarget)}>{entry.ongoing ? 'Cancel activity' : 'Dismiss'}</Button>
{/snippet}

{#if detail}
  {#key detail.key}<NotificationDialog notificationKey={detail.key} title={detail.title} {service} returnFocus={detail.returnFocus} onclose={() => detail = undefined} />{/key}
{/if}
<style>
  .actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--ss-space-2); margin: var(--ss-space-3); font-size: var(--ss-text-small); }
  .selection-count { font-variant-numeric: tabular-nums; white-space: nowrap; }
  input[type=checkbox] { accent-color: var(--ss-brand); vertical-align: middle; }
  .ongoing { font-size: .75rem; font-weight: 400; color: var(--ss-muted); flex: none; }
  p { margin-inline: var(--ss-space-3); }
  .empty { color: var(--ss-muted); padding-block: var(--ss-space-5); }
  .table-scroll { container-type: inline-size; }
  table { width: 100%; border-collapse: collapse; font-size: var(--ss-text-small); }
  th {
    position: sticky;
    top: var(--ss-header-height);
    z-index: 1;
    padding: .5rem .75rem;
    color: var(--ss-muted);
    background: var(--ss-canvas);
    box-shadow: inset 0 1px var(--ss-border), inset 0 -1px var(--ss-border);
    border-block: 1px solid var(--ss-border);
    text-align: left;
    font-size: .6875rem;
    font-weight: 600;
    letter-spacing: .06em;
    text-transform: uppercase;
  }
  td { padding: .7rem .75rem; vertical-align: middle; }
  tbody tr:not(:last-child) { border-bottom: 1px solid color-mix(in srgb, var(--ss-border) 45%, var(--ss-surface)); }
  tbody tr.checked, tbody tr:hover, tbody tr:focus-within { background: var(--ss-brand-subtle); }
  .message { width: 100%; max-width: 0; }
  .row-action { text-align: right; white-space: nowrap; }
  .received { text-align: right; white-space: nowrap; }
  .received time { display: block; font-variant-numeric: tabular-nums; }
  .message .copy p { font-size: .8rem; }
  .message h3 { font-weight: 400; }
  .message h3.unread { font-weight: 700; }
  .message h3 a, .message .title-action { color: var(--ss-text); }
  .message h3 a:hover, .message .title-action:hover { color: var(--ss-brand); }
  @container (max-width: 42rem) {
    table, thead, tbody { display: block; }
    thead { position: sticky; top: var(--ss-header-height); z-index: 1; }
    tr { display: grid; grid-template-columns: 2.25rem minmax(0, 1fr); align-items: center; }
    th { position: static; display: flex; align-items: center; align-self: stretch; padding-inline: .5rem; }
    th.received, th.row-action { position: absolute; clip-path: inset(50%); }
    tbody tr { padding-block: .5rem; }
    td { padding: .125rem .5rem; min-width: 0; }
    .message { width: auto; max-width: none; }
    td.select { grid-row: 1 / 4; }
    td.row-action { text-align: left; }
    .received time { text-align: left; white-space: normal; }
    .received br { display: none; }
  }
  ul { display:grid; grid-template-columns:minmax(0,1fr) max-content max-content; column-gap:1rem; list-style:none; margin:0; padding:0; }
  li { display:grid; grid-column:1 / -1; grid-template-columns:subgrid; align-items:center; column-gap:inherit; border-top:1px solid var(--ss-border); padding:.65rem 0; }
  .copy { min-width:0; }
  .copy a, .title-action { text-decoration: none; text-underline-offset: .2em; }
  .copy a:hover, .title-action:hover { text-decoration: underline; }
  h3 { display:flex; align-items:center; gap:.4rem; margin:0; font-size:var(--ss-text-small); }
  h3 a, h3 span, .title-action { display:block; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
  a, .title-action { color:var(--ss-brand); }
  .title-action { border:0; padding:0; background:none; font:inherit; text-align:left; cursor:pointer; }
  a:focus-visible, .title-action:focus-visible { outline:2px solid var(--ss-focus); outline-offset:2px; }
  .copy p { margin:.2rem 0 0; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; color:var(--ss-muted); font-size:var(--ss-text-small); }
  time { font-size:.75rem; color:var(--ss-muted); text-align:right; }
  .preview { overflow: auto; overscroll-behavior: contain; }
  .preview > p { margin: 0; padding: 1.25rem 1rem; text-align: center; color: var(--ss-muted); }
  .preview ul { grid-template-columns: minmax(0, 1fr) max-content; column-gap: .75rem; }
  .preview li { padding: .75rem 1rem; row-gap: .35rem; }
  .preview li:first-child { border-top: 0; }
  .preview .copy { grid-row: span 2; }
  .preview h3 { font-weight: 550; }
  .preview .copy p { font-size: .75rem; }
  .preview .copy p a { color: var(--ss-chrome-focus); }
  .preview h3 a, .preview .title-action { color: var(--ss-text); white-space: normal; overflow-wrap: anywhere; }
  .preview h3 a:hover, .preview .title-action:hover { color: var(--ss-chrome-focus); }
  .preview time { font-size: .7rem; }
  .preview li :global(button.secondary) { min-height: 1.5rem; padding: .125rem .5rem; font-size: .75rem; }
  .all {
    flex: none;
    padding: .75rem;
    border-top: 1px solid var(--ss-border);
    background: var(--ss-canvas);
    color: var(--ss-chrome-focus);
    text-align: center;
    text-decoration: none;
    font-weight: 550;
  }
  .all:hover, .all:focus-visible { background: var(--ss-brand-subtle); color: white; outline-offset: -3px; }
  @media(max-width:480px) { ul { column-gap:.4rem; } time { font-size:.65rem; } }
</style>
