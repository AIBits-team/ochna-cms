import { describe, expectTypeOf, it } from 'vitest';
import {
  createClient,
  f,
  variables,
  type Collection,
  type Filter,
  type Page,
  type SystemFields
} from '../src/index.js';
import type { Article, ArticleCreate, ArticleUpdate, Collections } from './fixtures/ochna.generated.js';

const ochna = createClient<Collections>({ url: 'http://localhost:8080' });
const articles = ochna.items('articles');

describe('collection names', () => {
  it('accepts known collections only', () => {
    ochna.items('articles');
    ochna.items('categories');
    // @ts-expect-error unknown collection
    ochna.items('nope');
  });
});

describe('results', () => {
  it('list returns full items without fields', () => {
    expectTypeOf(articles.list()).resolves.toEqualTypeOf<Article[]>();
    expectTypeOf(articles.get('id')).resolves.toEqualTypeOf<Article>();
  });

  it('fields narrows the result type', async () => {
    const rows = await articles.list({ fields: ['title', 'views'] });
    expectTypeOf(rows).toEqualTypeOf<Pick<Article, 'title' | 'views'>[]>();
    const one = await articles.get('id', { fields: ['slug'] });
    expectTypeOf(one).toEqualTypeOf<Pick<Article, 'slug'>>();
    const { data } = await articles.page({ fields: ['id'] });
    expectTypeOf(data).toEqualTypeOf<Pick<Article, 'id'>[]>();
    // @ts-expect-error not selected, so not on the result
    const _body = rows[0]?.body;
  });

  it('page returns data and total_count', () => {
    expectTypeOf(articles.page()).resolves.toEqualTypeOf<Page<Article>>();
    expectTypeOf(articles.count()).resolves.toBeNumber();
  });

  it('typed per collection', () => {
    expectTypeOf(ochna.items('categories').list()).resolves.toEqualTypeOf<Collections['categories']['item'][]>();
  });

  it('mutations return full items', () => {
    expectTypeOf(articles.create({ title: 't', word_count: 1 })).resolves.toEqualTypeOf<Article>();
    expectTypeOf(articles.createMany([])).resolves.toEqualTypeOf<Article[]>();
    expectTypeOf(articles.update('id', {})).resolves.toEqualTypeOf<Article>();
    expectTypeOf(articles.delete('id')).resolves.toBeVoid();
  });
});

describe('list query', () => {
  it('rejects wrong field names in fields, sort and filter', () => {
    // @ts-expect-error unknown field in fields
    articles.list({ fields: ['nope'] });
    // @ts-expect-error unknown field in sort
    articles.list({ sort: ['nope'] });
    // @ts-expect-error unknown descending sort field
    articles.list({ sort: ['-nope'] });
    // @ts-expect-error unknown field in filter
    articles.list({ filter: { nope: 'x' } });
    // @ts-expect-error unknown field in nested filter
    articles.list({ filter: { _or: [{ title: 'x' }, { nope: 1 }] } });
    // @ts-expect-error unknown field in _not
    articles.list({ filter: { _not: { nope: 1 } } });
  });

  it('accepts valid queries', () => {
    articles.list({
      fields: ['title', 'created_at'],
      filter: { title: { _contains: 'x' }, views: { _gte: 3 }, published: true },
      sort: ['-created_at', 'title'],
      limit: 10,
      offset: 0
    });
    articles.list({ filter: { _and: [{ title: 'a' }, { _or: [{ views: { _in: [1, 2] } }, { slug: { _null: true } }] }] } });
    articles.list({ filter: { views: { _between: [1, 5] }, title: { _istarts_with: 'a' } } });
    articles.list({ filter: { author_id: variables.currentUser, published_at: { _lt: variables.now } } });
  });

  it('rejects wrong value types in filters', () => {
    // @ts-expect-error number for a string field (shorthand)
    articles.list({ filter: { title: 3 } });
    // @ts-expect-error string for an integer field
    articles.list({ filter: { views: { _eq: 'many' } } });
    // @ts-expect-error string operator on a number
    articles.list({ filter: { views: { _contains: '1' } } });
    // @ts-expect-error ordering operator on a boolean
    articles.list({ filter: { published: { _gt: true } } });
    // @ts-expect-error unknown operator
    articles.list({ filter: { title: { _like: 'x' } } });
    // @ts-expect-error _in needs an array
    articles.list({ filter: { title: { _in: 'x' } } });
    // @ts-expect-error element type of _in
    articles.list({ filter: { views: { _in: ['1'] } } });
    // @ts-expect-error _between needs a pair
    articles.list({ filter: { views: { _between: [1] } } });
    // @ts-expect-error _null needs a boolean
    articles.list({ filter: { title: { _null: 'yes' } } });
    // @ts-expect-error wrong type inside _and
    articles.list({ filter: { _and: [{ views: 'x' }] } });
    // @ts-expect-error limit is a number
    articles.list({ limit: '10' });
  });

  it('count and bulk operations take typed filters', () => {
    articles.count({ title: 'x' });
    // @ts-expect-error unknown field
    articles.count({ nope: 'x' });
    articles.deleteMany({ filter: { views: { _lt: 1 } } });
    // @ts-expect-error wrong value type
    articles.deleteMany({ filter: { views: 'x' } });
    // @ts-expect-error need keys or filter
    articles.deleteMany({});
    // @ts-expect-error not both
    articles.deleteMany({ keys: ['a'], filter: { title: 'x' } });
    articles.updateMany({ keys: ['a'] }, { title: 'x' });
    // @ts-expect-error update data is typed
    articles.updateMany({ keys: ['a'] }, { views: 'x' });
  });
});

