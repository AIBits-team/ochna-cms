<script lang="ts">
  import { untrack } from 'svelte';
  import type { Permission } from '#lib/api/types.ts';
  import {
    ACTION_FEATURES,
    ACTION_LABEL,
    newPresetRow,
    normalizeFieldList,
    normalizePermission,
    presetRows,
    presetsFromRows,
    toggleField,
    type PresetRow
  } from '#lib/permissions.ts';
  import { FILTER_VARIABLES, type FilterFieldDef } from '#lib/filter/filter.ts';
  import FilterBuilder, { type FilterState } from './FilterBuilder.svelte';

  interface Props {
    /** The permission being edited. Read once: the parent remounts this editor per cell. */
    value: Permission;
    /** The collection's fields, system fields included in `filterFieldDefs` only. */
    fieldNames: readonly string[];
    filterFieldDefs: readonly FilterFieldDef[];
    /** The collection is in the permissions but no longer in the schema. */
    orphan?: boolean;
    onchange: (permission: Permission, valid: boolean) => void;
    uid: string;
  }

  let { value, fieldNames, filterFieldDefs, orphan = false, onchange, uid }: Props = $props();

  // Read once: the parent feeds every edit back as `value`, and reacting to that would loop.
  const initial = untrack(() => normalizePermission(value));
  const collection = initial.collection;
  const action = initial.action;
  const features = ACTION_FEATURES[action];
  const start = initial;

  /** Explicit list of allowed fields; null = all. */
  let fields = $state<string[] | null>(start.fields);
  let filter = $state<FilterState>({ filter: start.filter, valid: true, message: null });
  let validation = $state<FilterState>({ filter: start.validation, valid: true, message: null });
  let presets = $state<PresetRow[]>(presetRows(start.presets));

  const presetResult = $derived(presetsFromRows(presets, fieldNames));
  const valid = $derived(
    filter.valid && validation.valid && Object.keys(presetResult.errors).length === 0
  );

  const built = $derived<Permission>(
    normalizePermission({
      collection,
      action,
      fields: features.fields ? normalizeFieldList(fields, fieldNames) : null,
      filter: features.filter ? filter.filter : null,
      validation: features.validation ? validation.filter : null,
      presets: features.presets ? presetResult.presets : null
    })
  );

  $effect(() => {
    const p = built;
    const ok = valid;
    untrack(() => onchange(p, ok));
  });

  const allFields = $derived(fields === null);
  const selectedCount = $derived(fields === null ? fieldNames.length : fields.length);
</script>

