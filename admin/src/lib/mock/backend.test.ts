import { beforeEach, describe, expect, it } from 'vitest';
import { createClient, type OchnaClient } from '../api/client';
import { ApiError, ConfirmationRequiredError, RateLimitedError, SessionExpiredError } from '../api/errors';
import { TokenStore } from '../api/tokens';
import { MOCK_CREDENTIALS, expireAccessTokens, fakeBackendFetch, mockState, resetMockBackend, simulateRemoteChange } from './backend';

const mk = (): OchnaClient => createClient({ baseUrl: 'http://mock.test', fetch: fakeBackendFetch, tokens: new TokenStore(null) });
let anon: OchnaClient;
let admin: OchnaClient;
let editor: OchnaClient;

beforeEach(async () => {
  resetMockBackend({ latencyMs: 0 });
  anon = mk();
  admin = mk();
  editor = mk();
  await admin.login(MOCK_CREDENTIALS.admin.email, MOCK_CREDENTIALS.admin.password);
  await editor.login(MOCK_CREDENTIALS.editor.email, MOCK_CREDENTIALS.editor.password);
});

const code = async (p: Promise<unknown>) => {
  const e = await p.catch((x: unknown) => x);
  expect(e).toBeInstanceOf(ApiError);
  return `${(e as ApiError).status} ${(e as ApiError).code}`;
};

