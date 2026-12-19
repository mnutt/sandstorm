<script lang="ts">
  import { adminPages, type AdminSection } from './lib/admin-pages';
  import type { ShellConnection } from './lib/connection';
  import { rememberRoute } from './lib/router';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';
  import Panel from './components/ui/Panel.svelte';

  let {section, connection, ready, signedOut, isAdmin, link}: {
    section?: AdminSection; connection: ShellConnection; ready: boolean; signedOut: boolean; isAdmin: boolean;
    link: (event: MouseEvent, path: string) => void;
  } = $props();

  const screens = {
    Configuration: () => import('./admin/Configuration.svelte'),
    Identity: () => import('./admin/Identity.svelte'),
    Resources: () => import('./admin/Resources.svelte'),
    Tasks: () => import('./admin/Tasks.svelte'),
    Monitoring: () => import('./admin/Monitoring.svelte'),
    Certificates: () => import('./admin/Certificates.svelte'),
  };
  // A root snapshot may replace the model while the same editor is open.
  // Keep its import promise and draft until the selected screen actually changes.
  const loadScreen = $derived(ready && isAdmin && section ? screens[adminPages[section][1]] : undefined);
  const screen = $derived(loadScreen?.());
</script>

{#if signedOut}
  <Panel><a href="/login" onclick={rememberRoute}>Sign in to administer Sandstorm</a></Panel>
{:else if ready && !isAdmin}
  <Panel><p role="alert">Administrator access is required.</p></Panel>
{:else if !ready}
  <LoadingStatus label="Loading administration…" />
{:else if screen && section}
  <nav><a href="/admin" onclick={e => link(e, '/admin')}>Administration</a></nav>
  {#await screen}
    <LoadingStatus label="Loading administration…" />
  {:then module}
    <module.default {section} {connection} />
  {:catch}
    <Panel><p role="alert">Could not load administration. Reload the page to try again.</p></Panel>
  {/await}
{:else}
  <Panel>
    <nav aria-label="Administration"><ul>
      <li><a href="/admin/users" onclick={e => link(e, '/admin/users')}>Users</a></li>
      <li><a href="/admin/users/invite" onclick={e => link(e, '/admin/users/invite')}>Invite users</a></li>
      {#each Object.entries(adminPages) as [key, [title]]}
        <li><a href={'/admin/' + key} onclick={e => link(e, '/admin/' + key)}>{title}</a></li>
      {/each}
    </ul></nav>
  </Panel>
{/if}

<style>
  nav { margin-block-end: .6rem; }
  ul { list-style: none; padding: 0; display: grid; grid-template-columns: repeat(auto-fit, minmax(13rem, 1fr)); gap: .7rem; }
</style>
