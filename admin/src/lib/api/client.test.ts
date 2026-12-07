import { describe, expect, it, vi } from 'vitest';
import { createClient, type FetchLike } from './client';
import {
  ApiError,
  ConfirmationRequiredError,
  NetworkError,
  ProtocolError,
  RateLimitedError,
  SessionExpiredError
} from './errors';
import { TokenStore, type StorageLike } from './tokens';

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' }
  });
}

function setup(respond: (url: string, init?: RequestInit) => Response | Promise<Response>) {
  const calls: { url: string; init?: RequestInit }[] = [];
  const fetch: FetchLike = async (url, init) => {
    calls.push({ url, init });
    return respond(url, init);
  };
  return { client: createClient({ baseUrl: 'http://x.test/', fetch }), calls };
}

const schema = {
  version: 3,
  node_id: 'n1',
  collections: [
    {
      name: 'a',
      fields: [{ name: 'f', type: 'string', nullable: false, unique: false, default: null }]
    }
  ]
};
/** A phase 0 change response (see docs/api-phase0.md). */
function change(over: Record<string, unknown> = {}) {
  return {
    node_id: 'n1',
    applied: true,
    dry_run: false,
    confirmation_required: false,
    version: 4,
    class: 'instant',
    operations: [
      { kind: 'create_table', class: 'instant', description: 'create table c_a', sql: ['CREATE TABLE "c_a" ()', 'CREATE INDEX i'] }
    ],
    collection: null,
    ...over
  };
}

function memoryStorage(initial: Record<string, string> = {}): StorageLike {
  const m = new Map(Object.entries(initial));
  return {
    getItem: (k) => m.get(k) ?? null,
    setItem: (k, v) => void m.set(k, v),
    removeItem: (k) => void m.delete(k)
  };
}

const pair = (n: number) => ({
  data: { access_token: `at${n}`, refresh_token: `ochna_rt_${n}`, expires_in: 900 }
});
const me = {
  data: {
    id: 'u1',
    email: 'a@example.com',
    first_name: 'Ada',
    last_name: null,
    role: { id: 'r1', name: 'Admin' },
    admin: true,
    app_access: true
  }
};
const err = (code: string, message = code, details?: unknown) => ({ error: { code, message, details } });

function authSetup(respond: (url: string, init?: RequestInit) => Response | Promise<Response>, refresh = 'ochna_rt_0') {
  const calls: { url: string; init?: RequestInit }[] = [];
  const fetch: FetchLike = async (url, init) => {
    calls.push({ url, init });
    return respond(url, init);
  };
  const tokens = new TokenStore(memoryStorage(refresh ? { 'ochna.refresh_token': refresh } : {}));
  const client = createClient({ baseUrl: 'http://x.test', fetch, tokens });
  return { client, calls, tokens };
}
const authHeader = (c?: { init?: RequestInit }) => (c?.init?.headers as Record<string, string>)?.Authorization;