<section class="editor" aria-labelledby="{uid}-title" data-testid="permission-editor">
  <h3 id="{uid}-title">
    {ACTION_LABEL[action]} on <code>{collection}</code>
  </h3>
  {#if orphan}
    <p class="banner warn">This collection no longer exists in the schema. Only whole-permission editing is possible.</p>
  {/if}

  {#if features.fields}
    <fieldset class="block">
      <legend>Fields</legend>
      <p class="hint">
        {action === 'read' ? 'Fields this role may read.' : 'Fields this role may write.'}
        System fields (id, created_at, updated_at) are always readable.
      </p>
      <label class="radio">
        <input type="radio" name="{uid}-fields" checked={allFields} onchange={() => (fields = null)} />
        All fields
      </label>
      <label class="radio">
        <input
          type="radio"
          name="{uid}-fields"
          checked={!allFields}
          disabled={orphan}
          onchange={() => (fields = [...fieldNames])}
          data-testid="fields-some"
        />
        Only selected fields ({selectedCount} of {fieldNames.length})
      </label>
      {#if !allFields}
        <ul class="fieldlist">
          {#each fieldNames as f (f)}
            <li>
              <label>
                <input
                  type="checkbox"
                  checked={fields?.includes(f) ?? true}
                  onchange={(e) => (fields = toggleField(fields, fieldNames, f, e.currentTarget.checked))}
                />
                {f}
              </label>
            </li>
          {/each}
        </ul>
        {#if fields && fields.length === 0}
          <p class="banner warn">No fields selected: this role could {action === 'read' ? 'read only system fields' : 'write nothing'}.</p>
        {/if}
      {/if}
    </fieldset>
  {/if}

  {#if features.filter}
    <fieldset class="block">
      <legend>Row filter</legend>
      <p class="hint">
        {#if action === 'create'}
          Rows this role may create: a new item must match this filter.
        {:else if action === 'read'}
          Only rows matching this filter are visible. Rows outside it behave as if they did not exist.
        {:else if action === 'update'}
          Rows this role may update; an update may not move a row out of this filter.
        {:else if action === 'publish'}
          Rows this role may publish, unpublish or schedule.
        {:else}
          Rows this role may delete.
        {/if}
        Variables: {#each FILTER_VARIABLES as v, i (v)}<code>{v}</code>{i < FILTER_VARIABLES.length - 1 ? ', ' : ''}{/each}.
      </p>
      <FilterBuilder fields={filterFieldDefs} initial={start.filter} uid="{uid}-filter" onchange={(s) => (filter = s)} />
    </fieldset>
  {/if}

  {#if features.validation}
    <fieldset class="block">
      <legend>Validation</legend>
      <p class="hint">Every written row must satisfy this filter, otherwise the write is rejected (400 validation_failed).</p>
      <FilterBuilder fields={filterFieldDefs} initial={start.validation} uid="{uid}-validation" onchange={(s) => (validation = s)} />
    </fieldset>
  {/if}

  {#if features.presets}
    <fieldset class="block">
      <legend>Presets</legend>
      <p class="hint">Values forced on every create and update, overriding what the client sends. Use JSON (<code>5</code>, <code>true</code>, <code>"text"</code>) or a bare string such as <code>$CURRENT_USER</code>.</p>
      {#each presets as row, i (row.key)}
        <div class="preset">
          <select aria-label="Preset {i + 1} field" bind:value={row.field} aria-invalid={presetResult.errors[row.key] ? 'true' : undefined}>
            <option value="" disabled>Field…</option>
            {#each fieldNames as f (f)}<option value={f}>{f}</option>{/each}
          </select>
          <input
            type="text"
            aria-label="Preset {i + 1} value"
            list="{uid}-preset-vars"
            placeholder="value or $CURRENT_USER"
            bind:value={row.value}
            autocomplete="off"
            spellcheck="false"
          />
          <button type="button" class="small" onclick={() => (presets = presets.filter((p) => p.key !== row.key))} aria-label="Remove preset {i + 1}">Remove</button>
          {#if presetResult.errors[row.key]}<p class="field-error">{presetResult.errors[row.key]}</p>{/if}
        </div>
      {/each}
      <datalist id="{uid}-preset-vars">
        {#each FILTER_VARIABLES as v (v)}<option value={v}></option>{/each}
      </datalist>
      <button type="button" class="small" onclick={() => (presets = [...presets, newPresetRow()])} disabled={orphan} data-testid="add-preset">Add preset</button>
    </fieldset>
  {/if}

  {#if !valid}
    <p class="banner err" role="alert">This permission has errors. Fix them before saving the role.</p>
  {/if}
</section>

<style>
  .editor {
    display: grid;
    gap: var(--space-4);
  }
  h3 {
    margin: 0;
    font-size: var(--text-lg);
  }
  .block {
    border: 1px solid var(--border);
    border-radius: var(--radius-2);
    padding: var(--space-3) var(--space-4);
    display: grid;
    gap: var(--space-2);
    min-width: 0;
  }
  legend {
    font-weight: 600;
    padding: 0 var(--space-2);
  }
  .hint {
    margin: 0;
    font-size: var(--text-sm);
    color: var(--text-muted);
  }
  .radio,
  .fieldlist label {
    display: flex;
    gap: var(--space-2);
    align-items: center;
    color: var(--text);
    font-size: var(--text-md);
  }
  .fieldlist {
    list-style: none;
    margin: 0;
    padding: 0 0 0 var(--space-5);
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(11rem, 1fr));
    gap: var(--space-1) var(--space-3);
  }
  .preset {
    display: grid;
    grid-template-columns: minmax(8rem, 1fr) minmax(8rem, 2fr) auto;
    gap: var(--space-2);
    align-items: start;
  }
  .preset .field-error {
    grid-column: 1 / -1;
    margin: 0;
  }
  .banner {
    margin: 0;
  }
  button.small {
    justify-self: start;
  }
</style>
