<script lang="ts">
  import WorkflowSettings from '#lib/components/WorkflowSettings.svelte';
  import { auth } from '#lib/stores/auth.svelte.ts';
  import { live } from '#lib/stores/live.svelte.ts';
</script>

<svelte:head>
  <title>Data model · Ochna admin</title>
</svelte:head>

<div class="title">
  <h1>Data model</h1>
  {#if auth.isAdmin}<a class="btn" href="/collections/new">New collection</a>{/if}
</div>

{#if live.schemaError}
  <p class="error" role="alert">Could not load schema: {live.schemaError}</p>
{/if}

{#if !live.schema}
  {#if !live.schemaError}<p class="muted" role="status">Loading schema…</p>{/if}
{:else if live.schema.collections.length === 0}
  <p class="card muted">No collections yet. Create the first one.</p>
{:else}
  <div class="list">
    {#each live.schema.collections as col (col.name)}
      <section class="card" data-testid="collection" aria-labelledby="col-{col.name}">
        <div class="col-head">
          <h2 id="col-{col.name}"><code>{col.name}</code></h2>
          <a href="/content/{col.name}">Browse items</a>
        </div>
        {#if auth.isAdmin}
          {#key JSON.stringify([col.id, col.name, col.workflow])}
            <WorkflowSettings collection={col} />
          {/key}
        {/if}
        <table>
          <thead>
            <tr><th>Field</th><th>Type</th><th>Nullable</th><th>Unique</th><th>Default</th></tr>
          </thead>
          <tbody>
            {#each col.fields as f (f.name)}
              <tr>
                <td><code>{f.name}</code></td>
                <td>{f.type}</td>
                <td>{f.nullable ? 'yes' : 'no'}</td>
                <td>{f.unique ? 'yes' : 'no'}</td>
                <td>{f.default === null || f.default === undefined ? '–' : JSON.stringify(f.default)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </section>
    {/each}
  </div>
{/if}

<style>
  .title {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-bottom: var(--space-4);
  }
  .title h1 {
    margin: 0;
  }
  .btn {
    padding: var(--space-2) var(--space-4);
    border-radius: var(--radius-1);
    background: var(--accent);
    color: var(--accent-contrast);
    text-decoration: none;
    font-weight: 600;
  }
  .col-head {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: var(--space-3);
  }
  .list {
    display: grid;
    gap: var(--space-4);
  }
  table {
    width: 100%;
    border-collapse: collapse;
  }
  th,
  td {
    text-align: left;
    padding: var(--space-2) var(--space-3);
    border-bottom: 1px solid var(--border);
  }
  th {
    font-size: var(--text-sm);
    color: var(--text-muted);
    font-weight: 600;
  }
  tr:last-child td {
    border-bottom: 0;
  }
  .error {
    padding: var(--space-3);
    background: var(--danger-bg);
    color: var(--danger-fg);
    border-radius: var(--radius-1);
  }
</style>
