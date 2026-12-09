import { describe, expect, it } from 'vitest';
import type { Permission } from './api/types';
import {
  ACTION_FEATURES,
  cellTags,
  diffPermissions,
  findPermission,
  matrixRows,
  newPermission,
  normalizeFieldList,
  normalizePermission,
  parsePresetValue,
  presetRows,
  presetsFromRows,
  putPermission,
  setAllowed,
  setColumn,
  sortPermissions,
  toggleField
} from './permissions';

const read = newPermission('article', 'read');
const all = ['title', 'views', 'owner'];

describe('matrix editing', () => {
  it('granting starts with full access and no conditions', () => {
    const list = setAllowed([], 'article', 'read', true);
    expect(list).toEqual([{ collection: 'article', action: 'read', fields: null, filter: null, validation: null, presets: null }]);
  });

  it('granting twice keeps the configured permission', () => {
    const configured = { ...read, fields: ['title'] };
    expect(setAllowed([configured], 'article', 'read', true)).toEqual([configured]);
  });

  it('revoking removes only that cell', () => {
    const list = [read, newPermission('article', 'update'), newPermission('tag', 'read')];
    const out = setAllowed(list, 'article', 'read', false);
    expect(out.map((p) => `${p.collection}:${p.action}`)).toEqual(['article:update', 'tag:read']);
  });

  it('putPermission replaces a cell', () => {
    const out = putPermission([read], { ...read, fields: ['title'] });
    expect(out).toHaveLength(1);
    expect(findPermission(out, 'article', 'read')?.fields).toEqual(['title']);
  });

  it('setColumn grants an action everywhere without resetting existing cells', () => {
    const configured = { ...read, filter: { owner: { _eq: '$CURRENT_USER' } } };
    const out = setColumn([configured], ['article', 'tag'], 'read', true);
    expect(out).toHaveLength(2);
    expect(findPermission(out, 'article', 'read')?.filter).toEqual(configured.filter);
    expect(setColumn(out, ['article', 'tag'], 'read', false)).toEqual([]);
  });

  it('publish supports a row filter only, and create supports filters too', () => {
    expect(ACTION_FEATURES.publish).toEqual({ fields: false, filter: true, validation: false, presets: false });
    expect(cellTags({ ...newPermission('article', 'publish'), filter: { owner: 'me' } })).toEqual(['row filter']);
    expect(ACTION_FEATURES.create.filter).toBe(true);
    expect(ACTION_FEATURES.delete.fields).toBe(false);
    expect(ACTION_FEATURES.read.presets).toBe(false);
  });
});

describe('normalisation and tags', () => {
  it('turns empty objects into null so they are not saved', () => {
    const p = normalizePermission({ ...read, filter: {}, validation: {}, presets: {} });
    expect(p).toEqual(read);
  });

  it('describes a cell', () => {
    expect(cellTags(read)).toEqual(['all fields']);
    expect(cellTags({ ...read, fields: ['a'], filter: { a: 1 } })).toEqual(['1 field', 'row filter']);
    expect(cellTags({ ...read, fields: [] })).toEqual(['0 fields']);
    expect(cellTags({ ...newPermission('a', 'delete'), filter: { a: 1 } })).toEqual(['row filter']);
  });

  it('sorts by collection then action order', () => {
    const list = [newPermission('b', 'read'), newPermission('a', 'delete'), newPermission('a', 'create')];
    expect(sortPermissions(list).map((p) => `${p.collection}:${p.action}`)).toEqual(['a:create', 'a:delete', 'b:read']);
  });

  it('matrix rows include collections that only exist in permissions', () => {
    expect(matrixRows(['a', 'b'], [newPermission('b', 'read'), newPermission('gone', 'read')])).toEqual([
      { name: 'a', orphan: false },
      { name: 'b', orphan: false },
      { name: 'gone', orphan: true }
    ]);
  });
});

describe('diff', () => {
  it('is empty for equal lists in any order', () => {
    const a = [read, newPermission('tag', 'read')];
    expect(diffPermissions(a, [...a].reverse()).isEmpty).toBe(true);
  });

  it('reports added, removed and changed cells', () => {
    const before: Permission[] = [read, { ...newPermission('tag', 'read'), fields: ['name'] }];
    const after: Permission[] = [
      { ...read, filter: { owner: { _eq: '$CURRENT_USER' } }, fields: ['title'] },
      newPermission('tag', 'delete')
    ];
    const d = diffPermissions(before, after);
    expect(d.added.map((p) => `${p.collection}:${p.action}`)).toEqual(['tag:delete']);
    expect(d.removed.map((p) => `${p.collection}:${p.action}`)).toEqual(['tag:read']);
    expect(d.changed).toHaveLength(1);
    expect(d.changed[0].changes.map((c) => c.what)).toEqual(['fields', 'filter']);
    expect(d.changed[0].changes[0]).toMatchObject({ from: 'all fields', to: 'title' });
  });

  it('field order does not count as a change', () => {
    const d = diffPermissions([{ ...read, fields: ['a', 'b'] }], [{ ...read, fields: ['b', 'a'] }]);
    expect(d.isEmpty).toBe(true);
  });
});

describe('field lists', () => {
  it('unticking from "all fields" leaves the others allowed', () => {
    expect(toggleField(null, all, 'views', false)).toEqual(['title', 'owner']);
  });
  it('ticking adds in schema order', () => {
    expect(toggleField(['owner'], all, 'title', true)).toEqual(['title', 'owner']);
  });
  it('keeps names that are no longer in the schema', () => {
    expect(toggleField(['gone', 'title'], all, 'views', true)).toEqual(['title', 'views', 'gone']);
  });
  it('selecting everything collapses to null', () => {
    expect(normalizeFieldList(['title', 'views', 'owner'], all)).toBeNull();
    expect(normalizeFieldList(['title'], all)).toEqual(['title']);
    expect(normalizeFieldList([], all)).toEqual([]);
    expect(normalizeFieldList(null, all)).toBeNull();
  });
});

describe('presets', () => {
  it('parses typed values and falls back to strings', () => {
    expect(parsePresetValue('5')).toBe(5);
    expect(parsePresetValue('true')).toBe(true);
    expect(parsePresetValue('"x"')).toBe('x');
    expect(parsePresetValue('$CURRENT_USER')).toBe('$CURRENT_USER');
    expect(parsePresetValue('draft')).toBe('draft');
    expect(parsePresetValue('{"a":1}')).toEqual({ a: 1 });
  });

  it('round-trips through rows', () => {
    const presets = { owner: '$CURRENT_USER', views: 0, featured: false };
    const rows = presetRows(presets);
    expect(rows.map((r) => r.value)).toEqual(['$CURRENT_USER', '0', 'false']);
    expect(presetsFromRows(rows, ['owner', 'views', 'featured'])).toEqual({ presets, errors: {} });
  });

  it('reports unknown, duplicate and unnamed fields, and ignores blank rows', () => {
    const rows = [presetRows({ a: 1 })[0], presetRows({ a: 2 })[0], presetRows({ zz: 1 })[0]];
    rows.push({ key: 99, field: '', value: '' }, { key: 100, field: '', value: 'x' });
    const r = presetsFromRows(rows, ['a']);
    expect(Object.keys(r.errors).length).toBe(3);
    expect(r.presets).toEqual({ a: 1 });
    expect(presetsFromRows([{ key: 1, field: '', value: '' }], ['a']).presets).toBeNull();
  });
});
