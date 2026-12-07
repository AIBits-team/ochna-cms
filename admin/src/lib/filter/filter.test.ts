import { describe, expect, it } from 'vitest';
import type { Collection } from '../api/types';
import {
  OPERATORS,
  OPERATOR_META,
  combineFilters,
  conditionToJson,
  countConditions,
  emptyRoot,
  filterFields,
  filterLimitError,
  filterToTree,
  groupDepth,
  joinList,
  measureFilter,
  newCondition,
  newGroup,
  operatorsFor,
  parseFilterJson,
  parseScalar,
  searchFilter,
  searchableFields,
  splitList,
  treeToFilter,
  type FilterFieldDef,
  type GroupNode
} from './filter';

const collection: Collection = {
  name: 'article',
  fields: [
    { name: 'title', type: 'string', nullable: false, unique: false, default: null },
    { name: 'views', type: 'integer', nullable: false, unique: false, default: 0 },
    { name: 'price', type: 'decimal', nullable: true, unique: false, default: null },
    { name: 'published', type: 'boolean', nullable: true, unique: false, default: null },
    { name: 'meta', type: 'json', nullable: true, unique: false, default: null },
    { name: 'owner', type: 'uuid', nullable: true, unique: false, default: null }
  ]
};
const fields: FilterFieldDef[] = filterFields(collection);

const cond = (field: string, op: string, value = '', value2 = '') =>
  newCondition({ field, op: op as never, value, value2 });
const toJson = (root: GroupNode) => treeToFilter(root, fields);

describe('operator catalogue', () => {
  it('covers every operator of ochna-query plus the _nempty shorthand', () => {
    expect([...OPERATORS].sort()).toEqual(
      [
        '_eq', '_neq', '_lt', '_lte', '_gt', '_gte', '_in', '_nin', '_null', '_nnull', '_empty',
        '_contains', '_icontains', '_starts_with', '_istarts_with', '_ends_with', '_between'
      ].sort()
    );
    for (const op of OPERATORS) expect(OPERATOR_META[op].op).toBe(op);
    expect(OPERATOR_META._nempty.arity).toBe(0);
  });

  it('offers only operators the server accepts for the type', () => {
    expect(operatorsFor('string')).toContain('_icontains');
    expect(operatorsFor('string')).toContain('_empty');
    expect(operatorsFor('integer')).toContain('_between');
    expect(operatorsFor('integer')).not.toContain('_contains');
    expect(operatorsFor('boolean')).toEqual(['_eq', '_neq', '_in', '_nin', '_null', '_nnull']);
    expect(operatorsFor('uuid')).toEqual(['_eq', '_neq', '_in', '_nin', '_null', '_nnull']);
    expect(operatorsFor('json')).toEqual(['_eq', '_neq', '_contains', '_null', '_nnull']);
    expect(operatorsFor('timestamp')).toContain('_in');
    expect(operatorsFor('timestamp')).not.toContain('_contains');
  });
});

describe('parseScalar', () => {
  it('converts per type', () => {
    expect(parseScalar('integer', ' 42 ')).toEqual({ ok: true, value: 42 });
    expect(parseScalar('integer', '4.2').ok).toBe(false);
    expect(parseScalar('integer', '9007199254740993')).toEqual({ ok: true, value: '9007199254740993' });
    expect(parseScalar('decimal', '9.90')).toEqual({ ok: true, value: 9.9 });
    expect(parseScalar('decimal', 'abc').ok).toBe(false);
    expect(parseScalar('boolean', 'true')).toEqual({ ok: true, value: true });
    expect(parseScalar('boolean', 'yes').ok).toBe(false);
    expect(parseScalar('string', ' keep spaces ')).toEqual({ ok: true, value: ' keep spaces ' });
    expect(parseScalar('timestamp', '2026-01-31T10:00:00Z')).toEqual({ ok: true, value: '2026-01-31T10:00:00.000Z' });
    expect(parseScalar('timestamp', 'nope').ok).toBe(false);
    expect(parseScalar('uuid', 'not-a-uuid').ok).toBe(false);
    expect(parseScalar('json', '{"a":1}')).toEqual({ ok: true, value: { a: 1 } });
    expect(parseScalar('json', '{').ok).toBe(false);
  });

  it('passes variables through for any scalar type', () => {
    expect(parseScalar('uuid', '$CURRENT_USER')).toEqual({ ok: true, value: '$CURRENT_USER' });
    expect(parseScalar('timestamp', '$NOW')).toEqual({ ok: true, value: '$NOW' });
    expect(parseScalar('integer', '$CURRENT_ROLE')).toEqual({ ok: true, value: '$CURRENT_ROLE' });
  });
});

