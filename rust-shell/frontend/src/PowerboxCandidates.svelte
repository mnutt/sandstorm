<script lang="ts">
  import { onMount } from 'svelte';
  import { applicationErrorMessage } from './lib/results';
  import type { PowerboxCandidate, PowerboxState } from './lib/powerbox-native';
  import Avatar from './components/ui/Avatar.svelte';
  import GrainIcon from './components/ui/GrainIcon.svelte';
  import TextInput from './components/ui/TextInput.svelte';
  import LoadingStatus from './components/ui/LoadingStatus.svelte';

  type Choices = Extract<PowerboxState, {status:'choices'}>;
  let { initial, active, selectChoice, more }: {
    initial: Choices;
    active: boolean;
    selectChoice: (item: PowerboxCandidate) => void;
    more: (search:string, page:number) => Promise<PowerboxState>;
  } = $props();

  let alive = true;
  onMount(() => {
    resetChoices();
    return () => { alive = false; };
  });
  const limited = $derived(initial.limited);
  const hasLegacy = $derived(initial.legacy);
  const seenChoices = new Set<string>();
  let preferredChoices = $state<PowerboxCandidate[]>([]);
  let otherChoices = $state<PowerboxCandidate[]>([]);
  let search = $state('');
  let hasMore = $state(false);
  let paging = $state(false);
  let pageError = $state('');
  let query = $state('');
  let nextPage = $state(1);
  let list = $state<HTMLUListElement>();
  let nearEnd = $state(false);
  const visibleChoices = $derived([...preferredChoices, ...otherChoices]);
  const debouncing = $derived(search.trim() !== query);
  const searching = $derived(debouncing || paging || (hasMore && !pageError && visibleChoices.length < 2));

  function selectSoleMatch(event:KeyboardEvent) {
    if (event.key !== 'Enter' || event.isComposing || event.repeat) return;
    event.preventDefault();
    if (!searching && !hasMore && !limited && visibleChoices.length === 1) selectChoice(visibleChoices[0]);
  }
  function focusSearch(node:HTMLElement) {
    node.querySelector('input')?.focus({preventScroll:true});
  }
  function watchEnd(node:HTMLElement) {
    const observer = new IntersectionObserver(([entry]) => {
      nearEnd = entry.isIntersecting;
    }, {root:node.parentElement, rootMargin:'0px 0px 96px'});
    observer.observe(node);
    return {destroy() { observer.disconnect(); nearEnd = false; }};
  }
  $effect(() => {
    const value = search.trim();
    if (value === query) return;
    const timer = setTimeout(() => {
      query = value;
      resetChoices();
    }, value ? 180 : 0);
    return () => clearTimeout(timer);
  });
  $effect(() => {
    if (list && !debouncing && !paging && hasMore && !pageError && (nearEnd || visibleChoices.length < 2)) {
      void moreChoices(query, nextPage);
    }
  });
  function resetChoices() {
    nextPage = 1;
    pageError = '';
    seenChoices.clear();
    preferredChoices = [];
    otherChoices = [];
    if (list) list.scrollTop = 0;
    // The initial response also covers older servers with no paging support.
    const words = query.toLowerCase().split(/\s+/);
    addChoices({...initial, candidates:initial.candidates.filter(item => {
      const label = [item.title, item.appTitle, item.detail].join(' ').toLowerCase();
      return words.every(word => label.includes(word));
    })});
  }
  function addChoices(page:Choices) {
    for (const item of page.candidates) {
      if (seenChoices.has(item.key)) continue;
      seenChoices.add(item.key);
      (item.preferred ? preferredChoices : otherChoices).push(item);
    }
    hasMore = page.hasMore;
  }
  async function moreChoices(search:string, index:number) {
    if (paging || !hasMore) return;
    paging = true;
    try {
      const page = await more(search,index);
      if (!alive || search !== query || index !== nextPage) return;
      if (page.status !== 'choices') throw new Error('Invalid connection options.');
      nextPage++;
      addChoices(page);
    } catch (failure) {
      if (alive && search === query && index === nextPage) pageError = applicationErrorMessage(failure,'Could not load more options. Reopen the request to try again.');
    } finally {
      paging = false;
    }
  }