describe('schema endpoints', () => {
  const fields = [{ name: 'title', type: 'string' as const, unique: true }];

  it('require authentication and app access', async () => {
    expect(await code(anon.getSchema())).toBe('401 unauthenticated');
    const s = await editor.getSchema();
    expect(s.collections.map((c) => c.name)).toEqual(['articles', 'tags']);
    expect(await code(editor.createCollection({ name: 'x', fields }))).toBe('403 forbidden');
    await admin.createUser({ email: 'noapp@example.com', password: 'longenough' });
    const noApp = mk();
    await noApp.login('noapp@example.com', 'longenough');
    expect(await code(noApp.getSchema())).toBe('403 forbidden');
  });

  it('dry run returns a plan and leaves state untouched', async () => {
    const res = await admin.createCollection({ name: 'notes', fields }, { dryRun: true });
    expect(res.dryRun).toBe(true);
    expect(res.plan.map((p) => p.class)).toEqual(['instant', 'instant']);
    expect((await admin.getSchema()).collections.map((c) => c.name)).not.toContain('notes');
  });

  it('applies an instant plan and bumps the version', async () => {
    const res = await admin.createCollection({ name: 'notes', fields });
    expect(res.applied).toBe(true);
    expect(res.version).toBe(2);
    const s = await admin.getSchema();
    expect(s.collections.find((c) => c.name === 'notes')?.fields[0]).toMatchObject({ name: 'title', unique: true });
    expect((await admin.listItems('notes')).total).toBe(0);
  });

  it('requires confirm for rewrite/destructive plans', async () => {
    const err = await admin.createCollection({ name: 'demo_rewrite_x', fields }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ConfirmationRequiredError);
    expect((err as ConfirmationRequiredError).plan.some((p) => p.class === 'rewrite')).toBe(true);
    expect((await admin.getSchema()).version).toBe(1);
    const ok = await admin.createCollection({ name: 'demo_destructive_x', fields }, { confirm: true });
    expect(ok.plan.some((p) => p.class === 'destructive')).toBe(true);
  });

  it('previews, confirms and reverses a workflow on populated collections', async () => {
    await admin.createCollection({ name: 'notes', fields });
    await admin.createItem('notes', { title: 'Old' });
    const before = await admin.getSchema();
    const preview = await admin.setWorkflow('notes', 'draft_publish', { dryRun: true });
    expect(preview.plan.some((p) => p.class === 'rewrite')).toBe(true);
    expect(await admin.getSchema()).toEqual(before);
    await expect(admin.setWorkflow('notes', 'draft_publish')).rejects.toBeInstanceOf(ConfirmationRequiredError);
    await admin.setWorkflow('notes', 'draft_publish', { confirm: true });
    expect((await admin.listItems('notes')).data[0].status).toBe('published');
    const draft = await admin.createItem('notes', { title: 'New' });
    expect(draft.status).toBe('draft');
    await admin.setPermissions('public', [{
      collection: 'notes', action: 'read', fields: null, filter: null, presets: null, validation: null
    }]);
    expect((await anon.listItems('notes')).total).toBe(1);
    await expect(anon.getItem('notes', draft.id)).rejects.toMatchObject({ status: 404 });
    await expect(admin.deleteField('notes', 'status', { confirm: true })).rejects.toMatchObject({ status: 422 });
    const disable = await admin.setWorkflow('notes', 'none', { dryRun: true });
    expect(disable.plan.map((step) => step.class)).toEqual(Array(4).fill('destructive'));
    await expect(admin.setWorkflow('notes', 'none')).rejects.toBeInstanceOf(ConfirmationRequiredError);
    await admin.setWorkflow('notes', 'none', { confirm: true });
    expect((await admin.listItems('notes')).data[0]).not.toHaveProperty('status');
  });

  it('validates names and rejects duplicates', async () => {
    expect(await code(admin.createCollection({ name: 'Bad', fields }))).toBe('422 validation_error');
    expect(await code(admin.createCollection({ name: 'articles', fields }))).toBe('409 conflict');
  });

  it('deleting a collection needs confirmation', async () => {
    expect(await admin.deleteCollection('tags').catch((e: unknown) => e)).toBeInstanceOf(ConfirmationRequiredError);
    const res = await admin.deleteCollection('tags', { confirm: true });
    expect(res.plan[0].class).toBe('destructive');
    expect((await admin.getSchema()).collections.map((c) => c.name)).toEqual(['articles']);
  });

  it('adds fields: nullable instantly, NOT NULL without default is a rewrite', async () => {
    const instant = await admin.addField('articles', { name: 'sub', type: 'string', nullable: true });
    expect(instant.plan[0].class).toBe('instant');
    const err = await admin.addField('articles', { name: 'must', type: 'integer', nullable: false }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ConfirmationRequiredError);
    expect(await code(admin.addField('articles', { name: 'must', type: 'integer', nullable: false }, { confirm: true }))).toBe('409 migration_failed');
  });

  it('patches and drops fields', async () => {
    const r = await admin.updateField('tags', 'color', { name: 'colour' });
    expect(r.plan[0].op).toBe('rename_column');
    const items = await admin.listItems('tags', { fields: ['colour'] });
    expect(items.data[0]).toHaveProperty('colour');
    const noop = await admin.updateField('tags', 'colour', {});
    expect(noop.applied).toBe(false);
    expect(await admin.deleteField('tags', 'colour').catch((e: unknown) => e)).toBeInstanceOf(ConfirmationRequiredError);
    await admin.deleteField('tags', 'colour', { confirm: true });
    expect((await admin.getSchema()).collections.find((c) => c.name === 'tags')?.fields.map((f) => f.name)).toEqual(['name']);
  });

  it('simulateRemoteChange bumps the version', async () => {
    simulateRemoteChange();
    expect((await admin.getSchema()).version).toBe(2);
  });
});

