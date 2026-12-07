import { describe, expect, it } from 'vitest';
import { f, variables } from '../src/index.js';

describe('f helpers', () => {
  it('builds single-operator conditions', () => {
    expect(f.eq('title', 'x')).toEqual({ title: { _eq: 'x' } });
    expect(f.neq('title', 'x')).toEqual({ title: { _neq: 'x' } });
    expect(f.lt('n', 1)).toEqual({ n: { _lt: 1 } });
    expect(f.lte('n', 1)).toEqual({ n: { _lte: 1 } });
    expect(f.gt('n', 1)).toEqual({ n: { _gt: 1 } });
    expect(f.gte('n', 1)).toEqual({ n: { _gte: 1 } });
    expect(f.in('title', ['a', 'b'])).toEqual({ title: { _in: ['a', 'b'] } });
    expect(f.nin('title', ['a'])).toEqual({ title: { _nin: ['a'] } });
    expect(f.isNull('body')).toEqual({ body: { _null: true } });
    expect(f.isNull('body', false)).toEqual({ body: { _null: false } });
    expect(f.notNull('body')).toEqual({ body: { _nnull: true } });
    expect(f.contains('title', 'x')).toEqual({ title: { _contains: 'x' } });
    expect(f.icontains('title', 'x')).toEqual({ title: { _icontains: 'x' } });
    expect(f.startsWith('title', 'x')).toEqual({ title: { _starts_with: 'x' } });
    expect(f.istartsWith('title', 'x')).toEqual({ title: { _istarts_with: 'x' } });
    expect(f.endsWith('title', 'x')).toEqual({ title: { _ends_with: 'x' } });
    expect(f.between('n', 1, 5)).toEqual({ n: { _between: [1, 5] } });
    expect(f.empty('title')).toEqual({ title: { _empty: true } });
  });

  it('combines with and / or / not, nested', () => {
    expect(f.and(f.eq('a', 1), f.or(f.eq('b', 2), f.not(f.isNull('c'))))).toEqual({
      _and: [{ a: { _eq: 1 } }, { _or: [{ b: { _eq: 2 } }, { _not: { c: { _null: true } } }] }]
    });
  });

  it('skips undefined and null arguments so conditions can be optional', () => {
    const onlyPublished = false as boolean;
    expect(f.and(f.eq('a', 1), onlyPublished ? f.eq('published', true) : undefined, undefined, null)).toEqual({
      _and: [{ a: { _eq: 1 } }]
    });
  });

  it('exposes the dynamic variables', () => {
    expect(f.eq('owner', variables.currentUser)).toEqual({ owner: { _eq: '$CURRENT_USER' } });
    expect(variables).toEqual({ currentUser: '$CURRENT_USER', currentRole: '$CURRENT_ROLE', now: '$NOW' });
  });
});
