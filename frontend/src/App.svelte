<script lang="ts">
  import { pinned, activityLink } from './lib/pwa';
  import { watchDelivery, badge, pushRequest } from './lib/push';
  import { MediaQuery } from 'svelte/reactivity';
  import { horizontalSwipe } from './lib/horizontal-swipe';
  import TabCountIcon from './components/ui/TabCountIcon.svelte';
  import sandstormLogo from './sandstorm-logo.svg?no-inline';
  import { presentation } from './lib/shell-configuration';
  import { readTabs, saveTabs } from './lib/workspace-storage';
  import MaintenanceBanner from './components/configuration/MaintenanceBanner.svelte';
  import { Tooltip } from 'bits-ui';
  import ToolbarPopover from './components/ui/ToolbarPopover.svelte';
  import LazyPage from './components/LazyPage.svelte';
  import {adminPages} from './lib/admin-pages';
  import SignIn from './SignIn.svelte';
  import OAuthComplete from './OAuthComplete.svelte';
  import { readSidebarCollapsed, saveSidebarCollapsed } from './lib/preferences';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import GrainIcon from './components/ui/GrainIcon.svelte';
  import ShellIcon from './components/ui/ShellIcon.svelte';
  import Button from './components/ui/Button.svelte';
  import Panel from './components/ui/Panel.svelte';
  import { onMount, setContext, tick, untrack } from 'svelte';
  import { grainRoute, sharedRoute, rememberRoute } from './lib/router';
  import RestoreGrain from './RestoreGrain.svelte';
  import { NavigationController } from './lib/navigation';
  import { ShellService, initialShellState, type ShellState } from './lib/shell';
  import GrainFrame from './GrainFrame.svelte';
  import Apps from './Apps.svelte';
  import AccountMenu from './AccountMenu.svelte';
  import Grains from './Grains.svelte';
  import { cloneGrain, listScheduledTasks, saveSharedGrain } from './lib/grain-management';
  import Notifications from './Notifications.svelte';
  import './styles.css';

  let live = $state.raw<ShellState>(initialShellState());
  let held = $state.raw<ShellState | null>(null);
  let connectionRevision = $state(0);
  const model = $derived(held ?? live);
  const service = new ShellService(next => untrack(() => {
    // Retain only the rendered view. ShellService releases the failed
    // connection, its capabilities and any pending mutations as usual.
    if (!held && live.rpcReady && live.status === 'ready' && (!next.rpcReady || next.status === 'connecting')) held = live;
    if (held && (held.accountKey !== next.accountKey || next.status === 'signed-out' ||
        next.status === 'stopped' || (next.status === 'ready' && next.rpcReady))) {
      held = null;
      // Recreate route subscriptions against the new connection.
      connectionRevision++;
    }
    live = next;
  }));
  let pinUnread=$state(false);
  const pushAccount = $derived(live.status === 'ready' && !live.fixture ? live.accountKey : null);
  const signedOut = $derived(model.status === 'signed-out');
  $effect(()=>{
    connectionRevision;
    const account = pushAccount;
    if (signedOut) { badge(0); pinUnread=false; }
    if (!account) return;
    return watchDelivery(service,account,count=>pinUnread=count>0);
  });
  $effect(()=>{
    const account = pushAccount;
    if (route.page!=='notifications' || !account) return;
    const link=activityLink(location.pathname);
    if (!link) return;
    let active=true;
    void pushRequest<{path:string}>(account,'link',{id:link[2],grain:link[1]||''}).then(({path})=>{
      if(!active) return;
      void service.readNotification(link[2]);
      const target=pinned && path==='/grain/'+pinned ? path+'/' : path;
      history.replaceState(null,'',target);
      navigation.navigate(target,true);
    }).catch(()=>{if(active) location.replace(pinned ? '/grain/'+pinned+'/' : '/notifications');});
    return ()=>{active=false;};
  });
  let content = $state<HTMLDivElement>();
  let header = $state<HTMLElement>();
  let toolbarTarget = $state<HTMLDivElement>();
  let headerHeight = $state(44);
  let focusVersion = 0;
  let sharedAccount = $state<string>();
  let sharedTabs = $state<{webkey:string;path:string;title:string;iconSrc:string;opened:boolean;persist:boolean}[]>([]);
  $effect(() => {
    const current = route;
    // Login, callback, and log pages do not restore a workspace.
    if (['login','oauth-complete','grainlog'].includes(current.page)) {
      if (sharedAccount && sharedAccount !== (model.accountKey || 'guest')) {
        sharedAccount = undefined;
        sharedTabs = [];
      }
      return;
    }
    if (model.status === 'ready' || model.status === 'signed-out') {
      const account = model.accountKey || 'guest';
      if (sharedAccount !== account) {
        sharedAccount = account;
        sharedTabs = pinned ? [] : readTabs(account,'shared').map(tab=>({webkey:tab.id,path:tab.path,title:'Shared grain',iconSrc:'',opened:false,persist:true}));
      }
    }
    if (current.page === 'shared' && (model.status === 'ready' || model.status === 'signed-out')) {
      const tab = sharedTabs.find(tab => tab.webkey === current.webkey);
      if (tab) {
        tab.path = current.path;
        tab.opened = true;
      } else {
        sharedTabs.push({webkey:current.webkey,path:current.path,title:'Shared grain',iconSrc:'',opened:true,persist:false});
      }
    }
  });
  $effect(() => {
    // Wait for inspection so account-switch prompts never enter a saved workspace.
    if (!pinned && sharedAccount) saveTabs(sharedAccount, 'shared', sharedTabs
      .filter(tab => tab.persist)
      .map(tab => ({id:tab.webkey, path:tab.path})));
  });
  function sharedPathChanged(webkey:string,path:string) {
    sharedTabs = sharedTabs.map(tab=>tab.webkey===webkey?{...tab,path}:tab);
    navigation.updateSharedPath(webkey,path);
  }
  function closeShared(webkey:string) {
    sharedTabs=sharedTabs.filter(tab=>tab.webkey!==webkey);
    if (route.page==='shared' && route.webkey===webkey) navigate('/grain');
  }
  const mobile = new MediaQuery('(max-width: 600px)');
  let desktopCollapsed = $state(readSidebarCollapsed());
  const sidebarCollapsed = $derived(!mobile.current && desktopCollapsed);

  async function signOut(onSuccess?: () => void) {
    if (await service.logout(onSuccess)) navigation.navigate(pinned ? grainRoute(pinned) : '/login');
  }
  function toggleSidebar() {
    desktopCollapsed = !desktopCollapsed;
    saveSidebarCollapsed(desktopCollapsed);
  }
  const navigation = new NavigationController({
    close: () => service.selectGrain(null),
    open: (id, path) => service.openGrain(id, path),
    changed: (next, focus) => {
      route = next;
      service.selectGrain(next.page === 'grain' ? next.grainId : null);
      if (focus) {
        const version = ++focusVersion;
        void tick().then(() => { if (version === focusVersion) content?.focus(); });
      }
    },
  });
  let route = $state(navigation.route);
  const connecting = $derived(!model.activeGrain && !(route.page === 'grain' && model.rpcReady) && !['shared', 'missing'].includes(route.page) && ['connecting', 'reconnecting', 'waiting'].includes(model.status));
  // Guests can use the grain sidebar to return to shared tabs.
  const landingPage = $derived(route.page === 'grains' && !sharedTabs.length);
  const resumeAfterLogin = $derived(route.page === 'grain' || (route.page === 'notifications' && !!activityLink(location.pathname)));
  const loginPage = $derived(route.page === 'login' || ((landingPage || resumeAfterLogin) && signedOut));
  const hideNavigation = $derived(loginPage || (landingPage && connecting && !model.account));
  const view = $derived(route.page === 'grain' ? 'grains' : route.page);
  const pageTitle = $derived(loginPage ? 'Sign in' : model.activeGrain?.title || ({admin:route.page==='admin' && route.section ? adminPages[route.section][0] : 'Administration','oauth-complete':'Authorization',users:'Users',transfers:'Transfer grains','invite-users':'Invite users',signup:'Server invitation',login:'Sign in', install:'Install app', notifications:'Notifications', grains:'Grains', trash:'Trash', apps:'Apps', account:'Account', grain:'Grain', grainlog:'Grain debug log', shared:'Shared grain', missing:'Page not found'}[route.page]));
  $effect(() => {
    const current = route;
    if (held) return;
    navigation.sync(live);
    if (!pinned && model.status === 'ready' && !model.openingGrain && !['login','oauth-complete','grainlog'].includes(current.page)) {
      void service.restoreWorkspace(current.page === 'grain' ? current.grainId : undefined);
    }
  });
  const menuById = $derived(new Map(model.grains.map(grain => [grain.key,grain])));
  let switcher = $state<HTMLDivElement>();
  const tabs = $derived([
    ...model.openGrains.map(grain => ({
      key: grain.url, href: grainRoute(grain.grainId, grain.path),
      title: grain.title, icon: grain.iconSrc, current: model.activeGrain?.grainId === grain.grainId,
      unread: menuById.get(grain.grainId)?.unread, retry: false, close: () => closeTab(grain.grainId),
    })),
    ...model.retryTabs.map(tab => ({
      key: 'retry:' + tab.grainId, href: grainRoute(tab.grainId, tab.path),
      title: menuById.get(tab.grainId)?.title || tab.grainId, icon: menuById.get(tab.grainId)?.iconSrc || '',
      current: false, unread: false, retry: true, close: () => closeTab(tab.grainId),
    })),
    ...sharedTabs.map(tab => ({
      key: 'shared:' + tab.webkey, href: sharedRoute(tab.webkey, tab.path),
      title: tab.title, icon: tab.iconSrc, current: route.page === 'shared' && route.webkey === tab.webkey,
      unread: false, retry: false, close: () => closeShared(tab.webkey),
    })),
  ]);
  function followLink(event: MouseEvent, path: string) {
    switcher?.hidePopover();
    navigation.link(event, path);
  }

  // Grain frames own their touch events. Keep tab gestures on the shell toolbar.
  const tabSwipes = horizontalSwipe(direction => {
    const current = tabs.findIndex(tab => tab.current);
    if (current < 0) return;
    const next = tabs[current + (direction === 'left' ? 1 : -1)];
    if (next) navigate(next.href);
  });

  let frameTitle = $state.raw<{title: string}>();
  setContext('activeFrameTitle', (title: string) => {
    const current = {title};
    frameTitle = current;
    // A previously active frame may clean up after its successor.
    return () => { if (frameTitle === current) frameTitle = undefined; };
  });
  const windowTitle = $derived((frameTitle?.title ?? pageTitle) + ' · ' + ($presentation.serverTitle || 'Sandstorm'));
  const bannerApp = $derived(model.activeGrain && menuById.get(model.activeGrain.grainId)?.appTitle || '');
  const homeLabel = $derived($presentation.whitelabelUseServerTitleForHomeText && $presentation.serverTitle || 'Sandstorm');
  const navigate = (path: string) => navigation.navigate(path);
  $effect(() => {
    const bar = header;
    if (!bar) return;
    const observer = new ResizeObserver(() => { headerHeight = bar.getBoundingClientRect().height; });
    observer.observe(bar);
    return () => observer.disconnect();
  });
  onMount(() => {
    const resume=()=>{ if (!document.hidden) service.connection.retryPending(); };
    document.addEventListener('visibilitychange',resume);
    window.addEventListener('pageshow',resume);
    service.start();
    return () => {
      window.removeEventListener('pageshow',resume);
      document.removeEventListener('visibilitychange',resume);
      service.stop();
    };
  });
  function openAccountGrain(webkey: string, id: string) {
    if (route.page !== 'shared' || route.webkey !== webkey) return;
    sharedTabs = sharedTabs.filter(tab => tab.webkey !== webkey);
    // Back should return to the previous page without redeeming the link again.
    const path = grainRoute(id, route.path);
    history.replaceState(null, '', path);
    navigation.navigate(path, true);
  }
  async function copyGrain(id: string) {
    const account = model.accountKey;
    const copy = await cloneGrain(service.connection, id);
    if (account === model.accountKey && route.page === 'grain' && route.grainId === id) navigate(grainRoute(copy));
  }
  async function trashGrain(id: string) {
    const account = model.accountKey;
    await service.manageGrain(id, 'trash');
    if (account === model.accountKey && route.page === 'grain' && route.grainId === id) navigate('/grain');
  }
  function closeTab(id: string) {
    service.closeGrain(id);
    if (route.page === 'grain' && route.grainId === id) navigate('/grain');
  }
  function pathChanged(id: string, path: string) {
    service.grainPathChanged(id, path);
    navigation.updatePath(id, path);
  }
