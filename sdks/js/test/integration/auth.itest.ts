import { describe, expect, it } from 'vitest';
import { NetworkError, OchnaError, TimeoutError, createClient } from '../../src/index.js';
import { ADMIN_EMAIL, ADMIN_PASSWORD, enabled, sleep, uid, url } from './env.js';
import { adminClient, createApiToken, createUser } from './fixtures.js';

async function failure(p: Promise<unknown>): Promise<OchnaError> {
  try {
    await p;
  } catch (e) {
    expect(e).toBeInstanceOf(OchnaError);
    return e as OchnaError;
  }
  throw new Error('expected the promise to reject');
}

describe.skipIf(!enabled)('auth against the real server', () => {
  it('logs in and stores the token pair', async () => {
    const client = createClient({ url: url() });
    const tokens = await client.auth.login({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD });
    expect(tokens.accessToken.split('.')).toHaveLength(3); // a JWT
    expect(tokens.refreshToken).toMatch(/^ochna_rt_/);
    expect(tokens.expiresAt).toBeGreaterThan(Date.now());
    expect(await client.auth.getTokens()).toEqual(tokens);
  });

  it('maps wrong credentials to 401 invalid_credentials (unknown user and wrong password alike)', async () => {
    const client = createClient({ url: url() });
    const wrong = await failure(client.auth.login({ email: ADMIN_EMAIL, password: 'not the password' }));
    const unknown = await failure(client.auth.login({ email: `nobody-${uid()}@example.com`, password: 'x' }));
    for (const e of [wrong, unknown]) {
      expect(e.status).toBe(401);
      expect(e.code).toBe('invalid_credentials');
    }
    expect(wrong.message).toBe(unknown.message);
    expect(await client.auth.getTokens()).toBeNull();
  });

  it('throttles repeated failures with 429 too_many_attempts and details.retry_after', async () => {
    const client = createClient({ url: url() });
    const email = `throttle-${uid()}@example.com`;
    let error: OchnaError | undefined;
    for (let i = 0; i < 10 && !error; i++) {
      const e = await failure(client.auth.login({ email, password: 'wrong' }));
      if (e.code === 'too_many_attempts') error = e;
      else expect(e.code).toBe('invalid_credentials');
    }
    expect(error?.status).toBe(429);
    expect((error?.details as { retry_after: number }).retry_after).toBeGreaterThanOrEqual(1);
  });

  it('me() returns the profile with role {id, name}, admin and app_access', async () => {
    const client = await adminClient();
    const me = await client.auth.me();
    expect(me).toMatchObject({
      email: ADMIN_EMAIL,
      first_name: null,
      last_name: null,
      role: { name: 'Administrator' },
      admin: true,
      app_access: true
    });
    expect(typeof me.id).toBe('string');
    expect(typeof me.role?.id).toBe('string');
  });

  it('me() of a user without role has role null and no access flags', async () => {
    const admin = await adminClient();
    const user = await createUser(admin, { role: null });
    const me = await user.client.auth.me();
    expect(me).toMatchObject({ email: user.email, role: null, admin: false, app_access: false });
  });

  it('me() without a session is 401 unauthenticated', async () => {
    const e = await failure(createClient({ url: url() }).auth.me());
    expect([e.status, e.code]).toEqual([401, 'unauthenticated']);
  });

  it('refresh() rotates the refresh token; reusing the old one revokes the whole session', async () => {
    const client = createClient({ url: url() });
    const first = await client.auth.login({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD });
    const second = await client.auth.refresh();
    expect(second.refreshToken).toMatch(/^ochna_rt_/);
    expect(second.refreshToken).not.toBe(first.refreshToken);
    expect(second.accessToken).not.toBe(first.accessToken);
    expect(await client.auth.getTokens()).toEqual(second);
    await client.auth.me(); // the new access token works

    // Replaying the first (already used) refresh token is theft: 401 token_invalid ...
    const thief = createClient({ url: url() });
    await thief.auth.setTokens({ accessToken: first.accessToken, refreshToken: first.refreshToken });
    const replay = await failure(thief.auth.refresh());
    expect([replay.status, replay.code]).toEqual([401, 'token_invalid']);
    expect(await thief.auth.getTokens()).toBeNull(); // the SDK dropped the rejected session

    // ... and also kills the legitimate descendant.
    const e = await failure(client.auth.refresh());
    expect([e.status, e.code]).toEqual([401, 'token_invalid']);
  });

  it('refresh() without a stored refresh token fails locally with no_refresh_token', async () => {
    const e = await failure(createClient({ url: url() }).auth.refresh());
    expect([e.status, e.code]).toEqual([0, 'no_refresh_token']);
  });

  it('logout() revokes the session on the server and clears local tokens', async () => {
    const client = createClient({ url: url() });
    const tokens = await client.auth.login({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD });
    await client.auth.logout();
    expect(await client.auth.getTokens()).toBeNull();

    const other = createClient({ url: url() });
    await other.auth.setTokens({ accessToken: tokens.accessToken, refreshToken: tokens.refreshToken });
    const e = await failure(other.auth.refresh());
    expect([e.status, e.code]).toEqual([401, 'token_invalid']);
    await client.auth.logout(); // idempotent without a session
  });

  it('POST /auth/logout accepts unknown tokens silently (204, empty body)', async () => {
    const client = createClient({ url: url() });
    const body = await client.request('POST', '/auth/logout', { body: { refresh_token: 'ochna_rt_nonsense' } });
    expect(body).toBeUndefined();
  });

  it('a garbage access token is 401 token_invalid and is not refreshed', async () => {
    let refreshes = 0;
    const client = createClient({
      url: url(),
      fetch: (input, init) => {
        if (input.endsWith('/auth/refresh')) refreshes++;
        return fetch(input, init);
      }
    });
    await client.auth.setTokens({ accessToken: 'not-a-jwt', refreshToken: 'ochna_rt_whatever' });
    const e = await failure(client.auth.me());
    expect([e.status, e.code]).toEqual([401, 'token_invalid']);
    expect(refreshes).toBe(0);
  });

  it('a suspended user cannot log in (indistinguishable from wrong credentials)', async () => {
    const admin = await adminClient();
    const user = await createUser(admin);
    await admin.request('PATCH', `/users/${user.id}`, { body: { status: 'suspended' } });
    const e = await failure(createClient({ url: url() }).auth.login({ email: user.email, password: user.password }));
    expect([e.status, e.code]).toEqual([401, 'invalid_credentials']);
    // the existing refresh token no longer works either (sessions end on suspension)
    const tokens = await user.client.auth.getTokens();
    const stale = createClient({ url: url() });
    await stale.auth.setTokens({ accessToken: tokens!.accessToken, refreshToken: tokens!.refreshToken });
    const r = await failure(stale.auth.refresh());
    expect(r.status).toBe(401);
  });
});