describe('authentication', () => {
  it('login returns the current user', async () => {
    const c = mk();
    const user = await c.login(MOCK_CREDENTIALS.admin.email, MOCK_CREDENTIALS.admin.password);
    expect(user).toMatchObject({ email: 'admin@example.com', admin: true, app_access: true, role: { name: 'Administrator' } });
  });

  it('wrong password and unknown user are indistinguishable', async () => {
    expect(await code(mk().login('admin@example.com', 'nope'))).toBe('401 invalid_credentials');
    expect(await code(mk().login('nobody@example.com', 'nope'))).toBe('401 invalid_credentials');
  });

  it('throttles repeated failures with 429 and Retry-After', async () => {
    resetMockBackend({ latencyMs: 0, maxLoginFailures: 3, lockoutMs: 10_000 });
    const c = mk();
    for (let i = 0; i < 3; i++) await c.login('admin@example.com', 'bad').catch(() => undefined);
    const e = (await c.login('admin@example.com', MOCK_CREDENTIALS.admin.password).catch((x: unknown) => x)) as RateLimitedError;
    expect(e).toBeInstanceOf(RateLimitedError);
    expect(e.retryAfter).toBeGreaterThan(0);
    expect(e.retryAfter).toBeLessThanOrEqual(10);
  });

  it('refreshes transparently after the access token expires', async () => {
    expireAccessTokens();
    const user = await admin.me();
    expect(user.email).toBe('admin@example.com');
    expect(admin.tokens.access).not.toBeNull();
  });

  it('refresh tokens are single use: reusing one revokes the session', async () => {
    const old = admin.tokens.refresh as string;
    expireAccessTokens();
    await admin.me(); // rotates the refresh token
    const thief = createClient({
      baseUrl: 'http://mock.test',
      fetch: fakeBackendFetch,
      tokens: new TokenStore({ getItem: () => old, setItem: () => undefined, removeItem: () => undefined })
    });
    expect(await thief.restore()).toBeNull();
    // the honest session is gone too
    expireAccessTokens();
    await expect(admin.me()).rejects.toBeInstanceOf(SessionExpiredError);
  });

  it('logout revokes the session', async () => {
    const refresh = admin.tokens.refresh as string;
    await admin.logout();
    const again = createClient({
      baseUrl: 'http://mock.test',
      fetch: fakeBackendFetch,
      tokens: new TokenStore({ getItem: () => refresh, setItem: () => undefined, removeItem: () => undefined })
    });
    expect(await again.restore()).toBeNull();
  });

  it('suspending a user ends their sessions on refresh', async () => {
    const users = await admin.listUsers();
    const ed = users.find((u) => u.email === 'editor@example.com')!;
    await admin.updateUser(ed.id, { status: 'suspended' });
    expireAccessTokens();
    await expect(editor.me()).rejects.toBeInstanceOf(SessionExpiredError);
    expect(await code(mk().login('editor@example.com', MOCK_CREDENTIALS.editor.password))).toBe('401 invalid_credentials');
  });

  it('a bad bearer header is 401, never anonymous', async () => {
    const res = await fakeBackendFetch('http://mock.test/items/articles', { headers: { Authorization: 'Bearer garbage' } });
    expect(res.status).toBe(401);
    expect((await res.json()).error.code).toBe('token_invalid');
  });
});

