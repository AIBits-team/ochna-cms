<script lang="ts">
  import { live } from '#lib/stores/live.svelte.ts';

  const labels = { checking: 'Checking…', online: 'Connected', offline: 'Unreachable' } as const;
</script>

<span
  class="status {live.connection}"
  role="status"
  title={live.healthError ?? 'GET /health ok'}
  data-testid="connection-status"
>
  <span class="dot" aria-hidden="true"></span>
  {labels[live.connection]}
</span>

<style>
  .status {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--text-sm);
    padding: var(--space-1) var(--space-3);
    border: 1px solid var(--border);
    border-radius: 999px;
    background: var(--surface);
  }
  .dot {
    width: 0.6rem;
    height: 0.6rem;
    border-radius: 50%;
    background: var(--text-muted);
  }
  .online .dot {
    background: var(--ok-fg);
  }
  .offline .dot {
    background: var(--danger-fg);
  }
</style>
