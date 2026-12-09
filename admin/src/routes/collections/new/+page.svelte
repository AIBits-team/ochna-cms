<script lang="ts">
  import {
    api,
    describeError,
    isConfirmationRequired,
    FIELD_TYPES,
    type PlanStep
  } from '#lib/api/index.ts';
  import AdminOnly from '#lib/components/AdminOnly.svelte';
  import PlanView from '#lib/components/PlanView.svelte';
  import {
    MAX_ANNOTATION,
    isValid,
    newRow,
    toRequest,
    validateForm,
    type CollectionNotes,
    type FieldRow
  } from '#lib/collection-form.ts';
  import { applyLabel, requiresConfirmation, risky } from '#lib/plan.ts';
  import { live } from '#lib/stores/live.svelte.ts';

  type Step = 'edit' | 'review' | 'done';

  let name = $state('');
  let enableWorkflow = $state(false);
  let notes = $state<CollectionNotes>({ description: '', agent_hint: '' });
  let rows = $state<FieldRow[]>([newRow()]);
  let step = $state<Step>('edit');
  let plan = $state<PlanStep[]>([]);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let appliedVersion = $state<number | null>(null);
  let appliedName = $state('');
  let showErrors = $state(false);

  const errors = $derived(validateForm(name, rows, notes, enableWorkflow));
  const needsConfirm = $derived(requiresConfirmation(plan));
  const locked = $derived(step !== 'edit' || busy);

  function addRow() {
    rows.push(newRow());
  }

  function removeRow(key: number) {
    rows = rows.filter((r) => r.key !== key);
  }

  async function preview(event: SubmitEvent) {
    event.preventDefault();
    showErrors = true;
    if (!isValid(errors)) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const res = await api.createCollection(toRequest(name, rows, notes, enableWorkflow), { dryRun: true });
      plan = res.plan;
      step = 'review';
    } catch (e) {
      if (isConfirmationRequired(e)) {
        plan = e.plan;
        step = 'review';
      } else {
        error = describeError(e);
      }
    } finally {
      busy = false;
    }
  }

  async function apply() {
    busy = true;
    error = null;
    notice = null;
    try {
      const res = await api.createCollection(toRequest(name, rows, notes, enableWorkflow), {
        confirm: needsConfirm
      });
      appliedVersion = res.version;
      appliedName = name.trim();
      plan = res.plan;
      step = 'done';
      void live.refresh();
    } catch (e) {
      if (isConfirmationRequired(e)) {
        // The server's plan differs from what was previewed: show it and ask again.
        plan = e.plan;
        notice = 'The server now reports a different plan that needs confirmation. Review it below.';
      } else {
        error = describeError(e);
      }
    } finally {
      busy = false;
    }
  }

  function backToEdit() {
    step = 'edit';
    plan = [];
    error = null;
    notice = null;
  }

  function reset() {
    name = '';
    enableWorkflow = false;
    notes = { description: '', agent_hint: '' };
    rows = [newRow()];
    plan = [];
    step = 'edit';
    showErrors = false;
    error = null;
    notice = null;
  }
</script>

<svelte:head>
  <title>New collection · Ochna admin</title>
</svelte:head>

<h1>New collection</h1>

<AdminOnly>

