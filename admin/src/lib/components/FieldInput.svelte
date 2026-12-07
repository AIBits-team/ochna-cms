<script lang="ts">
  import type { FormField, RawValues } from '#lib/items/form.ts';

  interface Props {
    field: FormField;
    values: RawValues;
    error?: string;
    uid: string;
    disabled?: boolean;
  }

  let { field, values, error, uid, disabled = false }: Props = $props();

  const id = $derived(`${uid}-${field.name}`);
  const text = $derived(typeof values[field.name] === 'string' ? (values[field.name] as string) : '');
  const hint = $derived(
    field.kind === 'json'
      ? 'JSON value'
      : field.kind === 'decimal'
        ? 'Decimal number, e.g. 9.90'
        : field.kind === 'uuid'
          ? 'UUID'
          : field.type === 'integer'
            ? '32-bit whole number'
            : field.type === 'bigint'
              ? '64-bit whole number'
              : field.type === 'string'
                ? 'Up to 255 characters'
                : null
  );

  function set(v: string | boolean) {
    values[field.name] = v;
  }
</script>

<div class="field" data-field={field.name}>
  <label for={id}>
    <span class="name">{field.name}</span>
    <span class="type">{field.type}</span>
    {#if field.required}<span class="req" title="Required">required</span>{/if}
    {#if field.unique}<span class="req" title="Must be unique">unique</span>{/if}
  </label>

  {#if field.kind === 'textarea'}
    <textarea {id} rows="5" {disabled} value={text} oninput={(e) => set(e.currentTarget.value)} aria-invalid={error ? 'true' : undefined} aria-describedby={error ? `${id}-err` : undefined}></textarea>
  {:else if field.kind === 'json'}
    <textarea {id} rows="6" class="mono" spellcheck="false" {disabled} value={text} oninput={(e) => set(e.currentTarget.value)} aria-invalid={error ? 'true' : undefined} aria-describedby={error ? `${id}-err` : undefined}></textarea>
  {:else if field.kind === 'checkbox'}
    <div class="check">
      <input {id} type="checkbox" {disabled} checked={values[field.name] === true} onchange={(e) => set(e.currentTarget.checked)} aria-describedby={error ? `${id}-err` : undefined} />
      <span>{values[field.name] === true ? 'Yes' : 'No'}</span>
    </div>
  {:else if field.kind === 'tristate'}
    <select {id} {disabled} value={text} onchange={(e) => set(e.currentTarget.value)} aria-invalid={error ? 'true' : undefined} aria-describedby={error ? `${id}-err` : undefined}>
      <option value="">Not set</option>
      <option value="true">Yes</option>
      <option value="false">No</option>
    </select>
  {:else if field.kind === 'datetime'}
    <input {id} type="datetime-local" step="1" {disabled} value={text} oninput={(e) => set(e.currentTarget.value)} aria-invalid={error ? 'true' : undefined} aria-describedby={error ? `${id}-err` : undefined} />
  {:else}
    <input
      {id}
      type="text"
      class:mono={field.kind === 'uuid'}
      inputmode={field.kind === 'number' ? 'numeric' : field.kind === 'decimal' ? 'decimal' : undefined}
      maxlength={field.type === 'string' ? 255 : undefined}
      autocomplete="off"
      spellcheck="false"
      {disabled}
      value={text}
      oninput={(e) => set(e.currentTarget.value)}
      aria-invalid={error ? 'true' : undefined}
      aria-describedby={error ? `${id}-err` : undefined}
    />
  {/if}

  {#if error}
    <p class="field-error" id="{id}-err">{error}</p>
  {:else if hint}
    <p class="hint">{hint}{field.hasDefault ? `, default ${JSON.stringify(field.default)}` : ''}</p>
  {/if}
</div>

<style>
  .field {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  label {
    display: flex;
    gap: var(--space-2);
    align-items: baseline;
    flex-wrap: wrap;
  }
  .name {
    color: var(--text);
    font-weight: 600;
    font-size: var(--text-md);
  }
  .type {
    font-family: var(--font-mono);
    font-size: var(--text-sm);
  }
  .req {
    font-size: var(--text-sm);
    padding: 0 var(--space-2);
    border-radius: 999px;
    background: var(--surface-2);
    border: 1px solid var(--border);
  }
  input[type='text'],
  input[type='datetime-local'],
  select {
    width: 100%;
  }
  .mono {
    font-family: var(--font-mono);
    font-size: var(--text-sm);
  }
  .check {
    display: flex;
    gap: var(--space-2);
    align-items: center;
  }
  .hint {
    margin: 0;
    font-size: var(--text-sm);
    color: var(--text-muted);
  }
</style>
