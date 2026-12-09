<script lang="ts">
  import { beforeNavigate } from '$app/navigation';
  import { page } from '$app/state';
  import {
    ApiError,
    APPROVAL_LEVELS,
    PERMISSION_ACTIONS,
    PUBLIC_ROLE_ID,
    api,
    describeError,
    type ApprovalLevel,
    type Permission,
    type PermissionAction,
    type Role
  } from '#lib/api/index.ts';
  import AdminOnly from '#lib/components/AdminOnly.svelte';
  import PermissionEditor from '#lib/components/PermissionEditor.svelte';
  import { filterFields } from '#lib/filter/filter.ts';
  import {
    ACTION_LABEL,
    cellTags,
    diffPermissions,
    findPermission,
    matrixRows,
    normalizePermission,
    permKey,
    putPermission,
    setAllowed,
    setColumn,
    sortPermissions
  } from '#lib/permissions.ts';
  import { live } from '#lib/stores/live.svelte.ts';

  const roleId = $derived(page.params.id ?? '');
  const isPublic = $derived(roleId === PUBLIC_ROLE_ID);

  let role = $state<Role | null>(null);
  let saved = $state<Permission[]>([]);
  let draft = $state<Permission[]>([]);
  let loading = $state(true);
  let loadError = $state<string | null>(null);
  let seq = 0;

  async function load(id: string) {
    const mine = ++seq;
    loading = true;
    loadError = null;
    role = null;
    selected = null;
    try {
      const [r, p] = await Promise.all([api.getRole(id), api.getPermissions(id)]);
      if (mine !== seq) return;
      role = r;
      saved = sortPermissions(p.map(normalizePermission));
      draft = structuredClone($state.snapshot(saved));
      validity = {};
      detail = { name: r.name, description: r.description ?? '', admin_access: r.admin_access, app_access: r.app_access, approve_change_sets: r.approve_change_sets ?? 'none' };
    } catch (e) {
      if (mine === seq) loadError = e instanceof ApiError && e.status === 404 ? 'This role does not exist.' : describeError(e);
    } finally {
      if (mine === seq) loading = false;
    }
  }

  $effect(() => {
    void load(roleId);
  });

  /* ---- role details ---- */
  let detail = $state<{ name: string; description: string; admin_access: boolean; app_access: boolean; approve_change_sets: ApprovalLevel }>({ name: '', description: '', admin_access: false, app_access: false, approve_change_sets: 'none' });
  const APPROVAL_HELP: Record<ApprovalLevel, string> = {
    none: 'None: cannot approve change sets',
    instant: 'Instant changes only (for example adding a field)',
    rewrite: 'Instant and rewrite changes',
    destructive: 'Everything a person may approve, including removals'
  };
  let detailBusy = $state(false);
  let detailError = $state<string | null>(null);
  let detailSaved = $state(false);
  const detailDirty = $derived(
    role !== null &&
      (detail.name !== role.name ||
        detail.description !== (role.description ?? '') ||
        detail.admin_access !== role.admin_access ||
        detail.app_access !== role.app_access ||
        detail.approve_change_sets !== (role.approve_change_sets ?? 'none'))
  );

  async function saveDetail(event: SubmitEvent) {
    event.preventDefault();
    if (!role) return;
    detailBusy = true;
    detailError = null;
    detailSaved = false;
    try {
      role = await api.updateRole(role.id, {
        name: detail.name.trim(),
        description: detail.description,
        admin_access: detail.admin_access,
        app_access: detail.app_access || detail.admin_access,
        ...(role.is_system ? {} : { approve_change_sets: detail.approve_change_sets })
      });
      detail.app_access = role.app_access;
      detailSaved = true;
    } catch (e) {
      detailError = e instanceof ApiError && e.code === 'role_exists' ? 'Another role already has this name.' : describeError(e);
    } finally {
      detailBusy = false;
    }
  }

  /* ---- matrix ---- */
  const collectionNames = $derived(live.schema?.collections.map((c) => c.name) ?? []);
  const rows = $derived(matrixRows(collectionNames, draft));
  const workflowNames = $derived(new Set(live.schema?.collections
    .filter((c) => c.workflow === 'draft_publish').map((c) => c.name)));
  const actions = $derived(PERMISSION_ACTIONS.filter((a) => a !== 'publish' || workflowNames.size > 0));
  function editable(p: Permission) {
    return p.action !== 'publish' || workflowNames.has(p.collection);
  }

  // A live schema change can hide a Publish cell during an edit. Preserve its saved grant.
  const toSave = $derived([...draft.filter(editable), ...saved.filter((p) => !editable(p))]);
  const diff = $derived(diffPermissions(saved, toSave));
  const isAdminRole = $derived(role?.admin_access === true);

  let selected = $state<{ collection: string; action: PermissionAction } | null>(null);
  let validity = $state<Record<string, boolean>>({});
  const invalidCells = $derived(draft.filter(editable).map((p) => permKey(p.collection, p.action)).filter((key) => validity[key] === false));

  const selectedPerm = $derived(
    selected ? (findPermission(draft, selected.collection, selected.action) ?? null) : null
  );
  const selectedKey = $derived(selected ? permKey(selected.collection, selected.action) : '');
  const selectedCollection = $derived(selected ? live.schema?.collections.find((c) => c.name === selected!.collection) : undefined);
  const selectedFields = $derived(selectedCollection?.fields.map((f) => f.name) ?? []);

  function toggleCell(collection: string, action: PermissionAction, on: boolean) {
    draft = setAllowed(draft, collection, action, on);
    if (!on) {
      delete validity[permKey(collection, action)];
      if (selected?.collection === collection && selected.action === action) selected = null;
    } else {
      selected = { collection, action };
    }
  }

  function columnCollections(action: PermissionAction) {
    return action === 'publish' ? [...workflowNames] : rows.map((r) => r.name);
  }

  function toggleColumn(action: PermissionAction, on: boolean) {
    draft = setColumn(draft, columnCollections(action), action, on);
    if (!on && selected?.action === action) selected = null;
    if (!on) for (const r of rows) delete validity[permKey(r.name, action)];
  }

  function columnState(action: PermissionAction): boolean {
    const names = columnCollections(action);
    return names.length > 0 && names.every((name) => findPermission(draft, name, action));
  }

  function onEdited(p: Permission, ok: boolean) {
    const key = permKey(p.collection, p.action);
    const current = findPermission(draft, p.collection, p.action);
    // The editor reports once on mount; do not touch the draft unless something changed.
    if (!current || JSON.stringify(normalizePermission(current)) !== JSON.stringify(p)) {
      draft = putPermission(draft, p);
    }
    if (validity[key] !== ok) validity[key] = ok;
  }

  /* ---- saving ---- */
  let saving = $state(false);
  let saveError = $state<string | null>(null);
  let justSaved = $state(false);

  async function save() {
    if (invalidCells.length > 0) return;
    saving = true;
    saveError = null;
    justSaved = false;
    try {
      const result = await api.setPermissions(roleId, sortPermissions(toSave.map(normalizePermission)));
      saved = sortPermissions(result.map(normalizePermission));
      draft = structuredClone($state.snapshot(saved));
      validity = {};
      justSaved = true;
    } catch (e) {
      saveError =
        e instanceof ApiError && e.code === 'duplicate_permission'
          ? 'The list contains the same collection and action twice.'
          : describeError(e);
    } finally {
      saving = false;
    }
  }

  function discard() {
    draft = structuredClone($state.snapshot(saved));
    validity = {};
    selected = null;
    saveError = null;
  }

  beforeNavigate(({ cancel }) => {
    if (!diff.isEmpty && !confirm('You have unsaved permission changes. Leave this page and discard them?')) cancel();
  });

  const describe = (p: Permission) => `${ACTION_LABEL[p.action].toLowerCase()} on ${p.collection}`;
  const showValue = (v: string) => (v.length > 90 ? v.slice(0, 89) + '…' : v);
