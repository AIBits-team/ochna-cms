import { describe, expect, it, vi } from 'vitest';
import {
  MemoryTokenStorage,
  NetworkError,
  OchnaError,
  createClient,
  webTokenStorage,
  type TokenStorage,
  type Tokens
} from '../src/index.js';
import { expired, mockFetch, tick, tokenReply, type Handler, type MockReply } from './helpers.js';

const user = { id: 'u1', email: 'a@b.c', first_name: 'A', last_name: null, role: { id: 'r1', name: 'Administrator' }, admin: true, app_access: true };

/** A server where `valid` is the set of accepted access tokens. */
function server(valid: Set<string>, extra?: Handler): Handler {
  let issued = 0;
  return async (req, n) => {
    if (req.path === '/auth/login') {
      issued++;
      valid.add(`a${issued}`);
      return tokenReply(`a${issued}`, `r${issued}`);
    }
    if (req.path === '/auth/refresh') {
      issued++;
      valid.add(`a${issued}`);
      await tick(5);
      return tokenReply(`a${issued}`, `r${issued}`);
    }
    if (extra) {
      const r = await extra(req, n);
      if (r as MockReply | undefined) return r;
    }
    const bearer = req.headers.authorization?.replace('Bearer ', '');
    if (!bearer || !valid.has(bearer)) return expired;
    return req.path === '/users/me' ? { body: { data: user } } : { body: { data: [] } };
  };
}

describe('auth.login / me / logout', () => {
  it('login stores tokens, sends credentials without auth header, and later requests use the access token', async () => {
    const mock = mockFetch(server(new Set()));
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    const before = Date.now();
    const tokens = await c.auth.login({ email: 'a@b.c', password: 'pw' });
    expect(tokens).toMatchObject({ accessToken: 'a1', refreshToken: 'r1' });
    expect(tokens.expiresAt).toBeGreaterThanOrEqual(before + 900_000);
    expect(mock.calls[0]).toMatchObject({
      method: 'POST',
      path: '/auth/login',
      body: { email: 'a@b.c', password: 'pw' }
    });
    expect(mock.calls[0]!.headers.authorization).toBeUndefined();

    expect(await c.auth.me()).toEqual(user);
    expect(mock.calls[1]).toMatchObject({ method: 'GET', path: '/users/me' });
    expect(mock.calls[1]!.headers.authorization).toBe('Bearer a1');
    expect(await c.auth.getTokens()).toMatchObject({ accessToken: 'a1' });
  });

  it('a failed login maps to OchnaError and does not try to refresh', async () => {
    const mock = mockFetch(() => ({
      status: 401,
      body: { error: { code: 'invalid_credentials', message: 'nope' } }
    }));
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await expect(c.auth.login({ email: 'a', password: 'b' })).rejects.toMatchObject({
      status: 401,
      code: 'invalid_credentials'
    });
    expect(mock.calls).toHaveLength(1);
    expect(await c.auth.getTokens()).toBeNull();
  });

  it('logout posts the refresh token and clears storage', async () => {
    const mock = mockFetch(server(new Set(), (req) => (req.path === '/auth/logout' ? { status: 204 } : (undefined as never))));
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await c.auth.login({ email: 'a', password: 'b' });
    await c.auth.logout();
    expect(mock.calls[1]).toMatchObject({ method: 'POST', path: '/auth/logout', body: { refresh_token: 'r1' } });
    expect(await c.auth.getTokens()).toBeNull();
  });

  it('logout clears local tokens even when the server call fails', async () => {
    const mock = mockFetch((req) =>
      req.path === '/auth/login' ? tokenReply('a1', 'r1') : { networkError: new TypeError('offline') }
    );
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await c.auth.login({ email: 'a', password: 'b' });
    await expect(c.auth.logout()).rejects.toBeInstanceOf(NetworkError);
    expect(await c.auth.getTokens()).toBeNull();
  });

  it('logout without a session makes no request', async () => {
    const mock = mockFetch(() => ({ status: 204 }));
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await c.auth.logout();
    expect(mock.calls).toHaveLength(0);
  });
});