describe('items and permissions', () => {
  it('admin lists, sorts, pages and counts', async () => {
    const r = await admin.listItems('articles', { sort: ['-views', 'title'], limit: 5, offset: 5, fields: ['id', 'title', 'views'] });
    expect(r.total).toBe(57);
    expect(r.data).toHaveLength(5);
    expect(Object.keys(r.data[0]).sort()).toEqual(['id', 'title', 'views']);
    const views = r.data.map((x) => x.views as number);
    expect([...views].sort((a, b) => b - a)).toEqual(views);
  });

  it('filters with the full language', async () => {
    const count = async (filter: Record<string, unknown>) => (await admin.listItems('articles', { filter, limit: 0 })).total;
    expect(await count({ featured: { _eq: true } })).toBe(5);
    expect(await count({ published_at: { _null: true } })).toBe(14);
    expect(await count({ _not: { published_at: { _null: true } } })).toBe(43);
    expect(await count({ _or: [{ featured: true }, { views: { _gte: 900 } }] })).toBeGreaterThan(5);
    expect(await count({ title: { _istarts_with: 'RUST' } })).toBeGreaterThan(0);
    expect(await count({ title: { _starts_with: 'RUST' } })).toBe(0);
    expect(await count({ views: { _between: [0, 99] } })).toBeGreaterThan(0);
    expect(await count({ body: { _empty: true } })).toBe(19);
    expect(await count({ meta: { _contains: { tags: ['rust'] } } })).toBeGreaterThan(0);
    expect(await count({ _and: [{ views: { _in: [37, 74] } }, { title: { _contains: 'notes' } }] })).toBe(2);
  });

  it('rejects bad filters with the contract codes', async () => {
    expect(await code(admin.listItems('articles', { filter: { views: { _regex: 'x' } } }))).toBe('400 invalid_operator');
    expect(await code(admin.listItems('articles', { filter: { views: { _contains: 'x' } } }))).toBe('400 invalid_operator');
    expect(await code(admin.listItems('articles', { filter: { nope: { _eq: 1 } } }))).toBe('422 unknown_field');
    expect(await code(admin.listItems('articles', { filter: { views: { _between: [1] } } }))).toBe('400 invalid_filter');
    let deep: Record<string, unknown> = { views: 1 };
    for (let i = 0; i < 16; i++) deep = { _not: deep };
    expect(await code(admin.listItems('articles', { filter: deep }))).toBe('400 filter_too_deep');
    expect(await code(admin.listItems('articles', { limit: 5000 }))).toBe('400 limit_exceeded');
  });

  it('unknown query parameters and collections', async () => {
    const res = await fakeBackendFetch('http://mock.test/items/articles?bogus=1', { headers: { Authorization: `Bearer ${admin.tokens.access}` } });
    expect(res.status).toBe(400);
    expect(await code(admin.listItems('ghosts'))).toBe('404 unknown_collection');
  });

  it('anonymous callers get the Public role: published rows, allowed fields only', async () => {
    const r = await anon.listItems('articles', { limit: 1000 });
    expect(r.total).toBe(43);
    expect(Object.keys(r.data[0]).sort()).toEqual(['body', 'created_at', 'id', 'published_at', 'slug', 'title', 'updated_at']);
    expect(await code(anon.listItems('articles', { fields: ['views'] }))).toBe('403 field_not_allowed');
    expect(await code(anon.listItems('articles', { filter: { views: { _gt: 1 } } }))).toBe('403 field_not_allowed');
    expect(await code(anon.listItems('tags'))).toBe('401 unauthenticated');
    expect(await code(anon.createItem('articles', { title: 'x' }))).toBe('401 unauthenticated');
  });

  it('editors: row scope on update, presets on create, no delete', async () => {
    const mine = await editor.listItems('articles', { filter: { owner: { _eq: '$CURRENT_USER' } }, limit: 1 });
    const theirs = await editor.listItems('articles', { filter: { owner: { _neq: '$CURRENT_USER' } }, limit: 1 });
    const mineId = mine.data[0].id;
    const theirId = theirs.data[0].id;
    await expect(editor.updateItem('articles', mineId, { title: 'Edited' })).resolves.toMatchObject({ title: 'Edited' });
    expect(await code(editor.updateItem('articles', theirId, { title: 'Nope' }))).toBe('404 not_found');
    expect(await code(editor.updateItem('articles', mineId, { slug: 'new-slug' }))).toBe('403 field_not_allowed');
    expect(await code(editor.deleteItem('articles', mineId))).toBe('403 forbidden');

    const created = await editor.createItem('articles', { title: 'New', slug: 'brand-new' });
    const users = await admin.listUsers();
    expect(created.owner).toBe(users.find((u) => u.email === 'editor@example.com')!.id); // forced by the preset
    expect(await code(editor.createItem('articles', { title: 'x', slug: 'y', owner: users[0].id }))).toBe('403 field_not_allowed');
  });

  it('maps write errors to fields', async () => {
    expect(await code(admin.createItem('articles', { slug: 's' }))).toBe('422 missing_field');
    expect(await code(admin.createItem('articles', { title: 't', slug: 's', bogus: 1 }))).toBe('422 unknown_field');
    expect(await code(admin.createItem('articles', { id: 'x', title: 't', slug: 's' }))).toBe('400 invalid_value');
    const e = (await admin.createItem('articles', { title: 't', slug: 's2', views: 'abc' }).catch((x: unknown) => x)) as ApiError;
    expect(e.code).toBe('invalid_value');
    expect(e.details).toEqual({ field: 'views' });
    const dup = (await admin.createItem('articles', { title: 't', slug: 'postgres-notes-1' }).catch((x: unknown) => x)) as ApiError;
    expect(dup.status).toBe(409);
    expect(dup.details).toEqual({ constraint: 'c_articles_slug_key' });
  });

  it('applies defaults and returns system columns', async () => {
    const item = await admin.createItem('articles', { title: 'D', slug: 'defaults' });
    expect(item).toMatchObject({ views: 0, featured: false, body: null });
    expect(item.id).toMatch(/^[0-9a-f-]{36}$/);
    const fetched = await admin.getItem('articles', item.id);
    expect(fetched.title).toBe('D');
  });

  it('bulk create is all or nothing', async () => {
    const before = (await admin.listItems('tags', { limit: 0 })).total;
    const res = await fetchJson('POST', '/items/tags', [{ name: 'a1' }, { name: 'news' }], admin);
    expect(res.status).toBe(409);
    expect((await admin.listItems('tags', { limit: 0 })).total).toBe(before);
    const ok = await fetchJson('POST', '/items/tags', [{ name: 'a1' }, { name: 'a2' }], admin);
    expect(ok.status).toBe(201);
    expect((await ok.json()).data).toHaveLength(2);
  });

  it('bulk delete by keys', async () => {
    const tags = await admin.listItems('tags');
    await admin.deleteItems('tags', tags.data.slice(0, 2).map((t) => t.id));
    expect((await admin.listItems('tags', { limit: 0 })).total).toBe(3);
  });

  it('bulk update by filter refuses an empty filter', async () => {
    const res = await fetchJson('PATCH', '/items/tags', { filter: {}, data: { color: 'x' } }, admin);
    expect(res.status).toBe(400);
    expect((await res.json()).error.code).toBe('invalid_operation');
  });

  it('validation rules reject writes', async () => {
    const roles = await admin.listRoles();
    const editorRole = roles.find((r) => r.name === 'Editor')!;
    const perms = await admin.getPermissions(editorRole.id);
    await admin.setPermissions(
      editorRole.id,
      perms.map((p) => (p.action === 'create' ? { ...p, validation: { views: { _lt: 10 } } } : p))
    );
    expect(await code(editor.createItem('articles', { title: 't', slug: 'v1', views: 50 }))).toBe('400 validation_failed');
    await expect(editor.createItem('articles', { title: 't', slug: 'v2', views: 5 })).resolves.toBeTruthy();
  });

  it('a role without read permission reads back only system columns after create', async () => {
    const roles = await admin.listRoles();
    const editorRole = roles.find((r) => r.name === 'Editor')!;
    const perms = await admin.getPermissions(editorRole.id);
    await admin.setPermissions(editorRole.id, perms.filter((p) => !(p.collection === 'articles' && p.action === 'read')));
    const created = await editor.createItem('articles', { title: 't', slug: 'sys' });
    expect(Object.keys(created).sort()).toEqual(['created_at', 'id', 'updated_at']);
  });

  it('API tokens authenticate as their user', async () => {
    const t = await admin.createToken({ name: 'ci' });
    expect(t.token).toMatch(/^ochna_pat_/);
    const res = await fakeBackendFetch('http://mock.test/users/me', { headers: { Authorization: `Bearer ${t.token}` } });
    expect((await res.json()).data.email).toBe('admin@example.com');
    await admin.revokeToken(t.id);
    const after = await fakeBackendFetch('http://mock.test/users/me', { headers: { Authorization: `Bearer ${t.token}` } });
    expect(after.status).toBe(401);
  });
});

