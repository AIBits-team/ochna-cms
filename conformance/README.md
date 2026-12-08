# ochna-conformance: do the three protocols agree?

This is the Phase 2 exit gate of the [roadmap](../docs/roadmap.md): *the three protocols agree on a conformance suite*.

One protocol-neutral **scenario** (a fixture plus logical operations) is played through **REST**, **GraphQL** and **SOAP**
(1.1 and 1.2) against a real in-process `ochna-server` node and PostgreSQL. Each play gets its own freshly created
database. The *normalised* outcomes (rows including their field set, `total_count`, error code, HTTP status) and the
*post-state of the database* after every write are compared with REST's. A difference is a failure unless the scenario
declares it as an **allowed divergence** with a reason.

```bash
crates/scripts/test-pg.sh start                 # or any PostgreSQL 16 with a superuser, see below
export TEST_DATABASE_URL=postgres://postgres@127.0.0.1:5433/ochna_test
cargo test -p ochna-conformance                 # or: just conformance
```

The run writes [REPORT.md](REPORT.md) (scenario x protocol: `pass`, `allowed divergence (n)` or `FAIL`; the table of
allowed divergences; the list of normalisations; the failure details). It is generated, commit the new version when
scenarios change. The test fails when any cell is `FAIL`, so it is CI friendly: `cargo test --workspace` and
`cargo nextest run --workspace` both run it.

| Environment variable | Meaning |
| -------------------- | ------- |
| `TEST_DATABASE_URL` | PostgreSQL superuser URL; one throw-away database per run is created and dropped in it |
| `CONFORMANCE_FILTER=<text>` | only scenarios whose id contains the text; REPORT.md is not written |
| `CONFORMANCE_TRACE=<scenario id>` | with `cargo test -p ochna-conformance trace -- --nocapture`: print what every protocol answered, step by step |
| `CONFORMANCE_JOBS=<n>` | how many runs share the database server (default 3) |

## How it works

| Module | Role |
| ------ | ---- |
| `scenario` | The scenario format: `Fixture` (collections, roles and permissions, users, API tokens, seed rows), `Step`s, `Expect`, `Divergence` |
| `catalog/` | The scenarios: `lists`, `edges`, `writes`, `errors`, `perms`, `schema`, `workflow`, `versions` |
| `world` | A node on its own database with a client per principal: `admin`, `anon`, `bogus` (an invalid token), every fixture user (JWT) and every API token |
| `exec` | One logical operation through one protocol. REST and GraphQL requests come from `ochna_graphql::parity`, SOAP's from `ochna_soap::parity`; replies go back through the crates' `*_outcome` functions |
| `normalise` | Idioms that are not differences (ids, system timestamps, numeric representations, row order of unsorted lists, `json` as text in SOAP...). The list is printed in the report |
| `run` | Plays a scenario on every protocol, judges the traces, applies the declared divergences |
| `report` | Renders `REPORT.md` |

A **step** is a logical operation run as a principal (`admin`, `anon`, a user or a token of the fixture), or an
administrator call that changes the world (add, rename or drop a field, create or drop a collection, change a role).
Operations: list (every filter operator, `_and`/`_or`/`_not`, sort, limit/offset, `total_count`), get, create, create-many,
update, update-many (by keys or by filter), delete, delete-many, and for collections with the content workflow
(ADR-013) publish, unpublish (to draft or archived) and schedule, and, for pending draft versions of published items (ADR-017), read the draft, describe it, check its version, discard it. A `tick` step runs the node's scheduler with a
controlled clock (`Enforcer::run_scheduled(as_of)`), so scheduled publication is deterministic: scenarios schedule
dates in 2099 and tick with chosen instants, the wall clock never decides.

Seed rows get deterministic ids and results are normalised back to labels (`$row:alpha`, `$user:alice`, `$new:1` for rows
a step created), so ids never make two protocols look different, and a scenario can say "update `$row:alpha`".

### What is compared

* the outcome of every step: rows (field set and values), `total_count`, or the error `code` and HTTP status;
* the post-state of **every collection after every write** (read by the administrator over REST, plus the row count that
  PostgreSQL itself reports), so a protocol that answers the same but writes something else fails;
* REST is the reference: each step's `expect` pins what REST must answer, so all four protocols failing alike in a wrong
  way cannot pass.

### Allowed divergences

A divergence is declared **on a step** with `.diverges(protocols, alt, reason)` (or the shorthands `.gql_validation()`
and `.soap_typed(reason)`), is pinned to the exact alternative outcome, and *fails* if the protocol does something else
or stops diverging (a stale entry). The divergences that exist today follow from the design:

* **GraphQL validates the document before the permission layer** (docs/graphql.md, "Differences from REST"): an unknown
  collection, field, filter operator or a value of the wrong type is `invalid_request` (400), where REST says
  `unknown_collection`, `unknown_field`, `invalid_operator` or `invalid_value`. For anything the GraphQL schema accepts the
  codes are identical.
* **SOAP is XSD-typed** (docs/soap.md): a filter with an unknown operator or an operand of the wrong shape, and an id
  that is not a UUID, cannot be written as a SOAP request at all (`not expressible`; nothing is sent).

`json` fields travel as JSON text in SOAP; the SOAP helper parses them, so they are compared as JSON values (listed under
Normalisation in the report, pinned by `write.types.json_shapes`).

### Adding a scenario

Add it to a module of `src/catalog/` using the builders of `scenario` (`list(..).filter(..).sort(..).count().op()`,
`create`, `update_keys`, `delete_where`, ...), give it a unique `group.name` id (groups are `list`, `get`, `write`,
`err`, `perm`, `schema`) and say what REST must do (`.expect(Expect::Rows(2))`, `.fails("forbidden", 403)`).
Use `Expect::Any` only for matrices where the point is agreement. Run `CONFORMANCE_FILTER=<id> cargo test -p
ochna-conformance`.

A disagreement you did not expect is a **bug** in an adapter (or in the helper): fix it and keep the scenario as its
regression test. Do not declare a divergence to make a run green unless a document says it is by design.

### Mutation check

The suite was checked by breaking an adapter on purpose and watching it fail (then reverting): GraphQL reading as an
administrator (17 scenarios failed), SOAP `get` ignoring the row filter (6 scenarios, only the SOAP columns), GraphQL
create skipping presets and validation (16), and the SOAP `xsi:nil` decode fix removed (`list.edge.null_operands`).
Repeat it when you change the harness: if no scenario fails, the harness has gone blind.
