<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError, api, describeError, type Role, type User } from '#lib/api/index.ts';
  import { formatTimestamp } from '#lib/datetime.ts';
  import AdminOnly from '#lib/components/AdminOnly.svelte';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
  import { auth } from '#lib/stores/auth.svelte.ts';

  const PAGE = 100;

  let users = $state<User[]>([]);
  let roles = $state<Role[]>([]);
  let loading = $state(true);
  let error = $state<string | null>(null);
  let more = $state(false);
  let notice = $state<string | null>(null);
  let rowError = $state<Record<string, string>>({});
  let busyRow = $state<string | null>(null);

  let showForm = $state(false);
  let form = $state({ email: '', password: '', first_name: '', last_name: '', role_id: '' });
  let creating = $state(false);
  let formError = $state<string | null>(null);

  let toDelete = $state<User | null>(null);
  let deleting = $state(false);
  let deleteError = $state<string | null>(null);

  const roleName = (id: string | null) => (id ? (roles.find((r) => r.id === id)?.name ?? 'unknown role') : 'No role');

  async function load(offset = 0) {
    loading = true;
    error = null;
    try {
      const [page, r] = await Promise.all([api.listUsers({ limit: PAGE, offset }), offset === 0 ? api.listRoles() : Promise.resolve(roles)]);
      users = offset === 0 ? page : [...users, ...page];
      roles = r;
      more = page.length === PAGE;
    } catch (e) {
      error = describeError(e);
    } finally {
      loading = false;
    }
  }

  onMount(() => void load());

  async function create(event: SubmitEvent) {
    event.preventDefault();
    formError = null;
    notice = null;
    if (!form.email.trim()) {
      formError = 'Enter an email address.';
      return;
    }
    creating = true;
    try {
      const user = await api.createUser({
        email: form.email.trim(),
        ...(form.password ? { password: form.password } : {}),
        ...(form.first_name.trim() ? { first_name: form.first_name.trim() } : {}),
        ...(form.last_name.trim() ? { last_name: form.last_name.trim() } : {}),
        ...(form.role_id ? { role_id: form.role_id } : {})
      });
      users = [...users, user].sort((a, b) => a.email.localeCompare(b.email));
      notice = user.status === 'invited' ? `${user.email} was added as invited: they cannot sign in until a password is set.` : `${user.email} was created.`;
      form = { email: '', password: '', first_name: '', last_name: '', role_id: '' };
      showForm = false;
    } catch (e) {
      if (e instanceof ApiError && e.code === 'user_exists') formError = 'A user with this email already exists.';
      else if (e instanceof ApiError && e.code === 'weak_password') formError = `The password is too weak: ${e.message}`;
      else formError = describeError(e);
    } finally {
      creating = false;
    }
  }

  async function patch(user: User, input: Parameters<typeof api.updateUser>[1]) {
    busyRow = user.id;
    delete rowError[user.id];
    try {
      const updated = await api.updateUser(user.id, input);
      users = users.map((u) => (u.id === user.id ? updated : u));
    } catch (e) {
      rowError[user.id] = describeError(e);
    } finally {
      busyRow = null;
    }
  }

  async function remove() {
    if (!toDelete) return;
    deleting = true;
    deleteError = null;
    try {
      await api.deleteUser(toDelete.id);
      users = users.filter((u) => u.id !== toDelete!.id);
      notice = `${toDelete.email} was deleted.`;
      toDelete = null;
    } catch (e) {
      deleteError = describeError(e);
    } finally {
      deleting = false;
    }
  }

  const fullName = (u: User) => [u.first_name, u.last_name].filter(Boolean).join(' ');
</script>

<svelte:head>
  <title>Users · Ochna admin</title>
</svelte:head>

