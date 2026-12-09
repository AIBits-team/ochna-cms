<script lang="ts">
  import { api, describeError, type Collection, type PlanStep, type WorkflowMode } from '#lib/api/index.ts';
  import { requiresConfirmation, worstClass } from '#lib/plan.ts';
  import { live } from '#lib/stores/live.svelte.ts';
  import ConfirmDialog from './ConfirmDialog.svelte';
  import PlanView from './PlanView.svelte';

  let { collection }: { collection: Collection } = $props();
  const enabled = $derived(collection.workflow === 'draft_publish');
  const target: WorkflowMode = $derived(enabled ? 'none' : 'draft_publish');
  let plan = $state<PlanStep[] | null>(null);
  let busy = $state(false);
  let error = $state('');

  async function preview(event: Event) {
    (event.currentTarget as HTMLInputElement).checked = enabled;
    error = '';
    busy = true;
    try {
      plan = (await api.setWorkflow(collection.name, target, { dryRun: true })).plan;
    } catch (e) {
      error = describeError(e);
    } finally {
      busy = false;
    }
  }

  async function apply() {
    if (!plan || busy) return;
    error = '';
    busy = true;
    try {
      await api.setWorkflow(collection.name, target, { confirm: requiresConfirmation(plan) });
      await live.refresh();
    } catch (e) {
      error = describeError(e);
    } finally {
      plan = null;
      busy = false;
    }
  }
</script>

<label><input type="checkbox" checked={enabled} onchange={preview} disabled={busy} /> Draft / publish workflow</label>
{#if error}<p class="banner err" role="alert">{error}</p>{/if}
{#if plan}
  <ConfirmDialog open title="{enabled ? 'Disable' : 'Enable'} workflow for {collection.name}?"
    confirmLabel={enabled ? 'Disable workflow' : 'Enable workflow'} danger={worstClass(plan) === 'destructive'}
    {busy} oncancel={() => { if (!busy) plan = null; }} onconfirm={apply}>
    <p>{enabled ? 'Disabling removes workflow status, schedules and pending draft versions.' : 'Existing items stay published. New items start as drafts.'}</p>
    <PlanView {plan} />
  </ConfirmDialog>
{/if}