describe('lists', () => {
  it('splits comma form and JSON array form', () => {
    expect(splitList('a, b ,c')).toEqual(['a', 'b', 'c']);
    expect(splitList('["a,b", "c"]')).toEqual(['a,b', 'c']);
    expect(splitList(' , ')).toEqual([]);
  });
  it('joins back unambiguously', () => {
    expect(joinList(['a', 'b'])).toBe('a, b');
    expect(splitList(joinList(['a,b', 'c']))).toEqual(['a,b', 'c']);
  });
});

describe('conditionToJson', () => {
  it('builds every arity', () => {
    expect(conditionToJson(cond('views', '_gt', '5'), 'integer')).toEqual({ ok: true, value: { _gt: 5 } });
    expect(conditionToJson(cond('views', '_between', '1', '9'), 'integer')).toEqual({ ok: true, value: { _between: [1, 9] } });
    expect(conditionToJson(cond('views', '_in', '1, 2,3'), 'integer')).toEqual({ ok: true, value: { _in: [1, 2, 3] } });
    expect(conditionToJson(cond('title', '_null'), 'string')).toEqual({ ok: true, value: { _null: true } });
    expect(conditionToJson(cond('title', '_nnull'), 'string')).toEqual({ ok: true, value: { _nnull: true } });
    expect(conditionToJson(cond('title', '_empty'), 'string')).toEqual({ ok: true, value: { _empty: true } });
    expect(conditionToJson(cond('title', '_nempty'), 'string')).toEqual({ ok: true, value: { _empty: false } });
    expect(conditionToJson(cond('title', '_istarts_with', 'Ab'), 'string')).toEqual({ ok: true, value: { _istarts_with: 'Ab' } });
  });

  it('allows an empty string operand for text but demands a value elsewhere', () => {
    expect(conditionToJson(cond('title', '_eq', ''), 'string')).toEqual({ ok: true, value: { _eq: '' } });
    expect(conditionToJson(cond('views', '_eq', ''), 'integer').ok).toBe(false);
  });

  it('rejects operators that do not apply to the type', () => {
    const r = conditionToJson(cond('views', '_contains', 'x'), 'integer');
    expect(r.ok).toBe(false);
    expect(conditionToJson(cond('published', '_gt', 'true'), 'boolean').ok).toBe(false);
  });

  it('reports bad list and between operands', () => {
    expect(conditionToJson(cond('views', '_in', ''), 'integer').ok).toBe(false);
    expect(conditionToJson(cond('views', '_in', '1, x'), 'integer').ok).toBe(false);
    expect(conditionToJson(cond('views', '_between', '1', ''), 'integer').ok).toBe(false);
  });

  it('json fields compare with JSON operands', () => {
    expect(conditionToJson(cond('meta', '_contains', '{"tags":["a"]}'), 'json')).toEqual({
      ok: true,
      value: { _contains: { tags: ['a'] } }
    });
  });
});

