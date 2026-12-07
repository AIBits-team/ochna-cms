<script lang="ts">
  import type { Snippet } from 'svelte';
  import { auth } from '#lib/stores/auth.svelte.ts';

  let { children }: { children: Snippet } = $props();
</script>

{#if auth.isAdmin}
  {@render children()}
{:else}
  <div class="banner warn" role="alert" data-testid="admin-only">
    <p>This page needs administrator access.</p>
  </div>
{/if}