describe('f helpers', () => {
  it('check names and types from the context', () => {
    articles.list({
      filter: f.and(f.eq('title', 'x'), f.gt('views', 3), f.or(f.in('status', ['draft']), f.not(f.isNull('body'))))
    });
    articles.list({ filter: f.between('views', 1, 5) });
    articles.list({ filter: f.contains('title', 'x') });
    const flt: Filter<Article> = f.eq('title', 'x');
    expectTypeOf(flt).not.toBeAny();
    // @ts-expect-error unknown field
    articles.list({ filter: f.eq('nope', 'x') });
    // @ts-expect-error wrong value type
    articles.list({ filter: f.eq('title', 3) });
    // @ts-expect-error wrong value type inside and()
    articles.list({ filter: f.and(f.eq('title', 'x'), f.eq('views', 'x')) });
    // @ts-expect-error not orderable
    articles.list({ filter: f.gt('published', true) });
    // @ts-expect-error not a string field
    articles.list({ filter: f.contains('views', '1') });
    // @ts-expect-error element type
    articles.list({ filter: f.in('views', ['a']) });
  });

  it('are unchecked without a typed context', () => {
    const loose = f.eq('anything', 1);
    articles.list({ filter: loose }); // allowed: no way to check
    const nested = f.and(f.eq('a', 1), f.or(f.in('b', [1, 2]), f.not(f.isNull('c'))));
    articles.list({ filter: nested });
    expectTypeOf(loose).not.toBeAny();
  });
});

describe('create and update input', () => {
  it('requires fields without a default and optional otherwise', () => {
    articles.create({ title: 't', word_count: 1 });
    articles.create({ title: 't', word_count: '9007199254740993', slug: null, views: 3, meta: { a: 1 } });
    // @ts-expect-error title is required
    articles.create({ word_count: 1 });
    // @ts-expect-error word_count is required
    articles.create({ title: 't' });
    expectTypeOf<ArticleCreate['views']>().toEqualTypeOf<number | undefined>();
    expectTypeOf<ArticleCreate['title']>().toEqualTypeOf<string>();
  });

  it('rejects wrong value types and unknown fields', () => {
    // @ts-expect-error wrong type
    articles.create({ title: 5, word_count: 1 });
    // @ts-expect-error null for a non-nullable field
    articles.create({ title: null, word_count: 1 });
    // @ts-expect-error unknown field
    articles.create({ title: 't', word_count: 1, nope: true });
    // @ts-expect-error system fields are server-assigned
    articles.create({ title: 't', word_count: 1, id: 'x' });
    // @ts-expect-error wrong type in createMany
    articles.createMany([{ title: 't', word_count: 'x' }, { title: 1, word_count: 1 }]);
    // @ts-expect-error wrong type in update
    articles.update('id', { views: '3' });
    // @ts-expect-error unknown field in update
    articles.update('id', { nope: 3 });
    articles.update('id', { title: 'x', slug: null });
    expectTypeOf<ArticleUpdate>().toEqualTypeOf<Partial<ArticleUpdate>>();
  });
});

describe('untyped client', () => {
  const loose = createClient({ url: 'http://localhost:8080' });
  it('accepts any collection and field', () => {
    loose.items('whatever').list({ fields: ['x'], filter: { y: { _eq: 1 } }, sort: ['-z'] });
    loose.items('whatever').create({ anything: 1 });
    expectTypeOf(loose.items('whatever').get('id')).resolves.toExtend<SystemFields>();
  });
});

describe('hand-written collections', () => {
  interface Post extends SystemFields {
    title: string;
    stars: number | null;
  }
  type Mine = { posts: Collection<Post> };
  const mine = createClient<Mine>({ url: 'http://localhost:8080' });

  it('derives create and update from the item type', () => {
    mine.items('posts').create({ title: 'x' });
    mine.items('posts').list({ filter: { stars: { _gt: 1 } } });
    // @ts-expect-error wrong type
    mine.items('posts').create({ title: 1 });
    // @ts-expect-error unknown field
    mine.items('posts').list({ filter: { nope: 1 } });
    // @ts-expect-error system fields are not writable
    mine.items('posts').update('id', { created_at: 'x' });
  });

  it('works with an interface-declared collections map', () => {
    interface Declared {
      posts: Collection<Post>;
    }
    createClient<Declared>({ url: 'x' }).items('posts');
  });
});