describe('automatic refresh', () => {
  it('refreshes once on 401 token_expired and retries the request with the new token', async () => {
    const valid = new Set<string>();
    const mock = mockFetch(server(valid));
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await c.auth.login({ email: 'a', password: 'b' }); // a1
    valid.delete('a1'); // expires
    expect(await c.auth.me()).toEqual(user);
    expect(mock.calls.map((x) => x.path)).toEqual(['/auth/login', '/users/me', '/auth/refresh', '/users/me']);
    expect(mock.calls[2]!.body).toEqual({ refresh_token: 'r1' });
    expect(mock.calls[2]!.headers.authorization).toBeUndefined();
    expect(mock.calls[3]!.headers.authorization).toBe('Bearer a2');
    expect(await c.auth.getTokens()).toMatchObject({ accessToken: 'a2', refreshToken: 'r2' });
  });

  it('calls onTokenRefresh with the new tokens', async () => {
    const valid = new Set<string>();
    const mock = mockFetch(server(valid));
    const onTokenRefresh = vi.fn<(t: Tokens) => void>();
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch, onTokenRefresh });
    await c.auth.login({ email: 'a', password: 'b' });
    valid.clear();
    await c.auth.me();
    expect(onTokenRefresh).toHaveBeenCalledTimes(1);
    expect(onTokenRefresh.mock.calls[0]![0]).toMatchObject({ accessToken: 'a2', refreshToken: 'r2' });
  });

  it('single-flight: concurrent expired requests share one refresh', async () => {
    const valid = new Set<string>();
    const mock = mockFetch(server(valid));
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await c.auth.login({ email: 'a', password: 'b' });
    valid.clear();
    const results = await Promise.all(Array.from({ length: 10 }, () => c.items('a').list()));
    expect(results).toHaveLength(10);
    const refreshes = mock.calls.filter((x) => x.path === '/auth/refresh');
    expect(refreshes).toHaveLength(1);
    // 10 failed attempts + 10 retries, all retries on the new token
    const items = mock.calls.filter((x) => x.path === '/items/a');
    expect(items).toHaveLength(20);
    expect(items.slice(10).every((x) => x.headers.authorization === 'Bearer a2')).toBe(true);
  });

  it('does not refresh again for a request that failed with a token that was already replaced', async () => {
    // Request A is sent with a1 and answered 401 *after* another request's refresh completed.
    const valid = new Set<string>();
    let slowReplied = false;
    const handler = server(valid);
    const mock = mockFetch(async (req, n) => {
      if (req.path === '/items/slow' && !slowReplied) {
        slowReplied = true;
        await tick(60); // answered late
        return expired;
      }
      return handler(req, n);
    });
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await c.auth.login({ email: 'a', password: 'b' }); // a1
    const slow = c.items('slow').list(); // sent with a1, answered 401 late
    await tick(5);
    valid.delete('a1');
    await c.items('fast').list(); // 401 -> refresh -> a2
    await slow; // must retry with a2, without a second refresh
    expect(mock.calls.filter((x) => x.path === '/auth/refresh')).toHaveLength(1);
    const slowCalls = mock.calls.filter((x) => x.path === '/items/slow');
    expect(slowCalls.map((x) => x.headers.authorization)).toEqual(['Bearer a1', 'Bearer a2']);
  });

  it('retries only once: a second 401 is returned to the caller', async () => {
    const mock = mockFetch((req) => {
      if (req.path === '/auth/login') return tokenReply('a1', 'r1');
      if (req.path === '/auth/refresh') return tokenReply('a2', 'r2');
      return expired;
    });
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await c.auth.login({ email: 'a', password: 'b' });
    await expect(c.items('a').list()).rejects.toMatchObject({ status: 401, code: 'token_expired' });
    expect(mock.calls.filter((x) => x.path === '/auth/refresh')).toHaveLength(1);
    expect(mock.calls.filter((x) => x.path === '/items/a')).toHaveLength(2);
  });

  it('a rejected refresh token clears the session and surfaces the original 401 with the cause', async () => {
    const mock = mockFetch((req) => {
      if (req.path === '/auth/login') return tokenReply('a1', 'r1');
      if (req.path === '/auth/refresh') {
        return { status: 401, body: { error: { code: 'invalid_token', message: 'revoked' } } };
      }
      return expired;
    });
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await c.auth.login({ email: 'a', password: 'b' });
    const err = (await c.items('a').list().catch((e: unknown) => e)) as OchnaError;
    expect(err).toMatchObject({ status: 401, code: 'token_expired' });
    expect(err.cause).toMatchObject({ code: 'invalid_token' });
    expect(await c.auth.getTokens()).toBeNull();
  });

  it('a network failure during refresh keeps the session', async () => {
    const mock = mockFetch((req) => {
      if (req.path === '/auth/login') return tokenReply('a1', 'r1');
      if (req.path === '/auth/refresh') return { networkError: new TypeError('offline') };
      return expired;
    });
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await c.auth.login({ email: 'a', password: 'b' });
    await expect(c.items('a').list()).rejects.toBeInstanceOf(NetworkError);
    expect(await c.auth.getTokens()).toMatchObject({ refreshToken: 'r1' });
  });

  it('a 401 with another code does not trigger a refresh', async () => {
    const mock = mockFetch((req) =>
      req.path === '/auth/login'
        ? tokenReply('a1', 'r1')
        : { status: 401, body: { error: { code: 'invalid_token', message: 'bad' } } }
    );
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await c.auth.login({ email: 'a', password: 'b' });
    await expect(c.items('a').list()).rejects.toMatchObject({ code: 'invalid_token' });
    expect(mock.calls.some((x) => x.path === '/auth/refresh')).toBe(false);
  });

  it('a static API token is never refreshed', async () => {
    const mock = mockFetch(() => expired);
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch, token: 'api-token' });
    await expect(c.items('a').list()).rejects.toMatchObject({ status: 401, code: 'token_expired' });
    expect(mock.calls).toHaveLength(1);
  });

  it('autoRefresh: false disables the refresh', async () => {
    const mock = mockFetch((req) => (req.path === '/auth/login' ? tokenReply('a1', 'r1') : expired));
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch, autoRefresh: false });
    await c.auth.login({ email: 'a', password: 'b' });
    await expect(c.items('a').list()).rejects.toMatchObject({ status: 401 });
    expect(mock.calls.some((x) => x.path === '/auth/refresh')).toBe(false);
  });

  it('keeps the old refresh token when the server does not rotate it', async () => {
    const mock = mockFetch((req) => {
      if (req.path === '/auth/login') return tokenReply('a1', 'r1');
      if (req.path === '/auth/refresh') return { body: { data: { access_token: 'a2', expires_in: 60 } } };
      return { body: { data: user } };
    });
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await c.auth.login({ email: 'a', password: 'b' });
    expect(await c.auth.refresh()).toMatchObject({ accessToken: 'a2', refreshToken: 'r1' });
  });

  it('auth.refresh() without a session fails with no_refresh_token', async () => {
    const c = createClient({ url: 'http://x.test', fetch: mockFetch(() => ({})).fetch });
    await expect(c.auth.refresh()).rejects.toMatchObject({ code: 'no_refresh_token', status: 0 });
  });

  it('concurrent explicit refresh() calls share one request', async () => {
    const mock = mockFetch(server(new Set()));
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch });
    await c.auth.login({ email: 'a', password: 'b' });
    const [x, y] = await Promise.all([c.auth.refresh(), c.auth.refresh()]);
    expect(x).toEqual(y);
    expect(mock.calls.filter((r) => r.path === '/auth/refresh')).toHaveLength(1);
  });
});

