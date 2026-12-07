import { beforeAll, describe, expect, it } from 'vitest';
import { OchnaError, createClient, f, variables, type OchnaClient } from '../../src/index.js';
import { ADMIN_EMAIL, ADMIN_PASSWORD, ARTICLE, enabled, uid, url } from './env.js';
import { adminClient } from './fixtures.js';

let ochna: OchnaClient;
const articles = () => ochna.items(ARTICLE);

async function failure(p: Promise<unknown>): Promise<OchnaError> {
  try {
    await p;
  } catch (e) {
    expect(e).toBeInstanceOf(OchnaError);
    return e as OchnaError;
  }
  throw new Error('expected the promise to reject');
}

const titles = (rows: readonly Record<string, unknown>[]) => rows.map((r) => r.title);

describe.skipIf(!enabled)('items CRUD against the real server', () => {
  beforeAll(async () => {
    ochna = await adminClient();
  });

  it('creates an item with server defaults, then gets, updates and deletes it', async () => {
    const batch = uid();
    const created = await articles().create({ title: 'Hello', batch });
    expect(created).toMatchObject({ title: 'Hello', views: 0, published: false, status: 'draft', slug: null, batch });
    expect(created.id).toMatch(/^[0-9a-f-]{36}$/);
    expect(Date.parse(created.created_at)).not.toBeNaN();
    expect(Date.parse(created.updated_at)).not.toBeNaN();

    expect(await articles().get(created.id)).toEqual(created);

    const updated = await articles().update(created.id, { title: 'Hello again', views: 5 });
    expect(updated).toMatchObject({ id: created.id, title: 'Hello again', views: 5, batch });
    expect(Date.parse(updated.updated_at)).toBeGreaterThanOrEqual(Date.parse(created.updated_at));
    expect(updated.created_at).toBe(created.created_at);

    await expect(articles().delete(created.id)).resolves.toBeUndefined();
    const gone = await failure(articles().get(created.id));
    expect([gone.status, gone.code]).toEqual([404, 'not_found']);
    const again = await failure(articles().delete(created.id));
    expect([again.status, again.code]).toEqual([404, 'not_found']);
    const upd = await failure(articles().update(created.id, { title: 'x' }));
    expect([upd.status, upd.code]).toEqual([404, 'not_found']);
  });

  it('createMany creates all items in order and returns them as an array', async () => {
    const batch = uid();
    const rows = await articles().createMany([
      { title: 'one', batch },
      { title: 'two', batch },
      { title: 'three', batch }
    ]);
    expect(titles(rows)).toEqual(['one', 'two', 'three']);
    expect(new Set(rows.map((r) => r.id)).size).toBe(3);
    expect(await articles().createMany([])).toEqual([]);
    expect(await articles().count({ batch })).toBe(3);
  });

  it('createMany is all-or-nothing', async () => {
    const batch = uid();
    const e = await failure(
      articles().createMany([{ title: 'ok', batch }, { batch }])
    );
    expect([e.status, e.code]).toEqual([422, 'missing_field']);
    expect(await articles().count({ batch })).toBe(0);
  });

  it('round-trips every field type', async () => {
    const batch = uid();
    const ref = crypto.randomUUID();
    const created = await articles().create({
      title: 'types',
      batch,
      body: 'long text',
      views: 2_147_483_647,
      big: 9_007_199_254_740_991,
      price: '1234.50',
      published: true,
      published_at: '2026-03-04T05:06:07Z',
      ref,
      meta: { nested: { list: [1, 'two', null], ok: true } }
    });
    expect(created).toMatchObject({
      body: 'long text',
      views: 2_147_483_647,
      published: true,
      ref,
      meta: { nested: { list: [1, 'two', null], ok: true } }
    });
    expect(Date.parse(created.published_at as string)).toBe(Date.parse('2026-03-04T05:06:07Z'));
    // decimals travel as strings (precision); bigints as numbers when safe
    expect(typeof created.price).toBe('string');
    expect(Number(created.price)).toBe(1234.5);
    expect(Number(created.big)).toBe(9_007_199_254_740_991);
    const nulls = await articles().update(created.id, { meta: null, ref: null, price: null, big: null });
    expect(nulls).toMatchObject({ meta: null, ref: null, price: null, big: null });
  });

  it('a scalar json value and a decimal given as a number are accepted', async () => {
    const batch = uid();
    const row = await articles().create({ title: 'j', batch, meta: 'just a string', price: 7.25 });
    expect(row.meta).toBe('just a string');
    expect(Number(row.price)).toBe(7.25);
  });

  it('fields selects columns, for list and get', async () => {
    const batch = uid();
    const row = await articles().create({ title: 'select me', views: 3, batch });
    const list = await articles().list({ fields: ['title', 'views'], filter: { batch } });
    expect(list).toEqual([{ title: 'select me', views: 3 }]);
    const sys = await articles().list({ fields: ['id', 'created_at', 'updated_at'], filter: { batch } });
    expect(Object.keys(sys[0]!).sort()).toEqual(['created_at', 'id', 'updated_at']);
    expect(await articles().get(row.id, { fields: ['title'] })).toEqual({ title: 'select me' });
    // `*` (not expressible through the typed API) means all readable fields
    const all = await ochna.request<{ data: Record<string, unknown>[] }>('GET', `/items/${ARTICLE}`, {
      query: { fields: '*', filter: JSON.stringify({ batch }) }
    });
    expect(Object.keys(all.data[0]!)).toContain('slug');
  });

  it('sorts ascending, descending and by several keys', async () => {
    const batch = uid();
    await articles().createMany([
      { title: 'b', views: 2, batch },
      { title: 'a', views: 2, batch },
      { title: 'c', views: 1, batch },
      { title: 'd', views: 3, batch }
    ]);
    const t = async (sort: string[]) => titles(await articles().list({ filter: { batch }, sort }));
    expect(await t(['title'])).toEqual(['a', 'b', 'c', 'd']);
    expect(await t(['-title'])).toEqual(['d', 'c', 'b', 'a']);
    expect(await t(['-views', 'title'])).toEqual(['d', 'a', 'b', 'c']);
    expect(await t(['views', '-title'])).toEqual(['c', 'b', 'a', 'd']);
    expect(await t(['-created_at', 'title'])).toHaveLength(4);
  });

  it('limit, offset and total_count (page) and count()', async () => {
    const batch = uid();
    await articles().createMany(Array.from({ length: 7 }, (_, i) => ({ title: `t${i}`, views: i, batch })));
    const first = await articles().page({ filter: { batch }, sort: ['views'], limit: 3 });
    expect(titles(first.data)).toEqual(['t0', 't1', 't2']);
    expect(first.meta.total_count).toBe(7); // ignores limit
    const second = await articles().page({ filter: { batch }, sort: ['views'], limit: 3, offset: 3 });
    expect(titles(second.data)).toEqual(['t3', 't4', 't5']);
    const last = await articles().page({ filter: { batch }, sort: ['views'], limit: 3, offset: 6 });
    expect(titles(last.data)).toEqual(['t6']);
    const beyond = await articles().page({ filter: { batch }, offset: 100 });
    expect(beyond).toEqual({ data: [], meta: { total_count: 7 } });
    const none = await articles().page({ filter: { batch }, limit: 0 });
    expect(none).toEqual({ data: [], meta: { total_count: 7 } });

    expect(await articles().count({ batch })).toBe(7);
    expect(await articles().count({ batch, views: { _gte: 5 } })).toBe(2);
    expect(await articles().count({ batch: `${batch}-none` })).toBe(0);
    expect(await articles().count()).toBeGreaterThanOrEqual(7);
    expect(await articles().list({ filter: { batch } })).toHaveLength(7);
  });

  it('values with URL-special and non-ASCII characters survive the query string and the JSON body', async () => {
    const batch = uid();
    const weird = 'a&b=c#d+e%f/g?h é 日本語 😀 "quoted" \\ back';
    const row = await articles().create({ title: weird, body: weird, batch });
    expect(row.title).toBe(weird);
    expect(await articles().list({ filter: { batch, title: weird } })).toHaveLength(1);
    expect(await articles().count({ batch, title: { _contains: '&b=c#d+e%f/g?h é 日本' } })).toBe(1);
    expect(await articles().count({ batch, title: { _in: [weird, 'x'] } })).toBe(1);
    expect(await articles().count({ batch, title: { _starts_with: 'a&b' } })).toBe(1);
  });

  it('applies the server default limit (100) and honours limit up to 1000, createMany up to 1000 rows', async () => {
    const batch = uid();
    const created = await articles().createMany(
      Array.from({ length: 1000 }, (_, i) => ({ title: `bulk-${i}`, views: i, batch }))
    );
    expect(created).toHaveLength(1000);
    const dflt = await articles().page({ filter: { batch } });
    expect(dflt.data).toHaveLength(100);
    expect(dflt.meta.total_count).toBe(1000);
    expect(await articles().list({ filter: { batch }, limit: 1000 })).toHaveLength(1000);
    expect(await articles().count({ batch })).toBe(1000);
    // a filter with 1000 values (the documented maximum for _in) must fit in the query string
    const ids = created.map((r) => r.id);
    expect(await articles().count({ id: { _in: ids } })).toBe(1000);
    await articles().deleteMany({ keys: ids });
    expect(await articles().count({ batch })).toBe(0);
  });

  it('meta=* is accepted by the server like total_count', async () => {
    const res = await ochna.request<{ meta: { total_count: number } }>('GET', `/items/${ARTICLE}`, {
      query: { meta: '*', limit: 1 }
    });
    expect(typeof res.meta.total_count).toBe('number');
  });
});

