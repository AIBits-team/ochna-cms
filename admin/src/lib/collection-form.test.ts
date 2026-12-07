import { describe, expect, it } from 'vitest';
import { identifierError, isValid, newRow, toRequest, validateForm } from './collection-form';

describe('identifierError', () => {
  it('accepts snake_case identifiers', () => {
    expect(identifierError('blog_posts2', 'x')).toBeUndefined();
  });
  it.each(['', 'Posts', '1abc', 'a-b', 'a b', 'x'.repeat(64)])('rejects %j', (v) => {
    expect(identifierError(v, 'Name')).toBeTypeOf('string');
  });
});

describe('validateForm', () => {
  it('passes a valid form', () => {
    const rows = [newRow({ name: 'title' }), newRow({ name: 'body', type: 'text' })];
    expect(isValid(validateForm('posts', rows))).toBe(true);
  });

  it('flags empty field list, bad names and duplicates per row', () => {
    expect(validateForm('posts', []).fields).toBeTypeOf('string');
    const a = newRow({ name: 'dup' });
    const b = newRow({ name: 'dup' });
    const c = newRow({ name: '' });
    const errors = validateForm('Bad Name', [a, b, c]);
    expect(errors.name).toBeTypeOf('string');
    expect(errors.rows[a.key]).toBeUndefined();
    expect(errors.rows[b.key]).toMatch(/Duplicate/);
    expect(errors.rows[c.key]).toMatch(/required/);
    expect(isValid(errors)).toBe(false);
  });
});

describe('toRequest', () => {
  it('builds the wire body with explicit flags and trimmed names', () => {
    const rows = [newRow({ name: ' slug ', type: 'string', unique: true }), newRow({ name: 'n', type: 'integer', nullable: true })];
    expect(toRequest(' posts ', rows)).toEqual({
      name: 'posts',
      fields: [
        { name: 'slug', type: 'string', nullable: false, unique: true },
        { name: 'n', type: 'integer', nullable: true, unique: false }
      ]
    });
  });
});