describe('OchnaClient', () => {
  it('GET /health and strips trailing slash from base url', async () => {
    const { client, calls } = setup(() => jsonResponse(200, { status: 'ok' }));
    await expect(client.health()).resolves.toEqual({ status: 'ok' });
    expect(calls[0].url).toBe('http://x.test/health');
    expect(calls[0].init?.method).toBe('GET');
  });

  it('rejects an unexpected health body', async () => {
    const { client } = setup(() => jsonResponse(200, { status: 'degraded' }));
    await expect(client.health()).rejects.toBeInstanceOf(ProtocolError);
  });

  it('GET /schema returns the typed schema', async () => {
    const { client } = setup(() => jsonResponse(200, schema));
    const s = await client.getSchema();
    expect(s.version).toBe(3);
    expect(s.node_id).toBe('n1');
    expect(s.collections[0].fields[0].type).toBe('string');
  });

  it('rejects a malformed schema', async () => {
    const { client } = setup(() => jsonResponse(200, { version: 'x' }));
    await expect(client.getSchema()).rejects.toBeInstanceOf(ProtocolError);
    const bad = setup(() =>
      jsonResponse(200, { ...schema, collections: [{ name: 'a', fields: [{ name: 'f', type: 'nope' }] }] })
    );
    await expect(bad.client.getSchema()).rejects.toBeInstanceOf(ProtocolError);
  });

  it('parses operations[] (kind, sql array) from a change response', async () => {
    const { client, calls } = setup(() => jsonResponse(200, change({ dry_run: true, applied: false })));
    const res = await client.createCollection({ name: 'a', fields: [{ name: 'f', type: 'string' }] }, { dryRun: true });
    expect(res.dryRun).toBe(true);
    expect(res.plan).toEqual([
      { op: 'create_table', description: 'create table c_a', sql: 'CREATE TABLE "c_a" ();\nCREATE INDEX i', class: 'instant' }
    ]);
    expect(calls[0].url).toBe('http://x.test/schema/collections?dry_run=true');
    expect(calls[0].init?.method).toBe('POST');
    expect(JSON.parse(calls[0].init?.body as string)).toEqual({ name: 'a', fields: [{ name: 'f', type: 'string' }] });
  });

  it('sends confirm:true only when confirmed', async () => {
    const { client, calls } = setup(() => jsonResponse(201, change()));
    await client.createCollection({ name: 'a', fields: [] }, { confirm: true });
    expect(calls[0].url).toBe('http://x.test/schema/collections');
    expect(JSON.parse(calls[0].init?.body as string).confirm).toBe(true);
  });

  it('maps 409 confirmation_required (full change response) to ConfirmationRequiredError', async () => {
    const operations = [{ kind: 'drop_table', class: 'destructive', description: 'drop', sql: ['DROP TABLE c_a'] }];
    const { client } = setup(() =>
      jsonResponse(409, change({ applied: false, confirmation_required: true, class: 'destructive', operations, error: { code: 'confirmation_required', message: 'confirm needed' } }))
    );
    const e = await client.deleteCollection('a').catch((x: unknown) => x);
    expect(e).toBeInstanceOf(ConfirmationRequiredError);
    expect((e as ConfirmationRequiredError).plan[0]).toMatchObject({ op: 'drop_table', class: 'destructive' });
    expect((e as ConfirmationRequiredError).status).toBe(409);
    expect((e as Error).message).toBe('confirm needed');
  });

  it('deletes with ?confirm=true as a query flag and encodes the name', async () => {
    const { client, calls } = setup(() => jsonResponse(200, change()));
    await client.deleteCollection('a b', { confirm: true });
    expect(calls[0].url).toBe('http://x.test/schema/collections/a%20b?confirm=true');
    expect(calls[0].init?.method).toBe('DELETE');
    expect(calls[0].init?.body).toBeUndefined();
  });

  it('a 409 conflict is a plain ApiError', async () => {
    const { client } = setup(() => jsonResponse(409, err('conflict', 'collection exists')));
    const e = (await client.createCollection({ name: 'a', fields: [] }).catch((x: unknown) => x)) as ApiError;
    expect(e).toBeInstanceOf(ApiError);
    expect(e).not.toBeInstanceOf(ConfirmationRequiredError);
    expect(e.code).toBe('conflict');
    expect(e.message).toBe('collection exists');
  });

  it('exposes status, code and details of error bodies', async () => {
    const { client } = setup(() => jsonResponse(400, err('invalid_value', 'bad value', { field: 'views' })));
    const e = (await client.getItem('a', 'x').catch((x: unknown) => x)) as ApiError;
    expect(e.status).toBe(400);
    expect(e.code).toBe('invalid_value');
    expect(e.details).toEqual({ field: 'views' });
  });

  it('copes with non-JSON error bodies', async () => {
    const { client } = setup(() => new Response('upstream exploded', { status: 502 }));
    const e = (await client.getSchema().catch((x: unknown) => x)) as ApiError;
    expect(e).toBeInstanceOf(ApiError);
    expect(e.status).toBe(502);
    expect(e.message).toBe('upstream exploded');
  });

  it('wraps fetch failures in NetworkError', async () => {
    const { client } = setup(() => {
      throw new TypeError('Failed to fetch');
    });
    const e = await client.health().catch((x: unknown) => x);
    expect(e).toBeInstanceOf(NetworkError);
    expect((e as Error).message).toBe('Failed to fetch');
  });

  it('times out slow requests as NetworkError', async () => {
    vi.useFakeTimers();
    try {
      const fetch: FetchLike = (_url, init) =>
        new Promise((_resolve, reject) => {
          init?.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')));
        });
      const client = createClient({ baseUrl: 'http://x.test', fetch, timeoutMs: 50 });
      const p = client.health().catch((x: unknown) => x);
      await vi.advanceTimersByTimeAsync(60);
      const e = await p;
      expect(e).toBeInstanceOf(NetworkError);
      expect((e as Error).message).toMatch(/timed out/);
    } finally {
      vi.useRealTimers();
    }
  });

  it('rejects a change response with an unknown step class', async () => {
    const { client } = setup(() => jsonResponse(200, change({ operations: [{ kind: 'x', sql: ['y'], class: 'weird' }] })));
    await expect(client.createCollection({ name: 'a', fields: [] }, { dryRun: true })).rejects.toBeInstanceOf(ProtocolError);
  });
});

