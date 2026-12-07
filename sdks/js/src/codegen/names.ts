/**
 * Derive TypeScript type names from collection names, deterministically and without collisions.
 */

const IRREGULAR = new Map<string, string>([
  ['people', 'person'],
  ['children', 'child'],
  ['men', 'man'],
  ['women', 'woman'],
  ['mice', 'mouse'],
  ['geese', 'goose'],
  ['feet', 'foot'],
  ['teeth', 'tooth']
]);

/** Words that end in "s" (or look plural) but are singular, or have no useful singular. */
const UNCOUNTABLE = new Set([
  'news',
  'series',
  'species',
  'data',
  'media',
  'metadata',
  'analytics',
  'settings',
  'status',
  'bus',
  'alias',
  'canvas',
  'atlas',
  'gas',
  'lens'
]);

/** "...ies" plurals whose singular ends in "ie", not "y". */
const IE_PLURALS = new Set([
  'movies',
  'cookies',
  'zombies',
  'rookies',
  'selfies',
  'smoothies',
  'genies',
  'brownies',
  'calories',
  'hoodies'
]);

/** Singularise an English word, conservatively: when unsure, leave it alone. */
export function singularize(word: string): string {
  const lower = word.toLowerCase();
  if (UNCOUNTABLE.has(lower)) return word;
  const irregular = IRREGULAR.get(lower);
  if (irregular !== undefined) return matchCase(irregular, word);
  if (word.length <= 3) return word;
  if (IE_PLURALS.has(lower)) return word.slice(0, -1);
  if (/(status|bus|alias|campus|bonus|virus|focus|atlas|canvas)es$/i.test(word)) return word.slice(0, -2);
  if (/ies$/i.test(word) && word.length > 4) return word.slice(0, -3) + (isUpper(word) ? 'Y' : 'y');
  if (/(ss|us|is|ous)$/i.test(word)) return word;
  if (/(sses|shes|ches|xes|zes)$/i.test(word)) return word.slice(0, -2);
  if (/s$/i.test(word)) return word.slice(0, -1);
  return word;
}

function isUpper(word: string): boolean {
  return word === word.toUpperCase();
}

function matchCase(replacement: string, original: string): string {
  return /^[A-Z]/.test(original)
    ? replacement.charAt(0).toUpperCase() + replacement.slice(1)
    : replacement;
}

/** Split into alphanumeric words; every other character is a separator. */
function words(name: string): string[] {
  return name.split(/[^A-Za-z0-9]+/).filter((w) => w !== '');
}

function capitalize(word: string): string {
  return word.charAt(0).toUpperCase() + word.slice(1);
}

const MAX_BASE_LENGTH = 80;

function finish(parts: string[]): string {
  let base = parts.map(capitalize).join('');
  if (base === '') base = 'Collection';
  if (/^[0-9]/.test(base)) base = `_${base}`;
  return base.slice(0, MAX_BASE_LENGTH);
}

/** `blog_posts` -> `BlogPost` (the last word is singularised). */
export function singularPascal(name: string): string {
  const parts = words(name);
  const last = parts.pop();
  if (last !== undefined) parts.push(singularize(last));
  return finish(parts);
}

/** `blog_posts` -> `BlogPosts`. */
export function pascal(name: string): string {
  return finish(words(name));
}

/** Names the generated file declares itself or that would shadow globals it relies on. */
export const RESERVED_TYPE_NAMES: ReadonlySet<string> = new Set([
  'Collections',
  'OchnaSchemaVersion',
  'Array',
  'BigInt',
  'Boolean',
  'Date',
  'Error',
  'Function',
  'Map',
  'Number',
  'Object',
  'Omit',
  'Partial',
  'Pick',
  'Promise',
  'Readonly',
  'Record',
  'Set',
  'String',
  'Symbol'
]);

export interface TypeNames {
  /** Interface of an item as read, for example `Article`. */
  item: string;
  /** Input of `create`, for example `ArticleCreate`. */
  create: string;
  /** Input of `update`, for example `ArticleUpdate`. */
  update: string;
}

/**
 * Assign unique type names to collections. Collections are processed in code-point order of
 * their names; each takes the first free candidate of: singular PascalCase, plain PascalCase,
 * then those with an `Item` suffix and a counter. The `Create` and `Update` names must be free
 * too, so a collection called `article_create` cannot clash with `article`'s input type.
 */
export function assignTypeNames(collectionNames: readonly string[]): Map<string, TypeNames> {
  const taken = new Set<string>(RESERVED_TYPE_NAMES);
  const result = new Map<string, TypeNames>();
  const sorted = [...collectionNames].sort(compareCodePoints);

  for (const name of sorted) {
    const singular = singularPascal(name);
    const plain = pascal(name);
    let chosen = tryClaim(singular, taken) ?? tryClaim(plain, taken);
    for (let n = 0; !chosen; n++) {
      const suffix = n === 0 ? 'Item' : `Item${n + 1}`;
      chosen = tryClaim(singular + suffix, taken) ?? tryClaim(plain + suffix, taken);
    }
    result.set(name, chosen);
  }
  return result;
}

function tryClaim(base: string, taken: Set<string>): TypeNames | undefined {
  const names: TypeNames = { item: base, create: `${base}Create`, update: `${base}Update` };
  if (taken.has(names.item) || taken.has(names.create) || taken.has(names.update)) return undefined;
  taken.add(names.item);
  taken.add(names.create);
  taken.add(names.update);
  return names;
}

export function compareCodePoints(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

const IDENTIFIER = /^[A-Za-z_$][A-Za-z0-9_$]*$/;

/** A property key: bare when it is a valid identifier, otherwise a quoted string. */
export function propertyKey(name: string): string {
  return IDENTIFIER.test(name) ? name : JSON.stringify(name);
}
