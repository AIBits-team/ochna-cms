# ochna-graphql

The GraphQL protocol adapter of Ochna ([ADR-006](../../docs/adr/006-graphql-adapter.md)). User
documentation (curl, filters, errors, limits) is in [docs/graphql.md](../../docs/graphql.md); this file is for
people working on the crate or embedding it.

## What it is

A dynamic [`async-graphql`](https://crates.io/crates/async-graphql) schema generated from a `SchemaSnapshot`,
plus the pieces that make it safe to expose. Like every adapter (ADR-003) it translates a protocol request into
Operation IR calls and the result back, and nothing else: **it contains no authorisation logic and does not touch the
database**. Everything goes through the `Backend` trait, which `ochna-server` implements on top of the `Enforcer`
(the single enforcement point). The crate does not depend on `ochna-server`.

```
POST /graphql -> Auth extractor (as REST) -> GraphqlService::execute(who, request)
                    -> limits::check (depth, complexity, size, introspection)
                    -> async-graphql dynamic schema (cached per schema version)
                        -> resolvers -> Backend (-> Enforcer -> ochna-query)
                        -> RelLoader (per-request dataloader, batches relations)
```

## Modules

| Module | Role |
| ------ | ---- |
| `backend` | the `Backend` trait, `GqlError`, `ReadParams` |
| `schema` | builds the dynamic schema: types, filters, sort, queries, mutations, resolvers |
| `names` | collision-free type and field names for every collection |
| `relations` | derives relations from the `<collection>_id` naming convention |
| `loader` | the per-request dataloader (no N+1), per-key outcomes, relation row cap |
| `limits` | depth / complexity / expanded-size measurement and introspection gating, run before execution |
| `error` | `GqlError` to GraphQL error (`extensions.code`, `status`, `details`), per-field error paths |
| `service` | `GraphqlService`: schema cache per version, `execute` |
| `options` | `GraphqlOptions`, read from `OCHNA_GRAPHQL_*` |
| `parity` | the REST/GraphQL parity helper (below) |

## Design notes

* **Schema per version.** `GraphqlService::schema()` compares `backend.snapshot().version` with the cached one and rebuilds
  only on a change (the same approach as `openapi.rs`). Requests in flight keep the schema `Arc` they started with.
* **No N+1.** `many-to-one` and `one-to-many` fields resolve through a `DataLoader` created per request (so a loaded row is
  never shared between callers). Keys are grouped by target collection and shape; each group is one `Backend::read`
  (parent ids chunked at the 1000-value `_in` limit). Projections are the sub-selection (`fields`), looked ahead with
  `SelectionField`. `tests/batching.rs` counts reads with a mock backend to keep this honest.
* **Relations by convention.** The registry has no relations; see `relations.rs` and the docs. Replace `Relations::derive`
  when it does.
* **Errors.** `GqlError` has no `Display`/`Error` impl on purpose: `?` would otherwise go through async-graphql's blanket
  `From<impl Display>` and lose `extensions.code`. `From<QueryError>` uses REST's status table; the server builds `GqlError`
  from `ApiError::into_response()` so codes cannot drift.
* **Why limits run before the engine.** The engine's own recursion check runs before extension hooks and is exponential on
  fragment bombs; `GraphqlService::execute` parses first (`Request::parsed_query`) and checks the document itself.

## Tests

```bash
cargo test -p ochna-graphql                       # unit tests + the mock-backend tests (no database)
TEST_DATABASE_URL=postgres://... cargo test -p ochna-server --test graphql   # end to end against PostgreSQL
```

The server tests cover queries, every filter operator, sorting, paging, relations, mutations (single and bulk),
the permission matrix (field restrictions, row filters, presets, validation, post-write checks) compared with REST, error
codes, authentication, introspection modes, schema change without restart (also across nodes), limits and the playground flag.

## The parity helper

`ochna_graphql::parity` (public, no database or HTTP dependency) runs one *logical* operation through REST and GraphQL and
compares the normalised results. It is meant for the cross-protocol `conformance/` suite and for permission-parity tests.

```rust
use ochna_graphql::parity::{ListOp, LogicalOp, Parity, Transport};

let parity = Parity::new(snapshot);                       // schema snapshot of the node under test
let op = LogicalOp::List(ListOp {
    collection: "article".into(),
    fields: parity.all_fields("article"),                  // GraphQL must name its fields
    filter: Some(json!({"title": {"_icontains": "rust"}})),
    ..ListOp::default()
});
let outcome = parity.assert_same(&transport, &op).await;   // panics with both outcomes on a difference
```

API:

* `trait Transport { async fn rest(RestRequest) -> RestReply; async fn graphql(GraphqlRequest) -> serde_json::Value }`
  sends a request with the credentials the implementer chooses (one transport per principal). `RestRequest` is
  `{method, path (with query string), body}`, `RestReply` is `{status, body}`, `GraphqlRequest` is `{query, variables}`;
  `graphql` returns the full response body (`data` and `errors`). Implement it over an in-process axum router or over HTTP.
* `enum LogicalOp { List(ListOp), Get, Create, CreateMany, Update, UpdateMany, Delete, DeleteMany }`, with `BulkTarget::{Keys, Filter}`.
* `Parity::new(snapshot)`, `all_fields(collection)`, `rest_request(&op)`, `graphql_request(&op)` (to inspect or send by other means),
  `rest_outcome(&op, &reply)`, `graphql_outcome(&op, &body)`.
* `Parity::run(&t, &op) -> Comparison { rest, graphql }` and `Comparison::same()`; `assert_same` panics when they differ.
  `run_pair(&t, &rest_op, &graphql_op)` for operations with effects that cannot run twice on one fixture (a delete): the same
  logical operation on two equivalent fixtures.
* `enum Outcome { Ok { data, total_count }, Err { code, status } }`: the normal form. A GraphQL response with any error is `Err`
  with the first error's `extensions.code` and `status`. Normalised idioms: `get` of a missing/invisible item (REST 404,
  GraphQL `null`) is `Ok(null)`; deletes (REST 204, GraphQL the item or a count) are `Ok(null)`; REST write responses are
  projected onto the requested `fields`.

For effects, compare with follow-up reads (as `crates/ochna-server/tests/graphql.rs` does).
