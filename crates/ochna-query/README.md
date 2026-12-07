# ochna-query

The Operation IR, the filter language and the SQL compiler/executor (ADR-003).

Protocol adapters (REST, GraphQL, SOAP, the JS SDK) translate their requests into the JSON shapes
below; the single enforcement point turns the caller's permissions into a [`Scope`](#scope); this
crate validates everything against the current `SchemaSnapshot`, compiles it to parameterised SQL and
runs it.

```rust
let compiled = ochna_query::compile(&snapshot, &op, &scope, &vars)?;          // pure, no I/O
let output   = ochna_query::execute(&pool, &snapshot, op, scope, vars).await?; // compile + run
```

Everything in this document is the JSON form (serde). Unknown keys are rejected, so typos fail loudly.

## Operations

An operation is an object with an `"op"` tag.

### read

```json
{
  "op": "read",
  "collection": "article",
  "fields": ["title", "views"],
  "filter": { "views": { "_gt": 10 } },
  "sort": [ { "field": "created_at", "desc": true }, { "field": "title" } ],
  "limit": 50,
  "offset": 0,
  "total_count": true
}
```

| key           | default | notes |
|---------------|---------|-------|
| `collection`  | required | collection name (not the table name) |
| `fields`      | all readable fields | list of field selectors. `"title"` selects a field. `{"author": ["name"]}` (a field of a related record) is reserved for relations: it parses but is rejected with `not_supported`. Duplicates are ignored. Must not be empty if present. |
| `filter`      | none    | see [Filter language](#filter-language) |
| `sort`        | `[]`    | at most 16 keys; `desc` defaults to `false`. Rows are always tie-broken by `id` ascending, so pagination is stable. NULLs sort like PostgreSQL (last ascending, first descending). |
| `limit`       | `100`   | `0..=1000` (`limit_exceeded` above). `0` with `total_count` is a pure count. |
| `offset`      | `0`     | |
| `total_count` | `false` | also return the number of rows matching the filter and scope, ignoring `limit`/`offset`. Rows and count come from one snapshot (`REPEATABLE READ`). |

### create

```json
{ "op": "create", "collection": "article", "items": [ { "title": "A" }, { "title": "B", "views": 3 } ] }
```

1 to 1000 records, inserted by **one** `INSERT` statement, so all or none. Fields that are absent take the
column default from the database (`DEFAULT` is emitted per row). A NOT NULL field without a default must be
present in every item (`missing_field`). `id`, `created_at`, `updated_at` cannot be set (`field_not_allowed`).
JSON `null` stores SQL NULL (and is `invalid_value` for NOT NULL fields). All items together may use at most 65535
values (`limit_exceeded`).

### update

```json
{ "op": "update", "collection": "article", "target": { "id": "<uuid>" }, "patch": { "title": "New" } }
```

`patch` must change at least one field (presets count). `updated_at` is set to `now()` automatically.

### delete

```json
{ "op": "delete", "collection": "article", "target": { "filter": { "views": 0 } } }
```

### target (update and delete)

| JSON | meaning |
|------|---------|
| `{"id": "<uuid>"}` | one row |
| `{"ids": ["<uuid>", ...]}` | up to 1000 rows |
| `{"filter": {...}}` | all rows matching; an empty filter (`{}`) is refused (`invalid_operation`) so that a missing filter can never mean "every row" |

A target that matches nothing is **not** an error: the output has zero rows. Adapters decide whether that is a 404.
The same holds for rows hidden by the scope filter, so the response never reveals whether a hidden row exists.

### output

```json
{ "rows": [ { "id": "6f1c...", "created_at": "2026-12-07T10:00:00.123456Z", "updated_at": "...", "title": "A", "price": "12.50" } ],
  "total_count": 42 }
```

`total_count` is only present for reads with `total_count: true`. Writes return the affected rows
(`RETURNING`), restricted to the readable fields.

| field type  | JSON in output |
|-------------|----------------|
| `string`, `text` | string |
| `integer`, `bigint` | number |
| `boolean` | `true` / `false` |
| `decimal` | **string**, exact, scale preserved (`"12.50"`) |
| `timestamp`, `created_at`, `updated_at` | RFC 3339 UTC with microseconds, `"2026-03-04T03:06:07.123456Z"` |
| `uuid`, `id` | string |
| `json` | the nested JSON value |
| NULL | `null` |

### input value coercion (create, update)

| field type | accepted JSON |
|------------|---------------|
| `string` | string, at most 255 characters, no NUL |
| `text` | string, no NUL |
| `integer` | integer in the 32-bit range |
| `bigint` | integer in the 64-bit range |
| `boolean` | `true` / `false` |
| `decimal` | number, or a decimal string `-?digits[.digits]` (use strings for more than ~15 significant digits: JSON numbers are parsed as doubles) |
| `timestamp` | RFC 3339 string with offset; stored as UTC |
| `uuid` | UUID string |
| `json` | any JSON value other than `null` (`null` means SQL NULL); strings must not contain `\u0000` |

In filters the same rules apply, except that query-string style strings are also accepted for numbers and
booleans (`"5"`, `"true"`) and the 255 character limit is not enforced.

## Filter language

A filter is a JSON object.

```json
{ "title": { "_eq": "x" } }
{ "title": "x" }                                  // shorthand for _eq
{ "title": null }                                 // shorthand for _null
{ "views": { "_gt": 1, "_lt": 10 } }              // several operators on one field: AND
{ "published": true, "views": { "_gt": 1 } }      // several keys: AND
{ "_and": [ {...}, {...} ] }
{ "_or":  [ {...}, {...} ] }
{ "_not": {...} }
{}                                                // matches everything (as does {"_and": []}); {"_or": []} matches nothing
```

Keys starting with `_` are operators or logical groups, any other key is a field name (field names cannot start with `_`).
Names and values are never spliced into SQL: unknown names are rejected (`unknown_field`) and every value is a bind parameter.

Fields: every schema field plus the system columns `id`, `created_at`, `updated_at`.

### Operators

| operator | operand | applies to | meaning |
|----------|---------|------------|---------|
| `_eq`, `_neq` | value | all types | equal / not equal. `_eq: null` is `_null`, `_neq: null` is `_nnull` |
| `_lt` `_lte` `_gt` `_gte` | value | string, text, integer, bigint, decimal, timestamp | comparison (strings use the database collation) |
| `_between` | `[low, high]` (exactly 2) | same as above | inclusive range |
| `_in`, `_nin` | array, at most 1000 | all except json | membership. `_in: []` matches nothing, `_nin: []` everything |
| `_null`, `_nnull` | `true`/`false` | all types | `_null: false` is `_nnull: true` |
| `_contains` | string | string, text | substring, case sensitive |
| `_contains` | any JSON | json | jsonb containment (`@>`) |
| `_icontains` | string | string, text | substring, case insensitive |
| `_starts_with`, `_istarts_with` | string | string, text | prefix (case sensitive / insensitive) |
| `_ends_with` | string | string, text | suffix, case sensitive |
| `_empty` | `true`/`false` | string, text | `true`: NULL or `''`; `false`: neither |

`%` and `_` in the operand of the string operators are literal characters, not wildcards.
An operator that does not fit the field type is `invalid_operator`; an operand that cannot be converted is `invalid_value`.

### NULL semantics

Conditions are two-valued: a condition on a NULL value is simply "not matching", and `_not`, `_neq` and `_nin` are the
exact complement of `_eq`/`_in`, so **they match rows where the field is NULL**. `{"qty": {"_neq": 1}}` returns rows with `qty = 2`
and rows with `qty IS NULL`. Add `{"qty": {"_nnull": true}}` if that is not wanted.

### Limits

Nesting of `_and`/`_or`/`_not` is capped at depth 16 (`filter_too_deep`); the total number of nodes (operators and logical
groups) at 500 (`too_many_conditions`); `_in`/`_nin` lists at 1000 values (`limit_exceeded`).

### Dynamic variables

A string value that is *exactly* `"$CURRENT_USER"`, `"$CURRENT_ROLE"` or `"$NOW"` is replaced before compilation
(in filters, in the scope filter and in scope presets; never in `items`/`patch`).

| variable | value |
|----------|-------|
| `$CURRENT_USER` | `VarContext.user_id` (uuid) |
| `$CURRENT_ROLE` | `VarContext.role_id` (uuid) |
| `$NOW` | `VarContext.now` (RFC 3339) |

A variable without a value (`user_id: None`) is `unresolved_variable`; it is never treated as a literal.
`Filter::substitute(&VarContext)` does the substitution explicitly; `compile` does it for you.

## Scope

The permission hook. The enforcement point builds it from the caller's role; this crate only applies it.
`Scope::default()` allows everything.

```json
{
  "filter": { "author": "$CURRENT_USER" },
  "readable_fields": ["title", "views"],
  "writable_fields": ["title"],
  "presets": { "author": "$CURRENT_USER" }
}
```

| key | effect |
|-----|--------|
| `filter` | ANDed into the WHERE of read, update and delete (also into `total_count`). Out-of-scope rows are invisible and untouched, never an error. The scope filter is trusted: it may reference fields the caller cannot read. |
| `readable_fields` | `None` = all. Only these schema fields are returned (reads and `RETURNING` of writes). Requesting another one in `fields` is `field_not_allowed`. The same rule applies to fields used in the caller's `filter`, `sort` and filter `target`, so hidden values cannot be probed. System columns are always readable. |
| `writable_fields` | `None` = all. Any other field in `items`/`patch` is `field_not_allowed` and nothing is written. System columns are never writable. |
| `presets` | forced values for create **and** update. They override whatever the client sent for that field (even if it is writable) and satisfy required fields. May use dynamic variables. Keys must be schema fields (not system columns). |

## Errors

`QueryError::code()` is stable and part of the adapters' contract. `is_client_error()` separates request problems from
server problems. `From<QueryError> for ochna_core::Error` is provided.

| code | meaning | suggested HTTP |
|------|---------|----------------|
| `unknown_collection` | collection not in the snapshot | 404 |
| `unknown_field` | field not in the collection | 422 |
| `invalid_filter` | filter is structurally wrong | 400 |
| `invalid_operator` | unknown operator, or operator does not fit the field type | 400 |
| `invalid_value` | value cannot be converted / violates NOT NULL, length, range | 422 |
| `missing_field` | NOT NULL field without default absent from a create | 422 |
| `too_many_conditions` | filter has more than 500 nodes | 400 |
| `filter_too_deep` | filter nested deeper than 16 | 400 |
| `unresolved_variable` | `$CURRENT_USER`/`$CURRENT_ROLE` without a value | 401/403 |
| `field_not_allowed` | the scope forbids reading/writing the field, or it is a system column on write | 403 |
| `limit_exceeded` | limit, batch size, id list, sort keys or bind count over the maximum | 400 |
| `invalid_operation` | empty patch / items / filter target, bad preset, empty `fields` | 400 |
| `not_supported` | reserved feature (nested relation selection) | 501 |
| `conflict` | unique (or exclusion) constraint violated; carries the constraint name | 409 |
| `database_error`, `internal_error` | server side | 500 |

PostgreSQL data exceptions (class 22), NOT NULL and CHECK violations that slip past validation (for example against a
stale snapshot) are mapped to `invalid_value`.

## Compiled SQL

`compile` returns `Compiled { kind, sql, binds, count }`. Identifiers are looked up in the snapshot and quoted
(`"c_article"."title"`), values are `$n` binds (`Bind::{Text, I64, Bool, Uuid, UuidArray, Json, Numeric, Timestamp, Null}`;
numerics and timestamps are bound as text and cast in SQL, which keeps full precision without extra driver features).
Rows are converted to JSON inside PostgreSQL (`to_jsonb` over a column expression list), each statement returns one
`row` column. Stability rule: the compiled SQL text is not part of the public contract; the IR, the filter language and the
error codes are.
