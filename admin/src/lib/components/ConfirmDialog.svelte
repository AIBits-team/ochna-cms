<script lang="ts">
  import type { Snippet } from 'svelte';

  interface Props {
    open: boolean;
    title: string;
    confirmLabel?: string;
    /** Destructive action: red button, focus starts on Cancel. */
    danger?: boolean;
    busy?: boolean;
    onconfirm: () => void;
    oncancel: () => void;
    children?: Snippet;
  }

  let { open, title, confirmLabel = 'Confirm', danger = false, busy = false, onconfirm, oncancel, children }: Props =
    $props();

  const uid = $props.id();
  let dialog = $state<HTMLDialogElement>();

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) {
      // jsdom (component tests) has no showModal.
      if (typeof dialog.showModal === 'function') dialog.showModal();
      else dialog.setAttribute('open', '');
    } else if (!open && dialog.open) {
      if (typeof dialog.close === 'function') dialog.close();
      else dialog.removeAttribute('open');
    }
  });
</script>

<dialog
  bind:this={dialog}
  aria-labelledby="{uid}-title"
  onclose={() => {
    if (open) oncancel();
  }}
>
  <div class="body">
    <h2 id="{uid}-title">{title}</h2>
    {@render children?.()}
  </div>
  <div class="buttons">
    <!-- svelte-ignore a11y_autofocus -->
    <button type="button" onclick={oncancel} disabled={busy} autofocus={danger}>Cancel</button>
    <button
      type="button"
      class={danger ? 'danger' : 'primary'}
      onclick={onconfirm}
      disabled={busy}
      data-testid="confirm-dialog-confirm">{busy ? 'Working…' : confirmLabel}</button
    >
  </div>
</dialog>

<style>
  dialog {
    max-width: min(32rem, calc(100vw - 2rem));
    width: 100%;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: var(--radius-2);
    background: var(--surface);
    color: var(--text);
    box-shadow: var(--shadow);
  }
  dialog::backdrop {
    background: rgb(0 0 0 / 0.45);
  }
  .body {
    padding: var(--space-5) var(--space-5) var(--space-3);
  }
  .body :global(p) {
    margin: 0 0 var(--space-3);
  }
  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--space-3);
    padding: var(--space-3) var(--space-5) var(--space-4);
  }
</style>
