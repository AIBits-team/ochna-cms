<script lang="ts">
  import { onMount } from 'svelte';
  import { api, describeError, type ApiToken, type CreatedToken, type User } from '#lib/api/index.ts';
  import AdminOnly from '#lib/components/AdminOnly.svelte';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
  import { formatTimestamp } from '#lib/datetime.ts';
  import { auth } from '#lib/stores/auth.svelte.ts';

  let users = $state<User[]>([]);
  /** Whose tokens are listed (and who a new token is created for). */
  let userId = $state('');
  let tokens = $state<ApiToken[]>([]);
  let loading = $state(true);
  let error = $state<string | null>(null);

  let name = $state('');
  let expires = $state('');
  let creating = $state(false);
  let createError = $state<string | null>(null);
  /** The secret of the token just created; shown once. */
  let created = $state<CreatedToken | null>(null);
  let copied = $state(false);
  let copyFailed = $state(false);

  let toRevoke = $state<ApiToken | null>(null);
  let revoking = $state(false);
  let revokeError = $state<string | null>(null);

  const emailOf = (id: string) => users.find((u) => u.id === id)?.email ?? id;

  async function loadTokens() {
    loading = true;
    error = null;
    try {
      tokens = await api.listTokens(userId || undefined);
    } catch (e) {
      error = describeError(e);
    } finally {
      loading = false;
    }
  }

  onMount(async () => {
    userId = auth.user?.id ?? '';
    try {
      users = await api.listUsers({ limit: 1000 });
    } catch {
      /* the picker then only offers the caller */
    }
    await loadTokens();
  });

  async function create(event: SubmitEvent) {
    event.preventDefault();
    createError = null;
    copied = false;
    copyFailed = false;
    if (!name.trim()) {
      createError = 'Give the token a name, e.g. the system that will use it.';
      return;
    }
    let expiresAt: string | undefined;
    if (expires) {
      const t = Date.parse(expires);
      if (Number.isNaN(t) || t <= Date.now()) {
        createError = 'The expiry must be a date in the future.';
        return;
      }
      expiresAt = new Date(t).toISOString();
    }
    creating = true;
    try {
      created = await api.createToken({ name: name.trim(), user_id: userId || undefined, expires_at: expiresAt });
      name = '';
      expires = '';
      await loadTokens();
    } catch (e) {
      createError = describeError(e);
    } finally {
      creating = false;
    }
  }

  async function copy() {
    if (!created) return;
    try {
      await navigator.clipboard.writeText(created.token);
      copied = true;
      copyFailed = false;
    } catch {
      copyFailed = true;
    }
  }

  async function revoke() {
    if (!toRevoke) return;
    revoking = true;
    revokeError = null;
    try {
      await api.revokeToken(toRevoke.id);
      toRevoke = null;
      await loadTokens();
    } catch (e) {
      revokeError = describeError(e);
    } finally {
      revoking = false;
    }
  }

  function status(t: ApiToken): 'revoked' | 'expired' | 'active' {
    if (t.revoked_at) return 'revoked';
    if (t.expires_at && Date.parse(t.expires_at) <= Date.now()) return 'expired';
    return 'active';
  }
</script>

<svelte:head>
  <title>API tokens · Ochna admin</title>
</svelte:head>