</script>

<svelte:head>
  <title>{role?.name ?? 'Role'} · Ochna admin</title>
</svelte:head>

<svelte:window
  onbeforeunload={(e) => {
    if (!diff.isEmpty) e.preventDefault();
  }}
/>

<AdminOnly>
  <nav class="crumbs" aria-label="Breadcrumb">
    <a href="/roles">Roles</a> <span aria-hidden="true">/</span> <span aria-current="page">{role?.name ?? roleId}</span>
  </nav>

  {#if loadError}
    <p class="banner err" role="alert">{loadError}</p>
  {:else if loading || !role}
    <p class="muted" role="status">Loading role…</p>
  {:else}
    <div class="page-title">
      <h1>{role.name}</h1>
      {#if role.is_system}<span class="tag">built in</span>{/if}
    </div>

    {#if isPublic}
      <p class="muted">
        The Public role applies to anonymous requests and to users without a role. Whatever you grant here is reachable
        without signing in, so grant it carefully.
      </p>
    {:else}
      <form class="card details" onsubmit={saveDetail} aria-label="Role details" novalidate>
        <div class="field">
          <label for="d-name">Name</label>
          <input id="d-name" type="text" bind:value={detail.name} disabled={role.is_system} />
        </div>
        <div class="field">
          <label for="d-desc">Description</label>
          <input id="d-desc" type="text" bind:value={detail.description} />
        </div>
        <label class="check"><input type="checkbox" bind:checked={detail.app_access} disabled={detail.admin_access || role.is_system} /> May use the admin app</label>
        <label class="check"><input type="checkbox" bind:checked={detail.admin_access} disabled={role.is_system} /> Administrator</label>
        <div class="field">
          <label for="d-approve">May approve change sets</label>
          <select id="d-approve" bind:value={detail.approve_change_sets} disabled={role.is_system || detail.admin_access} data-testid="role-approve-level">
            {#each APPROVAL_LEVELS as level (level)}<option value={level}>{APPROVAL_HELP[level]}</option>{/each}
          </select>
          <p class="muted small">
            Reviewers decide the change sets that agents and people propose. Nobody approves their own, and permission changes always need an administrator.
          </p>
        </div>
        {#if detailError}<p class="banner err" role="alert">{detailError}</p>{/if}
        {#if detailSaved && !detailDirty}<p class="banner ok" role="status">Role saved.</p>{/if}
        <div class="actions">
          <button type="submit" class="primary" disabled={!detailDirty || detailBusy || !detail.name.trim()}>{detailBusy ? 'Saving…' : 'Save details'}</button>
        </div>
      </form>
    {/if}

    {#if isAdminRole}
      <p class="banner warn" role="status">
        Administrators are not restricted by permissions: they can read and write everything, including collections that
        have no permission rows. The matrix below has no effect for this role.
      </p>
    {/if}

    <h2 id="matrix-h">Permissions</h2>
    {#if live.schemaError && !live.schema}
      <p class="banner err" role="alert">The schema could not be loaded: {live.schemaError}</p>
    {:else if !live.schema}
      <p class="muted" role="status">Loading schema…</p>
    {:else if rows.length === 0}
      <p class="card muted">There are no collections to set permissions for.</p>
    {:else}
      <div class="table-wrap">
        <table class="data matrix" aria-labelledby="matrix-h" data-testid="permission-matrix">
          <thead>
            <tr>
              <th scope="col">Collection</th>
              {#each actions as action (action)}
                <th scope="col" class="cell-head">
                  <label class="allow">
                    <input
                      type="checkbox"
                      checked={columnState(action)}
                      disabled={isAdminRole}
                      onchange={(e) => toggleColumn(action, e.currentTarget.checked)}
                      aria-label={action === 'publish' ? 'Allow publish on all workflow collections' : `Allow ${action} on all collections`}
                    />
                    {ACTION_LABEL[action]}
                  </label>
                </th>
              {/each}
            </tr>
          </thead>
          <tbody>
            {#each rows as row (row.name)}
              <tr data-testid="matrix-row" data-collection={row.name}>
                <th scope="row">
                  <code>{row.name}</code>
                  {#if row.orphan}<span class="tag warn" title="Not in the schema any more">gone</span>{/if}
                </th>
                {#each actions as action (action)}
                  {@const perm = findPermission(draft, row.name, action)}
                  {@const key = permKey(row.name, action)}
                  {#if action === 'publish' && !workflowNames.has(row.name)}
                    <td><span aria-label="Not applicable">—</span></td>
                  {:else}
                    <td class:active={selected !== null && selectedKey === key} data-cell={key}>
                      <label class="allow">
                        <input
                          type="checkbox"
                          checked={perm !== undefined}
                          disabled={isAdminRole}
                          onchange={(e) => toggleCell(row.name, action, e.currentTarget.checked)}
                          aria-label="Allow {action} on {row.name}"
                        />
                        <span class="visually-hidden">{ACTION_LABEL[action]}</span>
                      </label>
                      {#if perm}
                        <div class="tags">
                          {#each cellTags(perm) as t (t)}<span class="tag" class:warn={t === 'row filter' || t === 'validation'}>{t}</span>{/each}
                        </div>
                        <button
                          type="button"
                          class="small"
                          aria-pressed={selected !== null && selectedKey === key}
                          disabled={isAdminRole}
                          onclick={() => (selected = selectedKey === key ? null : { collection: row.name, action })}
                          aria-label="Configure {action} on {row.name}"
                        >
                          {selected !== null && selectedKey === key ? 'Close' : 'Configure'}
                        </button>
                      {:else}
                        <span class="muted denied">no access</span>
                      {/if}
                    </td>
                  {/if}
                {/each}
              </tr>
            {/each}
          </tbody>
        </table>
      </div>

      {#if selected && selectedPerm && editable(selectedPerm)}
        <div class="card editor-card">
          {#key selectedKey}
            <PermissionEditor
              value={selectedPerm}
              fieldNames={selectedFields}
              filterFieldDefs={filterFields(selectedCollection)}
              orphan={selectedCollection === undefined}
              onchange={onEdited}
              uid="pe"
            />
          {/key}
        </div>
      {/if}
    {/if}

    <div class="savebar" role="region" aria-label="Save permissions">
      <div class="summary" aria-live="polite" data-testid="diff-summary">
        {#if diff.isEmpty}
          <span class="muted">No unsaved changes.</span>
        {:else}
          <strong>Unsaved:</strong>
          {diff.added.length} added, {diff.changed.length} changed, {diff.removed.length} removed
        {/if}
      </div>
      <div class="actions">
        <button type="button" onclick={discard} disabled={diff.isEmpty || saving}>Discard changes</button>
        <button type="button" class="primary" onclick={save} disabled={diff.isEmpty || saving || invalidCells.length > 0} data-testid="save-permissions">
          {saving ? 'Saving…' : 'Save permissions'}
        </button>
      </div>
    </div>
    {#if invalidCells.length > 0}
      <p class="banner err" role="alert">Fix the errors in {invalidCells.join(', ')} before saving.</p>
    {/if}
    {#if saveError}<p class="banner err" role="alert">{saveError}</p>{/if}
    {#if justSaved && diff.isEmpty}<p class="banner ok" role="status" data-testid="permissions-saved">Permissions saved. They apply immediately.</p>{/if}

    {#if !diff.isEmpty}
      <details class="diff">
        <summary>Review changes</summary>
        <ul>
          {#each diff.added as p (permKey(p.collection, p.action))}<li><span class="tag ok">added</span> {describe(p)}</li>{/each}
          {#each diff.removed as p (permKey(p.collection, p.action))}<li><span class="tag danger">removed</span> {describe(p)}</li>{/each}
          {#each diff.changed as c (permKey(c.collection, c.action))}
            <li>
              <span class="tag warn">changed</span> {c.action} on {c.collection}
              <ul>
                {#each c.changes as ch (ch.what)}<li><strong>{ch.what}</strong>: <code>{showValue(ch.from)}</code> to <code>{showValue(ch.to)}</code></li>{/each}
              </ul>
            </li>
          {/each}
        </ul>
      </details>
    {/if}
  {/if}
</AdminOnly>

<style>
  .crumbs {
    font-size: var(--text-sm);
    margin-bottom: var(--space-2);
    color: var(--text-muted);
  }
  .details {
    display: grid;
    gap: var(--space-3);
    max-width: 36rem;
    margin-bottom: var(--space-4);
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
  .matrix th[scope='row'] {
    font-weight: 400;
    color: var(--text);
    font-size: var(--text-md);
  }
  .matrix td {
    vertical-align: top;
    min-width: 8.5rem;
  }
  .matrix td.active {
    background: var(--info-bg);
  }
  .allow {
    display: inline-flex;
    gap: var(--space-2);
    align-items: center;
    color: var(--text);
    font-size: var(--text-md);
  }
  .cell-head .allow {
    font-weight: 600;
    color: var(--text-muted);
    font-size: var(--text-sm);
  }
  .tags {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
    margin: var(--space-1) 0;
  }
  .denied {
    font-size: var(--text-sm);
    margin-left: var(--space-2);
  }
  .editor-card {
    margin-top: var(--space-4);
  }
  .savebar {
    position: sticky;
    bottom: 0;
    z-index: 4;
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: var(--space-3);
    flex-wrap: wrap;
    margin-top: var(--space-4);
    padding: var(--space-3) var(--space-4);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius-2);
    box-shadow: var(--shadow);
  }
  .diff {
    margin-top: var(--space-3);
    font-size: var(--text-sm);
  }
  .diff ul {
    margin: var(--space-2) 0 0;
    padding-left: var(--space-4);
    display: grid;
    gap: var(--space-1);
  }
</style>
