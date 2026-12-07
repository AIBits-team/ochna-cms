# @ochna/client

Typed JavaScript/TypeScript client and type generator for [Ochna CMS](../../README.md).

- Zero runtime dependencies; only the standard `fetch` (browsers, Node 20+, Deno, Bun, edge runtimes).
- ESM with type declarations (consumers need TypeScript 5.4 or newer for the typed API).
- Field names and value types of filters, sorts, selected fields and create/update bodies are checked at
  compile time, from types generated out of your schema (`ochna codegen`).

> Status: pre-alpha, `private: true`. It targets the REST contract described under
> [Server contract](#server-contract); that adapter is being built alongside this package.

## Quick start

```sh
# 1. generate types from a running server (or --from-file schema.json)
pnpm exec ochna codegen --url http://localhost:8080 --token "$OCHNA_TOKEN" --out src/ochna.generated.ts
```

```ts
// 2. use them
import { createClient, f } from '@ochna/client';
import type { Collections } from './ochna.generated';

const ochna = createClient<Collections>({
  url: 'http://localhost:8080',
  token: process.env.OCHNA_TOKEN // static API token; or use ochna.auth.login(...)
});

const articles = ochna.items('articles');

// fields narrows the result type: rows is Pick<Article, 'title' | 'created_at'>[]
const rows = await articles.list({
  fields: ['title', 'created_at'],
  filter: { title: { _contains: 'ochna' }, views: { _gte: 10 } },
  sort: ['-created_at', 'title'],
  limit: 10
});

await articles.create({ title: 'Hello', word_count: 120 }); // required fields come from the schema
const created = await articles.create({ title: 'Again', word_count: 1 });
await articles.update(created.id, { title: 'Hello again' });
```

Without a type argument (`createClient({ url })`) every collection and field is accepted and values are `unknown`.

## Client

```ts
createClient<Collections>({
  url: 'http://localhost:8080', // required; a relative '/api' works in browsers
  token: 'api-token',           // static API token, sent as `Authorization: Bearer <token>`
  fetch: customFetch,           // default: global fetch
  storage: myTokenStorage,      // default: in memory
  onTokenRefresh: (tokens) => {},
  timeout: 30_000,              // ms; 0 disables
  headers: { 'x-request-source': 'web' },
  autoRefresh: true
});
```

| Member | |
| --- | --- |
| `client.items(name)` | typed handle for one collection, see below |
| `client.auth` | `login({email, password})`, `logout()`, `refresh()`, `me()`, `getTokens()`, `setTokens(tokens \| null)` |
| `client.schema.get()` | `GET /schema` (version, node id, collections) |
| `client.request(method, path, {query, body, signal, ...})` | authenticated escape hatch for any other endpoint |

### Items

| Method | Request | Returns |
| --- | --- | --- |
| `list(query?, opts?)` | `GET /items/{c}` | `Item[]` |
| `page(query?, opts?)` | same, with `meta=total_count` | `{data, meta: {total_count}}` |
| `get(id, {fields}?, opts?)` | `GET /items/{c}/{id}` | `Item` |
| `create(data, opts?)` | `POST /items/{c}` | `Item` |
| `createMany(data[], opts?)` | `POST /items/{c}` (array body) | `Item[]` |
| `update(id, data, opts?)` | `PATCH /items/{c}/{id}` | `Item` |
| `updateMany({keys} \| {filter}, data, opts?)` | `PATCH /items/{c}` `{keys\|filter, data}` | `Item[]` |
| `delete(id, opts?)` | `DELETE /items/{c}/{id}` | `void` |
| `deleteMany({keys} \| {filter}, opts?)` | `DELETE /items/{c}` `{keys\|filter}` | `void` |
| `count(filter?, opts?)` | `GET /items/{c}?fields=id&limit=1&meta=total_count` | `number` |

`list` query: `fields`, `filter`, `sort` (`'-created_at'` is descending), `limit` (0 to 1000, server default 100),
`offset`. Every method takes per-request options `{signal, timeout, headers}`.

Bulk operations need exactly one of `keys` or `filter`; anything else throws before a request is made, and an
empty `keys` list is a no-op, so a bug cannot widen a delete to everything.

### Filters

The filter language is plain JSON, typed per collection:

```ts
articles.list({
  filter: {
    _or: [
      { title: { _icontains: 'rust' } },
      { _and: [{ published: true }, { views: { _between: [100, 1000] } }] }
    ],
    slug: { _nnull: true },
    author_id: '$CURRENT_USER' // dynamic variables: $CURRENT_USER, $CURRENT_ROLE, $NOW
  }
});
```

Operators: `_eq _neq _lt _lte _gt _gte _in _nin _null _nnull _contains _icontains _starts_with
_istarts_with _ends_with _between _empty`. Which ones a field accepts depends on its type (ordering operators on
strings and numbers, string operators on strings); the shorthand `{title: 'x'}` means `_eq`.

The compile-time check cannot tell the string-like field types apart (`string`, `text`, `uuid`, `timestamp`
and `decimal` are all `string` in TypeScript), but the server can: the substring operators (`_contains
_icontains _starts_with _istarts_with _ends_with`) and `_empty` are only valid on `string` and `text` fields, and
ordering operators (`_lt _lte _gt _gte _between`) are not valid on `uuid`, `boolean` or `json`. Anything else is
`400 invalid_operator`. An empty `_in` list matches nothing, an empty `_nin` list everything, `_and: []` everything
and `_or: []` nothing. In `updateMany`/`deleteMany`, a `filter` that matches every row by construction (`{}`,
`{_and: []}`, `{_or: [{}]}`, which is also what `{title: undefined}` becomes) is rejected by the server with
`400 invalid_operation`.

The `f` helper builds the same objects, and checks them against the type expected where they are used:

```ts
import { f, variables } from '@ochna/client';

articles.list({
  filter: f.and(
    f.contains('title', 'rust'),
    f.or(f.in('status', ['draft', 'review']), f.gt('views', 100)),
    f.not(f.isNull('published_at')),
    f.eq('author_id', variables.currentUser)
  )
});

articles.list({ filter: f.eq('titel', 'x') });  // compile error: unknown field
articles.list({ filter: f.eq('title', 3) });    // compile error: number is not a string
```

`f.eq neq lt lte gt gte in nin isNull notNull contains icontains startsWith istartsWith endsWith between empty
and or not`. `and` / `or` skip `undefined` arguments, so `f.and(a, onlyMine ? f.eq(...) : undefined)` works. A filter
built outside a typed position (for example `const x = f.eq('title', 'a')`) is not checked; annotate it
(`const x: Filter<Article> = ...`) or pass the type: `f.eq<Article, 'title'>('title', 'a')`.

### Authentication

```ts
await ochna.auth.login({ email: 'a@example.com', password: '...' }); // POST /auth/login, tokens are stored
const me = await ochna.auth.me();                                    // GET /users/me
await ochna.auth.logout();                                           // POST /auth/logout, tokens cleared
```

When a request fails with 401 `token_expired`, the client refreshes the access token (`POST /auth/refresh`) and
retries that request once. Concurrent requests that expire together share one refresh (single-flight), and a
request that expired with a token that has since been replaced is retried without refreshing again, so a rotating
refresh token is never spent twice. If the refresh token is rejected, the session is cleared and the original 401
is thrown (the refresh error is its `cause`); a network failure during refresh keeps the session. Static API
tokens (`token` option) are never refreshed.

Tokens live in memory by default. To keep them across reloads implement `TokenStorage` (`get()` and `set()`,
sync or async) or use `webTokenStorage(localStorage)`; `onTokenRefresh` is called after each refresh:

```ts
import { createClient, webTokenStorage } from '@ochna/client';
createClient({ url, storage: webTokenStorage(localStorage, 'my-app.ochna') });
```

### Errors, aborting, timeouts

```ts
import { OchnaError, NetworkError, TimeoutError } from '@ochna/client';

try {
  await articles.get('missing');
} catch (e) {
  if (e instanceof OchnaError) console.log(e.status, e.code, e.message, e.details); // 404 'not_found' ...
  else if (e instanceof TimeoutError) { /* request exceeded `timeout` (a NetworkError) */ }
  else if (e instanceof NetworkError) { /* no HTTP response: offline, DNS, CORS, ... */ }
}

const ac = new AbortController();
const p = articles.list({}, { signal: ac.signal, timeout: 5_000 });
ac.abort(); // p rejects with ac.signal.reason, unchanged (AbortError by default)
```

`OchnaError` has `status`, `code` (`error.code` from the body, or `http_error` for non-Ochna responses such as
proxy pages) and `details`. `status` is `0` for errors raised by the client itself (`invalid_response`,
`no_refresh_token`).

## `ochna codegen`

```sh
ochna codegen --url http://localhost:8080 [--token T] [--out ochna.generated.ts] [--watch] [--interval 2]
ochna codegen --from-file schema.json [--out src/ochna.d.ts]
```

| Option | |
| --- | --- |
| `--url` | server URL (env `OCHNA_URL`) |
| `--token` | API token (env `OCHNA_TOKEN`; prefer the variable, command lines are visible to other users) |
| `--from-file` | read a `GET /schema` JSON document instead of calling a server |
| `--out` | output file, default `ochna.generated.ts`; a name ending in `.d.ts` emits declarations only |
| `--watch` | poll `GET /schema` and rewrite the file when `version` changes (also when it goes backwards) |
| `--interval` | polling interval in seconds, default 2 |

Exit codes: 0 success, 1 failure (server, network, bad file), 2 usage error. In watch mode the first fetch must
succeed; later failures are reported once and polling continues.

For a schema with an `articles` collection it writes (abridged):

```ts
export interface Article { id: string; created_at: string; updated_at: string; title: string; slug: string | null; views: number; /* ... */ }
export interface ArticleCreate { title: string; slug?: string | null; views?: number; /* ... */ }
export interface ArticleUpdate { title?: string; slug?: string | null; views?: number; /* ... */ }
export type Collections = { articles: { item: Article; create: ArticleCreate; update: ArticleUpdate } };
export const OchnaSchemaVersion = 7;
```

- Type mapping: `string text uuid timestamp decimal` -> `string` (decimals travel as strings), `integer` -> `number`,
  `bigint` -> `number | string`, `boolean`, `json` -> `unknown`; nullable adds `| null`.
- On create, a field is required only if it is not nullable and has no default.
- Output is deterministic (collections and fields sorted by code point; no timestamps or node ids), so diffs only
  show real schema changes. The file is only rewritten when its content changes.
- Type names are PascalCase and singular-ish (`blog_posts` -> `BlogPost`). Collisions (`article` and `articles`,
  or a collection called `article_create`), names starting with a digit, builtin type names (`Record`,
  `String`, ...) and very long names are resolved deterministically; see the snapshot tests for examples.
  The `Collections` map keys are always the real collection names.

Programmatically: `import { generateTypes } from '@ochna/client'` (or `@ochna/client/codegen`):
`generateTypes(schema, { declaration?: boolean }): string`.

To type a client without codegen, describe the collections yourself:

```ts
import type { Collection, SystemFields } from '@ochna/client';
interface Post extends SystemFields { title: string; stars: number | null }
type Mine = { posts: Collection<Post> }; // create/update derived: every non-system field optional
createClient<Mine>({ url });
```

## Server contract

The client expects:

- `POST /auth/login {email, password}`, `POST /auth/refresh {refresh_token}` -> `{data: {access_token, refresh_token, expires_in}}`;
  `POST /auth/logout {refresh_token}`; `GET /users/me` -> `{data: {id, email, first_name, last_name, role: {id, name} | null, admin, app_access}}`.
- `GET|POST /items/{collection}`, `GET|PATCH|DELETE /items/{collection}/{id}`, bulk `PATCH`/`DELETE /items/{collection}`
  with `{keys|filter, data?}`; responses `{data, meta?: {total_count}}`.
- List query parameters `fields` (comma separated), `filter` (JSON), `sort` (comma separated, leading `-` descending),
  `limit`, `offset`, `meta=total_count`.
- Errors: HTTP status and `{error: {code, message, details?}}`; an expired access token is `401` with
  `error.code = "token_expired"`.
- `GET /schema` -> `{version, node_id, collections: [{name, fields: [{name, type, nullable, unique, default}]}]}`.

## Development

```sh
pnpm install
pnpm typecheck && pnpm lint && pnpm test && pnpm build
node dist/cli.js codegen --from-file test/fixtures/schema.json --out /tmp/out.ts
```

`pnpm test:e2e` runs the integration suite (`test/integration`) against a real `ochna-server`: it starts PostgreSQL
(`crates/scripts/test-pg.sh`, port `PGPORT`, default 5433), builds and starts two server nodes on a fresh database
(one with 1 s access tokens to exercise `token_expired`), and runs every SDK method, filter operator, error code,
`ochna codegen` (compiled with `tsc`) and `/openapi.json` against them. Point `pnpm test:integration` at a server you
started yourself with `OCHNA_E2E_URL` (plus `OCHNA_E2E_SHORT_URL`, `OCHNA_E2E_ADMIN_EMAIL`, `OCHNA_E2E_ADMIN_PASSWORD`,
see `test/integration/env.ts`); without `OCHNA_E2E_URL` the suite is skipped. After a schema or generator change refresh
`test/integration/e2e.generated.ts` with `OCHNA_E2E_UPDATE_GENERATED=1`.

`pnpm test` also type-checks `test/*.test-d.ts`, which prove with `@ts-expect-error` that wrong field names and
value types do not compile. After changing the generator, regenerate the committed fixture used by those tests:
`node dist/cli.js codegen --from-file test/fixtures/schema.json --out test/fixtures/ochna.generated.ts`.
