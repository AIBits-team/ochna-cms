<script lang="ts">
  import { untrack } from 'svelte';
  import { ApiError, api, describeError, type Collection, type Item } from '#lib/api/index.ts';
  import {
    buildFormFields,
    initialValues,
    isDirty,
    mapServerErrors,
    toPayload,
    validateValues,
    type FieldErrors,
    type RawValues
  } from '#lib/items/form.ts';
  import ConfirmDialog from './ConfirmDialog.svelte';
  import FieldInput from './FieldInput.svelte';

  interface Props {
    collection: Collection;
    /** Absent when creating. */
    item?: Item | null;
    /** Called with the saved item (after create or update). */
    onsaved: (item: Item, mode: 'create' | 'update') => void;
    ondeleted?: () => void;
    oncancel: () => void;
  }

  let { collection, item = null, onsaved, ondeleted, oncancel }: Props = $props();

  const uid = $props.id();
  const mode = $derived(item ? 'update' : 'create');
  const fields = $derived(buildFormFields(collection));

  // The form is created for one item; the page remounts it (with {#key}) when the item changes.
  const initial = untrack(() => initialValues(buildFormFields(collection), item));
  let values = $state<RawValues>({ ...initial });
  let errors = $state<FieldErrors>({});
  let general = $state<string[]>([]);
  let busy = $state(false);
  let confirmDelete = $state(false);
  let deleting = $state(false);
  let deleteError = $state<string | null>(null);

  const dirty = $derived(isDirty(initial, values));

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    general = [];
    errors = validateValues(fields, values);
    if (Object.keys(errors).length > 0) {
      // Move focus to the first invalid field.
      const first = Object.keys(errors)[0];
      document.getElementById(`${uid}-${first}`)?.focus();
      return;
    }
    const payload = toPayload(fields, values, mode, item);
    if (mode === 'update' && Object.keys(payload).length === 0) {
      general = ['Nothing has changed.'];
      return;
    }
    busy = true;
    try {
      const result = item
        ? await api.updateItem(collection.name, item.id, payload)
        : await api.createItem(collection.name, payload);
      onsaved(result, mode);
    } catch (e) {
      const mapped = mapServerErrors(e, fields);
      errors = mapped.fields;
      general = mapped.general;
      const first = Object.keys(mapped.fields)[0];
      if (first) document.getElementById(`${uid}-${first}`)?.focus();
    } finally {
      busy = false;
    }
  }

  async function remove() {
    if (!item) return;
    deleting = true;
    deleteError = null;
    try {
      await api.deleteItem(collection.name, item.id);
      confirmDelete = false;
      ondeleted?.();
    } catch (e) {
      deleteError = e instanceof ApiError && e.status === 403 ? 'Your role may not delete this item.' : describeError(e);
    } finally {
      deleting = false;
    }
  }
</script>

<form onsubmit={submit} novalidate data-testid="item-form" aria-label={mode === 'create' ? `New ${collection.name} item` : `Edit ${collection.name} item`}>
  {#if item}
    <dl class="system">
      <div><dt>id</dt><dd><code>{item.id}</code></dd></div>
      <div><dt>created</dt><dd>{item.created_at}</dd></div>
      <div><dt>updated</dt><dd>{item.updated_at}</dd></div>
    </dl>
  {/if}

  {#if fields.length === 0}
    <p class="muted">This collection has no fields yet.</p>
  {/if}

  <div class="fields">
    {#each fields as f (f.name)}
      <FieldInput field={f} {values} error={errors[f.name]} {uid} disabled={busy} />
    {/each}
  </div>

  {#if Object.keys(errors).length > 0}
    <p class="banner err" role="alert">
      Fix {Object.keys(errors).length === 1 ? 'the highlighted field' : `${Object.keys(errors).length} highlighted fields`} and save again.
    </p>
  {/if}
  {#each general as g, i (i)}
    <p class="banner err" role="alert" data-testid="form-error">{g}</p>
  {/each}

  <div class="actions">
    <button type="submit" class="primary" disabled={busy || (mode === 'update' && !dirty)} data-testid="save-item">
      {busy ? 'Saving…' : mode === 'create' ? 'Create item' : 'Save changes'}
    </button>
    <button type="button" onclick={oncancel} disabled={busy}>{dirty ? 'Discard' : 'Back'}</button>
    {#if item && ondeleted}
      <button type="button" class="danger-outline" onclick={() => (confirmDelete = true)} disabled={busy} data-testid="delete-item">Delete</button>
    {/if}
  </div>
</form>

<ConfirmDialog
  open={confirmDelete}
  title="Delete this item?"
  confirmLabel="Delete item"
  danger
  busy={deleting}
  onconfirm={remove}
  oncancel={() => {
    confirmDelete = false;
    deleteError = null;
  }}
>
  <p>The item <code>{item?.id}</code> will be permanently deleted from <strong>{collection.name}</strong>. This cannot be undone.</p>
  {#if deleteError}<p class="banner err" role="alert">{deleteError}</p>{/if}
</ConfirmDialog>

<style>
  form {
    display: grid;
    gap: var(--space-4);
  }
  .fields {
    display: grid;
    gap: var(--space-4);
    max-width: 44rem;
  }
  .system {
    display: grid;
    gap: var(--space-1);
    margin: 0;
    padding: var(--space-3);
    background: var(--surface-2);
    border-radius: var(--radius-2);
    font-size: var(--text-sm);
  }
  .system div {
    display: flex;
    gap: var(--space-3);
    flex-wrap: wrap;
  }
  .system dt {
    color: var(--text-muted);
    min-width: 4.5rem;
  }
  .system dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .banner {
    margin: 0;
    max-width: 44rem;
  }
  .danger-outline {
    margin-left: auto;
    color: var(--danger-fg);
    border-color: var(--danger-fg);
  }
</style>
