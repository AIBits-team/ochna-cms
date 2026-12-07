import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { generateTypes, parseSchema, type SchemaSnapshot } from '../src/index.js';
import { assignTypeNames, pascal, singularPascal, singularize } from '../src/codegen/names.js';

const fixture = (name: string) => fileURLToPath(new URL(`./fixtures/${name}`, import.meta.url));
const schema = JSON.parse(readFileSync(fixture('schema.json'), 'utf8')) as SchemaSnapshot;

function field(name: string, type: string, extra: Record<string, unknown> = {}) {
  return { name, type, nullable: false, unique: false, default: null, ...extra };
}
function snap(...collections: { name: string; fields?: ReturnType<typeof field>[] }[]): SchemaSnapshot {
  return {
    version: 1,
    collections: collections.map((c) => ({ name: c.name, fields: (c.fields ?? []) as SchemaSnapshot['collections'][number]['fields'] }))
  };
}

describe('generateTypes', () => {
  it('matches the snapshot for a typical schema', () => {
    expect(generateTypes(schema)).toMatchSnapshot();
  });

  it('the committed fixture is up to date (run `node dist/cli.js codegen --from-file test/fixtures/schema.json --out test/fixtures/ochna.generated.ts` after changing the generator)', () => {
    expect(readFileSync(fixture('ochna.generated.ts'), 'utf8')).toBe(generateTypes(schema));
  });

  it('maps types, nullability and optionality', () => {
    const out = generateTypes(schema);
    const article = /export interface Article \{[^}]*\}/.exec(out)?.[0] ?? '';
    expect(article).toContain('title: string;');
    expect(article).toContain('slug: string | null;');
    expect(article).toContain('views: number;');
    expect(article).toContain('rating: string | null;'); // decimal travels as string
    expect(article).toContain('word_count: number | string;'); // bigint
    expect(article).toContain('published: boolean;');
    expect(article).toContain('published_at: string | null;');
    expect(article).toContain('author_id: string | null;');
    expect(article).toContain('meta: unknown;');
    const create = /export interface ArticleCreate \{[^}]*\}/.exec(out)?.[0] ?? '';
    expect(create).toContain('  title: string;'); // required: not null, no default
    expect(create).toContain('  word_count: number | string;'); // required
    expect(create).toContain('  views?: number;'); // has a default
    expect(create).toContain('  slug?: string | null;'); // nullable
    const update = /export interface ArticleUpdate \{[^}]*\}/.exec(out)?.[0] ?? '';
    expect(update).toContain('  title?: string;');
    expect(update).not.toContain('title: string;');
  });

  it('is deterministic: independent of input order, node id, field ids and version of ids', () => {
    const shuffled: SchemaSnapshot = {
      ...schema,
      node_id: 'node-b',
      collections: [...schema.collections]
        .reverse()
        .map((c) => ({ ...c, id: 'other', fields: [...c.fields].reverse().map((f) => ({ ...f, id: 'zzz' })) }))
    };
    expect(generateTypes(shuffled)).toBe(generateTypes(schema));
    expect(generateTypes(schema)).toBe(generateTypes(schema));
  });

  it('sorts collections and fields by code point', () => {
    const out = generateTypes(
      snap(
        { name: 'b', fields: [field('z', 'string'), field('B', 'string'), field('a', 'string')] },
        { name: 'a' }
      )
    );
    expect(out.indexOf('export interface A ')).toBeLessThan(out.indexOf('export interface B '));
    const b = /export interface B \{[^}]*\}/.exec(out)?.[0] ?? '';
    expect(b.indexOf('B: string')).toBeLessThan(b.indexOf('a: string'));
    expect(b.indexOf('a: string')).toBeLessThan(b.indexOf('z: string'));
  });

  it('emits declarations for .d.ts output', () => {
    expect(generateTypes(schema)).toContain('export const OchnaSchemaVersion = 7;');
    expect(generateTypes(schema, { declaration: true })).toContain('export declare const OchnaSchemaVersion: 7;');
  });

  it('handles an empty schema', () => {
    expect(generateTypes(snap())).toMatchSnapshot();
  });
});

