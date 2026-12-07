<script lang="ts">
  import { auth } from '#lib/stores/auth.svelte.ts';
  import { live } from '#lib/stores/live.svelte.ts';
</script>

<svelte:head>
  <title>Content · Ochna admin</title>
</svelte:head>

<div class="page-title">
  <h1>Content</h1>
  {#if auth.isAdmin}<a class="button primary" href="/collections/new">New collection</a>{/if}
</div>

{#if live.schemaError}
  <p class="banner err" role="alert">Could not load the schema: {live.schemaError}</p>
{:else if !live.schema}
  <p class="muted" role="status">Loading collections…</p>
{:else if live.schema.collections.length === 0}
  <div class="card">
    <p>There are no collections yet.</p>
    {#if auth.isAdmin}
      <p><a href="/collections/new">Create the first collection</a> to start adding content.</p>
    {:else}
      <p class="muted">Ask an administrator to create one.</p>
    {/if}
  </div>
{:else}
  <ul class="cards" data-testid="collection-cards">
    {#each live.schema.collections as c (c.name)}
      <li class="card">
        <h2><a href="/content/{c.name}">{c.name}</a></h2>
        <p class="muted">{c.fields.length} {c.fields.length === 1 ? 'field' : 'fields'}</p>
        <p class="actions">
          <a class="button small" href="/content/{c.name}">Browse items</a>
          <a class="button small" href="/content/{c.name}/new">New item</a>
        </p>
      </li>
    {/each}
  </ul>
{/if}

<style>
  .cards {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(15rem, 1fr));
    gap: var(--space-4);
  }
  .card h2 {
    margin: 0 0 var(--space-1);
  }
  .card p {
    margin: 0 0 var(--space-3);
  }
</style>
