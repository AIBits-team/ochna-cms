<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import ItemForm from '#lib/components/ItemForm.svelte';
  import { flash } from '#lib/stores/flash.ts';
  import { live } from '#lib/stores/live.svelte.ts';

  const name = $derived(page.params.collection ?? '');
  const collection = $derived(live.schema?.collections.find((c) => c.name === name));
</script>

<svelte:head>
  <title>New {name} item · Ochna admin</title>
</svelte:head>

<nav class="crumbs" aria-label="Breadcrumb">
  <a href="/content/{name}">{name}</a> <span aria-hidden="true">/</span> <span aria-current="page">New item</span>
</nav>
<h1>New {name} item</h1>

{#if collection}
  <ItemForm
    {collection}
    onsaved={(item) => {
      flash.markCreated(item.id);
      void goto(`/content/${name}/${item.id}`);
    }}
    oncancel={() => goto(`/content/${name}`)}
  />
{:else if live.schema}
  <p class="banner err" role="alert">There is no collection called <code>{name}</code>.</p>
{:else}
  <p class="muted" role="status">Loading…</p>
{/if}

<style>
  .crumbs {
    font-size: var(--text-sm);
    margin-bottom: var(--space-2);
    color: var(--text-muted);
  }
</style>
