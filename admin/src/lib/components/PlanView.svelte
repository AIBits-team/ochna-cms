<script lang="ts">
  import type { PlanStep } from '#lib/api/index.ts';
  import { summarizePlan } from '#lib/plan.ts';
  import ClassBadge from './ClassBadge.svelte';

  let { plan }: { plan: PlanStep[] } = $props();
</script>

<div class="plan">
  <p class="summary muted">{summarizePlan(plan)}</p>
  <ol>
    {#each plan as step, i (i)}
      <li data-class={step.class}>
        <div class="head">
          <span class="op">{step.op || `step ${i + 1}`}</span>
          <ClassBadge cls={step.class} />
        </div>
        <pre>{step.sql}</pre>
      </li>
    {/each}
  </ol>
</div>

<style>
  ol {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--space-3);
  }
  li {
    border: 1px solid var(--border);
    border-radius: var(--radius-2);
    background: var(--surface);
    overflow: hidden;
  }
  li[data-class='rewrite'] {
    border-left: 4px solid var(--warn-fg);
  }
  li[data-class='destructive'] {
    border-left: 4px solid var(--danger-fg);
  }
  li[data-class='instant'] {
    border-left: 4px solid var(--ok-fg);
  }
  .head {
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: var(--space-2) var(--space-3);
    background: var(--surface-2);
  }
  .op {
    font-family: var(--font-mono);
    font-size: var(--text-sm);
  }
  pre {
    margin: 0;
    padding: var(--space-3);
    overflow-x: auto;
    white-space: pre-wrap;
  }
  .summary {
    margin: 0 0 var(--space-2);
  }
</style>