<AdminOnly>
  <div class="page-title">
    <h1>Users</h1>
    <button type="button" class="primary" aria-expanded={showForm} aria-controls="user-form" onclick={() => (showForm = !showForm)} data-testid="toggle-user-form">New user</button>
  </div>

  {#if notice}<p class="banner ok" role="status" data-testid="users-notice">{notice}</p>{/if}

  {#if showForm}
    <form id="user-form" class="card form" onsubmit={create} novalidate>
      <h2>New user</h2>
      <div class="grid">
        <div class="field">
          <label for="u-email">Email</label>
          <input id="u-email" type="email" bind:value={form.email} autocomplete="off" required />
        </div>
        <div class="field">
          <label for="u-password">Password (optional)</label>
          <input id="u-password" type="password" bind:value={form.password} autocomplete="new-password" aria-describedby="u-password-hint" />
          <span class="hint" id="u-password-hint">Without a password the user is invited and cannot sign in yet.</span>
        </div>
        <div class="field">
          <label for="u-first">First name</label>
          <input id="u-first" type="text" bind:value={form.first_name} autocomplete="off" />
        </div>
        <div class="field">
          <label for="u-last">Last name</label>
          <input id="u-last" type="text" bind:value={form.last_name} autocomplete="off" />
        </div>
        <div class="field">
          <label for="u-role">Role</label>
          <select id="u-role" bind:value={form.role_id}>
            <option value="">No role (Public permissions)</option>
            {#each roles as r (r.id)}<option value={r.id}>{r.name}</option>{/each}
          </select>
        </div>
      </div>
      {#if formError}<p class="banner err" role="alert">{formError}</p>{/if}
      <div class="actions">
        <button type="submit" class="primary" disabled={creating} data-testid="create-user">{creating ? 'Creating…' : 'Create user'}</button>
        <button type="button" onclick={() => (showForm = false)}>Cancel</button>
      </div>
    </form>
  {/if}

  {#if error}
    <p class="banner err" role="alert">{error}</p>
  {:else if loading && users.length === 0}
    <p class="muted" role="status">Loading users…</p>
  {:else}
    <div class="table-wrap">
      <table class="data" data-testid="users-table">
        <caption class="visually-hidden">Users</caption>
        <thead>
          <tr><th>Email</th><th>Name</th><th>Role</th><th>Status</th><th>Last sign-in</th><th><span class="visually-hidden">Actions</span></th></tr>
        </thead>
        <tbody>
          {#each users as u (u.id)}
            {@const me = u.id === auth.user?.id}
            <tr data-testid="user-row" data-email={u.email}>
              <td>{u.email} {#if me}<span class="tag">you</span>{/if}</td>
              <td>{fullName(u) || '–'}</td>
              <td>
                <select
                  aria-label="Role of {u.email}"
                  value={u.role_id ?? ''}
                  disabled={busyRow === u.id || me}
                  title={me ? 'You cannot change your own role' : undefined}
                  onchange={(e) => patch(u, { role_id: e.currentTarget.value || null })}
                >
                  <option value="">No role</option>
                  {#each roles as r (r.id)}<option value={r.id}>{r.name}</option>{/each}
                  {#if u.role_id && !roles.some((r) => r.id === u.role_id)}<option value={u.role_id}>{roleName(u.role_id)}</option>{/if}
                </select>
              </td>
              <td>
                <span class="tag" class:ok={u.status === 'active'} class:warn={u.status === 'invited'} class:danger={u.status === 'suspended'}>{u.status}</span>
              </td>
              <td>{u.last_login_at ? formatTimestamp(u.last_login_at) : 'never'}</td>
              <td class="row-actions">
                {#if u.status === 'suspended'}
                  <button type="button" class="small" disabled={busyRow === u.id} onclick={() => patch(u, { status: 'active' })} aria-label="Reactivate {u.email}">Reactivate</button>
                {:else if u.status === 'active'}
                  <button type="button" class="small" disabled={busyRow === u.id || me} title={me ? 'You cannot suspend yourself' : undefined} onclick={() => patch(u, { status: 'suspended' })} aria-label="Suspend {u.email}">Suspend</button>
                {/if}
                <button type="button" class="small" disabled={me} title={me ? 'You cannot delete yourself' : undefined} onclick={() => (toDelete = u)} aria-label="Delete {u.email}">Delete</button>
                {#if rowError[u.id]}<p class="field-error" role="alert">{rowError[u.id]}</p>{/if}
              </td>
            </tr>
          {:else}
            <tr><td colspan="6" class="empty">No users.</td></tr>
          {/each}
        </tbody>
      </table>
    </div>
    {#if more}
      <p><button type="button" onclick={() => load(users.length)} disabled={loading}>{loading ? 'Loading…' : 'Load more'}</button></p>
    {/if}
  {/if}

  <ConfirmDialog
    open={toDelete !== null}
    title="Delete {toDelete?.email ?? 'user'}?"
    confirmLabel="Delete user"
    danger
    busy={deleting}
    onconfirm={remove}
    oncancel={() => {
      toDelete = null;
      deleteError = null;
    }}
  >
    <p>The user and their API tokens are removed and all their sessions end. Consider suspending instead if you may need them back.</p>
    {#if deleteError}<p class="banner err" role="alert">{deleteError}</p>{/if}
  </ConfirmDialog>
</AdminOnly>

<style>
  .form {
    display: grid;
    gap: var(--space-3);
    margin-bottom: var(--space-4);
    max-width: 44rem;
  }
  .form h2 {
    margin: 0;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(14rem, 1fr));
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
  .hint {
    font-size: var(--text-sm);
    color: var(--text-muted);
  }
  .banner {
    margin: 0 0 var(--space-3);
  }
  .row-actions {
    text-align: right;
    white-space: nowrap;
  }
  .row-actions .field-error {
    white-space: normal;
  }
  td.empty {
    text-align: center;
    color: var(--text-muted);
    padding: var(--space-5);
  }
</style>
