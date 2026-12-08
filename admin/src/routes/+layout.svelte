<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { onMount } from 'svelte';
  import { baseUrl, isMock, simulateRemoteChange, expireMockAccessTokens } from '#lib/api/index.ts';
  import ConnectionStatus from '#lib/components/ConnectionStatus.svelte';
  import VersionBanner from '#lib/components/VersionBanner.svelte';
  import { HOME_PATH, LOGIN_PATH, isActivePath, loginUrl, safeNext } from '#lib/nav.ts';
  import { auth } from '#lib/stores/auth.svelte.ts';
  import { live } from '#lib/stores/live.svelte.ts';
  import '#lib/styles/tokens.css';
  import '#lib/styles/base.css';

  let { children } = $props();

  let menuOpen = $state(false);
  let signingOut = $state(false);

  const path = $derived(page.url.pathname);
  const onLogin = $derived(path === LOGIN_PATH);
  const signedIn = $derived(auth.status === 'authenticated');

  onMount(() => {
    void auth.bootstrap();
    return live.start();
  });

  // The schema (sidebar, forms) needs a session with app access.
  $effect(() => {
    live.setSchemaPolling(signedIn && auth.hasAppAccess);
  });

  // Route guard: anonymous visitors go to the login page, signed-in users leave it.
  $effect(() => {
    if (auth.status === 'loading') return;
    if (auth.status === 'anonymous' && !onLogin) {
      void goto(loginUrl(page.url.pathname, page.url.search), { replace: true });
    } else if (signedIn && onLogin) {
      void goto(safeNext(page.url.searchParams.get('next')), { replace: true });
    }
  });

  // Close the mobile menu after navigating.
  $effect(() => {
    void path;
    menuOpen = false;
  });

  async function signOut() {
    signingOut = true;
    try {
      await auth.logout();
    } finally {
      signingOut = false;
    }
  }

  // Everyone with app access: change sets (their own, or all for reviewers) and their agents.
  const reviewLinks = [
    { href: '/change-sets', label: 'Change sets' },
    { href: '/agent', label: 'Agent panel' }
  ];

  const adminLinks = [
    { href: '/', label: 'Data model' },
    { href: '/collections/new', label: 'New collection' },
    { href: '/roles', label: 'Roles & permissions' },
    { href: '/users', label: 'Users' },
    { href: '/tokens', label: 'API tokens' },
    { href: '/agents', label: 'Agents' }
  ];
</script>

<svelte:head>
  <title>Ochna admin</title>
</svelte:head>

<a class="skip-link" href="#main">Skip to content</a>

