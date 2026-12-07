import { describe, expect, it } from 'vitest';
import { createClient, f } from '../src/index.js';
import { mockFetch } from './helpers.js';

interface Article {
  id: string;
  created_at: string;
  updated_at: string;
  title: string;
  views: number;
}

const article = (n: number): Article => ({
  id: `id-${n}`,
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
  title: `t${n}`,
  views: n
});

function setup(handler: Parameters<typeof mockFetch>[0], token?: string) {
  const mock = mockFetch(handler);
  const client = createClient({ url: 'http://x.test/', fetch: mock.fetch, ...(token ? { token } : {}) });
  return { client, calls: mock.calls };
}

describe('items().list', () => {
  it('requests /items/{collection} with the query string and returns data', async () => {
    const { client, calls } = setup(() => ({ body: { data: [article(1)] } }));
    const out = await client.items('articles').list({
      fields: ['title'],
      filter: f.contains('title', 'x'),
      sort: ['-created_at'],
      limit: 10,
      offset: 5
    });
    expect(out).toEqual([article(1)]);
    const call = calls[0]!;
    expect(call.method).toBe('GET');
    expect(call.path).toBe('/items/articles');
    expect(call.query.get('fields')).toBe('title');
    expect(JSON.parse(call.query.get('filter') ?? '')).toEqual({ title: { _contains: 'x' } });
    expect(call.query.get('sort')).toBe('-created_at');
    expect(call.query.get('limit')).toBe('10');
    expect(call.query.get('offset')).toBe('5');
    expect(call.query.has('meta')).toBe(false);
    expect(call.headers.accept).toBe('application/json');
    expect(call.headers['content-type']).toBeUndefined();
    expect(call.headers.authorization).toBeUndefined();
  });

  it('sends no query string for an empty query', async () => {
    const { client, calls } = setup(() => ({ body: { data: [] } }));
    await client.items('articles').list();
    expect(calls[0]!.rawQuery).toBe('');
  });

  it('encodes unusual collection names in the path', async () => {
    const { client, calls } = setup(() => ({ body: { data: [] } }));
    await client.items('we ird/name').list();
    expect(calls[0]!.url).toBe('http://x.test/items/we%20ird%2Fname');
  });

  it('sends the API token as a Bearer header', async () => {
    const { client, calls } = setup(() => ({ body: { data: [] } }), 'tok-1');
    await client.items('articles').list();
    expect(calls[0]!.headers.authorization).toBe('Bearer tok-1');
  });

  it('rejects a response without data', async () => {
    const { client } = setup(() => ({ body: { nope: 1 } }));
    await expect(client.items('articles').list()).rejects.toMatchObject({ code: 'invalid_response' });
  });
});

describe('items().page / count', () => {
  it('page asks for meta=total_count and returns it', async () => {
    const { client, calls } = setup(() => ({ body: { data: [article(1)], meta: { total_count: 42 } } }));
    const page = await client.items('articles').page({ limit: 1 });
    expect(page).toEqual({ data: [article(1)], meta: { total_count: 42 } });
    expect(calls[0]!.query.get('meta')).toBe('total_count');
  });

  it('page fails clearly when the server omits meta', async () => {
    const { client } = setup(() => ({ body: { data: [] } }));
    await expect(client.items('articles').page()).rejects.toMatchObject({ code: 'invalid_response' });
  });

  it('count requests one id with meta=total_count and applies the filter', async () => {
    const { client, calls } = setup(() => ({ body: { data: [{ id: 'a' }], meta: { total_count: 7 } } }));
    expect(await client.items('articles').count({ title: 'x' })).toBe(7);
    const q = calls[0]!.query;
    expect(q.get('fields')).toBe('id');
    expect(q.get('limit')).toBe('1');
    expect(q.get('meta')).toBe('total_count');
    expect(JSON.parse(q.get('filter') ?? '')).toEqual({ title: 'x' });
  });
});

describe('items().get', () => {
  it('requests the item and supports fields', async () => {
    const { client, calls } = setup(() => ({ body: { data: { id: 'a/b', title: 't' } } }));
    const item = await client.items('articles').get('a/b', { fields: ['title'] });
    expect(item).toEqual({ id: 'a/b', title: 't' });
    expect(calls[0]!.url).toBe('http://x.test/items/articles/a%2Fb?fields=title');
  });

  it('rejects an empty id without a request', async () => {
    const { client, calls } = setup(() => ({ body: { data: {} } }));
    await expect(client.items('articles').get('')).rejects.toThrow(TypeError);
    expect(calls).toHaveLength(0);
  });
});

