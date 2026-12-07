import { describe, expect, it } from 'vitest';
import type { Collection } from '../api/types';
import {
  DEFAULT_PAGE_SIZE,
  allColumns,
  buildListOptions,
  clampPage,
  defaultColumns,
  effectiveSort,
  formatSort,
  listQueryToParams,
  nextSort,
  offsetFor,
  orderColumns,
  pageCount,
  pageWindow,
  parseListQuery,
  parseSort,
  rangeLabel,
  sanitizeColumns,
  sortDirection,
  type ListQuery
} from './list-state';
import { formatCell } from './format';

const collection: Collection = {
  name: 'article',
  fields: ['a', 'b', 'c', 'd', 'e', 'f'].map((name, i) => ({
    name,
    type: i === 0 ? 'string' : 'integer',
    nullable: true,
    unique: false,
    default: null
  }))
};
const base: ListQuery = { page: 1, size: 25, sort: [], q: '', filter: null };

describe('sorting', () => {
  it('parses and formats the sort parameter', () => {
    const keys = parseSort('-created_at,title,-created_at,Bad Name');
    expect(keys).toEqual([{ field: 'created_at', desc: true }, { field: 'title', desc: false }]);
    expect(formatSort(keys)).toBe('-created_at,title');
    expect(parseSort(null)).toEqual([]);
  });

  it('defaults to newest first', () => {
    expect(effectiveSort([])).toEqual(['-created_at']);
    expect(effectiveSort(parseSort('title'))).toEqual(['title']);
  });

  it('header click cycles none -> asc -> desc -> none', () => {
    let s = nextSort([], 'title');
    expect(s).toEqual([{ field: 'title', desc: false }]);
    expect(sortDirection(s, 'title')).toBe('asc');
    s = nextSort(s, 'title');
    expect(s).toEqual([{ field: 'title', desc: true }]);
    s = nextSort(s, 'title');
    expect(s).toEqual([]);
  });

  it('a plain click replaces other keys, an additive click keeps them', () => {
    const s = parseSort('a');
    expect(nextSort(s, 'b')).toEqual([{ field: 'b', desc: false }]);
    expect(nextSort(s, 'b', true)).toEqual([{ field: 'a', desc: false }, { field: 'b', desc: false }]);
    expect(nextSort(parseSort('a,b'), 'a', true)).toEqual([{ field: 'a', desc: true }, { field: 'b', desc: false }]);
  });
});

describe('paging', () => {
  it('computes offsets, counts and clamps', () => {
    expect(offsetFor(1, 25)).toBe(0);
    expect(offsetFor(3, 25)).toBe(50);
    expect(offsetFor(0, 25)).toBe(0);
    expect(pageCount(0, 25)).toBe(1);
    expect(pageCount(101, 25)).toBe(5);
    expect(clampPage(9, 101, 25)).toBe(5);
    expect(clampPage(-2, 101, 25)).toBe(1);
  });

  it('shows a window of page numbers with gaps', () => {
    expect(pageWindow(1, 3)).toEqual([1, 2, 3]);
    expect(pageWindow(5, 10)).toEqual([1, '…', 4, 5, 6, '…', 10]);
    expect(pageWindow(2, 10)).toEqual([1, 2, 3, '…', 10]);
    expect(pageWindow(1, 1)).toEqual([1]);
  });

  it('labels the range', () => {
    expect(rangeLabel(2, 25, 60, 25)).toBe('26–50 of 60');
    expect(rangeLabel(1, 25, 0, 0)).toBe('0 items');
  });
});

describe('URL state', () => {
  it('round-trips and omits defaults', () => {
    const q: ListQuery = {
      page: 3,
      size: 50,
      sort: parseSort('-views'),
      q: ' hi ',
      filter: { views: { _gt: 5 } }
    };
    const params = listQueryToParams(q);
    expect(params.get('page')).toBe('3');
    expect(params.get('size')).toBe('50');
    expect(params.get('sort')).toBe('-views');
    expect(params.get('q')).toBe('hi');
    expect(parseListQuery(params)).toEqual({ ...q, q: 'hi' });
    expect(listQueryToParams(base).toString()).toBe('');
  });

  it('survives garbage', () => {
    const q = parseListQuery(new URLSearchParams('page=-1&size=7&filter=%7Bbad&sort=%20'));
    expect(q).toEqual({ ...base, size: DEFAULT_PAGE_SIZE });
  });
});

describe('buildListOptions', () => {
  it('builds paging, sort and fields', () => {
    const o = buildListOptions({ ...base, page: 3, size: 10, sort: parseSort('-a') }, collection, ['a', 'b']);
    expect(o).toEqual({
      fields: ['id', 'a', 'b'],
      filter: null,
      sort: ['-a'],
      limit: 10,
      offset: 20,
      totalCount: true
    });
  });

  it('reads everything the role may read when no columns are chosen', () => {
    expect(buildListOptions(base, collection, null).fields).toEqual(['*']);
    expect(buildListOptions(base, collection, ['id', 'a']).fields).toEqual(['id', 'a']);
  });

  it('ANDs the text search (string fields only) with the filter', () => {
    const o = buildListOptions({ ...base, q: 'foo', filter: { b: { _gt: 1 } } }, collection, null);
    expect(o.filter).toEqual({ _and: [{ a: { _icontains: 'foo' } }, { b: { _gt: 1 } }] });
    expect(buildListOptions({ ...base, q: 'foo' }, collection, null).filter).toEqual({ a: { _icontains: 'foo' } });
    expect(buildListOptions({ ...base, filter: { b: 1 } }, collection, null).filter).toEqual({ b: 1 });
  });

  it('leaves unreadable text fields out of the search (the server answers 403 field_not_allowed for them)', () => {
    expect(buildListOptions({ ...base, q: 'foo' }, collection, null, ['a']).filter).toBeNull();
    expect(buildListOptions({ ...base, q: 'foo', filter: { b: 1 } }, collection, null, ['a']).filter).toEqual({ b: 1 });
  });
});

describe('columns', () => {
  it('offers system columns and own fields', () => {
    expect(allColumns(collection).map((c) => c.name)).toEqual(['a', 'b', 'c', 'd', 'e', 'f', 'id', 'created_at', 'updated_at']);
    expect(defaultColumns(collection)).toEqual(['a', 'b', 'c', 'd', 'e', 'created_at']);
  });

  it('drops unknown saved columns and falls back to defaults', () => {
    expect(sanitizeColumns(['a', 'gone'], collection)).toEqual(['a']);
    expect(sanitizeColumns(['gone'], collection)).toEqual(defaultColumns(collection));
    expect(sanitizeColumns('x', collection)).toEqual(defaultColumns(collection));
  });

  it('orders by collection definition', () => {
    expect(orderColumns(['created_at', 'f', 'a'], collection)).toEqual(['a', 'f', 'created_at']);
  });
});

describe('formatCell', () => {
  it('formats values for display', () => {
    expect(formatCell(null, 'string')).toBe('–');
    expect(formatCell(true, 'boolean')).toBe('Yes');
    expect(formatCell(false, 'boolean')).toBe('No');
    expect(formatCell({ a: 1 }, 'json')).toBe('{"a":1}');
    expect(formatCell('x'.repeat(100), 'string', 10)).toBe('xxxxxxxxx…');
    expect(formatCell(5, 'integer')).toBe('5');
  });
});
