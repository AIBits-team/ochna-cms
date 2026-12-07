import { describe, expect, it } from 'vitest';
import { NetworkError, OchnaError, TimeoutError, createClient, isNetworkError, isOchnaError } from '../src/index.js';
import { mockFetch } from './helpers.js';

function client(handler: Parameters<typeof mockFetch>[0], extra: { timeout?: number } = {}) {
  const mock = mockFetch(handler);
  return { c: createClient({ url: 'http://x.test', fetch: mock.fetch, ...extra }), calls: mock.calls };
}

describe('error mapping', () => {
  it('maps {error:{code,message,details}} to OchnaError', async () => {
    const { c } = client(() => ({
      status: 422,
      body: { error: { code: 'validation_error', message: 'bad title', details: { field: 'title' } } }
    }));
    const err = await c.items('a').create({}).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(OchnaError);
    expect(isOchnaError(err)).toBe(true);
    expect(err).toMatchObject({
      name: 'OchnaError',
      status: 422,
      code: 'validation_error',
      message: 'bad title',
      details: { field: 'title' }
    });
  });

  it('maps 404 and 409', async () => {
    const { c } = client((req) =>
      req.method === 'GET'
        ? { status: 404, body: { error: { code: 'not_found', message: 'no such item' } } }
        : { status: 409, body: { error: { code: 'conflict', message: 'dup' } } }
    );
    await expect(c.items('a').get('x')).rejects.toMatchObject({ status: 404, code: 'not_found' });
    await expect(c.items('a').create({})).rejects.toMatchObject({ status: 409, code: 'conflict' });
  });

  it('uses http_error for non-JSON error bodies (proxy pages)', async () => {
    const { c } = client(() => ({ status: 502, text: '<html>Bad gateway</html>' }));
    const err = (await c.items('a').list().catch((e: unknown) => e)) as OchnaError;
    expect(err).toBeInstanceOf(OchnaError);
    expect(err).toMatchObject({ status: 502, code: 'http_error' });
    expect(err.message).toContain('502');
  });

  it('tolerates error JSON with missing members', async () => {
    const { c } = client(() => ({ status: 500, body: { error: { message: 'boom' } } }));
    await expect(c.items('a').list()).rejects.toMatchObject({ status: 500, code: 'http_error', message: 'boom' });
    const { c: c2 } = client(() => ({ status: 500, body: { unexpected: true } }));
    await expect(c2.items('a').list()).rejects.toMatchObject({ status: 500, code: 'http_error' });
  });

  it('rejects an invalid JSON success body as invalid_response', async () => {
    const { c } = client(() => ({ status: 200, text: 'not json' }));
    await expect(c.items('a').list()).rejects.toMatchObject({ status: 200, code: 'invalid_response' });
  });

  it('maps a failed fetch to NetworkError with the cause', async () => {
    const cause = new TypeError('fetch failed');
    const { c } = client(() => ({ networkError: cause }));
    const err = await c.items('a').list().catch((e: unknown) => e);
    expect(err).toBeInstanceOf(NetworkError);
    expect(isNetworkError(err)).toBe(true);
    expect(err).not.toBeInstanceOf(OchnaError);
    expect((err as NetworkError).cause).toBe(cause);
    expect((err as NetworkError).message).toContain('fetch failed');
  });
});

describe('abort and timeout', () => {
  it('times out with TimeoutError (a NetworkError)', async () => {
    const { c } = client(() => ({ delay: 500, body: { data: [] } }), { timeout: 20 });
    const err = await c.items('a').list().catch((e: unknown) => e);
    expect(err).toBeInstanceOf(TimeoutError);
    expect(err).toBeInstanceOf(NetworkError);
    expect((err as TimeoutError).timeout).toBe(20);
  });

  it('a per-request timeout overrides the client timeout, and 0 disables it', async () => {
    const { c } = client(() => ({ delay: 60, body: { data: [] } }), { timeout: 10 });
    await expect(c.items('a').list({}, { timeout: 5 })).rejects.toBeInstanceOf(TimeoutError);
    await expect(c.items('a').list({}, { timeout: 0 })).resolves.toEqual([]);
  });

  it('a fetch that ignores the abort signal still times out', async () => {
    const c = createClient({
      url: 'http://x.test',
      timeout: 20,
      fetch: () => new Promise<Response>(() => undefined)
    });
    await expect(c.items('a').list()).rejects.toBeInstanceOf(TimeoutError);
  });

  it('aborting rethrows the signal reason unchanged and does not wrap it', async () => {
    const { c } = client(() => ({ delay: 500, body: { data: [] } }));
    const ac = new AbortController();
    const p = c.items('a').list({}, { signal: ac.signal });
    setTimeout(() => {
      ac.abort();
    }, 10);
    const err = await p.catch((e: unknown) => e);
    expect(err).toBe(ac.signal.reason);
    expect((err as Error).name).toBe('AbortError');
    expect(err).not.toBeInstanceOf(NetworkError);
  });

  it('a custom abort reason is preserved', async () => {
    const { c } = client(() => ({ delay: 500, body: { data: [] } }));
    const ac = new AbortController();
    const reason = new Error('user navigated away');
    const p = c.items('a').list({}, { signal: ac.signal });
    ac.abort(reason);
    await expect(p).rejects.toBe(reason);
  });

  it('an already-aborted signal fails without sending a request', async () => {
    const { c, calls } = client(() => ({ body: { data: [] } }));
    const ac = new AbortController();
    ac.abort();
    await expect(c.items('a').list({}, { signal: ac.signal })).rejects.toBe(ac.signal.reason);
    expect(calls).toHaveLength(0);
  });
});

describe('createClient validation', () => {
  it('requires a url', () => {
    expect(() => createClient({ url: '' })).toThrow(TypeError);
  });
});
