import { beforeEach, describe, expect, it } from 'vitest';
import { createClient } from '../api/client';
import { ConfirmationRequiredError, ApiError } from '../api/errors';
import { fakeBackendFetch, resetMockBackend, simulateRemoteChange } from './backend';

const client = createClient({ baseUrl: 'http://mock.test', fetch: fakeBackendFetch });
const fields = [{ name: 'title', type: 'string' as const, unique: true }];

beforeEach(() => resetMockBackend({ latencyMs: 0 }));

describe('mock backend honours the contract', () => {
  it('serves health and schema', async () => {
    await expect(client.health()).resolves.toEqual({ status: 'ok' });
    const s = await client.getSchema();
    expect(s.version).toBe(1);
    expect(s.node_id).toBe('mock-node-1');
    expect(s.collections.map((c) => c.name)).toContain('articles');
  });

  it('dry run returns a plan and leaves state untouched', async () => {
    const res = await client.createCollection({ name: 'notes', fields }, { dryRun: true });
    expect(res.plan.map((p) => p.class)).toEqual(['instant', 'instant']);
    expect((await client.getSchema()).collections.map((c) => c.name)).not.toContain('notes');
  });

  it('applies an instant plan and bumps the version', async () => {
    const res = await client.createCollection({ name: 'notes', fields });
    expect(res.version).toBe(2);
    const s = await client.getSchema();
    expect(s.version).toBe(2);
    expect(s.collections.find((c) => c.name === 'notes')?.fields[0]).toMatchObject({
      name: 'title',
      nullable: false,
      unique: true
    });
  });

  it('requires confirm for rewrite/destructive plans', async () => {
    const err = await client.createCollection({ name: 'demo_rewrite_x', fields }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ConfirmationRequiredError);
    expect((err as ConfirmationRequiredError).plan.some((p) => p.class === 'rewrite')).toBe(true);
    expect((await client.getSchema()).version).toBe(1);
    const ok = await client.createCollection({ name: 'demo_destructive_x', fields }, { confirm: true });
    expect(ok.plan.some((p) => p.class === 'destructive')).toBe(true);
  });

  it('validates input and rejects duplicates', async () => {
    const bad = await client.createCollection({ name: 'Bad', fields }).catch((e: unknown) => e);
    expect((bad as ApiError).status).toBe(422);
    const dup = await client.createCollection({ name: 'articles', fields }).catch((e: unknown) => e);
    expect(dup).toBeInstanceOf(ApiError);
    expect(dup).not.toBeInstanceOf(ConfirmationRequiredError);
    expect((dup as ApiError).status).toBe(409);
  });

  it('deleting requires confirm:true', async () => {
    const err = await client.deleteCollection('articles').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ConfirmationRequiredError);
    const res = await client.deleteCollection('articles', { confirm: true });
    expect(res.plan[0].class).toBe('destructive');
    expect((await client.getSchema()).collections).toHaveLength(0);
  });

  it('adds a nullable field instantly but a NOT NULL field needs a rewrite', async () => {
    const instant = await client.addField('articles', { name: 'sub', type: 'string', nullable: true });
    expect(instant.plan[0].class).toBe('instant');
    const err = await client.addField('articles', { name: 'must', type: 'integer' }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ConfirmationRequiredError);
  });

  it('simulateRemoteChange bumps the version', async () => {
    simulateRemoteChange();
    expect((await client.getSchema()).version).toBe(2);
  });
});