describe('auth', () => {
  it('login stores tokens, then loads /users/me with the bearer token', async () => {
    const { client, calls, tokens } = authSetup((url) =>
      url.endsWith('/auth/login') ? jsonResponse(200, pair(1)) : jsonResponse(200, me), ''
    );
    const user = await client.login('a@example.com', 'pw');
    expect(user.email).toBe('a@example.com');
    expect(JSON.parse(calls[0].init?.body as string)).toEqual({ email: 'a@example.com', password: 'pw' });
    expect(authHeader(calls[0])).toBeUndefined();
    expect(calls[1].url).toBe('http://x.test/users/me');
    expect(authHeader(calls[1])).toBe('Bearer at1');
    expect(tokens.access).toBe('at1');
    expect(tokens.refresh).toBe('ochna_rt_1');
  });

  it('login with wrong credentials is a plain 401 ApiError and stores nothing', async () => {
    const { client, tokens } = authSetup(() => jsonResponse(401, err('invalid_credentials', 'invalid email or password')), '');
    const e = await client.login('a@example.com', 'x').catch((x: unknown) => x);
    expect(e).toBeInstanceOf(ApiError);
    expect(e).not.toBeInstanceOf(SessionExpiredError);
    expect((e as ApiError).code).toBe('invalid_credentials');
    expect(tokens.access).toBeNull();
  });

  it('login 429 carries Retry-After', async () => {
    const { client } = authSetup(
      () => new Response(JSON.stringify(err('too_many_attempts', 'slow down', { retry_after: 30 })), { status: 429, headers: { 'Retry-After': '42' } }),
      ''
    );
    const e = (await client.login('a@example.com', 'x').catch((x: unknown) => x)) as RateLimitedError;
    expect(e).toBeInstanceOf(RateLimitedError);
    expect(e.status).toBe(429);
    expect(e.retryAfter).toBe(42);
  });

  it('429 falls back to details.retry_after, then to 1 second', async () => {
    const a = authSetup(() => jsonResponse(429, err('too_many_attempts', 'x', { retry_after: 7 })), '');
    expect(((await a.client.login('a', 'b').catch((x: unknown) => x)) as RateLimitedError).retryAfter).toBe(7);
    const b = authSetup(() => jsonResponse(429, err('too_many_attempts', 'x')), '');
    expect(((await b.client.login('a', 'b').catch((x: unknown) => x)) as RateLimitedError).retryAfter).toBe(1);
  });

  it('refreshes once on token_expired and retries with the new token', async () => {
    let n = 0;
    const { client, calls, tokens } = authSetup((url, init) => {
      if (url.endsWith('/auth/refresh')) return jsonResponse(200, pair(2));
      n++;
      return (init?.headers as Record<string, string>).Authorization === 'Bearer at2'
        ? jsonResponse(200, { data: [] })
        : jsonResponse(401, err('token_expired'));
    });
    tokens.set({ access_token: 'at1', refresh_token: 'ochna_rt_1' });
    await expect(client.listRoles()).resolves.toEqual([]);
    expect(n).toBe(2);
    const refresh = calls.find((c) => c.url.endsWith('/auth/refresh'));
    expect(JSON.parse(refresh?.init?.body as string)).toEqual({ refresh_token: 'ochna_rt_1' });
    expect(tokens.access).toBe('at2');
    expect(tokens.refresh).toBe('ochna_rt_2');
  });

  it('concurrent expired requests share a single refresh call', async () => {
    const { client, calls, tokens } = authSetup(async (url, init) => {
      if (url.endsWith('/auth/refresh')) {
        await new Promise((r) => setTimeout(r, 5));
        return jsonResponse(200, pair(2));
      }
      return (init?.headers as Record<string, string>).Authorization === 'Bearer at2'
        ? jsonResponse(200, { data: [] })
        : jsonResponse(401, err('token_expired'));
    });
    tokens.set({ access_token: 'at1', refresh_token: 'ochna_rt_1' });
    await Promise.all([client.listRoles(), client.listUsers(), client.listTokens()]);
    expect(calls.filter((c) => c.url.endsWith('/auth/refresh'))).toHaveLength(1);
  });

  it('a rejected refresh ends the session: tokens cleared, onAuthLost fired, SessionExpiredError', async () => {
    const { client, tokens } = authSetup((url) =>
      url.endsWith('/auth/refresh') ? jsonResponse(401, err('token_invalid')) : jsonResponse(401, err('token_expired'))
    );
    tokens.set({ access_token: 'at1', refresh_token: 'ochna_rt_1' });
    const lost = vi.fn();
    client.onAuthLost = lost;
    await expect(client.listRoles()).rejects.toBeInstanceOf(SessionExpiredError);
    expect(lost).toHaveBeenCalledTimes(1);
    expect(tokens.access).toBeNull();
    expect(tokens.refresh).toBeNull();
  });

  it('token_invalid does not try to refresh', async () => {
    const { client, calls, tokens } = authSetup(() => jsonResponse(401, err('token_invalid')));
    tokens.set({ access_token: 'at1', refresh_token: 'ochna_rt_1' });
    await expect(client.listRoles()).rejects.toBeInstanceOf(SessionExpiredError);
    expect(calls).toHaveLength(1);
  });

  it('does not loop when the refreshed token is also rejected', async () => {
    const { client, calls, tokens } = authSetup((url) =>
      url.endsWith('/auth/refresh') ? jsonResponse(200, pair(2)) : jsonResponse(401, err('token_expired'))
    );
    tokens.set({ access_token: 'at1', refresh_token: 'ochna_rt_1' });
    await expect(client.listRoles()).rejects.toBeInstanceOf(SessionExpiredError);
    expect(calls.filter((c) => c.url.endsWith('/roles'))).toHaveLength(2);
  });

  it('a network failure during refresh keeps the tokens', async () => {
    const { client, tokens } = authSetup((url) => {
      if (url.endsWith('/auth/refresh')) throw new TypeError('offline');
      return jsonResponse(401, err('token_expired'));
    });
    tokens.set({ access_token: 'at1', refresh_token: 'ochna_rt_1' });
    await expect(client.listRoles()).rejects.toBeInstanceOf(NetworkError);
    expect(tokens.refresh).toBe('ochna_rt_1');
  });

  it('logout revokes the refresh token and clears locally even if the server is down', async () => {
    const ok = authSetup(() => new Response(null, { status: 204 }), 'ochna_rt_9');
    await ok.client.logout();
    expect(ok.calls[0].url).toBe('http://x.test/auth/logout');
    expect(JSON.parse(ok.calls[0].init?.body as string)).toEqual({ refresh_token: 'ochna_rt_9' });
    expect(ok.tokens.refresh).toBeNull();
    const down = authSetup(() => {
      throw new TypeError('offline');
    }, 'ochna_rt_9');
    await expect(down.client.logout()).resolves.toBeUndefined();
    expect(down.tokens.refresh).toBeNull();
  });

  it('restore: null without a refresh token, the user with one, null when refused', async () => {
    const none = authSetup(() => jsonResponse(200, me), '');
    await expect(none.client.restore()).resolves.toBeNull();
    expect(none.calls).toHaveLength(0);

    const good = authSetup((url) => (url.endsWith('/auth/refresh') ? jsonResponse(200, pair(3)) : jsonResponse(200, me)));
    await expect(good.client.restore()).resolves.toMatchObject({ email: 'a@example.com', admin: true });

    const refused = authSetup(() => jsonResponse(401, err('token_expired')));
    await expect(refused.client.restore()).resolves.toBeNull();
    expect(refused.tokens.refresh).toBeNull();
  });

  it('an anonymous 401 keeps its code and does not fire onAuthLost', async () => {
    const { client } = authSetup(() => jsonResponse(401, err('unauthenticated', 'sign in')), '');
    const lost = vi.fn();
    client.onAuthLost = lost;
    const e = (await client.getSchema().catch((x: unknown) => x)) as ApiError;
    expect(e).toBeInstanceOf(ApiError);
    expect(e).not.toBeInstanceOf(SessionExpiredError);
    expect(e.code).toBe('unauthenticated');
    expect(lost).not.toHaveBeenCalled();
  });

  it('keeps the refresh token in memory when there is no storage', () => {
    const t = new TokenStore(null);
    t.set({ access_token: 'a', refresh_token: 'r' });
    expect(t.refresh).toBe('r');
    t.clear();
    expect(t.refresh).toBeNull();
  });

  it('prefers the stored refresh token (another tab may have rotated it)', () => {
    const storage = memoryStorage();
    const t = new TokenStore(storage);
    t.set({ access_token: 'a', refresh_token: 'r1' });
    storage.setItem('ochna.refresh_token', 'r2');
    expect(t.refresh).toBe('r2');
  });
});

