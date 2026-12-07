<script lang="ts">
  import {
    FILTER_VARIABLES,
    OPERATOR_META,
    newCondition,
    newGroup,
    operatorsFor,
    type FilterFieldDef,
    type FilterNode,
    type GroupNode
  } from '#lib/filter/filter.ts';
  import FilterGroupEditor from './FilterGroupEditor.svelte';

  interface Props {
    node: GroupNode;
    fields: readonly FilterFieldDef[];
    /** Messages by node key, from `treeToFilter`. */
    errors: Record<number, string>;
    depth?: number;
    /** Present for nested groups. */
    onremove?: () => void;
    /** Prefix that keeps element ids unique when several builders are on one page. */
    uid: string;
  }

  let { node = $bindable(), fields, errors, depth = 0, onremove, uid }: Props = $props();

  /** The server allows 16 levels of nesting and a negated group costs two; stop well before. */
  const MAX_UI_DEPTH = 5;

  const typeOf = (name: string) => fields.find((f) => f.name === name)?.type;

  function addCondition() {
    node.children.push(newCondition({ field: fields[0]?.name ?? '' }));
  }

  function addGroup() {
    node.children.push(newGroup('and', [newCondition({ field: fields[0]?.name ?? '' })]));
  }

  function removeChild(key: number) {
    node.children = node.children.filter((c) => c.key !== key);
  }

  /** After the field changes, keep the operator and value valid for the new type. */
  function fieldChanged(node: Extract<FilterNode, { kind: 'condition' }>) {
    const type = typeOf(node.field);
    if (!type) return;
    if (!operatorsFor(type).includes(node.op)) node.op = '_eq';
    if (type === 'boolean' && OPERATOR_META[node.op].arity === 1 && node.value !== 'true' && node.value !== 'false') {
      node.value = 'true';
    }
  }

  function opChanged(node: Extract<FilterNode, { kind: 'condition' }>) {
    if (typeOf(node.field) === 'boolean' && OPERATOR_META[node.op].arity === 1 && node.value !== 'true' && node.value !== 'false') {
      node.value = 'true';
    }
  }
</script>