describe.skipIf(!enabled)('filters against the real server', () => {
  const batch = uid();
  let ids: Record<string, string>;

  beforeAll(async () => {
    ochna = await adminClient();
    const ref = crypto.randomUUID();
    const rows = await articles().createMany([
      { title: 'Alpha Rust', slug: `a-${batch}`, body: 'hello world', views: 1, published: true, published_at: '2026-01-01T00:00:00Z', price: '9.90', status: 'draft', ref, meta: { a: 1 }, batch },
      { title: 'beta rust guide', slug: null, body: '', views: 10, published: false, published_at: '2026-02-01T00:00:00Z', price: '19.90', status: 'review', batch },
      { title: 'Gamma', slug: `g-${batch}`, body: null, views: 100, published: true, published_at: null, price: null, status: 'published', batch },
      { title: 'delta_100%', slug: `d-${batch}`, body: 'x', views: 1000, published: false, published_at: '2026-03-01T00:00:00Z', price: '100.00', status: 'draft', batch }
    ]);
    ids = Object.fromEntries(rows.map((r) => [r.title as string, r.id]));
  });

  const q = async (filter: object) => titles(await articles().list({ filter: { batch, ...filter }, sort: ['views'] })).sort();
  const sorted = (...t: string[]) => [...t].sort();

  it('equality: shorthand, _eq, _neq, _in, _nin', async () => {
    expect(await q({ title: 'Gamma' })).toEqual(['Gamma']);
    expect(await q({ title: { _eq: 'Gamma' } })).toEqual(['Gamma']);
    expect(await q({ views: 10 })).toEqual(['beta rust guide']);
    expect(await q({ published: true })).toEqual(sorted('Alpha Rust', 'Gamma'));
    expect(await q({ published: { _eq: false } })).toEqual(sorted('beta rust guide', 'delta_100%'));
    expect(await q({ status: { _neq: 'draft' } })).toEqual(sorted('beta rust guide', 'Gamma'));
    expect(await q({ status: { _in: ['draft', 'review'] } })).toEqual(sorted('Alpha Rust', 'beta rust guide', 'delta_100%'));
    expect(await q({ status: { _nin: ['draft', 'review'] } })).toEqual(['Gamma']);
    expect(await q({ id: { _in: [ids.Gamma!, ids['Alpha Rust']!] } })).toEqual(sorted('Alpha Rust', 'Gamma'));
    expect(await q({ id: ids['delta_100%']! })).toEqual(['delta_100%']);
  });

  it('ordering: _lt _lte _gt _gte _between on integers, strings, decimals, timestamps', async () => {
    expect(await q({ views: { _lt: 10 } })).toEqual(['Alpha Rust']);
    expect(await q({ views: { _lte: 10 } })).toEqual(sorted('Alpha Rust', 'beta rust guide'));
    expect(await q({ views: { _gt: 10 } })).toEqual(sorted('Gamma', 'delta_100%'));
    expect(await q({ views: { _gte: 10 } })).toEqual(sorted('beta rust guide', 'Gamma', 'delta_100%'));
    expect(await q({ views: { _between: [10, 100] } })).toEqual(sorted('beta rust guide', 'Gamma'));
    expect(await q({ views: { _gt: 1, _lt: 1000 } })).toEqual(sorted('beta rust guide', 'Gamma'));
    expect(await q({ title: { _gte: 'beta', _lt: 'bf' } })).toEqual(['beta rust guide']);
    expect(await q({ price: { _gt: '10' } })).toEqual(sorted('beta rust guide', 'delta_100%'));
    expect(await q({ price: { _between: ['9', '20'] } })).toEqual(sorted('Alpha Rust', 'beta rust guide'));
    expect(await q({ published_at: { _gte: '2026-02-01T00:00:00Z' } })).toEqual(sorted('beta rust guide', 'delta_100%'));
    expect(await q({ published_at: { _lt: '2026-02-01T00:00:00Z' } })).toEqual(['Alpha Rust']);
    expect(await q({ created_at: { _lte: '2000-01-01T00:00:00Z' } })).toEqual([]);
  });

  it('null checks: _null, _nnull, and {_eq: null}', async () => {
    expect(await q({ slug: { _null: true } })).toEqual(['beta rust guide']);
    expect(await q({ slug: { _null: false } })).toEqual(sorted('Alpha Rust', 'Gamma', 'delta_100%'));
    expect(await q({ slug: { _nnull: true } })).toEqual(sorted('Alpha Rust', 'Gamma', 'delta_100%'));
    expect(await q({ slug: { _nnull: false } })).toEqual(['beta rust guide']);
    expect(await q({ published_at: { _null: true } })).toEqual(['Gamma']);
    expect(await q({ price: { _eq: null } })).toEqual(['Gamma']);
  });

  it('string operators: _contains _icontains _starts_with _istarts_with _ends_with _empty', async () => {
    expect(await q({ title: { _contains: 'rust' } })).toEqual(['beta rust guide']);
    expect(await q({ title: { _icontains: 'RUST' } })).toEqual(sorted('Alpha Rust', 'beta rust guide'));
    expect(await q({ title: { _starts_with: 'Al' } })).toEqual(['Alpha Rust']);
    expect(await q({ title: { _starts_with: 'al' } })).toEqual([]);
    expect(await q({ title: { _istarts_with: 'al' } })).toEqual(['Alpha Rust']);
    expect(await q({ title: { _ends_with: 'guide' } })).toEqual(['beta rust guide']);
    expect(await q({ body: { _empty: true } })).toEqual(sorted('beta rust guide', 'Gamma'));
    expect(await q({ body: { _empty: false } })).toEqual(sorted('Alpha Rust', 'delta_100%'));
    // LIKE wildcards in the value are literal
    expect(await q({ title: { _contains: '100%' } })).toEqual(['delta_100%']);
    expect(await q({ title: { _contains: '_100' } })).toEqual(['delta_100%']);
    expect(await q({ title: { _contains: '%' } })).toEqual(['delta_100%']);
    expect(await q({ title: { _contains: 'a_b' } })).toEqual([]);
  });

  it('logical operators: implicit and, _and, _or, _not, nesting', async () => {
    expect(await q({ published: true, views: { _gt: 1 } })).toEqual(['Gamma']);
    expect(await q({ _and: [{ published: true }, { views: { _gt: 1 } }] })).toEqual(['Gamma']);
    expect(await q({ _or: [{ title: 'Gamma' }, { views: 1000 }] })).toEqual(sorted('Gamma', 'delta_100%'));
    expect(await q({ _not: { published: true } })).toEqual(sorted('beta rust guide', 'delta_100%'));
    expect(
      await q({ _or: [{ title: { _icontains: 'rust' } }, { _and: [{ published: true }, { views: { _between: [50, 5000] } }] }] })
    ).toEqual(sorted('Alpha Rust', 'beta rust guide', 'Gamma'));
    expect(await q({ _and: [] })).toEqual(sorted('Alpha Rust', 'beta rust guide', 'Gamma', 'delta_100%'));
    expect(await q({ _not: { _or: [{ views: 1 }, { views: 10 }] } })).toEqual(sorted('Gamma', 'delta_100%'));
  });

  it('the f helpers produce filters the server understands', async () => {
    const filter = f.and(
      f.eq('batch', batch),
      f.or(f.in('status', ['draft', 'review']), f.gt('views', 500)),
      f.not(f.isNull('slug')),
      f.contains('title', '_'),
      undefined
    );
    expect(titles(await articles().list({ filter }))).toEqual(['delta_100%']);
    expect(
      titles(await articles().list({ filter: f.and(f.eq('batch', batch), f.between('views', 1, 10)), sort: ['views'] }))
    ).toEqual(['Alpha Rust', 'beta rust guide']);
    expect(
      titles(await articles().list({ filter: f.and(f.eq('batch', batch), f.empty('body'), f.startsWith('title', 'beta')) }))
    ).toEqual(['beta rust guide']);
    expect(
      titles(await articles().list({ filter: f.and(f.eq('batch', batch), f.endsWith('title', 'Rust'), f.notNull('slug')) }))
    ).toEqual(['Alpha Rust']);
    expect(
      titles(await articles().list({ filter: f.and(f.eq('batch', batch), f.nin('status', ['draft']), f.neq('title', 'Gamma')) }))
    ).toEqual(['beta rust guide']);
    expect(
      await articles().count(f.and(f.eq('batch', batch), f.gte('views', 10), f.lte('views', 100), f.lt('views', 100)))
    ).toBe(1);
    expect(await articles().count(f.and(f.eq('batch', batch), f.icontains('title', 'GAMMA'), f.istartsWith('title', 'ga')))).toBe(1);
  });

  it('operators the server only accepts on some field types (the TypeScript types cannot tell them apart)', async () => {
    // string-like TypeScript types that are not string/text columns reject the substring operators ...
    for (const filter of [
      { ref: { _contains: 'ab' } },
      { ref: { _starts_with: 'ab' } },
      { published_at: { _icontains: '2026' } },
      { price: { _ends_with: '0' } },
      { views: { _contains: '1' } },
      { body: { _gt: 1 } },
      { ref: { _gt: '00000000-0000-0000-0000-000000000000' } },
      { published: { _gt: false } },
      { price: { _empty: true } },
      { views: { _empty: true } },
      { meta: { _gt: 1 } }
    ]) {
      const e = await failure(articles().list({ filter: { batch, ...filter } }));
      expect({ status: e.status, code: e.code }, JSON.stringify(filter)).toMatchObject({ status: 400, code: expect.stringMatching(/^invalid_(operator|value)$/) });
    }
    // ... while ordering works on decimals, timestamps, bigints and strings
    expect(await q({ big: { _gte: 0 } })).toEqual([]);
    expect(await q({ price: { _lt: '10' } })).toEqual(['Alpha Rust']);
    expect(await q({ published_at: { _between: ['2026-01-15T00:00:00Z', '2026-02-15T00:00:00Z'] } })).toEqual(['beta rust guide']);
    // json supports equality
    expect(await q({ meta: { _eq: { a: 1 } } })).toEqual(['Alpha Rust']);
  });

  it('degenerate logical filters: _in [] matches nothing, _nin [] and _and [] everything, _or [] nothing', async () => {
    const everything = sorted('Alpha Rust', 'beta rust guide', 'Gamma', 'delta_100%');
    expect(await q({ status: { _in: [] } })).toEqual([]);
    expect(await q({ status: { _nin: [] } })).toEqual(everything);
    expect(await q({ _and: [] })).toEqual(everything);
    expect(await q({ _or: [] })).toEqual([]);
    expect(await q({ _or: [{}] })).toEqual(everything);
    expect(await q({ views: { _between: [10, 1] } })).toEqual([]);
  });

  it('dynamic variables: $NOW and $CURRENT_USER are resolved by the server', async () => {
    expect(await q({ published_at: { _lt: variables.now } })).toEqual(sorted('Alpha Rust', 'beta rust guide', 'delta_100%'));
    const me = await ochna.auth.me();
    expect(await q({ ref: variables.currentUser })).toEqual([]);
    await articles().update(ids.Gamma!, { ref: me.id });
    expect(await q({ ref: variables.currentUser })).toEqual(['Gamma']);
  });

  it('an empty filter {} matches everything for reads (the SDK omits it; the server agrees)', async () => {
    const all = await articles().page({ filter: {}, limit: 1 });
    const raw = await ochna.request<{ meta: { total_count: number } }>('GET', `/items/${ARTICLE}`, {
      query: { filter: '{}', limit: 1, meta: 'total_count' }
    });
    expect(all.meta.total_count).toBe(raw.meta.total_count);
    expect(all.meta.total_count).toBeGreaterThanOrEqual(4);
  });
});

