import { describe, expect, it } from 'vitest';
import { ApiError } from '../api/errors';
import type { Collection } from '../api/types';
import {
  buildFormFields,
  convertValue,
  initialValues,
  isDirty,
  mapServerErrors,
  toPayload,
  validateValues,
  type FormField
} from './form';

const collection: Collection = {
  name: 'article',
  fields: [
    { name: 'title', type: 'string', nullable: false, unique: false, default: null },
    { name: 'slug', type: 'string', nullable: true, unique: true, default: null },
    { name: 'body', type: 'text', nullable: true, unique: false, default: null },
    { name: 'views', type: 'integer', nullable: false, unique: false, default: 0 },
    { name: 'big', type: 'bigint', nullable: true, unique: false, default: null },
    { name: 'price', type: 'decimal', nullable: true, unique: false, default: null },
    { name: 'featured', type: 'boolean', nullable: false, unique: false, default: false },
    { name: 'published', type: 'boolean', nullable: true, unique: false, default: null },
    { name: 'published_at', type: 'timestamp', nullable: true, unique: false, default: null },
    { name: 'author', type: 'uuid', nullable: true, unique: false, default: null },
    { name: 'meta', type: 'json', nullable: true, unique: false, default: null }
  ]
};
const fields = buildFormFields(collection);
const by = (name: string): FormField => fields.find((f) => f.name === name) as FormField;
const UUID = '123e4567-e89b-12d3-a456-426614174000';

describe('form generation', () => {
  it('keeps a user-defined published_at editable only while the collection has no workflow', () => {
    expect(fields.some((field) => field.name === 'published_at')).toBe(true);
    expect(buildFormFields({ ...collection, workflow: 'draft_publish' }).some((field) => field.name === 'published_at')).toBe(false);
  });

  it('creates one input per field with the right kind', () => {
    expect(Object.fromEntries(fields.map((f) => [f.name, f.kind]))).toEqual({
      title: 'text',
      slug: 'text',
      body: 'textarea',
      views: 'number',
      big: 'number',
      price: 'decimal',
      featured: 'checkbox',
      published: 'tristate',
      published_at: 'datetime',
      author: 'uuid',
      meta: 'json'
    });
  });

  it('every Phase 1 field type has an input', () => {
    const types = new Set(fields.map((f) => f.type));
    for (const t of ['string', 'text', 'integer', 'bigint', 'boolean', 'decimal', 'timestamp', 'uuid', 'json']) {
      expect(types.has(t as never)).toBe(true);
    }
  });

  it('required means not nullable and without a default', () => {
    expect(by('title').required).toBe(true);
    expect(by('views').required).toBe(false); // has a default
    expect(by('slug').required).toBe(false);
    expect(by('slug').unique).toBe(true);
  });

  it('prefills defaults for new items and values for existing ones', () => {
    expect(initialValues(fields)).toMatchObject({ title: '', views: '0', featured: false, published: '' });
    const item = { title: 'Hi', views: 5, featured: true, published: false, meta: { a: 1 }, price: '9.90', body: null };
    expect(initialValues(fields, item)).toMatchObject({
      title: 'Hi',
      views: '5',
      featured: true,
      published: 'false',
      meta: '{\n  "a": 1\n}',
      price: '9.90',
      body: ''
    });
  });
});

describe('conversion and validation', () => {
  it('converts integers and checks ranges', () => {
    expect(convertValue(by('views'), ' 42 ')).toEqual({ ok: true, value: 42 });
    expect(convertValue(by('views'), '4.5').ok).toBe(false);
    expect(convertValue(by('views'), '2147483648').ok).toBe(false);
    expect(convertValue(by('big'), '2147483648')).toEqual({ ok: true, value: 2147483648 });
    // beyond 2^53 the digits must reach the server unrounded, as a JSON number (see bigIntLiteral)
    const huge = convertValue(by('big'), '9223372036854775807');
    expect(huge.ok && JSON.stringify({ big: huge.value })).toBe('{"big":9223372036854775807}');
    expect(convertValue(by('big'), '9223372036854775808').ok).toBe(false);
  });

  it('sends decimals as strings so no precision is lost', () => {
    expect(convertValue(by('price'), '9.90')).toEqual({ ok: true, value: '9.90' });
    expect(convertValue(by('price'), '.5')).toEqual({ ok: true, value: '0.5' });
    expect(convertValue(by('price'), '-.5')).toEqual({ ok: true, value: '-0.5' });
    expect(convertValue(by('price'), 'x').ok).toBe(false);
  });

  it('limits strings to 255 characters', () => {
    expect(convertValue(by('title'), 'a'.repeat(255)).ok).toBe(true);
    expect(convertValue(by('title'), 'a'.repeat(256)).ok).toBe(false);
    expect(convertValue(by('body'), 'a'.repeat(5000)).ok).toBe(true);
  });

  it('validates uuid, timestamp and json', () => {
    expect(convertValue(by('author'), UUID)).toEqual({ ok: true, value: UUID });
    expect(convertValue(by('author'), 'nope').ok).toBe(false);
    const ts = convertValue(by('published_at'), '2026-01-31T10:00');
    expect(ts.ok && typeof ts.value === 'string' && ts.value.endsWith('Z')).toBe(true);
    expect(convertValue(by('published_at'), 'yesterday').ok).toBe(false);
    expect(convertValue(by('meta'), '{"a": [1]}')).toEqual({ ok: true, value: { a: [1] } });
    expect(convertValue(by('meta'), '{').ok).toBe(false);
    expect(convertValue(by('meta'), 'null')).toEqual({ ok: true, value: null }); // nullable json
    expect(convertValue({ ...by('meta'), nullable: false }, 'null').ok).toBe(false);
  });

  it('tristate booleans', () => {
    expect(convertValue(by('published'), 'true')).toEqual({ ok: true, value: true });
    expect(convertValue(by('published'), 'false')).toEqual({ ok: true, value: false });
  });

  it('validateValues flags missing required and malformed values by field name', () => {
    const values = { ...initialValues(fields), views: 'abc', author: 'x' };
    const errors = validateValues(fields, values);
    expect(errors.title).toBe('This field is required');
    expect(errors.views).toBe('Enter a whole number');
    expect(errors.author).toMatch(/UUID/);
    expect(errors.slug).toBeUndefined();
    expect(errors.featured).toBeUndefined(); // a checkbox is never blank
    expect(validateValues(fields, { ...initialValues(fields), title: 'ok' })).toEqual({});
  });
});

