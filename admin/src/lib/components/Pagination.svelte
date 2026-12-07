<script lang="ts">
  import { pageWindow } from '#lib/items/list-state.ts';

  interface Props {
    page: number;
    pages: number;
    onpage: (page: number) => void;
  }
  let { page, pages, onpage }: Props = $props();

  const items = $derived(pageWindow(page, pages));
</script>

{#if pages > 1}
  <nav class="pager" aria-label="Pagination">
    <button type="button" onclick={() => onpage(page - 1)} disabled={page <= 1}>Previous</button>
    <ul>
      {#each items as it, i (i)}
        <li>
          {#if it === '…'}
            <span aria-hidden="true">…</span>
          {:else}
            <button
              type="button"
              class:current={it === page}
              aria-current={it === page ? 'page' : undefined}
              aria-label="Page {it}"
              onclick={() => onpage(it)}>{it}</button
            >
          {/if}
        </li>
      {/each}
    </ul>
    <button type="button" onclick={() => onpage(page + 1)} disabled={page >= pages}>Next</button>
  </nav>
{/if}

<style>
  .pager {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-wrap: wrap;
  }
  ul {
    display: flex;
    gap: var(--space-1);
    list-style: none;
    margin: 0;
    padding: 0;
  }
  li button {
    min-width: 2.25rem;
    padding: var(--space-1) var(--space-2);
  }
  button.current {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-contrast);
    font-weight: 600;
  }
  li span {
    padding: 0 var(--space-2);
    color: var(--text-muted);
  }
</style>
