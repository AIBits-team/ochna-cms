<script lang="ts">
  import { goto } from '$app/navigation';
  import { onMount } from 'svelte';
  import { ApiError, api, describeError, type Role } from '#lib/api/index.ts';
  import AdminOnly from '#lib/components/AdminOnly.svelte';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';

  let roles = $state<Role[]>([]);
  let loading = $state(true);
  let error = $state<string | null>(null);

  let showForm = $state(false);
  let name = $state('');
  let description = $state('');
  let adminAccess = $state(false);
  let appAccess = $state(true);
  let creating = $state(false);
  let createError = $state<string | null>(null);

  let toDelete = $state<Role | null>(null);
  let deleting = $state(false);
  let deleteError = $state<string | null>(null);

  async function load() {
    loading = true;
    error = null;
    try {
      roles = await api.listRoles();
    } catch (e) {
      error = describeError(e);
    } finally {
      loading = false;
    }
  }

  onMount(() => void load());

  async function create(event: SubmitEvent) {
    event.preventDefault();
    if (!name.trim()) {
      createError = 'Give the role a name.';
      return;
    }
    creating = true;
    createError = null;
    try {
      const role = await api.createRole({
        name: name.trim(),
        description: description.trim(),
        admin_access: adminAccess,
        app_access: appAccess || adminAccess
      });
      await goto(`/roles/${role.id}`);
    } catch (e) {
      createError = e instanceof ApiError && e.code === 'role_exists' ? `A role named "${name.trim()}" already exists.` : describeError(e);
    } finally {
      creating = false;
    }
  }

  async function remove() {
    if (!toDelete) return;
    deleting = true;
    deleteError = null;
    try {
      await api.deleteRole(toDelete.id);
      toDelete = null;
      await load();
    } catch (e) {
      deleteError = e instanceof ApiError && e.code === 'role_in_use' ? 'This role cannot be deleted: users still have it, or it is a built-in role.' : describeError(e);
    } finally {
      deleting = false;
    }
  }
</script>

<svelte:head>
  <title>Roles · Ochna admin</title>
</svelte:head>

<AdminOnly>
  <div class="page-title">
    <h1>Roles &amp; permissions</h1>
    <button type="button" class="primary" aria-expanded={showForm} aria-controls="role-form" onclick={() => (showForm = !showForm)} data-testid="toggle-role-form">
      New role
    </button>
  </div>

  {#if showForm}
    <form id="role-form" class="card form" onsubmit={create} novalidate>
      <h2>New role</h2>
      <div class="field">
        <label for="role-name">Name</label>
        <input id="role-name" type="text" bind:value={name} autocomplete="off" required />
      </div>
      <div class="field">
        <label for="role-desc">Description</label>
        <input id="role-desc" type="text" bind:value={description} autocomplete="off" />
      </div>
      <label class="check"><input type="checkbox" bind:checked={appAccess} disabled={adminAccess} /> May use the admin app</label>
      <label class="check"><input type="checkbox" bind:checked={adminAccess} /> Administrator (bypasses all permissions, manages roles, users and schema)</label>
      {#if createError}<p class="banner err" role="alert">{createError}</p>{/if}
      <div class="actions">
        <button type="submit" class="primary" disabled={creating} data-testid="create-role">{creating ? 'Creating…' : 'Create role'}</button>
        <button type="button" onclick={() => (showForm = false)}>Cancel</button>
      </div>
    </form>
  {/if}

  {#if error}
    <p class="banner err" role="alert">{error}</p>
  {:else if loading}
    <p class="muted" role="status">Loading roles…</p>
  {:else}
    <div class="table-wrap">
      <table class="data" data-testid="roles-table">
        <caption class="visually-hidden">Roles</caption>
        <thead>
          <tr><th>Name</th><th>Description</th><th>Access</th><th><span class="visually-hidden">Actions</span></th></tr>
        </thead>
        <tbody>
          <tr data-testid="role-public">
            <td><a href="/roles/public">Public</a> <span class="tag">built in</span></td>
            <td>Anonymous requests and users without a role</td>
            <td><span class="tag">no admin app</span></td>
            <td class="row-actions"><a class="button small" href="/roles/public">Permissions</a></td>
          </tr>
          {#each roles as role (role.id)}
            <tr data-testid="role-row">
              <td><a href="/roles/{role.id}">{role.name}</a> {#if role.is_system}<span class="tag">built in</span>{/if}</td>
              <td>{role.description || '–'}</td>
              <td>
                {#if role.admin_access}<span class="tag ok">administrator</span>
                {:else if role.app_access}<span class="tag">admin app</span>
                {:else}<span class="tag">API only</span>{/if}
                {#if !role.admin_access && role.approve_change_sets && role.approve_change_sets !== 'none'}<span class="tag warn" title="May approve change sets up to this risk class">approves: {role.approve_change_sets}</span>{/if}
              </td>
              <td class="row-actions">
                <a class="button small" href="/roles/{role.id}">{role.admin_access ? 'Open' : 'Permissions'}</a>
                <button type="button" class="small" disabled={role.is_system} title={role.is_system ? 'Built-in roles cannot be deleted' : undefined} onclick={() => (toDelete = role)} aria-label="Delete role {role.name}">Delete</button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}

  <ConfirmDialog
    open={toDelete !== null}
    title="Delete role {toDelete?.name ?? ''}?"
    confirmLabel="Delete role"
    danger
    busy={deleting}
    onconfirm={remove}
    oncancel={() => {
      toDelete = null;
      deleteError = null;
    }}
  >
    <p>The role and its permissions are removed. Users that still have it block the deletion.</p>
    {#if deleteError}<p class="banner err" role="alert">{deleteError}</p>{/if}
  </ConfirmDialog>
</AdminOnly>

<style>
  .form {
    display: grid;
    gap: var(--space-3);
    max-width: 36rem;
    margin-bottom: var(--space-4);
  }
  .form h2 {
    margin: 0;
  }
  .field {
    display: grid;
    gap: var(--space-1);
  }
  .field input {
    width: 100%;
  }
  .check {
    display: flex;
    gap: var(--space-2);
    align-items: center;
    color: var(--text);
    font-size: var(--text-md);
  }
  .banner {
    margin: 0;
  }
  .row-actions {
    text-align: right;
    white-space: nowrap;
  }
</style>
