// Automatic refresh on 401 token_expired, against a node whose access tokens live 1 second and
// refresh tokens 6 seconds (see OCHNA_E2E_SHORT_URL in env.ts).
import { describe, expect, it } from 'vitest';
import { OchnaError, createClient, type FetchLike, type Tokens } from '../../src/index.js';
import { ADMIN_EMAIL, ADMIN_PASSWORD, enabled, shortUrl, sleep } from './env.js';

function counting(): { fetch: FetchLike; refreshes: () => number; urls: string[] } {
  const urls: string[] = [];
  return {
    urls,
    refreshes: () => urls.filter((u) => u.endsWith('/auth/refresh')).length,
    fetch: (input, init) => {
      urls.push(input);
      return fetch(input, init);
    }
  };
}

describe.skipIf(!enabled)('token_expired handling against the real server', () => {
  it('login reports the short expires_in', async () => {
    const client = createClient({ url: shortUrl() });
    const tokens = await client.auth.login({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD });
    expect(tokens.expiresAt! - Date.now()).toBeLessThanOrEqual(1000);
  });

  it('refreshes once and retries when the access token has expired, then keeps the new tokens', async () => {
    const spy = counting();
    const seen: Tokens[] = [];
    const client = createClient({
      url: shortUrl(),
      fetch: spy.fetch,
      onTokenRefresh: (t) => void seen.push(t)
    });
    const first = await client.auth.login({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD });
    await sleep(2100);

    // raw check of what the SDK reacts to: the server says token_expired
    const raw = await fetch(`${shortUrl()}/users/me`, { headers: { authorization: `Bearer ${first.accessToken}` } });
    expect(raw.status).toBe(401);
    expect(((await raw.json()) as { error: { code: string } }).error.code).toBe('token_expired');

    const me = await client.auth.me();
    expect(me.email).toBe(ADMIN_EMAIL);
    expect(spy.refreshes()).toBe(1);
    expect(seen).toHaveLength(1);
    const now = await client.auth.getTokens();
    expect(now?.accessToken).not.toBe(first.accessToken);
    expect(now?.refreshToken).not.toBe(first.refreshToken);
  });

  it('concurrent requests that expire together share a single refresh (the refresh token is single use)', async () => {
    const spy = counting();
    const client = createClient({ url: shortUrl(), fetch: spy.fetch });
    await client.auth.login({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD });
    await sleep(2100);
    const results = await Promise.all(Array.from({ length: 6 }, () => client.items('e2e_article').count()));
    expect(results.every((n) => typeof n === 'number')).toBe(true);
    expect(spy.refreshes()).toBe(1);
    // the session is still alive (not revoked by a double use)
    await client.auth.me();
  });

  it('autoRefresh: false surfaces token_expired to the caller', async () => {
    const client = createClient({ url: shortUrl(), autoRefresh: false });
    await client.auth.login({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD });
    await sleep(2100);
    await expect(client.auth.me()).rejects.toMatchObject({ status: 401, code: 'token_expired' });
  });

  it('an expired refresh token ends the session: the original 401 is thrown with the refresh error as cause', async () => {
    const client = createClient({ url: shortUrl() });
    await client.auth.login({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD });
    await sleep(6500);
    let error: unknown;
    try {
      await client.auth.me();
    } catch (e) {
      error = e;
    }
    expect(error).toBeInstanceOf(OchnaError);
    const err = error as OchnaError;
    expect([err.status, err.code]).toEqual([401, 'token_expired']);
    expect((err.cause as OchnaError).status).toBe(401);
    expect((err.cause as OchnaError).code).toBe('token_expired');
    expect(await client.auth.getTokens()).toBeNull();
  });
});