{#if isMock}
  <div class="mock-bar" data-testid="mock-bar">
    <span>Mock mode: in-memory fake backend, nothing is persisted.</span>
    {#if signedIn}
      <button type="button" onclick={() => simulateRemoteChange()}>Simulate remote change</button>
      <button type="button" onclick={() => expireMockAccessTokens()}>Expire access token</button>
    {/if}
  </div>
{:else if live.connection === 'offline'}
  <div class="offline-bar" role="alert">
    Cannot reach the backend at <code>{baseUrl}</code>. Retrying every few seconds.
  </div>
{/if}

{#if onLogin}
  <main id="main" class="bare" tabindex="-1">
    {@render children()}
  </main>
{:else if auth.status === 'loading'}
  <main id="main" class="bare" tabindex="-1">
    <p class="muted" role="status">Loading…</p>
  </main>
{:else if auth.status === 'anonymous'}
  <main id="main" class="bare" tabindex="-1">
    <p class="muted" role="status">Redirecting to sign in…</p>
  </main>
{:else}
  <header>
    <button
      type="button"
      class="menu-toggle"
      aria-expanded={menuOpen}
      aria-controls="sidebar"
      onclick={() => (menuOpen = !menuOpen)}>Menu</button
    >
    <div class="brand"><a href={HOME_PATH}>Ochna <span class="muted">admin</span></a></div>
    <div class="meta">
      <span class="muted schema-meta" data-testid="schema-meta">
        {#if live.schema}
          schema v<strong data-testid="schema-version">{live.schema.version}</strong>
          &middot; node <code data-testid="node-id">{live.schema.node_id}</code>
        {:else}
          schema &ndash;
        {/if}
      </span>
      <ConnectionStatus />
      <span class="user" data-testid="current-user">
        <span class="who">{auth.user?.first_name ?? auth.user?.email}</span>
        {#if auth.user?.role}<span class="tag">{auth.user.role.name}</span>{/if}
      </span>
      <button type="button" onclick={signOut} disabled={signingOut} data-testid="sign-out">Sign out</button>
    </div>
  </header>

  <div class="shell">
    <nav id="sidebar" class:open={menuOpen} aria-label="Main">
      <h2 class="nav-title">Content</h2>
      {#if !auth.hasAppAccess}
        <p class="muted small">No access to the admin app.</p>
      {:else if live.schema}
        {#if live.schema.collections.length === 0}
          <p class="muted small">No collections yet.</p>
        {:else}
          <ul data-testid="collection-list">
            {#each live.schema.collections as c (c.name)}
              {@const href = `/content/${c.name}`}
              <li>
                <a {href} aria-current={isActivePath(href, path) ? 'page' : undefined}>{c.name}</a>
              </li>
            {/each}
          </ul>
        {/if}
      {:else if live.schemaError}
        <p class="muted small" role="alert">Schema unavailable.</p>
      {:else}
        <p class="muted small">Loading…</p>
      {/if}

      {#if auth.hasAppAccess}
        <h2 class="nav-title">Review</h2>
        <ul>
          {#each reviewLinks as item (item.href)}
            <li>
              <a href={item.href} aria-current={isActivePath(item.href, path) ? 'page' : undefined}>{item.label}</a>
            </li>
          {/each}
        </ul>
      {/if}

      {#if auth.isAdmin}
        <h2 class="nav-title">Administration</h2>
        <ul>
          {#each adminLinks as item (item.href)}
            <li>
              <a href={item.href} aria-current={isActivePath(item.href, path) ? 'page' : undefined}
                >{item.label}</a
              >
            </li>
          {/each}
        </ul>
      {/if}
    </nav>

    <main id="main" tabindex="-1">
      {#if !auth.hasAppAccess}
        <div class="banner warn" role="alert">
          <p>Your role has no access to the admin app. Ask an administrator to grant it.</p>
        </div>
      {:else}
        {@render children()}
      {/if}
    </main>
  </div>
{/if}

<VersionBanner />

<style>
  header {
    display: flex;
    align-items: center;
    gap: var(--space-4);
    padding: var(--space-3) var(--space-5);
    background: var(--surface);
    border-bottom: 1px solid var(--border);
    flex-wrap: wrap;
  }
  .brand {
    font-weight: 700;
    font-size: var(--text-lg);
  }
  .brand a {
    color: var(--accent);
    text-decoration: none;
  }
  .meta {
    margin-left: auto;
    display: flex;
    align-items: center;
    gap: var(--space-4);
    font-size: var(--text-sm);
    flex-wrap: wrap;
  }
  .user {
    display: inline-flex;
    gap: var(--space-2);
    align-items: center;
  }
  .menu-toggle {
    display: none;
  }
  .shell {
    display: grid;
    grid-template-columns: 15rem minmax(0, 1fr);
    min-height: calc(100vh - 4rem);
  }
  nav {
    padding: var(--space-4);
    background: var(--surface);
    border-right: 1px solid var(--border);
  }
  .nav-title {
    font-size: var(--text-sm);
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--text-muted);
    margin: var(--space-4) 0 var(--space-2);
  }
  .nav-title:first-child {
    margin-top: 0;
  }
  nav ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 2px;
  }
  nav a {
    display: block;
    padding: var(--space-1) var(--space-3);
    border-radius: var(--radius-1);
    color: var(--text);
    text-decoration: none;
    overflow-wrap: anywhere;
  }
  nav a:hover {
    background: var(--surface-2);
  }
  nav a[aria-current='page'] {
    background: var(--surface-2);
    font-weight: 600;
    box-shadow: inset 3px 0 0 var(--accent);
  }
  .small {
    font-size: var(--text-sm);
    margin: 0;
  }
  main {
    max-width: 80rem;
    width: 100%;
    margin: 0 auto;
    padding: var(--space-5);
    min-width: 0;
  }
  main:focus {
    outline: none;
  }
  main.bare {
    max-width: 30rem;
    padding-top: var(--space-6);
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

  @media (max-width: 52rem) {
    header {
      padding: var(--space-3);
    }
    .menu-toggle {
      display: inline-block;
    }
    .schema-meta {
      display: none;
    }
    .shell {
      grid-template-columns: minmax(0, 1fr);
    }
    nav {
      display: none;
      border-right: 0;
      border-bottom: 1px solid var(--border);
    }
    nav.open {
      display: block;
    }
    main {
      padding: var(--space-3);
    }
  }
</style>