describe('items() writes', () => {
  it('create POSTs one object, createMany an array', async () => {
    const { client, calls } = setup((req) => ({
      status: 201,
      body: { data: Array.isArray(req.body) ? [article(1), article(2)] : article(1) }
    }));
    const one = await client.items('articles').create({ title: 'a' });
    const many = await client.items('articles').createMany([{ title: 'a' }, { title: 'b' }]);
    expect(one).toEqual(article(1));
    expect(many).toHaveLength(2);
    expect(calls[0]).toMatchObject({ method: 'POST', path: '/items/articles', body: { title: 'a' } });
    expect(calls[0]!.headers['content-type']).toBe('application/json');
    expect(calls[1]!.body).toEqual([{ title: 'a' }, { title: 'b' }]);
  });

  it('createMany with nothing to create makes no request', async () => {
    const { client, calls } = setup(() => ({ body: { data: [] } }));
    expect(await client.items('articles').createMany([])).toEqual([]);
    expect(calls).toHaveLength(0);
  });

  it('update PATCHes the item', async () => {
    const { client, calls } = setup(() => ({ body: { data: article(1) } }));
    await client.items('articles').update('id-1', { title: 'new' });
    expect(calls[0]).toMatchObject({ method: 'PATCH', path: '/items/articles/id-1', body: { title: 'new' } });
  });

  it('updateMany sends {keys, data} or {filter, data}', async () => {
    const { client, calls } = setup(() => ({ body: { data: [article(1)] } }));
    await client.items('articles').updateMany({ keys: ['a', 'b'] }, { title: 'z' });
    await client.items('articles').updateMany({ filter: { views: { _gt: 3 } } }, { title: 'z' });
    expect(calls[0]).toMatchObject({ method: 'PATCH', path: '/items/articles', body: { keys: ['a', 'b'], data: { title: 'z' } } });
    expect(calls[1]!.body).toEqual({ filter: { views: { _gt: 3 } }, data: { title: 'z' } });
  });

  it('delete handles 204 and deleteMany sends {keys} or {filter}', async () => {
    const { client, calls } = setup(() => ({ status: 204 }));
    await expect(client.items('articles').delete('id-1')).resolves.toBeUndefined();
    await client.items('articles').deleteMany({ keys: ['a'] });
    await client.items('articles').deleteMany({ filter: { title: 'x' } });
    expect(calls[0]).toMatchObject({ method: 'DELETE', path: '/items/articles/id-1' });
    expect(calls[0]!.body).toBeUndefined();
    expect(calls[1]).toMatchObject({ method: 'DELETE', path: '/items/articles', body: { keys: ['a'] } });
    expect(calls[2]!.body).toEqual({ filter: { title: 'x' } });
  });

  it('empty key lists are no-ops (nothing is sent)', async () => {
    const { client, calls } = setup(() => ({ body: { data: [] } }));
    expect(await client.items('articles').updateMany({ keys: [] }, { title: 'z' })).toEqual([]);
    await client.items('articles').deleteMany({ keys: [] });
    expect(calls).toHaveLength(0);
  });

  it('refuses bulk operations without a usable selector (never "everything" by accident)', async () => {
    const { client, calls } = setup(() => ({ status: 204 }));
    const items = client.items('articles');
    // JS callers and `as any` casts can bypass the types; the runtime must still refuse.
    await expect(items.deleteMany({} as never)).rejects.toThrow(TypeError);
    await expect(items.deleteMany({ filter: undefined } as never)).rejects.toThrow(TypeError);
    await expect(items.deleteMany({ keys: ['a'], filter: {} } as never)).rejects.toThrow(TypeError);
    await expect(items.updateMany({} as never, {})).rejects.toThrow(TypeError);
    expect(calls).toHaveLength(0);
  });
});

describe('client.schema and client.request', () => {
  it('schema.get calls GET /schema', async () => {
    const snapshot = { version: 3, node_id: 'n', collections: [] };
    const { client, calls } = setup(() => ({ body: snapshot }));
    expect(await client.schema.get()).toEqual(snapshot);
    expect(calls[0]).toMatchObject({ method: 'GET', path: '/schema' });
  });

  it('request is an escape hatch with query and body', async () => {
    const { client, calls } = setup(() => ({ body: { ok: true } }));
    await client.request('POST', '/custom', { query: { a: 'b c' }, body: { x: 1 } });
    expect(calls[0]!.url).toBe('http://x.test/custom?a=b%20c');
    expect(calls[0]!.body).toEqual({ x: 1 });
  });

  it('request supports PUT (the server replaces role permissions with PUT /roles/{id}/permissions)', async () => {
    const { client, calls } = setup(() => ({ body: { data: [] } }));
    await client.request('PUT', '/roles/public/permissions', { body: [] });
    expect(calls[0]).toMatchObject({ method: 'PUT', path: '/roles/public/permissions', body: [] });
  });

  it('merges client and request headers', async () => {
    const mock = mockFetch(() => ({ body: { data: [] } }));
    const client = createClient({ url: 'http://x.test', fetch: mock.fetch, headers: { 'x-a': '1', 'x-b': '1' } });
    await client.items('a').list({}, { headers: { 'x-b': '2' } });
    expect(mock.calls[0]!.headers).toMatchObject({ 'x-a': '1', 'x-b': '2' });
  });
});
