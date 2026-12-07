# ochna-changeset

Change sets for Ochna CMS ([ADR-012](../../docs/adr/012-change-sets.md), user and agent guide:
[docs/change-sets.md](../../docs/change-sets.md)).

Every agent write becomes a change set: a list of operations (schema, item, permission, publish)
that is proposed, planned by a rolled-back dry run with the author's permissions, decided by a pure
policy over the plan and the author's autonomy level, applied in one transaction checked against the
schema version it was planned on, and undone by applying the inverses captured at apply time.

## Layout

| Module | What |
| ------ | ---- |
| `op` | `ChangeOp` / `SchemaOp`: the operations and their JSON (mirrors the REST bodies) |
| `plan` | `PlanReport`, `OpPlan`, `Decision` and the pure `decide(plan, level)` |
| `level` | `Level`: `suggest < draft < edit < publish` (same strings as `ochna_auth::AutonomyLevel`) |
| `gate` | `ItemGate`: the seam to the single enforcement point (implemented by `ochna-server`) |
| `exec` | runs operations on one transaction (dry run with savepoints, or apply), builds inverses |
| `service` | `ChangeSetService`: propose, plan, approve, reject, apply, undo, get, list |
| `migrate` | the crate's embedded, checksummed migrations (`ochna_changeset_migrations`, own advisory lock) |

## Tables

`ochna_change_sets` (one row per set: status, risk, author, autonomy, base schema version, last plan
and decision, who decided, `undo_of`, error) and `ochna_change_ops` (one row per operation: kind,
payload, class, inverse). See `migrations/0001_change_sets.sql`.

## Hooks in other crates

- `ochna_schema::SchemaService::apply_in(conn, change, opts)`: a schema change on the caller's
  transaction (nothing committed); `ochna_schema::service::DDL_LOCK_KEY` is public;
  `ochna_schema::store::load_snapshot_in(conn)` reads the registry inside a transaction (seeing its
  uncommitted schema changes).
- `ochna_server::enforce::Enforcer::write_in` / `check_fields`: an item write with its post-write
  checks on the caller's transaction against a given snapshot, and the permission verdict.

## Tests

Unit tests (`cargo test -p ochna-changeset`) cover the decision truth table (every level x class x
kind x draft flag, including the fixed rule) and the JSON shapes. The end-to-end tests against
PostgreSQL live in `crates/ochna-server/tests/change_sets.rs`, because applying needs the server's
enforcement point.
