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

describe('annotations', () => {
  it('are sent only when filled in, trimmed', () => {
    const rows = [
      newRow({ name: 'title', description: '  Headline ', agent_hint: '' }),
      newRow({ name: 'body', type: 'text' })
    ];
    expect(toRequest('posts', rows, { description: ' Blog posts ', agent_hint: '   ' })).toEqual({
      name: 'posts',
      description: 'Blog posts',
      fields: [
        { name: 'title', type: 'string', nullable: false, unique: false, description: 'Headline' },
        { name: 'body', type: 'text', nullable: false, unique: false }
      ]
    });
  });

  it('are limited in length', () => {
    const long = 'x'.repeat(2001);
    const row = newRow({ name: 'title', agent_hint: long });
    const errors = validateForm('posts', [row], { description: long, agent_hint: '' });
    expect(errors.notes).toMatch(/2000/);
    expect(errors.rows[row.key]).toMatch(/Agent hint/);
    expect(isValid(errors)).toBe(false);
    expect(isValid(validateForm('posts', [newRow({ name: 'ok' })], { description: 'fine', agent_hint: '' }))).toBe(true);
  });
});