describe.skipIf(!enabled)('bulk operations against the real server', () => {
  beforeAll(async () => {
    ochna = await adminClient();
  });

  it('updateMany by keys returns {data: [items]} unwrapped, skipping unknown ids', async () => {
    const batch = uid();
    const rows = await articles().createMany([
      { title: 'a', batch },
      { title: 'b', batch },
      { title: 'c', batch }
    ]);
    const updated = await articles().updateMany({ keys: [rows[0]!.id, rows[1]!.id, crypto.randomUUID()] }, { status: 'review' });
    expect(titles(updated).sort()).toEqual(['a', 'b']);
    expect(updated.every((r) => r.status === 'review')).toBe(true);
    expect(await articles().count({ batch, status: 'review' })).toBe(2);
    expect((await articles().get(rows[2]!.id)).status).toBe('draft');
  });

  it('updateMany by filter updates every match', async () => {
    const batch = uid();
    await articles().createMany(Array.from({ length: 5 }, (_, i) => ({ title: `t${i}`, views: i, batch })));
    const updated = await articles().updateMany({ filter: { batch, views: { _gte: 2 } } }, { published: true });
    expect(updated).toHaveLength(3);
    expect(await articles().count({ batch, published: true })).toBe(3);
    expect(await articles().updateMany({ filter: { batch: `${batch}-none` } }, { published: true })).toEqual([]);
  });

  it('updateMany with an empty keys list is a no-op, without a request', async () => {
    let requests = 0;
    const client = createClient({
      url: url(),
      fetch: (input, init) => {
        requests++;
        return fetch(input, init);
      }
    });
    await client.auth.login({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD });
    const before = requests;
    expect(await client.items(ARTICLE).updateMany({ keys: [] }, { status: 'x' })).toEqual([]);
    await client.items(ARTICLE).deleteMany({ keys: [] });
    expect(requests).toBe(before);
    // and the server agrees: an empty key list is `{data: []}` / 204
    expect(await ochna.request('PATCH', `/items/${ARTICLE}`, { body: { keys: [], data: { status: 'x' } } })).toEqual({ data: [] });
    expect(await ochna.request('DELETE', `/items/${ARTICLE}`, { body: { keys: [] } })).toBeUndefined();
  });

  it('an empty filter {} is rejected by the server (400 invalid_operation) and changes nothing', async () => {
    const batch = uid();
    await articles().createMany([{ title: 'keep1', batch }, { title: 'keep2', batch }]);
    const before = await articles().count();
    for (const filter of [
      {},
      { _and: [] },
      { title: undefined },
      // a JSON encoder turns these into `{_or: [{}]}`: an `_or` with a match-all branch matches every row
      { _or: [{ title: undefined }] },
      { _or: [{ batch }, { title: undefined }] },
      { _and: [{ _or: [{}] }] }
    ]) {
      const u = await failure(articles().updateMany({ filter }, { status: 'oops' }));
      expect([u.status, u.code]).toEqual([400, 'invalid_operation']);
      const d = await failure(articles().deleteMany({ filter }));
      expect([d.status, d.code]).toEqual([400, 'invalid_operation']);
    }
    expect(await articles().count()).toBe(before);
    expect(await articles().count({ batch, status: 'oops' })).toBe(0);
  });

  it('the SDK refuses a bulk target with neither or both of keys and filter before any request', async () => {
    await expect(articles().deleteMany({} as never)).rejects.toThrow(TypeError);
    await expect(articles().deleteMany({ keys: ['x'], filter: { a: 1 } } as never)).rejects.toThrow(TypeError);
    await expect(articles().updateMany({} as never, { status: 'x' })).rejects.toThrow(TypeError);
  });

  it('deleteMany by keys and by filter returns void (204), whatever number matched', async () => {
    const batch = uid();
    const rows = await articles().createMany(Array.from({ length: 6 }, (_, i) => ({ title: `d${i}`, views: i, batch })));
    await expect(articles().deleteMany({ keys: [rows[0]!.id, rows[1]!.id, crypto.randomUUID()] })).resolves.toBeUndefined();
    expect(await articles().count({ batch })).toBe(4);
    await expect(articles().deleteMany({ filter: { batch, views: { _gte: 4 } } })).resolves.toBeUndefined();
    expect(await articles().count({ batch })).toBe(2);
    await expect(articles().deleteMany({ filter: { batch: `${batch}-none` } })).resolves.toBeUndefined();
    await articles().deleteMany({ filter: { batch } });
    expect(await articles().count({ batch })).toBe(0);
  });

  it('a unique violation inside a bulk update rolls the whole batch back', async () => {
    const batch = uid();
    const [a, b] = await articles().createMany([
      { title: 'a', slug: `s1-${batch}`, batch },
      { title: 'b', slug: `s2-${batch}`, batch }
    ]);
    const e = await failure(articles().updateMany({ keys: [a!.id, b!.id] }, { slug: `same-${batch}` }));
    expect([e.status, e.code]).toEqual([409, 'conflict']);
    expect((await articles().get(a!.id)).slug).toBe(`s1-${batch}`);
  });
});