describe('administration', () => {
  it('is admin only', async () => {
    expect(await code(editor.listRoles())).toBe('403 forbidden');
    expect(await code(anon.listUsers())).toBe('401 unauthenticated');
    expect(await code(editor.listTokens())).toBe('403 forbidden');
  });

  it('roles: create, conflict, patch, delete, public pseudo role', async () => {
    const role = await admin.createRole({ name: 'Proofreader', description: 'x' });
    expect(role).toMatchObject({ name: 'Proofreader', admin_access: false, app_access: false, is_system: false, approve_change_sets: 'none' });
    expect(await code(admin.createRole({ name: 'proofreader' }))).toBe('409 role_exists');
    expect((await admin.updateRole(role.id, { app_access: true })).app_access).toBe(true);
    expect((await admin.getRole('public')).id).toBe('public');
    expect(await code(admin.updateRole('public', { name: 'x' }))).toBe('400 invalid_operation');
    expect((await admin.listRoles()).map((r) => r.name)).toEqual(['Administrator', 'Editor', 'Proofreader', 'Reviewer']);
    await admin.deleteRole(role.id);
    expect(await code(admin.deleteRole(mockState().roles[0].id))).toBe('409 role_in_use'); // built-in
    expect(await code(admin.deleteRole(mockState().roles[1].id))).toBe('409 role_in_use'); // has users
  });

  it('permissions: get/put round trip, duplicates and bad filters', async () => {
    const pub = await admin.getPermissions('public');
    expect(pub).toHaveLength(1);
    expect(await admin.setPermissions('public', pub)).toEqual(pub);
    expect(await code(admin.setPermissions('public', [...pub, ...pub]))).toBe('409 duplicate_permission');
    expect(await code(admin.setPermissions('public', [{ ...pub[0], filter: { x: { _nope: 1 } } }]))).toBe('422 validation_error');
    expect(await code(admin.setPermissions('public', [{ ...pub[0], action: 'burn' as never }]))).toBe('422 validation_error');
    await admin.setPermissions('public', []);
    expect(await code(anon.listItems('articles'))).toBe('401 unauthenticated');
  });

  it('permission changes apply immediately', async () => {
    await admin.setPermissions('public', [{ collection: 'tags', action: 'read', fields: ['name'], filter: null, validation: null, presets: null }]);
    const r = await anon.listItems('tags');
    expect(Object.keys(r.data[0]).sort()).toEqual(['created_at', 'id', 'name', 'updated_at']);
  });

  it('users: invited without password, conflicts, weak passwords, role change, suspend', async () => {
    const roles = await admin.listRoles();
    const invited = await admin.createUser({ email: 'new@example.com', role_id: roles[1].id });
    expect(invited.status).toBe('invited');
    expect(invited).not.toHaveProperty('password');
    expect(await code(mk().login('new@example.com', 'whatever1'))).toBe('401 invalid_credentials');
    expect(await code(admin.createUser({ email: 'NEW@example.com' }))).toBe('409 user_exists');
    expect(await code(admin.createUser({ email: 'x@example.com', password: 'short' }))).toBe('422 weak_password');
    const changed = await admin.updateUser(invited.id, { role_id: roles[0].id, status: 'suspended' });
    expect(changed).toMatchObject({ role_id: roles[0].id, status: 'suspended' });
    const list = await admin.listUsers({ limit: 2 });
    expect(list.map((u) => u.email)).toEqual(['admin@example.com', 'editor@example.com']);
  });

  it('tokens: secret only on create, revoked ones stay listed', async () => {
    const t = await admin.createToken({ name: 'ci', expires_at: new Date(Date.now() + 86_400_000).toISOString() });
    const list = await admin.listTokens();
    expect(list).toHaveLength(1);
    expect(list[0]).not.toHaveProperty('token');
    expect(list[0].prefix).toBe(t.token.slice('ochna_pat_'.length, 'ochna_pat_'.length + 8));
    await admin.revokeToken(t.id);
    await admin.revokeToken(t.id); // idempotent
    expect((await admin.listTokens())[0].revoked_at).not.toBeNull();
    expect(await code(admin.createToken({ name: 'x', expires_at: '2001-01-01T00:00:00Z' }))).toBe('422 validation_error');
  });
});

