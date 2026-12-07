<script lang="ts">
  import { classMeta } from '#lib/plan.ts';

  let { cls }: { cls: string } = $props();
  const meta = $derived(classMeta(cls));
</script>

<span class="badge {meta.tone}" title={meta.description} data-class={meta.class}>{meta.label}</span>

<style>
  .badge {
    display: inline-block;
    padding: 0 var(--space-2);
    border-radius: 999px;
    font-size: var(--text-sm);
    font-weight: 600;
    line-height: 1.6;
    white-space: nowrap;
  }
  .ok {
    background: var(--ok-bg);
    color: var(--ok-fg);
  }
  .warn {
    background: var(--warn-bg);
    color: var(--warn-fg);
  }
  .danger {
    background: var(--danger-bg);
    color: var(--danger-fg);
  }
</style>
