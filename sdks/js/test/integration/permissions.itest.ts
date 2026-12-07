// Permission enforcement as seen through the SDK: row scope, field allow-lists, presets,
// validation, the Public role, API tokens and GET /schema authorisation.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { OchnaError, createClient, type OchnaClient } from '../../src/index.js';
import { NOTE, enabled, uid, url } from './env.js';
import { adminClient, createApiToken, createUser, type TestUser } from './fixtures.js';

let admin: OchnaClient;

async function failure(p: Promise<unknown>): Promise<OchnaError> {
  try {
    await p;
  } catch (e) {
    expect(e).toBeInstanceOf(OchnaError);
    return e as OchnaError;
  }
  throw new Error('expected the promise to reject');
}

async function expectError(p: Promise<unknown>, status: number, code: string): Promise<OchnaError> {
  const e = await failure(p);
  expect({ status: e.status, code: e.code }).toEqual({ status, code });
  return e;
}

const ownerRole = (extra: Record<string, unknown> = {}) => ({
  permissions: [
    {
      collection: NOTE,
      action: 'read' as const,
      fields: ['title', 'status', 'owner', 'batch'],
      filter: { owner: { _eq: '$CURRENT_USER' } }
    },
    {
      collection: NOTE,
      action: 'create' as const,
      fields: ['title', 'status', 'batch'],
      validation: { status: { _in: ['draft', 'review'] } },
      presets: { owner: '$CURRENT_USER' },
      ...extra
    },
    {
      collection: NOTE,
      action: 'update' as const,
      fields: ['title', 'status'],
      filter: { owner: { _eq: '$CURRENT_USER' } },
      validation: { status: { _in: ['draft', 'review'] } }
    },
    { collection: NOTE, action: 'delete' as const, filter: { owner: { _eq: '$CURRENT_USER' } } }
  ]
});

