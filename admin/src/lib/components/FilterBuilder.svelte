<script lang="ts">
  import { untrack } from 'svelte';
  import type { Filter } from '#lib/api/types.ts';
  import {
    emptyRoot,
    filterLimitError,
    filterToTree,
    formatFilterJson,
    parseFilterJson,
    treeToFilter,
    type FilterFieldDef,
    type GroupNode
  } from '#lib/filter/filter.ts';
  import FilterGroupEditor from './FilterGroupEditor.svelte';

  export interface FilterState {
    /** The filter as it currently stands (null: no filter). */
    filter: Filter | null;
    /** False while the builder has incomplete conditions, or the JSON does not parse. */
    valid: boolean;
    /** Why it is invalid, for the page to show next to its Apply button. */
    message: string | null;
  }

  interface Props {
    fields: readonly FilterFieldDef[];
    /** Starting filter. Read once; remount (with `{#key}`) to load another. */
    initial?: Filter | null;
    onchange: (state: FilterState) => void;
    /** Unique per page so element ids do not clash. */
    uid?: string;
  }

  let { fields, initial = null, onchange, uid = 'fb' }: Props = $props();

  const start = untrack(() => filterToTree(initial, fields));
  let mode = $state<'builder' | 'json'>(start ? 'builder' : 'json');
  let root = $state<GroupNode>(start ?? emptyRoot());
  let jsonText = $state(start ? '' : untrack(() => formatFilterJson(initial)));
  let notice = $state<string | null>(
    start ? null : 'This filter uses something the builder cannot show, so it is kept as JSON.'
  );
  let copied = $state(false);

  const built = $derived(treeToFilter(root, fields));
  const parsed = $derived(parseFilterJson(jsonText));
  const incomplete = $derived(Object.keys(built.errors).length);

  const current = $derived.by<FilterState>(() => {
    if (mode === 'builder') {
      const limit = filterLimitError(built.filter);
      if (incomplete > 0) {
        return {
          filter: built.filter,
          valid: false,
          message: `${incomplete} incomplete ${incomplete === 1 ? 'condition' : 'conditions'}: fix or remove ${incomplete === 1 ? 'it' : 'them'}.`
        };
      }
      return { filter: built.filter, valid: limit === null, message: limit };
    }
    if (!parsed.ok) return { filter: null, valid: false, message: `Invalid JSON: ${parsed.error}` };
    const limit = filterLimitError(parsed.value);
    return { filter: parsed.value, valid: limit === null, message: limit };
  });

  $effect(() => {
    const state = current;
    untrack(() => onchange(state));
  });

  const shownJson = $derived(formatFilterJson(mode === 'builder' ? built.filter : parsed.ok ? parsed.value : null));

  function toJson() {
    jsonText = formatFilterJson(built.filter);
    notice = null;
    mode = 'json';
  }

  function toBuilder() {
    if (!parsed.ok) return;
    const tree = filterToTree(parsed.value, fields);
    if (!tree) {
      notice = 'This filter uses something the builder cannot show (an unknown operator or value shape). Keep editing it as JSON.';
      return;
    }
    root = tree;
    notice = null;
    mode = 'builder';
  }

  function clear() {
    root = emptyRoot();
    jsonText = '';
    notice = null;
  }

  async function copy() {
    try {
      await navigator.clipboard.writeText(shownJson || '{}');
      copied = true;
      setTimeout(() => (copied = false), 1500);
    } catch {
      /* clipboard unavailable: the JSON is selectable on screen */
    }
  }
</script>

<div class="builder" data-testid="filter-builder">
  <div class="bar">
    <div class="tabs" role="group" aria-label="Filter editor mode">
      <button type="button" class:active={mode === 'builder'} aria-pressed={mode === 'builder'} onclick={toBuilder} disabled={mode === 'json' && !parsed.ok}>Builder</button>
      <button type="button" class:active={mode === 'json'} aria-pressed={mode === 'json'} onclick={toJson} data-testid="filter-mode-json">JSON</button>
    </div>
    <button type="button" class="small" onclick={clear}>Clear</button>
  </div>

  {#if notice}<p class="banner warn" role="status">{notice}</p>{/if}

  {#if mode === 'builder'}
    <FilterGroupEditor bind:node={root} {fields} errors={built.errors} {uid} />
  {:else}
    <label for="{uid}-json" class="visually-hidden">Filter as JSON</label>
    <textarea
      id="{uid}-json"
      rows="8"
      spellcheck="false"
      bind:value={jsonText}
      class="mono"
      aria-invalid={!parsed.ok ? 'true' : undefined}
      aria-describedby="{uid}-json-err"
      placeholder={'{"title": {"_contains": "hello"}}'}
      data-testid="filter-json-input"
    ></textarea>
    <div id="{uid}-json-err">
      {#if !parsed.ok}<p class="field-error">{parsed.error}</p>{/if}
    </div>
  {/if}

  {#if current.message && mode === 'builder'}
    <p class="field-error" role="status">{current.message}</p>
  {:else if current.message && parsed.ok}
    <p class="field-error" role="status">{current.message}</p>
  {/if}

  <div class="preview">
    <div class="preview-head">
      <h3>Filter JSON</h3>
      <button type="button" class="small" onclick={copy} disabled={!shownJson}>{copied ? 'Copied' : 'Copy'}</button>
    </div>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre data-testid="filter-json" aria-label="Generated filter JSON" tabindex="0">{shownJson || '(no filter: matches everything)'}</pre>
  </div>
</div>

<style>
  .builder {
    display: grid;
    gap: var(--space-3);
  }
  .bar {
    display: flex;
    justify-content: space-between;
    gap: var(--space-3);
    align-items: center;
  }
  .tabs {
    display: inline-flex;
  }
  .tabs button {
    border-radius: 0;
  }
  .tabs button:first-child {
    border-radius: var(--radius-1) 0 0 var(--radius-1);
  }
  .tabs button:last-child {
    border-radius: 0 var(--radius-1) var(--radius-1) 0;
    border-left: 0;
  }
  .tabs button.active {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-contrast);
    font-weight: 600;
  }
  .mono {
    font-family: var(--font-mono);
    font-size: var(--text-sm);
  }
  .banner {
    margin: 0;
  }
  .preview {
    border: 1px solid var(--border);
    border-radius: var(--radius-2);
    background: var(--surface);
  }
  .preview-head {
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: var(--space-1) var(--space-3);
    border-bottom: 1px solid var(--border);
  }
  .preview-head h3 {
    margin: 0;
    font-size: var(--text-sm);
    color: var(--text-muted);
  }
  pre {
    margin: 0;
    padding: var(--space-3);
    overflow: auto;
    max-height: 16rem;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
</style>