describe('agents', () => {
  it('are admin only', async () => {
    expect(await code(editor.listAgents())).toBe('403 forbidden');
    expect(await code(anon.listAgents())).toBe('401 unauthenticated');
  });

  it('crud, pause/resume, tokens that act for the owner and stop when revoked or paused', async () => {
    const roles = await admin.listRoles();
    const editorRole = roles.find((r) => r.name === 'Editor')!;
    const owner = (await admin.listUsers()).find((u) => u.email === 'editor@example.com')!;
    const a = await admin.createAgent({ name: 'Writer', owner_user_id: owner.id, cap_role_id: editorRole.id });
    expect(a).toMatchObject({ name: 'Writer', status: 'active', autonomy_level: 'draft', cap_role_id: editorRole.id });
    expect(await code(admin.createAgent({ name: 'x', autonomy_level: 'god' as never }))).toBe('422 validation_error');
    expect(await code(admin.createAgent({ name: 'x', cap_role_id: 'nope' }))).toBe('404 not_found');
    const u = await admin.updateAgent(a.id, { autonomy_level: 'edit', cap_role_id: null, max_runs_per_day: 3 });
    expect(u).toMatchObject({ autonomy_level: 'edit', cap_role_id: null, max_runs_per_day: 3 });
    expect((await admin.listAgents()).map((x) => x.name)).toEqual(['Writer']);

    const t = await admin.createAgentToken(a.id, { name: 'run' });
    expect(t.token).toMatch(/^ochna_agt_/);
    expect(Date.parse(t.expires_at!) - Date.now()).toBeGreaterThan(23 * 3_600_000);
    const listed = await admin.listAgentTokens(a.id);
    expect(listed).toHaveLength(1);
    expect(listed[0]).not.toHaveProperty('token');
    const me = () => fakeBackendFetch('http://mock.test/users/me', { headers: { Authorization: `Bearer ${t.token}` } });
    expect((await (await me()).json()).data.email).toBe('editor@example.com');

    expect((await admin.pauseAgent(a.id)).status).toBe('paused');
    expect((await me()).status).toBe(403);
    expect((await admin.resumeAgent(a.id)).status).toBe('active');
    expect((await me()).status).toBe(200);

    await admin.revokeAgentToken(a.id, t.id);
    await admin.revokeAgentToken(a.id, t.id); // idempotent
    expect((await me()).status).toBe(401);
    expect(await code(admin.createAgentToken(a.id, { name: 'x', expires_at: '2001-01-01T00:00:00Z' }))).toBe('422 invalid_input');

    await admin.deleteAgent(a.id);
    expect(await code(admin.listAgentTokens(a.id))).toBe('404 not_found');
  });

  it('an admin-owned agent is admin only with an admin cap role', async () => {
    const roles = await admin.listRoles();
    const adminRole = roles.find((r) => r.admin_access)!;
    const plain = await admin.createAgent({ name: 'plain' });
    const root = await admin.createAgent({ name: 'root', cap_role_id: adminRole.id });
    const roleList = async (agentId: string) => {
      const t = await admin.createAgentToken(agentId, { name: 'x' });
      return (await fakeBackendFetch('http://mock.test/roles', { headers: { Authorization: `Bearer ${t.token}` } })).status;
    };
    expect(await roleList(plain.id)).toBe(403);
    expect(await roleList(root.id)).toBe(200);
  });
});

async function fetchJson(method: string, path: string, body: unknown, c: OchnaClient): Promise<Response> {
  return fakeBackendFetch(`http://mock.test${path}`, {
    method,
    headers: { Authorization: `Bearer ${c.tokens.access}`, 'Content-Type': 'application/json' },
    body: JSON.stringify(body)
  });
}