<div class="group" class:nested={depth > 0} role="group" aria-label={depth === 0 ? 'Filter conditions' : `Condition group, level ${depth + 1}`}>
  <div class="head">
    <label class="inline">
      <span class="visually-hidden">Combine the conditions of this group with</span>
      <select bind:value={node.combinator} data-testid="combinator">
        <option value="and">All of these (AND)</option>
        <option value="or">Any of these (OR)</option>
      </select>
    </label>
    <label class="inline check" title="Match rows for which this group is NOT true">
      <input type="checkbox" bind:checked={node.negate} data-testid="negate" />
      <span>NOT</span>
    </label>
    <span class="spacer"></span>
    <button type="button" class="small" onclick={addCondition} data-testid="add-condition">Add condition</button>
    <button type="button" class="small" onclick={addGroup} disabled={depth >= MAX_UI_DEPTH} data-testid="add-group">Add group</button>
    {#if onremove}
      <button type="button" class="small" onclick={onremove} aria-label="Remove this group">Remove group</button>
    {/if}
  </div>

  {#if node.children.length === 0}
    <p class="muted empty">No conditions: matches everything.</p>
  {/if}

  <ul>
    {#each node.children as child, i (child.key)}
      <li>
        {#if child.kind === 'group'}
          {@const g = child}
          <FilterGroupEditor
            bind:node={() => g, (v) => (node.children[i] = v)}
            {fields}
            {errors}
            {uid}
            depth={depth + 1}
            onremove={() => removeChild(g.key)}
          />
        {:else}
          {@const c = child}
          {@const type = typeOf(c.field)}
          {@const meta = OPERATOR_META[c.op]}
          <div class="row" data-testid="condition">
            <select
              aria-label="Field of condition {i + 1}"
              bind:value={c.field}
              onchange={() => fieldChanged(c)}
              aria-invalid={errors[c.key] && !type ? 'true' : undefined}
            >
              <option value="" disabled>Field…</option>
              {#each fields as f (f.name)}
                <option value={f.name}>{f.name}</option>
              {/each}
            </select>

            <select aria-label="Operator of condition {i + 1}" bind:value={c.op} onchange={() => opChanged(c)}>
              {#each type ? operatorsFor(type) : [c.op] as op (op)}
                <option value={op}>{OPERATOR_META[op].label}</option>
              {/each}
            </select>

            <div class="values">
              {#if meta.arity === 0}
                <span class="muted">no value needed</span>
              {:else if type === 'boolean' && meta.arity === 1}
                <select aria-label="Value of condition {i + 1}" bind:value={c.value}>
                  <option value="true">true</option>
                  <option value="false">false</option>
                </select>
              {:else}
                <input
                  type="text"
                  aria-label={meta.arity === 2 ? `Lower bound of condition ${i + 1}` : `Value of condition ${i + 1}`}
                  placeholder={meta.arity === 'list'
                    ? 'a, b, c'
                    : meta.arity === 2
                      ? 'from'
                      : type === 'timestamp'
                        ? '2026-01-31T10:00 or $NOW'
                        : type === 'json'
                          ? '{"key": "value"}'
                          : 'value or $CURRENT_USER'}
                  list={type === 'json' ? undefined : `${uid}-vars`}
                  bind:value={c.value}
                  autocomplete="off"
                  spellcheck="false"
                  aria-invalid={errors[c.key] ? 'true' : undefined}
                  aria-describedby={errors[c.key] ? `${uid}-err-${c.key}` : undefined}
                />
                {#if meta.arity === 2}
                  <input
                    type="text"
                    aria-label="Upper bound of condition {i + 1}"
                    placeholder="to"
                    list={`${uid}-vars`}
                    bind:value={c.value2}
                    autocomplete="off"
                    spellcheck="false"
                    aria-invalid={errors[c.key] ? 'true' : undefined}
                  />
                {/if}
              {/if}
            </div>

            <button type="button" class="small" onclick={() => removeChild(c.key)} aria-label="Remove condition {i + 1}">Remove</button>
          </div>
          {#if errors[c.key]}
            <p class="field-error" id="{uid}-err-{c.key}">{errors[c.key]}</p>
          {/if}
        {/if}
      </li>
    {/each}
  </ul>

  {#if depth === 0}
    <datalist id="{uid}-vars">
      {#each FILTER_VARIABLES as v (v)}<option value={v}></option>{/each}
    </datalist>
  {/if}
</div>

<style>
  .group {
    display: grid;
    gap: var(--space-2);
    padding: var(--space-3);
    border: 1px solid var(--border);
    border-radius: var(--radius-2);
    background: var(--surface);
  }
  .group.nested {
    background: var(--surface-2);
  }
  .head {
    display: flex;
    gap: var(--space-2);
    align-items: center;
    flex-wrap: wrap;
  }
  .spacer {
    flex: 1;
  }
  .inline {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
  }
  .check span {
    font-weight: 600;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--space-2);
  }
  .empty {
    margin: 0;
    font-size: var(--text-sm);
  }
  .row {
    display: grid;
    grid-template-columns: minmax(7rem, 1fr) minmax(8rem, 1fr) minmax(10rem, 2fr) auto;
    gap: var(--space-2);
    align-items: start;
  }
  .values {
    display: flex;
    gap: var(--space-2);
    min-width: 0;
  }
  .values :global(input),
  .values :global(select) {
    flex: 1;
    width: 100%;
  }
  .values .muted {
    padding: var(--space-2) 0;
    font-size: var(--text-sm);
  }
  .row select,
  .row input {
    min-width: 0;
  }
  @media (max-width: 44rem) {
    .row {
      grid-template-columns: 1fr 1fr;
    }
    .values {
      grid-column: 1 / -1;
    }
  }
</style>
