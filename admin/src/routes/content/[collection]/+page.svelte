<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { untrack } from 'svelte';
  import { ApiError, api, describeError, type Item } from '#lib/api/index.ts';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
  import FilterBuilder, { type FilterState } from '#lib/components/FilterBuilder.svelte';
  import Pagination from '#lib/components/Pagination.svelte';
  import { filterFields, isEmptyFilter, searchableFields } from '#lib/filter/filter.ts';
  import { formatCell } from '#lib/items/format.ts';
  import {
    PAGE_SIZES,
    allColumns,
    buildListOptions,
    clampPage,
    listQueryToParams,
    nextSort,
    orderColumns,
    pageCount,
    parseListQuery,
    rangeLabel,
    sanitizeColumns,
    sortDirection,
    defaultColumns,
    type ListQuery
  } from '#lib/items/list-state.ts';
  import { live } from '#lib/stores/live.svelte.ts';

  const name = $derived(page.params.collection ?? '');
  const collection = $derived(live.schema?.collections.find((c) => c.name === name));
  /** Changes only when the fields really change (the schema object is replaced on every poll). */
  const schemaKey = $derived(collection ? collection.fields.map((f) => `${f.name}:${f.type}`).join(',') : '');
  const query = $derived(parseListQuery(page.url.searchParams));
  const columnDefs = $derived(allColumns(collection));
  const typeOf = $derived(new Map(columnDefs.map((c) => [c.name, c.type])));
  const fields = $derived(filterFields(collection));

  /* ---- columns (persisted per collection) ---- */
  let chosen = $state<string[]>([]);
  let chosenFor = '';
  $effect(() => {
    if (!collection || chosenFor === `${name}|${schemaKey}`) return;
    chosenFor = `${name}|${schemaKey}`;
    let saved: unknown = null;
    try {
      saved = JSON.parse(localStorage.getItem(`ochna.columns.${name}`) ?? 'null');
    } catch {
      /* corrupt or unavailable: use defaults */
    }
    chosen = sanitizeColumns(saved, collection);
  });

  function setColumns(next: string[]) {
    chosen = next;
    try {
      localStorage.setItem(`ochna.columns.${name}`, JSON.stringify(next));
    } catch {
      /* not persisted */
    }
  }

  function toggleColumn(col: string, on: boolean) {
    const next = on ? [...chosen, col] : chosen.filter((c) => c !== col);
    if (next.length === 0) return; // keep at least one column
    setColumns(orderColumns(next, collection));
  }

  /* ---- data ---- */
  let rows = $state<Item[]>([]);
  let total = $state<number | null>(null);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let forbidden = $state(false);
  /** `columns`: ask for the chosen fields; `all`: ask for `*` (a role with a field allow-list). */
  let fieldMode = $state<'columns' | 'all'>('columns');
  /** Text fields the server refused to search because the role may not read them (learned from 403 `details.field`). */
  let unreadable: string[] = [];
  let seq = 0;

  const shownColumns = $derived.by(() => {
    const ordered = orderColumns(chosen, collection);
    if (fieldMode === 'all' && rows.length > 0) return ordered.filter((c) => c in rows[0]);
    return ordered;
  });
  const hiddenByRole = $derived(fieldMode === 'all' && orderColumns(chosen, collection).length > shownColumns.length);

  async function load() {
    if (!collection) return;
    const mine = ++seq;
    loading = true;
    error = null;
    forbidden = false;
    const q = untrack(() => query);
    const cols = untrack(() => chosen);
    try {
      let result;
      // A role with a field allow-list gets 403 field_not_allowed (details.field) for anything it may not read:
      // first the chosen columns (-> ask for `*`), then the text fields the search filters on (-> leave them out).
      for (let attempt = 0; ; attempt++) {
        try {
          result = await api.listItems(
            name,
            buildListOptions(q, collection, fieldMode === 'columns' ? orderColumns(cols, collection) : null, unreadable)
          );
          break;
        } catch (e) {
          if (!(e instanceof ApiError) || e.code !== 'field_not_allowed' || attempt > 30) throw e;
          const field = (e.details as { field?: unknown } | undefined)?.field;
          if (fieldMode === 'columns' && (typeof field !== 'string' || cols.includes(field))) {
            fieldMode = 'all';
          } else if (q.q.trim() && typeof field === 'string' && searchableFields(collection).includes(field) && !unreadable.includes(field)) {
            unreadable = [...unreadable, field];
            if (searchableFields(collection).every((f) => unreadable.includes(f))) {
              throw new Error('Search is not available: your role may not read any text field of this collection.', { cause: e });
            }
          } else throw e;
        }
      }
      if (mine !== seq) return;
      rows = result.data;
      total = result.total;
      selected = [];
      // A page past the end (after deleting, or a stale link): go to the last one.
      if (result.total !== null && result.data.length === 0 && q.page > 1) {
        void go({ page: clampPage(q.page, result.total, q.size) });
      }
    } catch (e) {
      if (mine !== seq) return;
      rows = [];
      total = null;
      if (e instanceof ApiError && (e.status === 403 || e.status === 401) && e.code !== 'field_not_allowed') {
        forbidden = true;
      }
      error = describeError(e);
    } finally {
      if (mine === seq) loading = false;
    }
  }

  // Reset per-collection state when navigating between collections.
  $effect(() => {
    void name;
    untrack(() => {
      fieldMode = 'columns';
      unreadable = [];
      rows = [];
      total = null;
      selected = [];
      filterOpen = false;
    });
  });

  // Reload when the URL, the collection's fields or the chosen columns change.
  $effect(() => {
    void name;
    void page.url.search;
    void schemaKey;
    void chosen.join(',');
    void fieldMode;
    if (collection && chosen.length > 0) untrack(() => void load());
  });

  /* ---- URL state ---- */
  async function go(patch: Partial<ListQuery>) {
    const next: ListQuery = { ...query, ...patch };
    if (!('page' in patch)) next.page = 1;
    const params = listQueryToParams(next).toString();
    await goto(`${page.url.pathname}${params ? `?${params}` : ''}`, { reset: false });
  }

  const pages = $derived(pageCount(total ?? 0, query.size));

  let searchText = $derived(query.q);
  let searchTimer: ReturnType<typeof setTimeout> | null = null;
  function onSearch(value: string) {
    searchText = value;
    if (searchTimer) clearTimeout(searchTimer);
    searchTimer = setTimeout(() => void go({ q: value }), 350);
  }

  function sortBy(col: string, additive: boolean) {
    void go({ sort: nextSort(query.sort, col, additive) });
  }

  /* ---- filter ---- */
  let filterOpen = $state(false);
  let draft = $state<FilterState>({ filter: null, valid: true, message: null });
  const filterKey = $derived(JSON.stringify(query.filter));
  const filterActive = $derived(!isEmptyFilter(query.filter));
  const draftChanged = $derived(JSON.stringify(draft.filter) !== filterKey && !(draft.filter === null && query.filter === null));

  function applyFilter() {
    if (!draft.valid) return;
    void go({ filter: draft.filter });
  }

  /* ---- selection / delete ---- */
  let selected = $state<string[]>([]);
  let confirmOpen = $state(false);
  let deleting = $state(false);
  let deleteError = $state<string | null>(null);
  const allSelected = $derived(rows.length > 0 && selected.length === rows.length);

  function toggleAll(on: boolean) {
    selected = on ? rows.map((r) => r.id) : [];
  }

  function toggleRow(id: string, on: boolean) {
    selected = on ? [...selected, id] : selected.filter((x) => x !== id);
  }

  async function deleteSelected() {
    deleting = true;
    deleteError = null;
    try {
      await api.deleteItems(name, selected);
      confirmOpen = false;
      await load();
    } catch (e) {
      deleteError = describeError(e);
    } finally {
      deleting = false;
    }
  }

  const colLabel = (c: string) => c;
