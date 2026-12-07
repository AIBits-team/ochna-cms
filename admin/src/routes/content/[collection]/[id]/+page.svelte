<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { ApiError, api, describeError, type Item } from '#lib/api/index.ts';
  import ItemForm from '#lib/components/ItemForm.svelte';
  import { flash } from '#lib/stores/flash.ts';
  import { live } from '#lib/stores/live.svelte.ts';

  const name = $derived(page.params.collection ?? '');
  const id = $derived(page.params.id ?? '');
  const collection = $derived(live.schema?.collections.find((c) => c.name === name));

  let item = $state<Item | null>(null);
  let loading = $state(true);
  let error = $state<string | null>(null);
  let notFound = $state(false);
  /** Just created, but the role may not read the row back (outside its read filter or fields). */
  let createdUnreadable = $state(false);
  let justSaved = $state(false);
  let seq = 0;

  async function load(collectionName: string, itemId: string) {
    const mine = ++seq;
    loading = true;
    justSaved = false;
    error = null;
    notFound = false;
    createdUnreadable = false;
    const justCreated = flash.takeCreated(itemId);
    try {
      const result = await api.getItem(collectionName, itemId);
      if (mine === seq) item = result;
    } catch (e) {
      if (mine !== seq) return;
      item = null;
      if (justCreated && e instanceof ApiError && (e.status === 404 || e.status === 403)) createdUnreadable = true;
      else if (e instanceof ApiError && e.status === 404) notFound = true;
      else if (e instanceof ApiError && e.status === 403) error = 'Your role may not read this item.';
      else error = describeError(e);
    } finally {
      if (mine === seq) loading = false;
    }
  }

  $effect(() => {
    void load(name, id);
  });
</script>

<svelte:head>
  <title>Edit {name} item · Ochna admin</title>
</svelte:head>

<nav class="crumbs" aria-label="Breadcrumb">
  <a href="/content/{name}">{name}</a> <span aria-hidden="true">/</span> <span aria-current="page">Edit item</span>
</nav>
<h1>Edit {name} item</h1>

{#if loading && !item}
  <p class="muted" role="status">Loading…</p>
{:else if createdUnreadable}
  <p class="banner ok" role="status" data-testid="created-unreadable">
    The item was created. Your role may not read it back, so it cannot be shown here. <a href="/content/{name}">Back to {name}</a>
  </p>
{:else if notFound}
  <p class="banner err" role="alert">This item does not exist, or you may not see it. <a href="/content/{name}">Back to {name}</a></p>
{:else if error}
  <p class="banner err" role="alert">{error}</p>
{:else if item && collection}
  {#if justSaved}<p class="banner ok" role="status" data-testid="saved">Saved.</p>{/if}
  {#key item.updated_at}
    <ItemForm
      {collection}
      {item}
      onsaved={(saved) => {
        // The server answers with the stored item (the fields this role may read).
        item = { ...item, ...saved };
        justSaved = true;
      }}
      ondeleted={() => goto(`/content/${name}`)}
      oncancel={() => goto(`/content/${name}`)}
    />
  {/key}
{:else if live.schema && !collection}
  <p class="banner err" role="alert">There is no collection called <code>{name}</code>.</p>
{/if}

<style>
  .crumbs {
    font-size: var(--text-sm);
    margin-bottom: var(--space-2);
    color: var(--text-muted);
  }
</style>