describe('treeToFilter', () => {
  it('is null for an empty tree', () => {
    expect(toJson(emptyRoot())).toEqual({ filter: null, errors: {}, conditions: 0 });
  });

  it('a single condition is not wrapped', () => {
    const r = toJson(newGroup('and', [cond('title', '_eq', 'x')]));
    expect(r.filter).toEqual({ title: { _eq: 'x' } });
    expect(r.conditions).toBe(1);
  });

  it('wraps several conditions in _and / _or', () => {
    const kids = () => [cond('title', '_contains', 'a'), cond('views', '_gte', '10')];
    expect(toJson(newGroup('and', kids())).filter).toEqual({
      _and: [{ title: { _contains: 'a' } }, { views: { _gte: 10 } }]
    });
    expect(toJson(newGroup('or', kids())).filter).toEqual({
      _or: [{ title: { _contains: 'a' } }, { views: { _gte: 10 } }]
    });
  });

  it('nests groups and negation', () => {
    const tree = newGroup('and', [
      cond('published', '_eq', 'true'),
      newGroup('or', [cond('views', '_gt', '100'), cond('title', '_starts_with', 'Hot')]),
      newGroup('and', [cond('owner', '_eq', '$CURRENT_USER')], true)
    ]);
    expect(toJson(tree).filter).toEqual({
      _and: [
        { published: { _eq: true } },
        { _or: [{ views: { _gt: 100 } }, { title: { _starts_with: 'Hot' } }] },
        { _not: { owner: { _eq: '$CURRENT_USER' } } }
      ]
    });
    expect(groupDepth(tree)).toBe(2);
    expect(countConditions(tree)).toBe(4);
  });

  it('a negated group with several children negates the combination', () => {
    const tree = newGroup('or', [cond('views', '_lt', '1'), cond('views', '_gt', '9')], true);
    expect(toJson(tree).filter).toEqual({ _not: { _or: [{ views: { _lt: 1 } }, { views: { _gt: 9 } }] } });
  });

  it('skips invalid conditions and reports them by key', () => {
    const bad = cond('views', '_eq', 'abc');
    const noField = cond('', '_eq', 'x');
    const unknown = cond('nope', '_eq', 'x');
    const ok = cond('title', '_eq', 'x');
    const r = toJson(newGroup('and', [bad, noField, unknown, ok]));
    expect(r.filter).toEqual({ title: { _eq: 'x' } });
    expect(Object.keys(r.errors).map(Number).sort()).toEqual([bad.key, noField.key, unknown.key].sort());
    expect(r.errors[noField.key]).toBe('Choose a field');
  });

  it('empty nested groups contribute nothing', () => {
    expect(toJson(newGroup('and', [newGroup('or', []), newGroup('and', [], true)])).filter).toBeNull();
  });
});

describe('filterToTree', () => {
  const roundTrip = (filter: Record<string, unknown>) => {
    const tree = filterToTree(filter, fields);
    expect(tree).not.toBeNull();
    return toJson(tree as GroupNode);
  };

  it('treats empty input as an empty root', () => {
    expect(filterToTree(null)?.children).toEqual([]);
    expect(filterToTree({})?.children).toEqual([]);
  });

  it('round-trips every operator', () => {
    const samples: Record<string, unknown>[] = [
      { views: { _eq: 1 } },
      { views: { _neq: 1 } },
      { views: { _lt: 1 } },
      { views: { _lte: 1 } },
      { views: { _gt: 1 } },
      { views: { _gte: 1 } },
      { views: { _in: [1, 2] } },
      { views: { _nin: [1, 2] } },
      { views: { _null: true } },
      { views: { _nnull: true } },
      { title: { _empty: true } },
      { title: { _empty: false } },
      { title: { _contains: 'a' } },
      { title: { _icontains: 'a' } },
      { title: { _starts_with: 'a' } },
      { title: { _istarts_with: 'a' } },
      { title: { _ends_with: 'a' } },
      { views: { _between: [1, 5] } }
    ];
    for (const f of samples) expect(roundTrip(f).filter).toEqual(f);
  });

  it('round-trips nested groups with _not', () => {
    const f = {
      _and: [
        { published: { _eq: true } },
        { _or: [{ views: { _gt: 100 } }, { _not: { title: { _icontains: 'draft' } } }] },
        { _not: { _or: [{ views: { _lt: 1 } }, { views: { _gt: 9 } }] } }
      ]
    };
    const r = roundTrip(f);
    expect(r.errors).toEqual({});
    expect(r.filter).toEqual(f);
  });

  it('understands shorthands and normalises them', () => {
    expect(roundTrip({ title: 'x' }).filter).toEqual({ title: { _eq: 'x' } });
    expect(roundTrip({ title: null }).filter).toEqual({ title: { _null: true } });
    expect(roundTrip({ title: { _eq: null } }).filter).toEqual({ title: { _null: true } });
    expect(roundTrip({ title: { _neq: null } }).filter).toEqual({ title: { _nnull: true } });
    expect(roundTrip({ views: { _null: false } }).filter).toEqual({ views: { _nnull: true } });
    expect(roundTrip({ views: { _nnull: false } }).filter).toEqual({ views: { _null: true } });
  });

  it('turns an implicit AND (several keys / several operators) into an and group', () => {
    expect(roundTrip({ title: { _eq: 'a' }, views: { _gt: 1 } }).filter).toEqual({
      _and: [{ title: { _eq: 'a' } }, { views: { _gt: 1 } }]
    });
    expect(roundTrip({ views: { _gt: 1, _lt: 5 } }).filter).toEqual({
      _and: [{ views: { _gt: 1 } }, { views: { _lt: 5 } }]
    });
  });

  it('keeps variables and json operands', () => {
    expect(roundTrip({ owner: { _eq: '$CURRENT_USER' } }).filter).toEqual({ owner: { _eq: '$CURRENT_USER' } });
    expect(roundTrip({ meta: { _contains: { tags: ['a'] } } }).filter).toEqual({ meta: { _contains: { tags: ['a'] } } });
    expect(roundTrip({ meta: { _contains: '5' } }).filter).toEqual({ meta: { _contains: '5' } });
    expect(roundTrip({ title: { _in: ['a,b', 'c'] } }).filter).toEqual({ title: { _in: ['a,b', 'c'] } });
  });

  it('puts a lone negated condition into a negated group', () => {
    const tree = filterToTree({ _not: { title: { _eq: 'x' } } }, fields) as GroupNode;
    expect(tree.children).toHaveLength(1);
    const g = tree.children[0] as GroupNode;
    expect(g.kind).toBe('group');
    expect(g.negate).toBe(true);
    expect(toJson(tree).filter).toEqual({ _not: { title: { _eq: 'x' } } });
  });

  it('returns null for what the builder cannot show', () => {
    expect(filterToTree({ title: { _regex: 'x' } })).toBeNull();
    expect(filterToTree({ title: { _in: 'x' } })).toBeNull();
    expect(filterToTree({ title: { _between: [1] } })).toBeNull();
    expect(filterToTree({ title: { nested: { _eq: 1 } } })).toBeNull();
    expect(filterToTree({ _and: 'x' })).toBeNull();
    expect(filterToTree({ title: [1] })).toBeNull();
    expect(filterToTree({ _bogus: [] })).toBeNull();
    expect(filterToTree({ title: {} })).toBeNull();
  });
});