describe('odd names', () => {
  const odd = snap(
    { name: 'class', fields: [field('default', 'string'), field('class', 'integer'), field('my-field', 'string'), field('2x', 'boolean', { nullable: true }), field('constructor', 'string'), field('__proto__', 'json', { nullable: true })] },
    { name: '2fa_codes', fields: [field('code', 'string')] },
    { name: 'article' },
    { name: 'articles' },
    { name: 'article_create' },
    { name: 'article_creates' },
    { name: 'string' },
    { name: 'record' },
    { name: 'collections' },
    { name: 'constructor' },
    { name: 'toString' },
    { name: 'a'.repeat(61) },
    { name: 'long_' + 'segment_'.repeat(7) + 'name' },
    { name: 'news' },
    { name: 'status' },
    { name: 'statuses' },
    { name: 'people' },
    { name: 'categories' },
    { name: 'movies' },
    { name: '___' },
    { name: 'Weird-Name.x y' },
    {
      name: 'defaults',
      fields: [
        field('evil', 'string', { default: '*/ export const pwned = 1; /*', nullable: false }),
        field('multi', 'text', { default: 'line1\nline2' }),
        field('id', 'string'),
        field('future', 'hologram')
      ]
    }
  );

  it('matches the snapshot', () => {
    expect(generateTypes(odd)).toMatchSnapshot();
  });

  it('assigns unique, valid identifiers (including Create/Update names)', () => {
    const names = assignTypeNames(odd.collections.map((c) => c.name));
    const all: string[] = [];
    for (const n of names.values()) all.push(n.item, n.create, n.update);
    expect(new Set(all).size).toBe(all.length);
    for (const n of all) expect(n).toMatch(/^[A-Za-z_$][A-Za-z0-9_$]*$/);
    // reserved names are never used for items
    for (const n of names.values()) {
      expect(['Collections', 'OchnaSchemaVersion', 'Record', 'String', 'Array']).not.toContain(n.item);
    }
  });

  it('keeps colliding collections apart deterministically', () => {
    const names = assignTypeNames(['articles', 'article', 'article_create']);
    expect(names.get('article')).toEqual({ item: 'Article', create: 'ArticleCreate', update: 'ArticleUpdate' });
    expect(names.get('articles')?.item).toBe('Articles');
    expect(names.get('article_create')?.item).toBe('ArticleCreateItem');
    // same result regardless of input order
    expect([...assignTypeNames(['article_create', 'article', 'articles'])].sort()).toEqual([...names].sort());
  });

  it('never lets a field default end the doc comment or inject code', () => {
    const out = generateTypes(odd);
    expect(out).not.toMatch(/^export const pwned/m);
    expect(out).toContain('Default: "*\\/ export const pwned = 1; /*".');
    expect(out).toContain('Default: "line1\\nline2".');
  });

  it('degrades unknown field types to unknown and drops colliding system fields', () => {
    const out = generateTypes(odd);
    const defaults = /export interface Default \{[^}]*\}/.exec(out)?.[0] ?? '';
    expect(defaults).toContain('future: unknown;');
    expect(defaults.match(/\bid: /g)).toHaveLength(1);
    expect(defaults).toContain('id: string;');
  });

  it('produces code that type-checks, as .ts and as .d.ts', () => {
    const dir = mkdtempSync(join(tmpdir(), 'ochna-gen-'));
    try {
      writeFileSync(join(dir, 'a.generated.ts'), generateTypes(odd));
      writeFileSync(join(dir, 'b.generated.d.ts'), generateTypes(odd, { declaration: true }));
      writeFileSync(join(dir, 'use.ts'), "import type { Collections } from './a.generated.js';\nexport type X = Collections['class']['item']['default'];\n");
      writeFileSync(
        join(dir, 'tsconfig.json'),
        JSON.stringify({
          compilerOptions: {
            noEmit: true,
            strict: true,
            skipLibCheck: false,
            target: 'es2022',
            module: 'nodenext',
            types: []
          },
          files: ['a.generated.ts', 'b.generated.d.ts', 'use.ts']
        })
      );
      const tsc = fileURLToPath(new URL('../node_modules/typescript/bin/tsc', import.meta.url));
      try {
        execFileSync(process.execPath, [tsc, '-p', dir], { stdio: 'pipe' });
      } catch (error) {
        throw new Error(String((error as { stdout?: Buffer }).stdout), { cause: error });
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }, 30_000);
});

describe('naming helpers', () => {
  it('singularises conservatively', () => {
    const cases: [string, string][] = [
      ['articles', 'article'],
      ['categories', 'category'],
      ['boxes', 'box'],
      ['classes', 'class'],
      ['statuses', 'status'],
      ['people', 'person'],
      ['movies', 'movie'],
      ['status', 'status'],
      ['news', 'news'],
      ['address', 'address'],
      ['analysis', 'analysis'],
      ['bus', 'bus'],
      ['ids', 'ids'],
      ['a', 'a'],
      ['constructor', 'constructor']
    ];
    for (const [input, expected] of cases) expect(singularize(input), input).toBe(expected);
  });

  it('builds PascalCase', () => {
    expect(singularPascal('blog_posts')).toBe('BlogPost');
    expect(pascal('blog_posts')).toBe('BlogPosts');
    expect(singularPascal('2fa_codes')).toBe('_2faCode');
    expect(singularPascal('___')).toBe('Collection');
    expect(singularPascal('héllo_wörld')).toBe('HLloWRld');
    expect(singularPascal('blogPosts')).toBe('BlogPost');
  });
});

describe('parseSchema', () => {
  it('defaults nullable to true and unique to false', () => {
    const s = parseSchema({ version: 1, collections: [{ name: 'a', fields: [{ name: 'x', type: 'string' }] }] });
    expect(s.collections[0]?.fields[0]).toMatchObject({ nullable: true, unique: false, default: null });
  });

  it('reports malformed input', () => {
    expect(() => parseSchema(null)).toThrow(/expected an object/);
    expect(() => parseSchema({ collections: [] })).toThrow(/version/);
    expect(() => parseSchema({ version: 1 })).toThrow(/collections/);
    expect(() => parseSchema({ version: 1, collections: [{}] })).toThrow(/name/);
    expect(() => parseSchema({ version: 1, collections: [{ name: 'a' }, { name: 'a' }] })).toThrow(/duplicate collection/);
    expect(() => parseSchema({ version: 1, collections: [{ name: 'a', fields: [{ name: 'x' }] }] })).toThrow(/type/);
    expect(() =>
      parseSchema({ version: 1, collections: [{ name: 'a', fields: [{ name: 'x', type: 'string' }, { name: 'x', type: 'string' }] }] })
    ).toThrow(/duplicate field/);
  });
});
