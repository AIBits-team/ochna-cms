// Every error code the server documents (docs/api-phase1.md, Errors), observed through the SDK:
// status, `code`, `details`, and that the message never leaks internals.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { OchnaError, createClient, type FetchLike, type OchnaClient } from '../../src/index.js';
import { ARTICLE, NOTE, enabled, uid, url } from './env.js';
import { PASSWORD, adminClient, createUser } from './fixtures.js';

let admin: OchnaClient;
let plain: OchnaClient; // a user with a role that has no permissions and no app access

async function failure(p: Promise<unknown>): Promise<OchnaError> {
  try {
    await p;
  } catch (e) {
    expect(e).toBeInstanceOf(OchnaError);
    return e as OchnaError;
  }
  throw new Error('expected the promise to reject');
}

/** Assert `[status, code]` and return the error for further checks. */
async function expectError(p: Promise<unknown>, status: number, code: string): Promise<OchnaError> {
  const e = await failure(p);
  expect({ status: e.status, code: e.code }).toEqual({ status, code });
  expect(typeof e.message).toBe('string');
  expect(e.message.length).toBeGreaterThan(0);
  return e;
}

/** A client whose requests are rewritten on the wire (to send what the typed API would not). */
async function tampered(rewrite: (init: RequestInit) => RequestInit): Promise<OchnaClient> {
  const tokens = await admin.auth.getTokens();
  const wireFetch: FetchLike = (input, init) => fetch(input, rewrite(init ?? {}));
  return createClient({ url: url(), token: tokens!.accessToken, fetch: wireFetch });
}

const list = (client: OchnaClient, query: Record<string, string | number>) =>
  client.request('GET', `/items/${ARTICLE}`, { query });