describe('limits', () => {
  it('measures depth and size like the server', () => {
    expect(measureFilter({ a: { _eq: 1 } })).toEqual({ depth: 1, nodes: 1 });
    expect(measureFilter({ _and: [{ a: { _eq: 1 } }, { _not: { b: { _gt: 2, _lt: 3 } } }] })).toEqual({
      depth: 3,
      nodes: 5
    });
  });

  it('reports filters over the limits', () => {
    let f: Record<string, unknown> = { a: { _eq: 1 } };
    for (let i = 0; i < 15; i++) f = { _not: f };
    expect(filterLimitError(f)).toBeNull(); // depth 16
    expect(filterLimitError({ _not: f })).toMatch(/17 levels/);
    const many = { _or: Array.from({ length: 501 }, (_, i) => ({ a: { _eq: i } })) };
    expect(filterLimitError(many)).toMatch(/502 conditions/);
    expect(filterLimitError(null)).toBeNull();
  });
});

describe('raw JSON and combining', () => {
  it('parses the JSON editor text', () => {
    expect(parseFilterJson('')).toEqual({ ok: true, value: null });
    expect(parseFilterJson('{}')).toEqual({ ok: true, value: null });
    expect(parseFilterJson('{"a": 1}')).toEqual({ ok: true, value: { a: 1 } });
    expect(parseFilterJson('[1]').ok).toBe(false);
    expect(parseFilterJson('{oops').ok).toBe(false);
  });

  it('combines filters with AND, ignoring empty ones', () => {
    expect(combineFilters(null, {}, undefined)).toBeNull();
    expect(combineFilters({ a: 1 }, null)).toEqual({ a: 1 });
    expect(combineFilters({ a: 1 }, { b: 2 })).toEqual({ _and: [{ a: 1 }, { b: 2 }] });
  });

  it('builds a search filter over text fields', () => {
    expect(searchableFields(collection)).toEqual(['title']);
    expect(searchFilter('  hi ', ['title'])).toEqual({ title: { _icontains: 'hi' } });
    expect(searchFilter('hi', ['a', 'b'])).toEqual({ _or: [{ a: { _icontains: 'hi' } }, { b: { _icontains: 'hi' } }] });
    expect(searchFilter('  ', ['a'])).toBeNull();
    expect(searchFilter('x', [])).toBeNull();
  });
});
