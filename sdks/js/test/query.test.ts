import { describe, expect, it } from 'vitest';
import { buildQueryString, listParams } from '../src/query.js';

describe('buildQueryString', () => {
  it('returns an empty string without parameters', () => {
    expect(buildQueryString({})).toBe('');
    expect(buildQueryString({ a: undefined })).toBe('');
  });

  it('skips undefined, keeps order, stringifies numbers and booleans', () => {
    expect(buildQueryString({ limit: 10, skip: undefined, offset: 0, flag: true })).toBe(
      '?limit=10&offset=0&flag=true'
    );
  });

  it('percent-encodes with %20 (never +) and escapes reserved characters', () => {
    expect(buildQueryString({ q: 'a b&c=d?e#f/g+h' })).toBe('?q=a%20b%26c%3Dd%3Fe%23f%2Fg%2Bh');
    expect(buildQueryString({ 'we ird': 'ü€' })).toBe('?we%20ird=%C3%BC%E2%82%AC');
  });

  it('keeps commas readable only in fields and sort', () => {
    expect(buildQueryString({ fields: 'a,b', sort: '-a,b', other: 'a,b' })).toBe(
      '?fields=a,b&sort=-a,b&other=a%2Cb'
    );
  });
});

describe('listParams', () => {
  it('builds fields, filter, sort, limit, offset and meta in a stable order', () => {
    const qs = buildQueryString(
      listParams(
        {
          fields: ['title', 'created_at'],
          filter: { title: { _eq: 'x' } },
          sort: ['-created_at', 'title'],
          limit: 5,
          offset: 10
        },
        'total_count'
      )
    );
    expect(qs).toBe(
      '?fields=title,created_at' +
        `&filter=${encodeURIComponent('{"title":{"_eq":"x"}}')}` +
        '&sort=-created_at,title&limit=5&offset=10&meta=total_count'
    );
  });

  it('omits empty fields, sort and filter', () => {
    expect(buildQueryString(listParams({ fields: [], sort: [], filter: {} }))).toBe('');
    expect(buildQueryString(listParams())).toBe('');
  });

  it('JSON-encodes filters with quotes, unicode and special characters safely', () => {
    const filter = { title: { _contains: 'say "hi" & 100% ünï/ç?=#' } };
    const qs = buildQueryString(listParams({ filter }));
    const back = new URLSearchParams(qs).get('filter');
    expect(JSON.parse(back ?? '')).toEqual(filter);
    // Only unreserved characters and percent escapes remain after the `?filter=` prefix.
    expect(qs).toMatch(/^\?filter=[A-Za-z0-9\-_.!~*'()%]+$/);
  });

  it('serialises dynamic variables as plain strings and drops undefined members', () => {
    const qs = buildQueryString(
      listParams({ filter: { owner: '$CURRENT_USER', gone: undefined, at: { _lt: '$NOW' } } })
    );
    expect(JSON.parse(new URLSearchParams(qs).get('filter') ?? '')).toEqual({
      owner: '$CURRENT_USER',
      at: { _lt: '$NOW' }
    });
  });

  it('rejects invalid limit and offset', () => {
    expect(() => listParams({ limit: -1 })).toThrow(RangeError);
    expect(() => listParams({ limit: 1.5 })).toThrow(RangeError);
    expect(() => listParams({ offset: Number.NaN })).toThrow(RangeError);
    expect(listParams({ limit: 0 }).limit).toBe(0);
  });
});
