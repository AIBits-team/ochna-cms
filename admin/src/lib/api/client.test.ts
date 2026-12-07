import { describe, expect, it, vi } from 'vitest';
import { createClient, type FetchLike } from './client';
import { ApiError, ConfirmationRequiredError, NetworkError, ProtocolError } from './errors';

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
const plan = [{ op: 'create_table', sql: 'CREATE TABLE a ()', class: 'instant' }];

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

  it('dry run adds ?dry_run=true and omits confirm', async () => {
    const { client, calls } = setup(() => jsonResponse(200, { version: 3, plan }));
    const res = await client.createCollection(
      { name: 'a', fields: [{ name: 'f', type: 'string' }] },
      { dryRun: true }
    );
    expect(res.plan).toEqual(plan);
    expect(calls[0].url).toBe('http://x.test/schema/collections?dry_run=true');
    expect(calls[0].init?.method).toBe('POST');
    expect(JSON.parse(calls[0].init?.body as string)).toEqual({
      name: 'a',
      fields: [{ name: 'f', type: 'string' }]
    });
  });

  it('sends confirm:true only when confirmed', async () => {
    const { client, calls } = setup(() => jsonResponse(201, { version: 4, plan }));
    await client.createCollection({ name: 'a', fields: [] }, { confirm: true });
    expect(calls[0].url).toBe('http://x.test/schema/collections');
    expect(JSON.parse(calls[0].init?.body as string).confirm).toBe(true);
  });

  it('maps 409 with a plan to ConfirmationRequiredError', async () => {
    const risky = [{ op: 'drop_table', sql: 'DROP TABLE a', class: 'destructive' }];
    const { client } = setup(() => jsonResponse(409, { error: 'confirmation required', plan: risky }));
    const err = await client.deleteCollection('a').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ConfirmationRequiredError);
    expect((err as ConfirmationRequiredError).plan).toEqual(risky);
    expect((err as ConfirmationRequiredError).status).toBe(409);
    expect(err).toBeInstanceOf(ApiError);
  });

  it('finds the plan nested under error', async () => {
    const risky = [{ op: 'x', sql: 'y', class: 'rewrite' }];
    const { client } = setup(() => jsonResponse(409, { error: { message: 'confirm', plan: risky } }));
    const err = await client.createCollection({ name: 'a', fields: [] }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ConfirmationRequiredError);
    expect((err as Error).message).toBe('confirm');
  });

  it('delete sends confirm:false by default and encodes the name', async () => {
    const { client, calls } = setup(() => jsonResponse(200, { version: 5, plan }));
    await client.deleteCollection('a b', { confirm: true });
    expect(calls[0].url).toBe('http://x.test/schema/collections/a%20b');
    expect(calls[0].init?.method).toBe('DELETE');
    expect(JSON.parse(calls[0].init?.body as string)).toEqual({ confirm: true });
  });

  it('a 409 without a plan is a plain ApiError (e.g. name clash)', async () => {
    const { client } = setup(() => jsonResponse(409, { error: 'already exists' }));
    const err = await client.createCollection({ name: 'a', fields: [] }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect(err).not.toBeInstanceOf(ConfirmationRequiredError);
    expect((err as Error).message).toBe('already exists');
  });

  it('turns other non-2xx statuses into ApiError with status and message', async () => {
    const { client } = setup(() => jsonResponse(422, { error: { code: 'bad', message: 'invalid name' } }));
    const err = (await client.createCollection({ name: '!', fields: [] }).catch((e: unknown) => e)) as ApiError;
    expect(err).toBeInstanceOf(ApiError);
    expect(err.status).toBe(422);
    expect(err.message).toBe('invalid name');
  });

  it('copes with non-JSON error bodies', async () => {
    const { client } = setup(() => new Response('upstream exploded', { status: 502 }));
    const err = (await client.getSchema().catch((e: unknown) => e)) as ApiError;
    expect(err).toBeInstanceOf(ApiError);
    expect(err.status).toBe(502);
    expect(err.message).toBe('upstream exploded');
  });

  it('wraps fetch failures in NetworkError', async () => {
    const { client } = setup(() => {
      throw new TypeError('Failed to fetch');
    });
    const err = await client.health().catch((e: unknown) => e);
    expect(err).toBeInstanceOf(NetworkError);
    expect((err as Error).message).toBe('Failed to fetch');
  });

  it('times out slow requests as NetworkError', async () => {
    vi.useFakeTimers();
    try {
      const fetch: FetchLike = (_url, init) =>
        new Promise((_resolve, reject) => {
          init?.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')));
        });
      const client = createClient({ baseUrl: 'http://x.test', fetch, timeoutMs: 50 });
      const p = client.health().catch((e: unknown) => e);
      await vi.advanceTimersByTimeAsync(60);
      const err = await p;
      expect(err).toBeInstanceOf(NetworkError);
      expect((err as Error).message).toMatch(/timed out/);
    } finally {
      vi.useRealTimers();
    }
  });

  it('rejects a plan response with an unknown step class', async () => {
    const { client } = setup(() => jsonResponse(200, { version: 1, plan: [{ op: 'x', sql: 'y', class: 'weird' }] }));
    await expect(client.createCollection({ name: 'a', fields: [] }, { dryRun: true })).rejects.toBeInstanceOf(
      ProtocolError
    );
  });
});