describe('items', () => {
  it('builds the list query: fields, filter JSON, sort, paging and total_count', async () => {
    const { client, calls } = setup(() => jsonResponse(200, { data: [{ id: '1' }], meta: { total_count: 42 } }));
    const res = await client.listItems('article', {
      fields: ['id', 'title'],
      filter: { title: { _contains: 'a&b' } },
      sort: ['-created_at', 'title'],
      limit: 25,
      offset: 50
    });
    expect(res.total).toBe(42);
    expect(res.data).toHaveLength(1);
    const url = new URL(calls[0].url);
    expect(url.pathname).toBe('/items/article');
    expect(url.searchParams.get('fields')).toBe('id,title');
    expect(JSON.parse(url.searchParams.get('filter') as string)).toEqual({ title: { _contains: 'a&b' } });
    expect(url.searchParams.get('sort')).toBe('-created_at,title');
    expect(url.searchParams.get('limit')).toBe('25');
    expect(url.searchParams.get('offset')).toBe('50');
    expect(url.searchParams.get('meta')).toBe('total_count');
  });

  it('omits empty filter and sort; total is null without meta', async () => {
    const { client, calls } = setup(() => jsonResponse(200, { data: [] }));
    const res = await client.listItems('article', { filter: {}, sort: [], totalCount: false });
    expect(res.total).toBeNull();
    expect(calls[0].url).toBe('http://x.test/items/article');
  });

  it('CRUD uses the contract paths and bodies', async () => {
    const { client, calls } = setup((url, init) =>
      init?.method === 'DELETE' ? new Response(null, { status: 204 }) : jsonResponse(200, { data: { id: 'i 1' } })
    );
    await client.createItem('article', { title: 'x' });
    await client.updateItem('article', 'i 1', { title: 'y' });
    await client.getItem('article', 'i 1');
    await client.deleteItem('article', 'i 1');
    await client.deleteItems('article', ['a', 'b']);
    expect(calls.map((c) => `${c.init?.method} ${c.url.replace('http://x.test', '')}`)).toEqual([
      'POST /items/article',
      'PATCH /items/article/i%201',
      'GET /items/article/i%201',
      'DELETE /items/article/i%201',
      'DELETE /items/article'
    ]);
    expect(JSON.parse(calls[4].init?.body as string)).toEqual({ keys: ['a', 'b'] });
  });

  it('deleteItems with no ids sends nothing', async () => {
    const { client, calls } = setup(() => new Response(null, { status: 204 }));
    await client.deleteItems('article', []);
    expect(calls).toHaveLength(0);
  });
});