</script>

<svelte:head>
  <title>{name} · Ochna admin</title>
</svelte:head>

<div class="page-title">
  <h1>{name}</h1>
  <div class="actions">
    {#if collection}
      <a class="button primary" href="/content/{name}/new" data-testid="new-item">New item</a>
    {/if}
  </div>
</div>

{#if live.schema && !collection}
  <p class="banner err" role="alert">There is no collection called <code>{name}</code>.</p>
{:else if !collection}
  <p class="muted" role="status">Loading…</p>
{:else}
  <div class="toolbar" role="search">
    <label class="search">
      <span class="visually-hidden">Search text fields</span>
      <input
        type="search"
        placeholder="Search text fields…"
        value={searchText}
        oninput={(e) => onSearch(e.currentTarget.value)}
        data-testid="search"
      />
    </label>

    <button
      type="button"
      aria-expanded={filterOpen}
      aria-controls="filter-panel"
      onclick={() => (filterOpen = !filterOpen)}
      data-testid="toggle-filter"
    >
      Filter{filterActive ? ' (active)' : ''}
    </button>

    <details class="columns">
      <summary>Columns</summary>
      <div class="menu">
        <ul>
          {#each columnDefs as c (c.name)}
            <li>
              <label>
                <input
                  type="checkbox"
                  checked={chosen.includes(c.name)}
                  onchange={(e) => toggleColumn(c.name, e.currentTarget.checked)}
                />
                {colLabel(c.name)}
              </label>
            </li>
          {/each}
        </ul>
        <button type="button" class="small" onclick={() => setColumns(defaultColumns(collection))}>Reset</button>
      </div>
    </details>

    <label class="size">
      <span>Per page</span>
      <select value={query.size} onchange={(e) => go({ size: Number(e.currentTarget.value) })}>
        {#each PAGE_SIZES as s (s)}<option value={s}>{s}</option>{/each}
      </select>
    </label>
  </div>

  {#if filterOpen}
    <section id="filter-panel" class="card filter-panel" aria-label="Filter">
      {#key filterKey}
        <FilterBuilder {fields} initial={query.filter} uid="list-filter" onchange={(s) => (draft = s)} />
      {/key}
      <div class="actions">
        <button type="button" class="primary" onclick={applyFilter} disabled={!draft.valid || !draftChanged} data-testid="apply-filter">Apply filter</button>
        {#if filterActive}
          <button type="button" onclick={() => go({ filter: null })} data-testid="clear-filter">Remove filter</button>
        {/if}
        {#if !draft.valid && draft.message}<span class="field-error">{draft.message}</span>{/if}
      </div>
    </section>
  {:else if filterActive}
    <p class="active-filter muted">
      Filtered by <code data-testid="active-filter">{JSON.stringify(query.filter)}</code>
      <button type="button" class="link" onclick={() => go({ filter: null })}>remove</button>
    </p>
  {/if}

  {#if selected.length > 0}
    <div class="bulk" role="status">
      <span>{selected.length} selected</span>
      <button type="button" class="danger-outline" onclick={() => (confirmOpen = true)} data-testid="delete-selected">Delete selected</button>
      <button type="button" class="small" onclick={() => (selected = [])}>Clear selection</button>
    </div>
  {/if}

  {#if error}
    <div class="banner err" role="alert" data-testid="list-error">
      <p>{forbidden ? 'Your role may not read this collection, or the request was refused: ' : ''}{error}</p>
      {#if query.sort.length || query.q || filterActive}
        <button type="button" onclick={() => goto(page.url.pathname)}>Reset view</button>
      {/if}
    </div>
  {/if}

  {#if hiddenByRole}
    <p class="muted small-note">Some columns are hidden because your role may not read those fields.</p>
  {/if}

  <div class="table-wrap" aria-busy={loading}>
    <table class="data" data-testid="items-table">
      <caption class="visually-hidden">{name} items, {total ?? 0} in total</caption>
      <thead>
        <tr>
          <th class="select"><input type="checkbox" aria-label="Select all items on this page" checked={allSelected} onchange={(e) => toggleAll(e.currentTarget.checked)} disabled={rows.length === 0} /></th>
          {#each shownColumns as c (c)}
            {@const dir = sortDirection(query.sort, c)}
            <th aria-sort={dir === 'asc' ? 'ascending' : dir === 'desc' ? 'descending' : undefined}>
              {#if typeOf.get(c) === 'json'}
                {c}
              {:else}
                <button
                  type="button"
                  class="th"
                  onclick={(e) => sortBy(c, e.shiftKey)}
                  title="Sort by {c} (shift-click adds a sort key)"
                >
                  {c}<span aria-hidden="true">{dir === 'asc' ? ' ▲' : dir === 'desc' ? ' ▼' : ''}</span>
                </button>
              {/if}
            </th>
          {/each}
          <th><span class="visually-hidden">Actions</span></th>
        </tr>
      </thead>
      <tbody>
        {#each rows as row, i (row.id)}
          <tr data-testid="item-row">
            <td class="select"><input type="checkbox" aria-label="Select item {row.id}" checked={selected.includes(row.id)} onchange={(e) => toggleRow(row.id, e.currentTarget.checked)} /></td>
            {#each shownColumns as c, ci (c)}
              <td class:mono={typeOf.get(c) === 'uuid'} class:nowrap={typeOf.get(c) === 'timestamp'}>
                {#if ci === 0}
                  <a href="/content/{name}/{row.id}">{formatCell(row[c], typeOf.get(c) ?? '') || row.id}</a>
                {:else}
                  {formatCell(row[c], typeOf.get(c) ?? '')}
                {/if}
              </td>
            {/each}
            <td class="row-actions"><a class="small" href="/content/{name}/{row.id}" aria-label="Edit item {i + 1}">Edit</a></td>
          </tr>
        {:else}
          <tr>
            <td colspan={shownColumns.length + 2} class="empty">
              {#if loading}
                Loading…
              {:else if error}
                No items could be loaded.
              {:else if filterActive || query.q}
                No items match. <button type="button" class="link" onclick={() => goto(page.url.pathname)}>Reset search and filter</button>
              {:else}
                No items yet. <a href="/content/{name}/new">Create the first one</a>.
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>

  <div class="footer">
    <span class="muted" data-testid="range" aria-live="polite">
      {#if total !== null}{rangeLabel(query.page, query.size, total, rows.length)}{/if}
    </span>
    <Pagination page={query.page} {pages} onpage={(p) => go({ page: p })} />
  </div>

  <ConfirmDialog
    open={confirmOpen}
    title="Delete {selected.length} {selected.length === 1 ? 'item' : 'items'}?"
    confirmLabel="Delete {selected.length === 1 ? 'item' : 'items'}"
    danger
    busy={deleting}
    onconfirm={deleteSelected}
    oncancel={() => {
      confirmOpen = false;
      deleteError = null;
    }}
  >
    <p>The selected {selected.length === 1 ? 'item' : 'items'} will be permanently deleted from <strong>{name}</strong>. This cannot be undone.</p>
    {#if deleteError}<p class="banner err" role="alert">{deleteError}</p>{/if}
  </ConfirmDialog>
{/if}

<style>
  .toolbar {
    display: flex;
    gap: var(--space-3);
    align-items: center;
    flex-wrap: wrap;
    margin-bottom: var(--space-3);
  }
  .search {
    flex: 1 1 14rem;
  }
  .search input {
    width: 100%;
  }
  .size {
    display: inline-flex;
    gap: var(--space-2);
    align-items: center;
  }
  .columns {
    position: relative;
  }
  .columns summary {
    cursor: pointer;
    list-style: none;
    padding: var(--space-2) var(--space-4);
    border: 1px solid var(--border);
    border-radius: var(--radius-1);
    background: var(--surface);
  }
  .columns summary::-webkit-details-marker {
    display: none;
  }
  .menu {
    position: absolute;
    z-index: 5;
    right: 0;
    margin-top: var(--space-1);
    padding: var(--space-3);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius-2);
    box-shadow: var(--shadow);
    min-width: 12rem;
    max-height: 20rem;
    overflow: auto;
  }
  .menu ul {
    list-style: none;
    margin: 0 0 var(--space-2);
    padding: 0;
    display: grid;
    gap: var(--space-1);
  }
  .menu label {
    display: flex;
    gap: var(--space-2);
    align-items: center;
    color: var(--text);
  }
  .filter-panel {
    display: grid;
    gap: var(--space-3);
    margin-bottom: var(--space-3);
  }
  .active-filter {
    margin: 0 0 var(--space-3);
    font-size: var(--text-sm);
    overflow-wrap: anywhere;
  }
  .bulk {
    display: flex;
    gap: var(--space-3);
    align-items: center;
    padding: var(--space-2) var(--space-3);
    margin-bottom: var(--space-3);
    background: var(--info-bg);
    color: var(--info-fg);
    border-radius: var(--radius-1);
  }
  .danger-outline {
    color: var(--danger-fg);
    border-color: var(--danger-fg);
  }
  .small-note {
    font-size: var(--text-sm);
    margin: 0 0 var(--space-2);
  }
  th.select,
  td.select {
    width: 2.5rem;
  }
  button.th {
    background: none;
    border: 0;
    padding: 0;
    font: inherit;
    font-weight: 600;
    color: inherit;
    cursor: pointer;
  }
  button.th:hover:not(:disabled) {
    background: none;
    color: var(--text);
    text-decoration: underline;
  }
  td {
    max-width: 22rem;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  td.nowrap {
    white-space: nowrap;
  }
  td.mono {
    font-family: var(--font-mono);
    font-size: var(--text-sm);
  }
  td.empty {
    text-align: center;
    color: var(--text-muted);
    padding: var(--space-5);
  }
  .row-actions {
    text-align: right;
    white-space: nowrap;
  }
  .footer {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: var(--space-3);
    flex-wrap: wrap;
    margin-top: var(--space-3);
  }
  .banner {
    display: flex;
    gap: var(--space-3);
    align-items: center;
    justify-content: space-between;
  }
  .banner p {
    margin: 0;
  }
</style>