describe.skipIf(!enabled)('error mapping against the real server', () => {
  const tempCollections: string[] = [];

  beforeAll(async () => {
    admin = await adminClient();
    plain = (await createUser(admin)).client;
  });

  afterAll(async () => {
    for (const name of tempCollections) {
      await admin.request('DELETE', `/schema/collections/${name}`, { query: { confirm: 'true' } }).catch(() => undefined);
    }
  });

  it('400 invalid_request: unknown query parameter, unknown meta value, bad JSON, wrong content type', async () => {
    await expectError(list(admin, { bogus: '1' }), 400, 'invalid_request');
    await expectError(list(admin, { meta: 'everything' }), 400, 'invalid_request');
    await expectError(admin.request('GET', `/items/${ARTICLE}/${crypto.randomUUID()}`, { query: { limit: 1 } }), 400, 'invalid_request');
    await expectError(list(admin, { limit: 'many' }), 400, 'invalid_request');
    await expectError(list(admin, { sort: '-' }), 400, 'invalid_request');
    const badJson = await tampered((init) => ({ ...init, body: '{"title": ' }));
    await expectError(badJson.items(ARTICLE).create({ title: 'x' }), 400, 'invalid_request');
    const badType = await tampered((init) => ({ ...init, headers: { ...(init.headers as object), 'content-type': 'text/plain' } }));
    await expectError(badType.items(ARTICLE).create({ title: 'x' }), 400, 'invalid_request');
  });

  it('400 invalid_filter, invalid_operator, too_many_conditions, filter_too_deep', async () => {
    const filter = (f: unknown) => admin.items(ARTICLE).list({ filter: f as never });
    await expectError(list(admin, { filter: '{oops' }), 400, 'invalid_filter');
    await expectError(filter({ _and: { title: 'x' } }), 400, 'invalid_filter');
    await expectError(filter({ title: { _between: [1] } }), 400, 'invalid_filter');
    await expectError(filter({ title: { _wat: 1 } }), 400, 'invalid_operator');
    await expectError(filter({ _or: Array.from({ length: 600 }, (_, i) => ({ views: i })) }), 400, 'too_many_conditions');
    let deep: object = { views: 1 };
    for (let i = 0; i < 30; i++) deep = { _not: deep };
    await expectError(filter(deep), 400, 'filter_too_deep');
  });

  it('a filter on an unknown field is 422 unknown_field', async () => {
    await expectError(admin.items(ARTICLE).list({ filter: { nope: 1 } }), 422, 'unknown_field');
    await expectError(admin.items(ARTICLE).list({ fields: ['nope'] as never }), 422, 'unknown_field');
    await expectError(admin.items(ARTICLE).list({ sort: ['nope'] as never }), 422, 'unknown_field');
  });

  it('400 invalid_value with details.field: client-set id/timestamps, wrong types, NOT NULL, bad ids', async () => {
    for (const field of ['id', 'created_at', 'updated_at']) {
      const e = await expectError(admin.items(ARTICLE).create({ title: 'x', [field]: 'x' }), 400, 'invalid_value');
      expect(e.details).toEqual({ field });
    }
    const wrongType = await expectError(admin.items(ARTICLE).create({ title: 'x', views: 'many' }), 400, 'invalid_value');
    expect(wrongType.details).toEqual({ field: 'views' });
    await expectError(admin.items(ARTICLE).create({ title: 'x', ref: 'not-a-uuid' }), 400, 'invalid_value');
    await expectError(admin.items(ARTICLE).create({ title: 'x', published_at: 'yesterday' }), 400, 'invalid_value');
    await expectError(admin.items(ARTICLE).create({ title: null }), 400, 'invalid_value');
    const longTitle = await expectError(admin.items(ARTICLE).create({ title: 'x'.repeat(256) }), 400, 'invalid_value');
    expect(longTitle.details).toEqual({ field: 'title' });
    const badId = await expectError(admin.items(ARTICLE).get('not-a-uuid'), 400, 'invalid_value');
    expect(badId.details).toEqual({ field: 'id' });
    await expectError(admin.items(ARTICLE).update('not-a-uuid', { title: 'x' }), 400, 'invalid_value');
    await expectError(admin.items(ARTICLE).delete('not-a-uuid'), 400, 'invalid_value');
  });

  it('400 limit_exceeded and invalid_operation', async () => {
    await expectError(admin.items(ARTICLE).list({ limit: 1001 }), 400, 'limit_exceeded');
    await expectError(admin.items(ARTICLE).createMany(Array.from({ length: 1001 }, () => ({ title: 'x' }))), 400, 'limit_exceeded');
    const row = await admin.items(ARTICLE).create({ title: 'op', batch: uid() });
    await expectError(admin.items(ARTICLE).update(row.id, {}), 400, 'invalid_operation');
    await expectError(admin.request('POST', `/items/${ARTICLE}`, { body: [] }), 400, 'invalid_operation');
    await expectError(admin.request('POST', `/items/${ARTICLE}`, { body: [1, 2] }), 400, 'invalid_operation');
    await expectError(admin.request('PATCH', `/items/${ARTICLE}`, { body: { data: { views: 1 } } }), 400, 'invalid_operation');
    await expectError(
      admin.request('PATCH', `/items/${ARTICLE}`, { body: { keys: [row.id], filter: { views: 1 }, data: { views: 1 } } }),
      400,
      'invalid_operation'
    );
    await expectError(admin.request('DELETE', `/items/${ARTICLE}`, { body: {} }), 400, 'invalid_operation');
    await expectError(list(admin, { fields: '' }), 400, 'invalid_operation');
  });

  it('401 unauthenticated for an anonymous caller without permission, and for endpoints needing a login', async () => {
    const anon = createClient({ url: url() });
    await expectError(anon.items(ARTICLE).list(), 401, 'unauthenticated');
    await expectError(anon.items(ARTICLE).create({ title: 'x' }), 401, 'unauthenticated');
    await expectError(anon.auth.me(), 401, 'unauthenticated');
    await expectError(anon.schema.get(), 401, 'unauthenticated');
    await expectError(anon.request('GET', '/roles'), 401, 'unauthenticated');
    await expectError(anon.request('GET', '/openapi.json'), 401, 'unauthenticated');
  });

  it('401 token_invalid for a malformed credential (never downgraded to anonymous)', async () => {
    for (const token of ['garbage', 'ochna_pat_doesnotexist', 'ochna_rt_notanaccesstoken']) {
      await expectError(createClient({ url: url(), token }).items(ARTICLE).list(), 401, 'token_invalid');
    }
    const wrongScheme = createClient({ url: url(), headers: { authorization: 'Basic Zm9vOmJhcg==' } });
    await expectError(wrongScheme.items(ARTICLE).list(), 401, 'token_invalid');
  });

  it('403 forbidden: role without permission, non-admin on admin and schema endpoints', async () => {
    await expectError(plain.items(ARTICLE).list(), 403, 'forbidden');
    await expectError(plain.items(ARTICLE).create({ title: 'x' }), 403, 'forbidden');
    await expectError(plain.items(ARTICLE).get(crypto.randomUUID()), 403, 'forbidden');
    await expectError(plain.items(ARTICLE).delete(crypto.randomUUID()), 403, 'forbidden');
    await expectError(plain.request('PATCH', `/items/${ARTICLE}`, { body: { keys: [], data: { title: 'x' } } }), 403, 'forbidden');
    await expectError(plain.request('GET', '/roles'), 403, 'forbidden');
    await expectError(plain.request('POST', '/tokens', { body: { name: 'x' } }), 403, 'forbidden');
    await expectError(plain.request('POST', '/schema/collections', { body: { name: 'nope' } }), 403, 'forbidden');
    await expectError(plain.schema.get(), 403, 'forbidden'); // GET /schema needs app_access
    await expectError(plain.request('GET', '/openapi.json'), 403, 'forbidden');
  });

  it('404 not_found and unknown_collection; unknown routes use the error envelope', async () => {
    await expectError(admin.items(ARTICLE).get(crypto.randomUUID()), 404, 'not_found');
    await expectError(admin.items(ARTICLE).update(crypto.randomUUID(), { title: 'x' }), 404, 'not_found');
    await expectError(admin.items(ARTICLE).delete(crypto.randomUUID()), 404, 'not_found');
    await expectError(admin.items('e2e_missing').list(), 404, 'unknown_collection');
    await expectError(admin.items('e2e_missing').create({ title: 'x' }), 404, 'unknown_collection');
    await expectError(admin.items('e2e_missing').count(), 404, 'unknown_collection');
    await expectError(admin.request('GET', '/definitely/not/a/route'), 404, 'not_found');
    await expectError(admin.request('GET', `/roles/${crypto.randomUUID()}`), 404, 'not_found');
    await expectError(admin.request('GET', `/users/${crypto.randomUUID()}`), 404, 'not_found');
    await expectError(admin.request('DELETE', '/schema/collections/e2e_missing', { query: { confirm: 'true' } }), 404, 'not_found');
    await expectError(admin.items('e2e/odd name').list(), 404, 'unknown_collection'); // the path is encoded, not interpreted
  });

  it('405 method_not_allowed', async () => {
    await expectError(admin.request('DELETE', '/auth/login'), 405, 'method_not_allowed');
    await expectError(admin.request('POST', '/users/me', { body: {} }), 405, 'method_not_allowed');
    await expectError(admin.request('POST', `/items/${ARTICLE}/${crypto.randomUUID()}`, { body: {} }), 405, 'method_not_allowed');
  });

  it('409 conflict (unique), user_exists, role_exists, role_in_use, duplicate_permission', async () => {
    const batch = uid();
    await admin.items(ARTICLE).create({ title: 'a', slug: `dup-${batch}`, batch });
    const conflict = await expectError(admin.items(ARTICLE).create({ title: 'b', slug: `dup-${batch}`, batch }), 409, 'conflict');
    expect(conflict.message).not.toContain(batch); // the clashing value is never echoed
    await expectError(
      admin.items(ARTICLE).createMany([{ title: 'c', slug: `x-${batch}`, batch }, { title: 'd', slug: `dup-${batch}`, batch }]),
      409,
      'conflict'
    );
    expect(await admin.items(ARTICLE).count({ slug: `x-${batch}` })).toBe(0);

    const user = await createUser(admin);
    await expectError(admin.request('POST', '/users', { body: { email: user.email, password: PASSWORD } }), 409, 'user_exists');
    const roleName = `e2e-role-${uid()}`;
    await admin.request('POST', '/roles', { body: { name: roleName } });
    await expectError(admin.request('POST', '/roles', { body: { name: roleName } }), 409, 'role_exists');
    await expectError(admin.request('DELETE', `/roles/${user.roleId}`), 409, 'role_in_use');
    const perm = { collection: ARTICLE, action: 'read', fields: null, filter: null, validation: null, presets: null };
    await expectError(admin.request('PUT', `/roles/${user.roleId}/permissions`, { body: [perm, perm] }), 409, 'duplicate_permission');
  });

  it('409 confirmation_required and migration_failed on schema changes', async () => {
    const name = `e2e_tmp_${uid()}`;
    tempCollections.push(name);
    await admin.request('POST', '/schema/collections', {
      body: { name, fields: [{ name: 'label', type: 'string' }] }
    });
    await expectError(admin.request('POST', '/schema/collections', { body: { name } }), 409, 'conflict');
    await expectError(admin.request('DELETE', `/schema/collections/${name}/fields/label`), 409, 'confirmation_required');
    await admin.items(name).create({ label: 'abc' });
    const failed = await expectError(
      admin.request('PATCH', `/schema/collections/${name}/fields/label`, { body: { type: 'integer', confirm: true } }),
      409,
      'migration_failed'
    );
    expect(failed.message).toBeTruthy();
    // rolled back: the data and type are intact
    expect((await admin.items(name).list())[0]?.label).toBe('abc');
  });

  it('413 payload_too_large', async () => {
    const e = await failure(admin.items(ARTICLE).create({ title: 'big', body: 'x'.repeat(3 * 1024 * 1024) }));
    expect({ status: e.status, code: e.code }).toEqual({ status: 413, code: 'payload_too_large' });
  });

  it('422 unknown_field, missing_field, validation_error, weak_password, invalid_input', async () => {
    const unknown = await expectError(admin.items(ARTICLE).create({ title: 'x', nope: 1 }), 422, 'unknown_field');
    expect(unknown.message).toContain('nope');
    await expectError(admin.items(ARTICLE).update(crypto.randomUUID(), { nope: 1 }), 422, 'unknown_field');
    await expectError(admin.items(ARTICLE).create({}), 422, 'missing_field');
    // unknown keys in request bodies other than item data
    await expectError(admin.request('POST', '/auth/login', { body: { email: 'a@b.c', password: 'x', extra: 1 } }), 422, 'validation_error');
    await expectError(admin.request('PATCH', `/items/${ARTICLE}`, { body: { keys: [], data: {}, extra: 1 } }), 422, 'validation_error');
    await expectError(admin.request('POST', '/schema/collections', { body: { name: 'Bad Name' } }), 422, 'validation_error');
    await expectError(admin.request('POST', '/users', { body: { email: `weak-${uid()}@example.com`, password: 'short' } }), 422, 'weak_password');
    await expectError(
      admin.request('PUT', `/roles/public/permissions`, {
        body: [{ collection: NOTE, action: 'read', filter: { title: { _wat: 1 } } }]
      }),
      422,
      'invalid_input'
    );
  });

  it('501 not_supported is reserved: related-record selection is not reachable over REST yet', async () => {
    // Relations are not implemented; the REST adapter treats `ref.name` as a plain (unknown) field name.
    await expectError(list(admin, { fields: 'ref.name' }), 422, 'unknown_field');
  });

  it('error messages of failures never carry stack traces or SQL', async () => {
    const e = await failure(admin.items(ARTICLE).create({ title: 'x', slug: null, views: 'NaN' }));
    expect(e.message).not.toMatch(/sqlx|postgres|SELECT|INSERT|panicked/i);
  });
});
