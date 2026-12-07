<script lang="ts">
  import { live } from '#lib/stores/live.svelte.ts';
</script>

{#if live.change}
  <div class="toast" role="status" aria-live="polite" data-testid="version-banner">
    <span>
      Schema changed: version <strong>{live.change.from}</strong> to
      <strong>{live.change.to}</strong>.
    </span>
    <button type="button" onclick={() => live.dismiss()}>Dismiss</button>
  </div>
{/if}

<style>
  .toast {
    position: fixed;
    right: var(--space-5);
    bottom: var(--space-5);
    z-index: 10;
    display: flex;
    align-items: center;
    gap: var(--space-4);
    padding: var(--space-3) var(--space-4);
    background: var(--info-bg);
    color: var(--info-fg);
    border: 1px solid var(--info-fg);
    border-radius: var(--radius-2);
    box-shadow: var(--shadow);
  }
</style>