describe('toPayload', () => {
  it('create: leaves blank optional fields out so server defaults apply', () => {
    const values = { ...initialValues(fields), title: 'Hello', views: '7', price: '1.5' };
    expect(toPayload(fields, values, 'create')).toEqual({ title: 'Hello', views: 7, price: '1.5', featured: false });
  });

  it('update: sends only what changed, and null for cleared nullable fields', () => {
    const original = { title: 'Hello', slug: 'hello', views: 7, price: '1.50', featured: false, published_at: '2026-01-01T00:00:00Z' };
    const values = initialValues(fields, original);
    expect(toPayload(fields, values, 'update', original)).toEqual({});
    const changed = { ...values, title: 'Bye', slug: '', views: '8' };
    expect(toPayload(fields, changed, 'update', original)).toEqual({ title: 'Bye', slug: null, views: 8 });
    // a bigint beyond 2^53 (rounded by JSON.parse on the way in) that is not touched is not sent again, and an edit is
    const stored = { ...original, big: 9007199254740992 };
    const big = initialValues(fields, stored);
    expect(toPayload(fields, big, 'update', stored)).toEqual({});
    expect(JSON.stringify(toPayload(fields, { ...big, big: '9007199254740993' }, 'update', stored))).toBe(
      '{"big":9007199254740993}'
    );
  });

  it('update: equal numbers rendered differently do not count as changes', () => {
    const original = { title: 't', views: 1, price: '9.9', featured: false };
    const values = { ...initialValues(fields, original), price: '9.90' };
    expect(toPayload(fields, values, 'update', original)).toEqual({});
  });

  it('isDirty compares against the initial values', () => {
    const a = initialValues(fields);
    expect(isDirty(a, { ...a })).toBe(false);
    expect(isDirty(a, { ...a, title: 'x' })).toBe(true);
  });
});

describe('mapServerErrors', () => {
  const api = (status: number, code: string, message: string, details?: unknown) =>
    new ApiError(status, message, undefined, { code, details });

  it('maps details.field (invalid_value, field_not_allowed)', () => {
    const r = mapServerErrors(api(400, 'invalid_value', "invalid value for field 'views': too big", { field: 'views' }), fields);
    expect(r.fields).toEqual({ views: "invalid value for field 'views': too big" });
    expect(r.general).toEqual([]);
  });

  it('maps missing_field and unknown_field from the message', () => {
    expect(mapServerErrors(api(422, 'missing_field', "field 'title' is required"), fields).fields).toHaveProperty('title');
    expect(mapServerErrors(api(422, 'unknown_field', "unknown field 'nope' in collection 'article'"), fields).general).toHaveLength(1);
  });

  it('maps a unique violation via the constraint name', () => {
    const r = mapServerErrors(api(409, 'conflict', 'a unique constraint was violated', { constraint: 'c_article_slug_key' }), fields);
    expect(r.fields.slug).toMatch(/unique/);
    expect(mapServerErrors(api(409, 'conflict', 'x', { constraint: 'c_article_zzz_key' }), fields).general).toHaveLength(1);
  });

  it('everything else is a general message', () => {
    expect(mapServerErrors(api(400, 'validation_failed', 'validation failed', { rows: 1 }), fields)).toEqual({
      fields: {},
      general: ['validation failed']
    });
    expect(mapServerErrors(new Error('boom'), fields).general).toEqual(['boom']);
    expect(mapServerErrors('weird', fields).general).toEqual(['weird']);
  });

  it('ignores details.field naming something that is not in the form', () => {
    const r = mapServerErrors(api(403, 'field_not_allowed', "field 'secret' is not allowed", { field: 'secret' }), fields);
    expect(r.fields).toEqual({});
    expect(r.general).toHaveLength(1);
  });
});
