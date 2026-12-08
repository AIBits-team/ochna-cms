<script lang="ts">
  import type { ChangeSet } from '#lib/api/index.ts';
  import { statusLabel, statusTone } from '#lib/changesets/summary.ts';

  let { set }: { set: Pick<ChangeSet, 'status' | 'decision'> } = $props();
  const tone = $derived(statusTone(set.status));
</script>

<span class="tag" class:ok={tone === 'ok'} class:warn={tone === 'warn'} class:danger={tone === 'danger'} data-testid="status-tag" data-status={set.status}>{statusLabel(set)}</span>