</script>

{#if active}
  <div use:focusSearch>
    <TextInput aria-label="Search connection options" bind:value={search} maxlength={256}
      onkeydown={selectSoleMatch} placeholder="Search apps and capabilities" />
  </div>
  <!-- Keep the previous rows in place during debounce, but prevent stale selections. -->
  <ul class="candidates" bind:this={list} aria-busy={searching} inert={debouncing}>
    {#each visibleChoices as item (item.key)}
      <li class="option">
        <button class="candidate" onclick={() => selectChoice(item)}>
          {#if item.identity}
            <Avatar src={item.iconSrc || ''} name={item.title} size={24} />
          {:else}
            <span class="icon">
              {#if item.iconSrc || item.uiView || item.hostedObject}
                <GrainIcon src={item.iconSrc || ''} />
              {:else}
                <svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round">
                  <path d="M10 13a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.7 1.7M14 11a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7" />
                </svg>
              {/if}
            </span>
          {/if}
          <span class="label">
            <strong>{item.title}</strong>
            {#if item.detail}<small>{item.detail}</small>{/if}
          </span>
        </button>
      </li>
    {:else}
      {#if !hasMore && !pageError && !limited && (!hasLegacy || query)}<li class="empty">No matching options.</li>{/if}
    {/each}
    {#if hasMore && !pageError}<li class="sentinel" aria-hidden="true" use:watchEnd></li>{/if}
    {#if pageError}<li role="alert">{pageError}</li>
    {:else if searching && !debouncing}<li><LoadingStatus label={query ? 'Searching options…' : 'Loading more options…'} /></li>{/if}
  </ul>
  {#if limited}<p class="hint">Showing the first 64 options.</p>{/if}
{/if}

<style>
  .hint { margin: 0; }
  .hint, small, .empty { color: var(--ss-muted); font-size: var(--ss-text-small); }
  .candidates {
    list-style: none;
    padding: 0;
    margin: 0;
    flex: 1 0 4rem;
    overflow: auto;
    border: 1px solid var(--ss-border);
    border-radius: var(--ss-radius-panel);
  }
  .sentinel { height: 1px; }
  .empty, li[role=alert] { padding: var(--ss-space-3); }
  .option + .option { border-top: 1px solid var(--ss-border); }
  .candidate {
    display: flex;
    align-items: center;
    gap: var(--ss-space-2);
    width: 100%;
    min-height: 2.375rem;
    border: 0;
    padding: var(--ss-space-1) var(--ss-space-3) var(--ss-space-1) var(--ss-space-2);
    background: var(--ss-surface);
    color: var(--ss-text);
    font: var(--ss-text-small)/1.3 var(--ss-font);
    text-align: left;
    cursor: pointer;
  }
  .candidate::after {
    content: '';
    flex: none;
    width: .4rem;
    height: .4rem;
    border: solid var(--ss-control-border);
    border-width: 2px 2px 0 0;
    transform: rotate(45deg);
  }
  .candidate:hover, .candidate:focus-visible { background: var(--ss-brand-subtle); }
  .candidate:is(:hover, :focus-visible)::after { border-color: var(--ss-brand); }
  .candidate:focus-visible { outline: 2px solid var(--ss-focus); outline-offset: -2px; }
  .icon {
    display: grid;
    place-items: center;
    flex: none;
    width: 1.5rem;
    height: 1.5rem;
    border-radius: .375rem;
    background: var(--ss-canvas);
    color: var(--ss-brand);
  }
  .label { flex: 1; min-width: 0; overflow-wrap: anywhere; line-height: 1.3; }
  .label strong { display: block; font-weight: 600; }
  .label small { display: block; font-size: .8125rem; }
  [role=alert] { color: var(--ss-danger); overflow-wrap: anywhere; }
</style>
