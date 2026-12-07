<script lang="ts">
  import { page } from '$app/state';
  import { onMount } from 'svelte';
  import { isMock, baseUrl, simulateRemoteChange } from '#lib/api/index.ts';
  import ConnectionStatus from '#lib/components/ConnectionStatus.svelte';
  import VersionBanner from '#lib/components/VersionBanner.svelte';
  import { live } from '#lib/stores/live.svelte.ts';
  import '#lib/styles/tokens.css';
  import '#lib/styles/base.css';

  let { children } = $props();

  onMount(() => live.start());

  const nav = [
    { href: '/', label: 'Data model' },
    { href: '/collections/new', label: 'New collection' }
  ];

  const isActive = (href: string) =>
    href === '/' ? page.url.pathname === '/' : page.url.pathname.startsWith(href);
</script>

<svelte:head>
  <title>Ochna admin</title>
</svelte:head>

<header>
  <div class="brand">Ochna <span class="muted">admin</span></div>
  <nav aria-label="Main">
    {#each nav as item (item.href)}
      <a href={item.href} aria-current={isActive(item.href) ? 'page' : undefined}>{item.label}</a>
    {/each}
  </nav>
  <div class="meta">
    <span class="muted" data-testid="schema-meta">
      {#if live.schema}
        schema v<strong data-testid="schema-version">{live.schema.version}</strong>
        &middot; node <code data-testid="node-id">{live.schema.node_id}</code>
      {:else}
        schema &ndash;
      {/if}
    </span>
    <ConnectionStatus />
  </div>
</header>

{#if isMock}
  <div class="mock-bar" data-testid="mock-bar">
    Mock mode: in-memory fake backend, nothing is persisted.
    <button type="button" onclick={() => simulateRemoteChange()}>Simulate remote change</button>
  </div>
{:else if live.connection === 'offline'}
  <div class="offline-bar" role="alert">
    Cannot reach the backend at <code>{baseUrl}</code>. Retrying every few seconds.
  </div>
{/if}

<main>
  {@render children()}
</main>

<VersionBanner />

<style>
  header {
    display: flex;
    align-items: center;
    gap: var(--space-5);
    padding: var(--space-3) var(--space-5);
    background: var(--surface);
    border-bottom: 1px solid var(--border);
    flex-wrap: wrap;
  }
  .brand {
    font-weight: 700;
    font-size: var(--text-lg);
    color: var(--accent);
  }
  nav {
    display: flex;
    gap: var(--space-4);
  }
  nav a {
    text-decoration: none;
    color: var(--text-muted);
    padding: var(--space-1) 0;
    border-bottom: 2px solid transparent;
  }
  nav a[aria-current='page'] {
    color: var(--text);
    border-bottom-color: var(--accent);
  }
  .meta {
    margin-left: auto;
    display: flex;
    align-items: center;
    gap: var(--space-4);
    font-size: var(--text-sm);
  }
  main {
    max-width: 60rem;
    margin: 0 auto;
    padding: var(--space-5);
  }
  .mock-bar,
  .offline-bar {
    padding: var(--space-2) var(--space-5);
    font-size: var(--text-sm);
  }
  .mock-bar {
    background: var(--info-bg);
    color: var(--info-fg);
  }
  .mock-bar button {
    margin-left: var(--space-3);
    padding: 0 var(--space-3);
    font-size: var(--text-sm);
  }
  .offline-bar {
    background: var(--danger-bg);
    color: var(--danger-fg);
  }
</style>