describe.skipIf(!enabled)('permissions against the real server', () => {
  let alice: TestUser;
  let bob: TestUser;
  const batch = uid();

  beforeAll(async () => {
    admin = await adminClient();
    alice = await createUser(admin, { role: ownerRole() });
    bob = await createUser(admin, { role: ownerRole() });
  });

  it('presets force the owner on create; read, update and delete are scoped to the caller rows', async () => {
    const mine = await alice.client.items(NOTE).create({ title: 'alice note', batch, owner: bob.id }).catch((e: unknown) => e);
    // `owner` is outside alice's write allow-list, so sending it is rejected rather than silently dropped
    expect((mine as OchnaError).code).toBe('field_not_allowed');

    const a = await alice.client.items(NOTE).create({ title: 'alice note', batch });
    expect(a).toMatchObject({ title: 'alice note', owner: alice.id, status: 'draft' });
    const b = await bob.client.items(NOTE).create({ title: 'bob note', batch });
    expect(b.owner).toBe(bob.id);

    // reads only see own rows (others behave as if they did not exist)
    expect((await alice.client.items(NOTE).list({ filter: { batch } })).map((r) => r.title)).toEqual(['alice note']);
    expect(await alice.client.items(NOTE).page({ filter: { batch } })).toMatchObject({ meta: { total_count: 1 } });
    expect(await alice.client.items(NOTE).count({ batch })).toBe(1);
    await expectError(alice.client.items(NOTE).get(b.id), 404, 'not_found');
    await expectError(alice.client.items(NOTE).update(b.id, { title: 'hijack' }), 404, 'not_found');
    await expectError(alice.client.items(NOTE).delete(b.id), 404, 'not_found');
    expect(await alice.client.items(NOTE).updateMany({ keys: [a.id, b.id] }, { status: 'review' })).toMatchObject([{ id: a.id, status: 'review' }]);
    await alice.client.items(NOTE).deleteMany({ keys: [b.id] }); // silently skipped
    expect(await admin.items(NOTE).get(b.id)).toMatchObject({ title: 'bob note', status: 'draft' });

    // the admin sees everything, including fields outside the allow-list
    expect((await admin.items(NOTE).get(a.id)).owner).toBe(alice.id);
    await alice.client.items(NOTE).delete(a.id);
    await bob.client.items(NOTE).delete(b.id);
  });

  it('403 field_not_allowed for fields outside the role allow-list (read, filter, sort, write)', async () => {
    const note = await alice.client.items(NOTE).create({ title: 'n', batch });
    const items = alice.client.items(NOTE);
    for (const attempt of [
      () => items.list({ fields: ['secret'] }),
      () => items.list({ filter: { secret: 'x' } }),
      () => items.list({ sort: ['secret'] }),
      () => items.get(note.id, { fields: ['secret'] }),
      () => items.create({ title: 'x', secret: 'x' }),
      () => items.update(note.id, { secret: 'x' }),
      () => items.updateMany({ keys: [note.id] }, { secret: 'x' })
    ]) {
      const e = await expectError(attempt(), 403, 'field_not_allowed');
      expect(e.details).toEqual({ field: 'secret' });
    }
    // without `fields`, only the readable columns come back
    expect(Object.keys(await alice.client.items(NOTE).get(note.id)).sort()).toEqual(['batch', 'created_at', 'id', 'owner', 'status', 'title', 'updated_at']);
    await alice.client.items(NOTE).delete(note.id);
  });

  it('400 validation_failed (details.rows) rolls the whole create or update back', async () => {
    const e = await expectError(alice.client.items(NOTE).create({ title: 'v', status: 'published', batch }), 400, 'validation_failed');
    expect(e.details).toMatchObject({ rows: 1 });
    const many = await expectError(
      alice.client.items(NOTE).createMany([
        { title: 'ok', batch },
        { title: 'bad1', status: 'published', batch },
        { title: 'bad2', status: 'archived', batch }
      ]),
      400,
      'validation_failed'
    );
    expect(many.details).toMatchObject({ rows: 2 });
    expect(await admin.items(NOTE).count({ batch, title: 'ok' })).toBe(0);

    const note = await alice.client.items(NOTE).create({ title: 'v', batch });
    const other = await alice.client.items(NOTE).create({ title: 'w', batch });
    await expectError(alice.client.items(NOTE).update(note.id, { status: 'published' }), 400, 'validation_failed');
    await expectError(
      alice.client.items(NOTE).updateMany({ keys: [note.id, other.id] }, { status: 'published' }),
      400,
      'validation_failed'
    );
    expect(await admin.items(NOTE).count({ batch, status: 'published' })).toBe(0);
    await alice.client.items(NOTE).deleteMany({ keys: [note.id, other.id] });
  });

  it('403 forbidden when a write would leave the caller row scope (no preset forcing the owner)', async () => {
    const free = await createUser(admin, {
      role: {
        permissions: [
          { collection: NOTE, action: 'create', fields: ['title', 'owner', 'batch'], filter: { owner: { _eq: '$CURRENT_USER' } } },
          { collection: NOTE, action: 'read', filter: { owner: { _eq: '$CURRENT_USER' } } },
          { collection: NOTE, action: 'update', fields: ['title', 'owner'], filter: { owner: { _eq: '$CURRENT_USER' } } }
        ]
      }
    });
    const stranger = crypto.randomUUID();
    await expectError(free.client.items(NOTE).create({ title: 'x', owner: stranger, batch }), 403, 'forbidden');
    const mine = await free.client.items(NOTE).create({ title: 'mine', owner: free.id, batch });
    await expectError(free.client.items(NOTE).update(mine.id, { owner: stranger }), 403, 'forbidden');
    expect((await admin.items(NOTE).get(mine.id)).owner).toBe(free.id);
    // no delete permission at all
    await expectError(free.client.items(NOTE).delete(mine.id), 403, 'forbidden');
    await admin.items(NOTE).delete(mine.id);
  });

  it('a role that can create but not read gets only the system columns back', async () => {
    const writer = await createUser(admin, {
      role: { permissions: [{ collection: NOTE, action: 'create', fields: ['title', 'batch'] }] }
    });
    const created = await writer.client.items(NOTE).create({ title: 'blind', batch });
    expect(Object.keys(created).sort()).toEqual(['created_at', 'id', 'updated_at']);
    await expectError(writer.client.items(NOTE).list(), 403, 'forbidden');
    await admin.items(NOTE).delete(created.id);
  });

  it('API tokens act with the current role of their user (role changes apply at once)', async () => {
    const reader = await createUser(admin, {
      role: { permissions: [{ collection: NOTE, action: 'read', fields: ['title', 'batch'] }] }
    });
    const { token, id } = await createApiToken(admin, reader.id);
    const viaToken = createClient({ url: url(), token });
    await viaToken.items(NOTE).list({ limit: 1 });
    await expectError(viaToken.items(NOTE).create({ title: 'no' }), 403, 'forbidden');

    const bare = await admin.request<{ data: { id: string } }>('POST', '/roles', { body: { name: `e2e-bare-${uid()}` } });
    await admin.request('PATCH', `/users/${reader.id}`, { body: { role_id: bare.data.id } });
    await expectError(viaToken.items(NOTE).list({ limit: 1 }), 403, 'forbidden');

    // suspension ends the token's usefulness too
    await admin.request('PATCH', `/users/${reader.id}`, { body: { status: 'suspended' } });
    const e = await failure(viaToken.items(NOTE).list({ limit: 1 }));
    expect(e.status).toBe(401);
    await admin.request('DELETE', `/tokens/${id}`);
  });

  it('GET /schema needs app_access: allowed with it (JWT or API token), 403 without, 401 anonymous', async () => {
    const withApp = await createUser(admin, { role: { app_access: true } });
    const schema = await withApp.client.schema.get();
    expect(schema.collections.map((c) => c.name)).toEqual(expect.arrayContaining([NOTE]));
    const { token } = await createApiToken(admin, withApp.id);
    expect((await createClient({ url: url(), token }).schema.get()).version).toBe(schema.version);
    // but only an administrator may change it
    await expectError(withApp.client.request('POST', '/schema/collections', { body: { name: 'e2e_nope' } }), 403, 'forbidden');

    const without = await createUser(admin);
    await expectError(without.client.schema.get(), 403, 'forbidden');
    const bareUser = await createUser(admin, { role: null });
    await expectError(bareUser.client.schema.get(), 403, 'forbidden');
    await expectError(createClient({ url: url() }).schema.get(), 401, 'unauthenticated');
  });
});