<AdminOnly>
  <div class="page-title"><h1>API tokens</h1></div>
  <p class="muted lead">
    A token acts as its user, with that user's current role. Send it as <code>Authorization: Bearer ochna_pat_…</code>.
  </p>

  {#if created}
    <section class="banner ok secret" role="alert" aria-labelledby="secret-h" data-testid="token-secret-panel">
      <h2 id="secret-h">Token “{created.name}” created</h2>
      <p><strong>Copy it now.</strong> This is the only time the secret is shown; it cannot be retrieved later.</p>
      <div class="secret-row">
        <code data-testid="token-secret">{created.token}</code>
        <button type="button" onclick={copy} data-testid="copy-token">{copied ? 'Copied' : 'Copy'}</button>
      </div>
      {#if copyFailed}<p class="field-error">Copying failed: select the token above and copy it by hand.</p>{/if}
      <button type="button" onclick={() => (created = null)} data-testid="dismiss-secret">I have stored it, hide it</button>
    </section>
  {/if}

  <form class="card form" onsubmit={create} novalidate>
    <h2>New token</h2>
    <div class="grid">
      <div class="field">
        <label for="t-name">Name</label>
        <input id="t-name" type="text" bind:value={name} autocomplete="off" placeholder="e.g. deploy pipeline" />
      </div>
      <div class="field">
        <label for="t-user">For user</label>
        <select id="t-user" bind:value={userId} onchange={loadTokens}>
          {#if users.length === 0}<option value={auth.user?.id ?? ''}>{auth.user?.email ?? 'me'}</option>{/if}
          {#each users as u (u.id)}<option value={u.id}>{u.email}</option>{/each}
        </select>
      </div>
      <div class="field">
        <label for="t-exp">Expires (optional)</label>
        <input id="t-exp" type="datetime-local" bind:value={expires} />
      </div>
    </div>
    {#if createError}<p class="banner err" role="alert">{createError}</p>{/if}
    <div class="actions">
      <button type="submit" class="primary" disabled={creating} data-testid="create-token">{creating ? 'Creating…' : 'Create token'}</button>
    </div>
  </form>

  {#if error}
    <p class="banner err" role="alert">{error}</p>
  {:else if loading}
    <p class="muted" role="status">Loading tokens…</p>
  {:else}
    <div class="table-wrap">
      <table class="data" data-testid="tokens-table">
        <caption class="visually-hidden">Tokens of {emailOf(userId)}</caption>
        <thead>
          <tr><th>Name</th><th>Prefix</th><th>Status</th><th>Created</th><th>Expires</th><th>Last used</th><th><span class="visually-hidden">Actions</span></th></tr>
        </thead>
        <tbody>
          {#each tokens as t (t.id)}
            {@const s = status(t)}
            <tr data-testid="token-row">
              <td>{t.name}</td>
              <td><code>ochna_pat_{t.prefix}…</code></td>
              <td><span class="tag" class:ok={s === 'active'} class:danger={s === 'revoked'} class:warn={s === 'expired'}>{s}</span></td>
              <td>{formatTimestamp(t.created_at)}</td>
              <td>{t.expires_at ? formatTimestamp(t.expires_at) : 'never'}</td>
              <td>{t.last_used_at ? formatTimestamp(t.last_used_at) : 'never'}</td>
              <td class="row-actions">
                <button type="button" class="small" disabled={s === 'revoked'} onclick={() => (toRevoke = t)} aria-label="Revoke token {t.name}">Revoke</button>
              </td>
            </tr>
          {:else}
            <tr><td colspan="7" class="empty">No tokens for {emailOf(userId)}.</td></tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}

  <ConfirmDialog
    open={toRevoke !== null}
    title="Revoke token {toRevoke?.name ?? ''}?"
    confirmLabel="Revoke token"
    danger
    busy={revoking}
    onconfirm={revoke}
    oncancel={() => {
      toRevoke = null;
      revokeError = null;
    }}
  >
    <p>Anything using this token stops working immediately. This cannot be undone.</p>
    {#if revokeError}<p class="banner err" role="alert">{revokeError}</p>{/if}
  </ConfirmDialog>
</AdminOnly>

<style>
  .lead {
    margin-top: 0;
  }
  .form {
    display: grid;
    gap: var(--space-3);
    margin-bottom: var(--space-4);
    max-width: 52rem;
  }
  .form h2 {
    margin: 0;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(13rem, 1fr));
    gap: var(--space-3);
  }
  .field {
    display: grid;
    gap: var(--space-1);
    align-content: start;
  }
  .field input,
  .field select {
    width: 100%;
  }
  .banner {
    margin: 0;
  }
  .secret {
    margin-bottom: var(--space-4);
    display: grid;
    gap: var(--space-2);
  }
  .secret h2,
  .secret p {
    margin: 0;
  }
  .secret-row {
    display: flex;
    gap: var(--space-3);
    align-items: center;
    flex-wrap: wrap;
  }
  .secret code {
    padding: var(--space-2) var(--space-3);
    background: var(--surface);
    color: var(--text);
    border: 1px solid var(--border);
    border-radius: var(--radius-1);
    overflow-wrap: anywhere;
    user-select: all;
  }
  .secret > button {
    justify-self: start;
  }
  .row-actions {
    text-align: right;
  }
  td.empty {
    text-align: center;
    color: var(--text-muted);
    padding: var(--space-5);
  }
</style>