</script>

<svelte:document onvisibilitychange={() => { if (!document.hidden) service.connection.retryPending(); }} />
<svelte:window ononline={() => service.connection.retryPending()} onpopstate={() => navigation.navigate(location.pathname + location.search + location.hash, true)} />
<svelte:head>
  {#if route.page !== 'grainlog' || model.status !== 'ready'}<title>{windowTitle}</title>{/if}
  <meta name="description" content="Experimental Sandstorm shell running on Rust and Svelte." />
</svelte:head>

{#if route.page === 'grainlog'}
  {@const id = route.grainId}
  <main>
    {#if model.status === 'ready'}
      {#key JSON.stringify([model.accountKey, id])}
        <LazyPage module={import('./GrainLog.svelte')}>
          {#snippet children(GrainLog)}<GrainLog grainId={id} title={menuById.get(id)?.title} {windowTitle} {connectionRevision} />{/snippet}
        </LazyPage>
      {/key}
    {:else if model.status === 'signed-out'}
      <Panel><a href="/login" onclick={rememberRoute}>Sign in to view the grain debug log</a></Panel>
    {:else if model.connectionError}
      <p role="alert">{model.connectionError}</p>
    {:else}
      <LoadingStatus label="Connecting to Sandstorm…" />
    {/if}
  </main>
{:else}
<Tooltip.Provider delayDuration={200}>
<div class="shell" style:--ss-header-height={`${headerHeight}px`}>
  {#if live.updateAvailable || held}
    <div class="update-notice"><span role="status">{live.updateAvailable ? 'Sandstorm was updated.' : 'Reconnecting to Sandstorm…'}</span>
      {#if live.updateAvailable}<Button variant="secondary" onclick={() => location.reload()}>Reload page</Button>{/if}</div>
  {/if}
<header {@attach mobile.current ? tabSwipes : undefined} inert={!!held} bind:this={header} class:has-grain={!!model.activeGrain}>
  <div class="brand-group" class:compact={sidebarCollapsed && !loginPage}>
    <a class="brand" href="/grain" aria-label={homeLabel} onclick={event => navigation.link(event, '/grain')}>
      <img class="brand-logo" src={sandstormLogo} width="28" height="30" alt="" />
      <span class="wordmark-clip"><span class="wordmark">{homeLabel}</span></span>
    </a>
  </div>
  <div class="grain-toolbar" bind:this={toolbarTarget}>
    {#if route.page === 'apps' || ((route.page === 'grains' || route.page === 'notifications') && !hideNavigation) || route.page === 'trash' || route.page === 'install' || route.page === 'admin'}
      <h1 class="page-title">{pageTitle}</h1>
    {/if}
  </div>
  <MaintenanceBanner appName={bannerApp} />
  <div class="topbar-actions">
    {#if !hideNavigation}
    <!-- The portal lives outside the inert header. Close it when its connection goes away. -->
    {#key held ?? model.accountKey}
      {#if mobile.current && !pinned}
        <Button variant="chrome" aria-haspopup="dialog" aria-label={`Open tabs (${tabs.length})`}
          popovertarget="tab-switcher">
          <TabCountIcon count={tabs.length} />
        </Button>
      {/if}
      <ToolbarPopover label="Notifications" icon="bell" compact
        unread={model.fixture ? model.entries.some(entry => entry.unread) : pinned ? pinUnread : model.hasUnread}>
        {#snippet children(onclose)}
          <Notifications {model} {service} {navigate} {onclose} />
        {/snippet}
      </ToolbarPopover>
    {/key}
    {/if}
    {#if !hideNavigation || loginPage}
      <AccountMenu {model} navigate={(event, path) => navigation.link(event, path)} {signOut} />
    {/if}
  </div>
</header>
<main inert={!!held} class="shell-layout" class:login-page={loginPage || !!pinned} class:collapsed={sidebarCollapsed}>
  {#if !hideNavigation && !pinned}
  {#snippet shellLinks()}
    <nav aria-label="Shell pages">
      <a href="/apps" aria-label="Apps" title={sidebarCollapsed ? 'Apps' : undefined} aria-current={view === 'apps' || view === 'install' ? 'page' : undefined} onclick={event => followLink(event, '/apps')}><ShellIcon name="apps" /><span>Apps</span></a>
      <a href="/grain" aria-label="Grains" title={sidebarCollapsed ? 'Grains' : undefined} aria-current={route.page === 'grains' ? 'page' : undefined} onclick={event => followLink(event, '/grain')}><ShellIcon name="folder" /><span>Grains</span></a>
      <ul class="open-grains" aria-label="Open grains">
        {#each tabs as tab (tab.key)}
          <li class:current={tab.current}>
            <a href={tab.href} title={tab.title} aria-current={tab.current ? 'page' : undefined}
              aria-label={`${tab.retry ? 'Reopen' : 'Switch to'} ${tab.title}${tab.unread ? ', unread activity' : ''}`}
              onclick={event => followLink(event, tab.href)}>
              <GrainIcon src={tab.icon} /><span>{tab.title}</span>
              {#if tab.unread}<small aria-hidden="true">●</small>{/if}
            </a>
            <div class="close-grain"><Button variant="chrome" aria-label={`Close ${tab.title}`}
              title={`Close ${tab.title}`} onclick={tab.close}><ShellIcon name="close" /></Button></div>
          </li>
        {/each}
      </ul>
    </nav>
    <div class="shell-links">
      {#if !mobile.current}
        <div class="sidebar-toggle"><Button variant="chrome" onclick={toggleSidebar} aria-controls="shell-sidebar" aria-expanded={!sidebarCollapsed}
          aria-label={sidebarCollapsed ? 'Expand sidebar' : 'Collapse sidebar'} title={sidebarCollapsed ? 'Expand sidebar' : 'Collapse sidebar'}><ShellIcon name="sidebar" /></Button></div>
      {/if}
    </div>
  {/snippet}
  {#if mobile.current}
    {#key held ?? model.accountKey}
      <div id="tab-switcher" popover="auto" role="dialog" bind:this={switcher} aria-label="Open tabs">
        <div class="switcher-heading">
          <h2>Open tabs ({tabs.length})</h2>
          <Button variant="chrome" aria-label="Dismiss tab switcher" popovertarget="tab-switcher" popovertargetaction="hide"><ShellIcon name="close" /></Button>
        </div>
        {@render shellLinks()}
      </div>
    {/key}
  {:else}
    <aside id="shell-sidebar" aria-label="Shell navigation">{@render shellLinks()}</aside>
  {/if}
  {/if}
  <div class="route-content" class:connecting class:workspace={!!model.activeGrain || route.page === 'shared'} bind:this={content} tabindex="-1">
  <p class="sr-only" aria-live="polite" aria-atomic="true">{pageTitle}</p>
  {#if model.connectionError && !held}<p class="error" role="alert">{model.connectionError}</p>{/if}
  {#if model.notificationError || model.grainError}
    <div class="error" role="alert"><p>{model.notificationError}</p><p>{model.grainError}</p>
      <Button onclick={() => service.clearErrors()}>Dismiss message</Button></div>
  {/if}
  {#if toolbarTarget}
    {#each sharedTabs.filter(tab => tab.opened) as tab (tab.webkey)}
      {@const toolbar = toolbarTarget}
      {@const active = route.page==='shared' && route.webkey===tab.webkey}
      <LazyPage module={import('./SharedGrain.svelte')} {active}>
        {#snippet children(SharedGrain)}
          <SharedGrain switchAccount={() => signOut(rememberRoute)} redeem={() => saveSharedGrain(service.connection, tab.webkey)}
            openAccountGrain={id => openAccountGrain(tab.webkey, id)} unreadFor={id => menuById.get(id)?.unread} webkey={tab.webkey} path={tab.path} {active}
            openOffer={target => { if (navigation.route.page === 'shared' && navigation.route.webkey === tab.webkey) navigate(target); }}
            toolbarTarget={toolbar} accountKey={model.accountKey} pathChanged={path=>sharedPathChanged(tab.webkey,path)}
            metadataChanged={(title, iconSrc, recipientOnly) => {
              sharedTabs = sharedTabs.map(item => item.webkey === tab.webkey ? {...item, title, iconSrc, persist:!recipientOnly} : item);
            }} />
        {/snippet}
      </LazyPage>
    {/each}
    {#each model.openGrains as grain (grain.url + ":" + (grain.frameRevision ?? 0))}
      {@const active = route.page === 'grain' && route.grainId === grain.grainId && model.activeGrain?.grainId === grain.grainId}
      <GrainFrame {toolbarTarget} {active} clone={() => copyGrain(grain.grainId)} trash={() => trashGrain(grain.grainId)}
        suspended={!!held || grain.suspended} activityReady={!held && !grain.suspended && model.status === 'ready'} unread={menuById.get(grain.grainId)?.unread}
        acknowledgeActivity={() => service.acknowledgeActivity(grain)}
        onFrameReload={() => service.frameReloaded(grain.grainId)} viewOffers={service.viewOffers(grain.grainId)}
        openOffer={target => {
          if (navigation.route.page === 'grain' && navigation.route.grainId === grain.grainId && model.activeGrain?.url === grain.url) navigate(target);
        }}
        scheduledTasks={after => listScheduledTasks(service.connection, grain.grainId, after)}
        restart={() => service.manageGrain(grain.grainId, 'restart')} prepareBackup={() => service.prepareBackup(grain.grainId)}
        pathChanged={path => pathChanged(grain.grainId, path)} rename={title => service.renameGrain(grain.grainId, title)}
        powerboxActions={service.powerbox(grain.grainId)} sharingActions={service.sharing(grain.grainId)} renderTemplate={(input, lifetime) => service.renderTemplate(grain.grainId, input, lifetime)} {grain} />
    {/each}
  {/if}
  {#if !model.activeGrain}
  {#if connecting}
    <div class="connection-loading"><LoadingStatus
      label={model.status === 'waiting' ? 'Waiting for Sandstorm…' : model.status === 'reconnecting' ? 'Reconnecting to Sandstorm…' : 'Connecting to Sandstorm…'}
      detail={model.status === 'waiting' ? 'Your login will be checked when the server returns.' : ''} /></div>
  {/if}
  <div class="route-page" hidden={connecting}>
  {#key connectionRevision}
  {#if route.page === 'missing'}
    <Panel><h2>Page not found</h2><Button onclick={() => navigate('/grain')}>Go to grains</Button></Panel>
  {:else if route.page === 'oauth-complete'}
    <OAuthComplete />
  {:else if loginPage}
    <SignIn grain={resumeAfterLogin} />
  {:else if route.page === 'admin'}
    {@const section = route.section}
    {#key model.accountKey}
      <LazyPage module={import('./Admin.svelte')}>
        {#snippet children(Admin)}<Admin isAdmin={model.isAdmin} {section} connection={service.connection} ready={model.status==='ready'} signedOut={model.status==='signed-out'} link={(e,path)=>navigation.link(e,path)} />{/snippet}
      </LazyPage>
    {/key}
  {:else if route.page === 'users'}
    {@const id = route.id}
    {#key [model.accountKey, id].join(':')}
      <LazyPage module={import('./Users.svelte')}>
        {#snippet children(Users)}<Users {id} settings={service.accountSettings} ready={model.status === 'ready' && !model.fixture} signedOut={model.status === 'signed-out'} link={(event,path)=>navigation.link(event,path)} />{/snippet}
      </LazyPage>
    {/key}
  {:else if route.page === 'transfers'}
    {#key model.accountKey}
      <LazyPage module={import('./Transfers.svelte')}>
        {#snippet children(Transfers)}<Transfers {model} />{/snippet}
      </LazyPage>
    {/key}
  {:else if route.page === 'invite-users'}
    {#key model.accountKey}
      <LazyPage module={import('./InviteUsers.svelte')}>
        {#snippet children(InviteUsers)}<InviteUsers {model} settings={service.accountSettings} />{/snippet}
      </LazyPage>
    {/key}
  {:else if route.page === 'signup'}
    {@const invitationKey = route.key}
    {#key model.accountKey + invitationKey}
      <LazyPage module={import('./Invitation.svelte')}>
        {#snippet children(Invitation)}<Invitation settings={service.accountSettings} {invitationKey} signedIn={model.status === 'ready'} />{/snippet}
      </LazyPage>
    {/key}
  {:else if route.page === 'install'}
    {@const {packageId, url} = route}
    {#key (packageId || '') + url + model.accountKey}
      <LazyPage module={import('./Install.svelte')}>
        {#snippet children(Install)}<Install {service} {model} {navigate} {packageId} {url} />{/snippet}
      </LazyPage>
    {/key}
  {:else if route.page === 'shared'}
    {@const webkey = route.webkey}
    {#if !sharedTabs.some(tab=>tab.webkey===webkey)}<Panel><LoadingStatus label="Connecting…" /></Panel>{/if}
  {:else if route.page === 'grain'}
    <Panel aria-label="Grain route">
      <h2>Grain</h2>
      {#if model.status === 'waiting'}
        <LoadingStatus label="Waiting for Sandstorm…" detail="Your login will be checked when the server returns." />
      {:else if !model.rpcReady || model.openingGrain}<LoadingStatus label="Opening grain…" detail="Starting the app and establishing its session." />
      {:else if model.grainTrash === 'personal'}
        {@const id = route.grainId}
        {#key JSON.stringify([model.accountKey, id])}
          <RestoreGrain restore={() => service.manageGrain(id, 'restore')} reopen={() => navigation.reopen()} />
        {/key}
      {:else}
        {#if model.grainTrash === 'owner'}<p>The owner moved this grain to the Trash. You can open it again if they restore it.</p>{/if}
        <Button onclick={() => navigation.reopen()}>Reopen grain</Button>
      {/if}
      <Button variant="secondary" onclick={() => navigate('/grain')}>Back to grains</Button>
    </Panel>
  {:else if view === 'account'}
    <LazyPage module={import('./Account.svelte')}>
      {#snippet children(Account)}<Account {model} {service} link={(event, path) => navigation.link(event, path)} />{/snippet}
    </LazyPage>
  {:else if view === 'apps'}
    <Apps {service} {model} {navigate} appId={route.page === 'apps' ? route.appId : undefined}
      created={id => navigate(grainRoute(id))} checkGrains={() => navigate('/grain')} />
  {:else if view === 'grains' || view === 'trash'}
    <Grains {model} {service} {navigate} trash={route.page === 'trash'} />
  {:else}
    <Notifications {model} {service} {navigate} />
  {/if}
  {/key}
  </div>
  {/if}
  </div>
</main>
</div>
</Tooltip.Provider>
{/if}

<style>
  .update-notice {
    position: fixed;
    z-index: calc(var(--ss-layer-chrome) + 1);
    top: var(--ss-space-2);
    inset-inline: 0;
    width: max-content;
    max-width: calc(100% - 2 * var(--ss-space-2));
    margin-inline: auto;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--ss-space-2);
    padding: var(--ss-space-2) var(--ss-space-3);
    background: var(--ss-surface);
    border: 1px solid var(--ss-border);
    border-radius: var(--ss-radius-panel);
    box-shadow: var(--ss-shadow-dialog);
  }
  @media (prefers-reduced-motion: no-preference) {
    .update-notice { animation: update-arrives 100ms ease-out; }
  }
  @keyframes update-arrives {
    from { transform: translateY(calc(-100% - var(--ss-space-2))); }
    to { transform: translateY(0); }
  }
  .page-title { margin: 0; font-size: 1rem; font-weight: 600; color: var(--ss-chrome-text); }
  header {
    position: sticky;
    top: 0;
    z-index: var(--ss-layer-chrome);

    display: flex;
    justify-content: space-between;
    align-items: center;
    min-height: 2.75rem;
    --ss-control-height: 2.25rem;
    padding: 0 var(--ss-space-3);
    background: var(--ss-chrome-header);
    color: var(--ss-chrome-text);
  }

  .shell {
    /* Match the expanded links' 20px icons and inline padding. */
    --collapsed-width: calc(20px + 2 * var(--ss-space-3));
    --sidebar-transition: 90ms ease-out;
  }
  .brand-group {
    flex: 0 0 11.25rem;
    max-width: 11.25rem;
    display: flex;
    align-items: center;
    gap: var(--ss-space-2);
    min-width: 0;
  }

  .brand-group.compact { max-width: calc(var(--collapsed-width) - var(--ss-space-3)); }
  .wordmark-clip { overflow: clip; min-width: 0; }
  .wordmark {
    display: block;
    width: max-content;
    max-width: calc(11.25rem - 28px - var(--ss-space-2));
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .compact .wordmark { transform: translateX(-100%); visibility: hidden; }
  .brand-logo {
    flex-shrink: 0;
    margin-right: -6px;
    margin-top: -4px;
    filter: brightness(0) invert(1);
  }

  .brand {
    min-width:0;
    display: flex;
    align-items: center;
    gap: var(--ss-space-2);
    font-size: 1.125rem;
    font-weight: 700;
    letter-spacing: -.03em;
    color: inherit;
    text-decoration: none;
  }

  .topbar-actions {
    display: flex;
    align-items: center;
    gap: var(--ss-space-1);
    min-width: 0;
  }

  .shell-layout {
    display: grid;
    grid-template-columns: 12rem minmax(0, 1fr);
    min-height: calc(100dvh - var(--ss-header-height));

  }

  .shell-layout.collapsed {
    grid-template-columns: var(--collapsed-width) minmax(0, 1fr);
  }

  aside {
    position: sticky;
    top: var(--ss-header-height);
    height: calc(100dvh - var(--ss-header-height));
    overflow: clip;
    align-self: start;
    scrollbar-width: thin;
    color-scheme: dark;
    min-width: 0;
    display: flex;
    flex-direction: column;
    box-shadow: inset -1px 0 var(--ss-chrome-border);
    background: linear-gradient(12deg, transparent 35%, #ffffff08) top / 100% 5rem no-repeat var(--ss-chrome);
    color: var(--ss-chrome-text);
    padding: var(--ss-space-2) 0;
  }

  nav {
    grid-template-columns: minmax(0, 1fr);
    overflow-y: auto;
    overflow-x: hidden;
    min-height: 0;
    display: grid;
    gap: 0;
  }

  nav a {
    display: flex;
    align-items: center;
    min-height: var(--ss-control-height);
    padding: 0 var(--ss-space-3);
    gap: var(--ss-space-3);
    border-radius: 0;
    color: var(--ss-chrome-muted);
    text-decoration: none;
    font-weight: 600;
  }

  nav a:hover {
    background: var(--ss-chrome-hover);
  }

  nav a[aria-current=page] {
    color: var(--ss-chrome-text);
    background: var(--ss-chrome-selected);
  }

  .shell-links {
    flex-shrink: 0;
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    justify-content: space-between;
    gap: var(--ss-space-1);
    margin-top: auto;
    padding: var(--ss-space-2) 0;
    font-size: var(--ss-text-small);
  }

  .sidebar-toggle { margin-left: auto; }
  .collapsed .sidebar-toggle { margin: auto; }
  .collapsed .shell-links { flex-direction: column; align-items: stretch; }
  .collapsed nav a { padding-right: 0; }

  .collapsed aside span {
    display: none;
  }

  aside a:focus-visible, #tab-switcher a:focus-visible {
    outline-color: var(--ss-chrome-focus);
  }

  a {
    color: var(--ss-brand);
    text-underline-offset: .2em;
  }

  a:focus-visible {
    outline: 3px solid var(--ss-focus);
    outline-offset: -3px;
  }

  header a:focus-visible {
    outline-color: white;
  }

  h2 {
    font-size: var(--ss-text-title);
  }

  .route-content {
    grid-column: 2;
    min-width: 0;
    padding: var(--ss-space-3);
  }

  .shell-layout.login-page { display: flex; }
  .login-page .route-content { flex: 1; display: flex; flex-direction: column; padding: 0; }
  .route-content.connecting { display: flex; flex-direction: column; }
  .connection-loading { flex: 1; display: grid; place-items: center; min-width: 0; }
  .route-page { display: contents; }
  .route-page[hidden] { display: none; }

  .route-content:focus {
    outline: none;
  }

  .error {
    padding: var(--ss-space-3);
    margin: 0 0 var(--ss-space-3);
    color: var(--ss-danger);
    background: var(--ss-danger-subtle);
    border-radius: var(--ss-radius-control);
  }

  .grain-toolbar { flex: 1; min-width: 0; padding: 0 var(--ss-space-3); }
  .workspace { padding: 0; height: calc(100dvh - var(--ss-header-height)); display: flex; flex-direction: column; }
  .workspace > :global(.grain-view:not([hidden])), .workspace > :global(.shared-view:not([hidden])) { flex: 1; min-height: 0; }
  .open-grains { list-style: none; padding: 0; margin: 0; }
  .open-grains li { display: flex; align-items: center; min-width: 0; position: relative; }
  .open-grains li.current { background: var(--ss-chrome-selected); }
  .open-grains a { flex: 1; min-width: 0; font-weight: 400; font-size: .8125rem; padding-left: var(--ss-space-3); padding-right: 0; }
  .close-grain { flex: none; opacity: 0; }
  /* Inset the hover fill without shrinking the button's hit area. */
  .shell-layout:not(.collapsed) aside .close-grain :global(button.chrome) {
    padding: 0;
    border-width: 5px;
    border-radius: 9px;
    background-clip: padding-box;
  }
  .shell-layout:not(.collapsed) .open-grains li:is(:hover, :focus-within) .close-grain { opacity: 1; }
  @media (hover: none) {
    .shell-layout:not(.collapsed) .close-grain { opacity: 1; }
  }
  .collapsed .close-grain {
    position: absolute;
    left: 2px;
    top: 2px;
    display: flex;
    pointer-events: none;
  }
  .collapsed .close-grain :global(button.chrome) {
    min-width: 0;
    min-height: 0;
    width: 14px;
    height: 14px;
    padding: 0;
    border-radius: 4px;
    background: var(--ss-chrome-header) padding-box;
    color: var(--ss-chrome-text);
  }
  .collapsed .close-grain :global(button.chrome:hover) {
    background: var(--ss-chrome-text) padding-box;
    color: var(--ss-chrome-header);
  }
  .collapsed .close-grain :global(button.chrome:focus-visible) { outline-offset: 1px; }
  .collapsed .close-grain :global(svg) { width: 12px; height: 12px; stroke-width: 3; }
  .collapsed .close-grain:has(:global(button:focus-visible)),
  .collapsed .open-grains li:hover .close-grain {
    opacity: 1;
    pointer-events: auto;
  }
  .open-grains span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  header.has-grain .grain-toolbar { min-width: min(13rem, 55vw); }
  #tab-switcher {
    inset: var(--ss-header-height) 0 0;
    margin: 0;
    padding: 0 0 env(safe-area-inset-bottom);
    border: none;
    width: 100%;
    height: auto;
    max-width: none;
    max-height: none;
    background: var(--ss-chrome);
    color: var(--ss-chrome-text);
    overscroll-behavior: contain;
    --ss-control-height: 3rem;
  }
  #tab-switcher:popover-open { display: flex; flex-direction: column; }
  .switcher-heading {
    --ss-control-height: 2.75rem;
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding-left: var(--ss-space-3);
    background: var(--ss-chrome-header);
  }
  #tab-switcher .open-grains { border-top: 1px solid var(--ss-chrome-border); }
  #tab-switcher .open-grains a { font-size: 1rem; }
  #tab-switcher .close-grain { opacity: 1; }
  .switcher-heading h2 { margin: 0; font-size: .875rem; font-weight: 600; }
  #tab-switcher :global(button.chrome) {
    width: var(--ss-control-height);
    height: var(--ss-control-height);
    border: none;
    border-radius: 0;
  }

  @media (max-width: 32rem) {
    header.has-grain .brand-group { max-width: 28px; }
    header.has-grain .wordmark-clip { display: none; }
    header.has-grain .grain-toolbar { padding-inline: var(--ss-space-2); }
  }
  @media (prefers-reduced-motion: no-preference) {
    .brand-group { transition: max-width var(--sidebar-transition); }
    .wordmark { transition: transform var(--sidebar-transition), visibility var(--sidebar-transition); }
    @media (width > 600px) {
      .shell-layout { transition: grid-template-columns var(--sidebar-transition); }
    }
  }
  @media (max-width: 420px) {
    header:has(.page-title) { flex-wrap: wrap; }
    .grain-toolbar:has(.page-title) {
      order: 3;
      flex-basis: 100%;
      padding: 0 0 var(--ss-space-2);
    }
  }
  @media (max-width: 600px) {
    .shell-layout { grid-template-columns: minmax(0, 1fr); }
    .route-content { grid-column: 1; }
    header { touch-action: pan-y pinch-zoom; padding-right: var(--ss-space-2); }
    header.has-grain .grain-toolbar { min-width: 0; }
    header:not(.has-grain) .brand-group { flex: 0 1 auto; max-width:40vw; }
    header:not(.has-grain) .wordmark { max-width: calc(40vw - 28px - var(--ss-space-2)); }
    header:not(.has-grain) .brand { font-size: 1rem; }
    .route-content:not(.workspace) { padding: var(--ss-space-2); }
  }
</style>