describe.skipIf(!enabled)('the Public role against the real server', () => {
  const open = `e2e_pub_open_${uid()}`;
  const withVar = `e2e_pub_var_${uid()}`;

  beforeAll(async () => {
    admin = await adminClient();
    for (const name of [open, withVar]) {
      await admin.request('POST', '/schema/collections', {
        body: { name, fields: [{ name: 'title', type: 'string' }, { name: 'owner', type: 'string' }] }
      });
    }
    await admin.items(open).createMany([{ title: 'one' }, { title: 'two' }]);
    await admin.request('PUT', '/roles/public/permissions', {
      body: [
        { collection: open, action: 'read', fields: ['title'], filter: null, validation: null, presets: null },
        { collection: withVar, action: 'read', fields: null, filter: { owner: { _eq: '$CURRENT_ROLE' } }, validation: null, presets: null }
      ]
    });
  });

  afterAll(async () => {
    await admin.request('PUT', '/roles/public/permissions', { body: [] });
    for (const name of [open, withVar]) {
      await admin.request('DELETE', `/schema/collections/${name}`, { query: { confirm: 'true' } });
    }
  });

  it('anonymous clients read what the Public role allows, nothing more', async () => {
    const anon = createClient({ url: url() });
    const rows = await anon.items(open).list({ sort: ['title'] });
    expect(rows.map((r) => r.title)).toEqual(['one', 'two']);
    expect(await anon.items(open).count()).toBe(2);
    await expectError(anon.items(open).list({ fields: ['owner'] }), 403, 'field_not_allowed');
    await expectError(anon.items(open).create({ title: 'x' }), 401, 'unauthenticated');
    // an anonymous caller has no identity at all: 401, not the 403 a role-less user gets
    await expectError(anon.items(withVar).list(), 401, 'unauthenticated');
    await expectError(anon.items(NOTE).list(), 401, 'unauthenticated');
  });

  it('a user without a role gets the Public permissions; $CURRENT_ROLE is unresolved for them', async () => {
    const bare = await createUser(admin, { role: null });
    expect(await bare.client.items(open).count()).toBe(2);
    await expectError(bare.client.items(withVar).list(), 403, 'unresolved_variable');
    await expectError(bare.client.items(open).create({ title: 'x' }), 403, 'forbidden');
  });

  it('GET /roles/public returns the pseudo role and the permissions can be read back', async () => {
    const role = await admin.request<{ data: { id: string } }>('GET', '/roles/public');
    expect(role.data.id).toBe('public');
    const perms = await admin.request<{ data: { collection: string }[] }>('GET', '/roles/public/permissions');
    expect(perms.data.map((p) => p.collection).sort()).toEqual([open, withVar].sort());
  });
});