describe.skipIf(!enabled)('transport behaviour against the real server', () => {
  it('a tiny timeout raises TimeoutError (a NetworkError); an abort rethrows the abort reason', async () => {
    const client = createClient({ url: url() });
    const credentials = { email: ADMIN_EMAIL, password: ADMIN_PASSWORD };
    await expect(client.auth.login(credentials, { timeout: 1 })).rejects.toBeInstanceOf(TimeoutError);
    await expect(client.auth.login(credentials, { timeout: 1 })).rejects.toBeInstanceOf(NetworkError);
    const ac = new AbortController();
    const pending = client.auth.login(credentials, { signal: ac.signal });
    ac.abort(new Error('stop'));
    await expect(pending).rejects.toThrow('stop');
    expect(await client.auth.getTokens()).toBeNull();
  });

  it('an unreachable server is a NetworkError, not an OchnaError', async () => {
    const e = await createClient({ url: 'http://127.0.0.1:1' })
      .items('x')
      .list()
      .catch((error: unknown) => error);
    expect(e).toBeInstanceOf(NetworkError);
    expect(e).not.toBeInstanceOf(OchnaError);
  });

  it('a base URL with trailing slashes works', async () => {
    const client = createClient({ url: `${url()}///` });
    await client.auth.login({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD });
    expect((await client.auth.me()).email).toBe(ADMIN_EMAIL);
  });
});

describe.skipIf(!enabled)('API token authentication against the real server', () => {
  it('a static API token authenticates as the owning user and is never refreshed', async () => {
    const admin = await adminClient();
    const me = await admin.auth.me();
    const { token } = await createApiToken(admin, me.id);
    expect(token).toMatch(/^ochna_pat_/);

    let refreshes = 0;
    const client = createClient({
      url: url(),
      token,
      fetch: (input, init) => {
        if (input.endsWith('/auth/refresh')) refreshes++;
        return fetch(input, init);
      }
    });
    expect((await client.auth.me()).email).toBe(ADMIN_EMAIL);
    expect(await client.items('e2e_article').count()).toBeGreaterThanOrEqual(0);
    expect(refreshes).toBe(0);
  });

  it('a revoked API token is 401 token_invalid', async () => {
    const admin = await adminClient();
    const me = await admin.auth.me();
    const { id, token } = await createApiToken(admin, me.id);
    const client = createClient({ url: url(), token });
    await client.auth.me();
    await admin.request('DELETE', `/tokens/${id}`);
    const e = await failure(client.auth.me());
    expect([e.status, e.code]).toEqual([401, 'token_invalid']);
  });

  it('an expired API token is 401 token_expired and the SDK does not try to refresh it', async () => {
    const admin = await adminClient();
    const me = await admin.auth.me();
    const { token } = await createApiToken(admin, me.id, { expires_at: new Date(Date.now() + 1500).toISOString() });
    let refreshes = 0;
    const client = createClient({
      url: url(),
      token,
      fetch: (input, init) => {
        if (input.endsWith('/auth/refresh')) refreshes++;
        return fetch(input, init);
      }
    });
    await client.auth.me();
    await sleep(2200);
    const e = await failure(client.auth.me());
    expect([e.status, e.code]).toEqual([401, 'token_expired']);
    expect(refreshes).toBe(0);
  });

  it('a user session wins over the static token option', async () => {
    const admin = await adminClient();
    const user = await createUser(admin, { role: null });
    const me = await admin.auth.me();
    const { token } = await createApiToken(admin, me.id);
    const client = createClient({ url: url(), token });
    await client.auth.login({ email: user.email, password: user.password });
    expect((await client.auth.me()).email).toBe(user.email);
    await client.auth.logout();
    expect((await client.auth.me()).email).toBe(ADMIN_EMAIL); // falls back to the static token
  });
});
