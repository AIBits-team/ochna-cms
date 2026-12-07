# ochna-audit

Revisions and the append-only activity log of Ochna CMS ([ADR-009](../../docs/adr/009-revisions-and-activity-log.md)).

## Tables

- `ochna_activity`: who (`actor_kind`, `actor_id`, `on_behalf_of`), what (`action`, e.g. `item.create`,
  `item.update`, `item.delete`, `schema.apply`), where (`collection`, `item_key`), `change_set_id`, `ip`, `at` and a
  `summary` JSONB.
- `ochna_revisions`: per-item versions (`version` 1, 2, ...) with the full `data` after the write (`null` for a delete)
  and the `delta` of changed fields. Schema changes are revisions of the pseudo collection `$schema`
  (`SCHEMA_COLLECTION`), keyed by collection name.

Triggers refuse `UPDATE`, `DELETE` and `TRUNCATE` on both tables for every role.

## Migrations

`ochna_audit::migrate(&pool)` applies the crate's own idempotent steps (`migrations/`), recorded in
`ochna_audit_migrations` with a checksum and serialised by an advisory lock key of its own. `ochna-server` runs it at
startup after the registry migrations.

## API

```rust
let audit = AuditService::new(pool.clone());
let mut tx = pool.begin().await?;
// ... perform the change on `tx` ...
audit
    .record(
        &mut tx,
        ActivityRecord::new(Actor::from_accountability(&who), actions::ITEM_UPDATE)
            .item("article", id.to_string())
            .ip(who.ip.clone())
            .summary(json!({ "fields": ["title"] })),
        Some(RevisionRecord {
            collection: "article".into(),
            item_key: id.to_string(),
            data: Some(row),
            delta: Some(json!({ "title": "new" })),
        }),
    )
    .await?;
tx.commit().await?; // log and change commit (or roll back) together
```

- `record` / `record_batch`: append inside the caller's transaction; the revision version is assigned as the item's
  latest version + 1 (callers hold the item's row lock; the unique constraint catches anything else).
- `latest_data`: the latest snapshot of several items (for deltas).
- `list_activity(&ActivityFilter, Page)`, `list_revisions(collection, key, Page)`, `get_revision(id)`: readers,
  newest first, with optional total counts.
- `Actor::from_accountability`: the single place that maps a request principal to an actor (agent accounts will
  extend it).

The crate never decides permissions; `ochna-server` does (`/activity` and `/revisions/{id}` are admin-only,
`/items/{collection}/{id}/revisions` needs read permission on the item).

## Tests

`cargo test -p ochna-audit` (unit tests; the integration tests in `tests/` need `TEST_DATABASE_URL`). End-to-end
tests through every protocol are in `crates/ochna-server/tests/audit.rs`.