describe('administration', () => {
  it('roles and permissions', async () => {
    const { client, calls } = setup(() => jsonResponse(200, { data: [] }));
    await client.listRoles();
    await client.getPermissions('public');
    await client.setPermissions('r1', [
      { collection: 'a', action: 'read', fields: null, filter: null, validation: null, presets: null }
    ]);
    expect(calls.map((c) => `${c.init?.method} ${c.url.replace('http://x.test', '')}`)).toEqual([
      'GET /roles',
      'GET /roles/public/permissions',
      'PUT /roles/r1/permissions'
    ]);
    expect(JSON.parse(calls[2].init?.body as string)).toHaveLength(1);
  });

  it('users: list paging, create without password, patch', async () => {
    const { client, calls } = setup(() => jsonResponse(200, { data: [] }));
    await client.listUsers({ limit: 10, offset: 20 });
    await client.createUser({ email: 'x@example.com' });
    await client.updateUser('u1', { status: 'suspended' });
    expect(calls[0].url).toBe('http://x.test/users?limit=10&offset=20');
    expect(JSON.parse(calls[1].init?.body as string)).toEqual({ email: 'x@example.com' });
    expect(calls[2].init?.method).toBe('PATCH');
  });

  it('tokens: create returns the secret, list can filter by user, revoke deletes', async () => {
    const created = { id: 't1', user_id: 'u1', name: 'ci', prefix: 'ab12cd34', created_at: 'x', expires_at: null, last_used_at: null, revoked_at: null, token: 'ochna_pat_secret' };
    const { client, calls } = setup((_u, init) =>
      init?.method === 'DELETE' ? new Response(null, { status: 204 }) : jsonResponse(init?.method === 'POST' ? 201 : 200, { data: init?.method === 'POST' ? created : [] })
    );
    expect((await client.createToken({ name: 'ci' })).token).toBe('ochna_pat_secret');
    await client.listTokens('u1');
    await client.revokeToken('t1');
    expect(calls[1].url).toBe('http://x.test/tokens?user_id=u1');
    expect(calls[2].url).toBe('http://x.test/tokens/t1');
  });

  it('rejects a token response without a secret', async () => {
    const { client } = setup(() => jsonResponse(201, { data: { id: 't1' } }));
    await expect(client.createToken({ name: 'ci' })).rejects.toBeInstanceOf(ProtocolError);
  });

  it('a non-enveloped success body is a ProtocolError', async () => {
    const { client } = setup(() => jsonResponse(200, [1]));
    await expect(client.listRoles()).rejects.toBeInstanceOf(ProtocolError);
  });
});
