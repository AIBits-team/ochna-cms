//! Pending draft versions of published items (ADR-017).
//!
//! A collection with the `draft_publish` workflow keeps its published item in
//! its own table; an edit of a published item is stored here instead, as a
//! sparse `patch` (the fields the draft changes), until it is published or
//! discarded. These are plain functions on the caller's connection: the
//! enforcement point calls them inside the transaction that holds the lock of
//! the item's published row, which is what serialises everybody who touches
//! one item's draft.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::{PgConnection, Row, postgres::PgRow};
use uuid::Uuid;

use crate::{error::Result, model::Actor};

/// A pending draft version of one item.
#[derive(Debug, Clone, PartialEq)]
pub struct DraftVersion {
    pub collection: String,
    pub item_key: Uuid,
    /// Opaque, strictly increasing: changes on every save, never reused.
    pub version: i64,
    /// The changed fields and their new values.
    pub patch: Map<String, Value>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub created_by: Actor,
    pub updated_by: Actor,
}

fn actor(kind: &str, id: Uuid, on_behalf_of: Option<Uuid>) -> Actor {
    Actor {
        kind: crate::model::ActorKind::parse(kind).unwrap_or(crate::model::ActorKind::System),
        id,
        on_behalf_of,
    }
}

fn draft_row(r: &PgRow) -> Result<DraftVersion> {
    let patch: Value = r.try_get("patch")?;
    let on_behalf_of: Option<Uuid> = r.try_get("on_behalf_of")?;
    Ok(DraftVersion {
        collection: r.try_get("collection")?,
        item_key: r.try_get("item_key")?,
        version: r.try_get("version")?,
        patch: match patch {
            Value::Object(m) => m,
            _ => Map::new(),
        },
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
        created_by: actor(
            &r.try_get::<String, _>("created_kind")?,
            r.try_get("created_by")?,
            None,
        ),
        updated_by: actor(
            &r.try_get::<String, _>("updated_kind")?,
            r.try_get("updated_by")?,
            on_behalf_of,
        ),
    })
}

/// The drafts of `keys` of `collection`, keyed by item.
pub async fn get_drafts(
    conn: &mut PgConnection,
    collection: &str,
    keys: &[Uuid],
) -> Result<HashMap<Uuid, DraftVersion>> {
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query(
        "SELECT collection, item_key, version, patch, created_at, updated_at, created_by, \
                created_kind, updated_by, updated_kind, on_behalf_of \
         FROM ochna_item_drafts WHERE collection = $1 AND item_key = ANY($2)",
    )
    .bind(collection)
    .bind(keys)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = HashMap::with_capacity(rows.len());
    for r in &rows {
        let d = draft_row(r)?;
        out.insert(d.item_key, d);
    }
    Ok(out)
}

/// Insert the draft of `key` or replace its patch; returns the new version
/// token. `created_*` is kept when the draft already exists.
pub async fn save_draft(
    conn: &mut PgConnection,
    collection: &str,
    key: Uuid,
    patch: &Map<String, Value>,
    by: Actor,
) -> Result<i64> {
    let version: i64 = sqlx::query_scalar(
        "INSERT INTO ochna_item_drafts \
            (collection, item_key, patch, created_by, created_kind, updated_by, updated_kind, on_behalf_of) \
         VALUES ($1, $2, $3, $4, $5, $4, $5, $6) \
         ON CONFLICT (collection, item_key) DO UPDATE SET \
            version = nextval('ochna_item_draft_version_seq'), patch = EXCLUDED.patch, \
            updated_at = now(), updated_by = EXCLUDED.updated_by, \
            updated_kind = EXCLUDED.updated_kind, on_behalf_of = EXCLUDED.on_behalf_of \
         RETURNING version",
    )
    .bind(collection)
    .bind(key)
    .bind(Value::Object(patch.clone()))
    .bind(by.id)
    .bind(by.kind.as_str())
    .bind(by.on_behalf_of)
    .fetch_one(&mut *conn)
    .await?;
    Ok(version)
}

/// Delete the drafts of `keys`; returns how many existed.
pub async fn delete_drafts(
    conn: &mut PgConnection,
    collection: &str,
    keys: &[Uuid],
) -> Result<u64> {
    if keys.is_empty() {
        return Ok(0);
    }
    Ok(
        sqlx::query("DELETE FROM ochna_item_drafts WHERE collection = $1 AND item_key = ANY($2)")
            .bind(collection)
            .bind(keys)
            .execute(&mut *conn)
            .await?
            .rows_affected(),
    )
}

/// Delete every draft of `collection` (the collection was dropped or turned
/// its workflow off); returns how many there were.
pub async fn delete_collection_drafts(conn: &mut PgConnection, collection: &str) -> Result<u64> {
    Ok(
        sqlx::query("DELETE FROM ochna_item_drafts WHERE collection = $1")
            .bind(collection)
            .execute(&mut *conn)
            .await?
            .rows_affected(),
    )
}

/// A field of `collection` was dropped: drop it from its drafts too.
pub async fn drop_field_in_drafts(
    conn: &mut PgConnection,
    collection: &str,
    field: &str,
) -> Result<u64> {
    Ok(sqlx::query(
        "UPDATE ochna_item_drafts SET patch = patch - $2::text \
         WHERE collection = $1 AND patch ? $2::text",
    )
    .bind(collection)
    .bind(field)
    .execute(&mut *conn)
    .await?
    .rows_affected())
}

/// A field of `collection` was renamed: rename it in its drafts too.
pub async fn rename_field_in_drafts(
    conn: &mut PgConnection,
    collection: &str,
    from: &str,
    to: &str,
) -> Result<u64> {
    Ok(sqlx::query(
        "UPDATE ochna_item_drafts \
         SET patch = (patch - $2::text) || jsonb_build_object($3::text, patch -> $2::text) \
         WHERE collection = $1 AND patch ? $2::text",
    )
    .bind(collection)
    .bind(from)
    .bind(to)
    .execute(&mut *conn)
    .await?
    .rows_affected())
}

/// Put the patch of a draft over `row` (the item as stored): a field is
/// replaced only when `row` has it, so a read that selected some fields, or
/// that the caller's permissions limit, shows exactly those fields.
/// `updated_at` takes the draft's time.
pub fn overlay(row: &mut Map<String, Value>, draft: &DraftVersion) {
    for (k, v) in &draft.patch {
        if row.contains_key(k) {
            row.insert(k.clone(), v.clone());
        }
    }
    if row.contains_key("updated_at") {
        row.insert(
            "updated_at".into(),
            Value::String(
                draft
                    .updated_at
                    .to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn draft(patch: Value) -> DraftVersion {
        DraftVersion {
            collection: "post".into(),
            item_key: Uuid::nil(),
            version: 7,
            patch: patch.as_object().cloned().unwrap(),
            created_at: Utc::now(),
            updated_at: "2026-12-08T10:00:00Z".parse().unwrap(),
            created_by: Actor::system(),
            updated_by: Actor::system(),
        }
    }

    #[test]
    fn overlay_replaces_only_fields_the_row_has() {
        let mut row = json!({"id": "1", "title": "old", "updated_at": "x"})
            .as_object()
            .cloned()
            .unwrap();
        overlay(&mut row, &draft(json!({"title": "new", "hidden": 1})));
        assert_eq!(row["title"], "new");
        assert!(
            !row.contains_key("hidden"),
            "a field the read does not show stays hidden"
        );
        assert_eq!(row["updated_at"], "2026-12-08T10:00:00.000000Z");
    }
}