describe('token storage', () => {
  it('uses a custom (async) storage', async () => {
    const store = new Map<string, Tokens | null>();
    const storage: TokenStorage = {
      get: () => Promise.resolve(store.get('t') ?? null),
      set: (t) => {
        store.set('t', t);
        return Promise.resolve();
      }
    };
    await storage.set({ accessToken: 'saved', refreshToken: 'r0' });
    const mock = mockFetch(() => ({ body: { data: [] } }));
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch, storage });
    await c.items('a').list();
    expect(mock.calls[0]!.headers.authorization).toBe('Bearer saved');
    await c.auth.setTokens(null);
    await c.items('a').list();
    expect(mock.calls[1]!.headers.authorization).toBeUndefined();
  });

  it('prefers the session over the static token', async () => {
    const storage = new MemoryTokenStorage();
    storage.set({ accessToken: 'session' });
    const mock = mockFetch(() => ({ body: { data: [] } }));
    const c = createClient({ url: 'http://x.test', fetch: mock.fetch, storage, token: 'static' });
    await c.items('a').list();
    expect(mock.calls[0]!.headers.authorization).toBe('Bearer session');
  });

  it('webTokenStorage round-trips and survives corrupt content', () => {
    const data = new Map<string, string>();
    const web = {
      getItem: (k: string) => data.get(k) ?? null,
      setItem: (k: string, v: string) => void data.set(k, v),
      removeItem: (k: string) => void data.delete(k)
    };
    const s = webTokenStorage(web, 'k');
    expect(s.get()).toBeNull();
    s.set({ accessToken: 'a', refreshToken: 'r' });
    expect(s.get()).toEqual({ accessToken: 'a', refreshToken: 'r' });
    data.set('k', '{not json');
    expect(s.get()).toBeNull();
    data.set('k', '{"x":1}');
    expect(s.get()).toBeNull();
    s.set(null);
    expect(data.has('k')).toBe(false);
  });
});
