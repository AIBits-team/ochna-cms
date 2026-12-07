// The generated types (e2e.generated.ts, produced by `ochna codegen` from the live schema and kept
// in sync by codegen.itest.ts) used for real: compile-time checks via `pnpm typecheck`, and the
// same calls executed against the server.
import { beforeAll, describe, expect, expectTypeOf, it } from 'vitest';
import { createClient, f, type Filter, type OchnaClient } from '../../src/index.js';
import { enabled, uid, url } from './env.js';
import { ADMIN_EMAIL, ADMIN_PASSWORD } from './env.js';
import type { Collections, E2eArticle, E2eNote } from './e2e.generated.js';

let ochna: OchnaClient<Collections>;

describe.skipIf(!enabled)('generated types against the real server', () => {
  beforeAll(async () => {
    ochna = createClient<Collections>({ url: url() });
    await ochna.auth.login({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD });
  });

  it('create/get/update/list are typed from the schema and behave as typed', async () => {
    const articles = ochna.items('e2e_article');
    const batch = uid();
    const created = await articles.create({ title: 'typed', views: 3, batch, published_at: '2026-01-01T00:00:00Z', meta: { any: 'thing' } });
    expectTypeOf(created).toEqualTypeOf<E2eArticle>();
    expect(created.views).toBe(3);
    expect(created.slug).toBeNull();

    // @ts-expect-error `title` is required on create
    void articles.create({ views: 1 }).catch(() => undefined);
    // @ts-expect-error unknown field
    void articles.create({ title: 'x', nope: 1 }).catch(() => undefined);
    // @ts-expect-error views is a number
    void articles.create({ title: 'x', views: 'many' }).catch(() => undefined);

    const updated = await articles.update(created.id, { status: 'review' });
    expect(updated.status).toBe('review');

    const picked = await articles.list({ fields: ['title', 'views'], filter: { batch }, sort: ['-views'] });
    expectTypeOf(picked).toEqualTypeOf<Pick<E2eArticle, 'title' | 'views'>[]>();
    expect(picked).toEqual([{ title: 'typed', views: 3 }]);

    const one = await articles.get(created.id, { fields: ['id', 'slug'] });
    expectTypeOf(one).toEqualTypeOf<Pick<E2eArticle, 'id' | 'slug'>>();
    expect(one).toEqual({ id: created.id, slug: null });
  });

  it('typed filters, f helpers, page, count and bulk operations', async () => {
    const articles = ochna.items('e2e_article');
    const batch = uid();
    await articles.createMany([
      { title: 'a', views: 1, batch },
      { title: 'b', views: 2, batch },
      { title: 'c', views: 3, batch }
    ]);
    const filter: Filter<E2eArticle> = { batch, views: { _between: [2, 3] }, title: { _in: ['b', 'c', 'z'] } };
    expect((await articles.page({ filter, sort: ['title'] })).data.map((r) => r.title)).toEqual(['b', 'c']);
    expect(await articles.count(f.and(f.eq('batch', batch), f.gte('views', 2)))).toBe(2);

    // @ts-expect-error unknown field in a filter
    void articles.list({ filter: { nope: 1 } }).catch(() => undefined);
    // @ts-expect-error wrong value type in a filter
    void articles.list({ filter: { views: 'x' } }).catch(() => undefined);
    // @ts-expect-error string operators do not apply to numbers
    void articles.list({ filter: { views: { _contains: '1' } } }).catch(() => undefined);

    const bumped = await articles.updateMany({ filter: { batch, views: { _gte: 2 } } }, { published: true });
    expectTypeOf(bumped).toEqualTypeOf<E2eArticle[]>();
    expect(bumped).toHaveLength(2);
    await articles.deleteMany({ filter: { batch } });
    expect(await articles.count({ batch })).toBe(0);
  });

  it('a second collection keeps its own types', async () => {
    const notes = ochna.items('e2e_note');
    const batch = uid();
    const note = await notes.create({ title: 'n', batch });
    expectTypeOf(note).toEqualTypeOf<E2eNote>();
    expect(note).toMatchObject({ status: 'draft', owner: null });
    // @ts-expect-error `slug` belongs to e2e_article
    void notes.list({ fields: ['slug'] }).catch(() => undefined);
    // @ts-expect-error unknown collection
    void ochna.items('nope');
    await notes.delete(note.id);
  });
});