{#if step === 'done'}
  <div class="card ok" role="status" data-testid="applied">
    <p>
      Collection <code>{appliedName}</code> created. Schema is now at version
      <strong>{appliedVersion}</strong>.
    </p>
    <PlanView {plan} />
    <p class="actions">
      <a href="/">View data model</a>
      <button type="button" onclick={reset}>Create another</button>
    </p>
  </div>
{:else}
  <form onsubmit={preview} novalidate>
    <div class="field">
      <label for="col-name">Collection name</label>
      <input
        id="col-name"
        type="text"
        bind:value={name}
        disabled={locked}
        autocomplete="off"
        spellcheck="false"
        placeholder="e.g. articles"
        aria-invalid={showErrors && errors.name ? 'true' : undefined}
        aria-describedby={showErrors && errors.name ? 'col-name-err' : undefined}
      />
      {#if showErrors && errors.name}<p class="err" id="col-name-err">{errors.name}</p>{/if}
    </div>

    <div class="notes">
      <div class="field">
        <label for="col-description">Description <span class="optional">(optional)</span></label>
        <textarea
          id="col-description"
          rows="2"
          maxlength={MAX_ANNOTATION}
          bind:value={notes.description}
          disabled={locked}
          placeholder="What this collection holds, for editors and AI agents"
        ></textarea>
      </div>
      <div class="field">
        <label for="col-agent-hint">Agent hint <span class="optional">(optional)</span></label>
        <textarea
          id="col-agent-hint"
          rows="2"
          maxlength={MAX_ANNOTATION}
          bind:value={notes.agent_hint}
          disabled={locked}
          placeholder="Guidance for AI agents, e.g. how items are written or reviewed"
        ></textarea>
      </div>
      {#if showErrors && errors.notes}<p class="err">{errors.notes}</p>{/if}
    </div>

    <label class="check"><input type="checkbox" bind:checked={enableWorkflow} disabled={locked} /> Draft / publish workflow</label>

    <fieldset disabled={locked}>
      <legend>Fields</legend>
      <div class="rows">
        <div class="row head" aria-hidden="true">
          <span>Name</span><span>Type</span><span class="options">Options</span><span></span>
        </div>
        {#each rows as row, i (row.key)}
          <div class="row" data-testid="field-row">
            <div>
              <input
                type="text"
                aria-label="Field {i + 1} name"
                bind:value={row.name}
                autocomplete="off"
                spellcheck="false"
                aria-invalid={showErrors && errors.rows[row.key] ? 'true' : undefined}
              />
              {#if showErrors && errors.rows[row.key]}<p class="err">{errors.rows[row.key]}</p>{/if}
            </div>
            <select aria-label="Field {i + 1} type" bind:value={row.type}>
              {#each FIELD_TYPES as t (t)}<option value={t}>{t}</option>{/each}
            </select>
            <label class="check"
              ><input type="checkbox" bind:checked={row.nullable} /> <span>Nullable</span></label
            >
            <label class="check"
              ><input type="checkbox" bind:checked={row.unique} /> <span>Unique</span></label
            >
            <button
              type="button"
              onclick={() => removeRow(row.key)}
              aria-label="Remove field {i + 1}"
              disabled={rows.length === 1}>Remove</button
            >
            <details class="row-notes">
              <summary>Description and agent hint</summary>
              <textarea
                rows="2"
                maxlength={MAX_ANNOTATION}
                aria-label="Field {i + 1} description"
                placeholder="What this field means (optional)"
                bind:value={row.description}
              ></textarea>
              <textarea
                rows="2"
                maxlength={MAX_ANNOTATION}
                aria-label="Field {i + 1} agent hint"
                placeholder="Guidance for AI agents (optional)"
                bind:value={row.agent_hint}
              ></textarea>
            </details>
          </div>
        {/each}
      </div>
      {#if showErrors && errors.fields}<p class="err">{errors.fields}</p>{/if}
      <button type="button" onclick={addRow}>Add field</button>
    </fieldset>

    {#if step === 'edit'}
      <p class="actions">
        <button type="submit" class="primary" disabled={busy}>
          {busy ? 'Checking…' : 'Preview migration'}
        </button>
      </p>
    {/if}
  </form>

  {#if error}<p class="banner err-banner" role="alert">{error}</p>{/if}

  {#if step === 'review'}
    <section class="review" aria-labelledby="plan-h" data-testid="plan-review">
      <h2 id="plan-h">Migration plan</h2>
      {#if notice}<p class="banner warn-banner" role="alert">{notice}</p>{/if}
      <PlanView {plan} />

      {#if needsConfirm}
        <p class="banner warn-banner">
          This plan contains {risky(plan).length} rewrite or destructive
          {risky(plan).length === 1 ? 'step' : 'steps'}. Nothing runs until you confirm.
        </p>
      {/if}

      <p class="actions">
        <button type="button" onclick={backToEdit} disabled={busy}>Back to edit</button>
        <button
          type="button"
          class={needsConfirm ? 'danger' : 'primary'}
          onclick={apply}
          disabled={busy}
          data-testid="apply"
        >
          {busy ? 'Applying…' : applyLabel(plan)}
        </button>
      </p>
    </section>
  {/if}
{/if}
</AdminOnly>

<style>
  form {
    display: grid;
    gap: var(--space-4);
  }
  .field {
    display: grid;
    gap: var(--space-1);
    max-width: 24rem;
  }
  fieldset {
    border: 1px solid var(--border);
    border-radius: var(--radius-2);
    background: var(--surface);
    padding: var(--space-4);
    display: grid;
    gap: var(--space-3);
    min-width: 0;
  }
  fieldset > button {
    justify-self: start;
  }
  legend {
    padding: 0 var(--space-2);
    font-weight: 600;
  }
  .rows {
    display: grid;
    gap: var(--space-2);
  }
  .row {
    display: grid;
    grid-template-columns: minmax(8rem, 2fr) minmax(7rem, 1fr) 6rem 6rem auto;
    gap: var(--space-3);
    align-items: start;
  }
  .notes {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(16rem, 1fr));
    gap: var(--space-3);
    max-width: 48rem;
  }
  .notes .field {
    max-width: none;
  }
  .notes textarea,
  .row-notes textarea {
    width: 100%;
    resize: vertical;
    font: inherit;
  }
  .optional {
    color: var(--text-muted);
    font-weight: normal;
    font-size: var(--text-sm);
  }
  .row-notes {
    grid-column: 1 / -1;
    display: grid;
    gap: var(--space-2);
  }
  .row-notes summary {
    cursor: pointer;
    font-size: var(--text-sm);
    color: var(--text-muted);
  }
  .row-notes textarea + textarea {
    margin-top: var(--space-2);
  }
  .row.head {
    font-size: var(--text-sm);
    color: var(--text-muted);
  }
  .row.head .options {
    grid-column: span 2;
  }
  .row input[type='text'] {
    width: 100%;
  }
  .check {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding-top: var(--space-2);
  }
  .err {
    margin: var(--space-1) 0 0;
    color: var(--danger-fg);
    font-size: var(--text-sm);
  }
  .actions {
    display: flex;
    gap: var(--space-3);
    align-items: center;
    margin: var(--space-4) 0 0;
  }
  .banner {
    padding: var(--space-3);
    border-radius: var(--radius-1);
    margin: var(--space-4) 0;
  }
  .err-banner {
    background: var(--danger-bg);
    color: var(--danger-fg);
  }
  .warn-banner {
    background: var(--warn-bg);
    color: var(--warn-fg);
  }
  .review {
    margin-top: var(--space-5);
  }
  .card.ok {
    border-color: var(--ok-fg);
  }
  @media (max-width: 40rem) {
    .row {
      grid-template-columns: 1fr 1fr;
    }
    .row.head {
      display: none;
    }
  }
</style>
