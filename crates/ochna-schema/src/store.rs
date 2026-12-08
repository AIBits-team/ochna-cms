//! Registry persistence: loading snapshots and writing registry rows.
//!
//! All statements here are fixed strings with bound parameters (no DDL, no
//! string building). DDL lives in [`crate::ddl`] and is executed by
//! [`crate::service`].

use std::collections::HashMap;

use ochna_core::{Error, Result, Value};
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use crate::{
    field::{FieldDef, FieldType},
    model::{CollectionDef, CollectionMode, FlexSettings, SchemaSnapshot, WorkflowMode},
};

fn field_from_row(row: &sqlx::postgres::PgRow) -> Result<FieldDef> {
    let ty: String = row.try_get("field_type")?;
    let default: Option<serde_json::Value> = row.try_get("default_value")?;
    Ok(FieldDef {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        field_type: FieldType::parse(&ty)?,
        nullable: row.try_get("nullable")?,
        unique: row.try_get("is_unique")?,
        default: default.map(Value::from),
        description: row.try_get("description")?,
        agent_hint: row.try_get("agent_hint")?,
    })
}

fn collection_from_row(r: &sqlx::postgres::PgRow) -> Result<CollectionDef> {
    let mode: String = r.try_get("mode")?;
    let max: i32 = r.try_get("max_attributes")?;
    let workflow: String = r.try_get("workflow")?;
    Ok(CollectionDef {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        description: r.try_get("description")?,
        agent_hint: r.try_get("agent_hint")?,
        mode: CollectionMode::parse(&mode)?,
        flex: FlexSettings {
            infer_attributes: r.try_get("infer_attributes")?,
            max_attributes: u32::try_from(max)
                .map_err(|_| Error::Internal("registry holds a negative max_attributes".into()))?,
        },
        workflow: WorkflowMode::parse(&workflow)?,
        fields: Vec::new(),
    })
}

/// Cheap poll of the global version counter.
pub async fn current_version(pool: &PgPool) -> Result<i64> {
    let v: i64 = sqlx::query_scalar("SELECT version FROM ochna_schema_counter")
        .fetch_one(pool)
        .await?;
    Ok(v)
}

/// Build a snapshot of the whole registry. Runs in a single REPEATABLE READ
/// transaction so the version, collections and fields are one consistent view
/// even if a schema change commits halfway through.
pub async fn load_snapshot(pool: &PgPool) -> Result<SchemaSnapshot> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let snapshot = load_snapshot_in(&mut tx).await?;
    tx.commit().await?;
    Ok(snapshot)
}

/// Build a snapshot of the whole registry through an open connection or
/// transaction. Inside a transaction that has applied schema changes (see
/// [`crate::SchemaService::apply_in`]) the snapshot includes those uncommitted
/// changes, which is what lets later item writes of the same transaction be
/// compiled against them.
pub async fn load_snapshot_in(conn: &mut PgConnection) -> Result<SchemaSnapshot> {
    let version: i64 = sqlx::query_scalar("SELECT version FROM ochna_schema_counter")
        .fetch_one(&mut *conn)
        .await?;

    let coll_rows = sqlx::query(
        "SELECT id, name, description, agent_hint, mode, infer_attributes, max_attributes, workflow \
         FROM ochna_collections ORDER BY name",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut collections: Vec<CollectionDef> = Vec::with_capacity(coll_rows.len());
    let mut index: HashMap<Uuid, usize> = HashMap::new();
    for r in &coll_rows {
        let def = collection_from_row(r)?;
        index.insert(def.id, collections.len());
        collections.push(def);
    }

    let field_rows = sqlx::query(
        "SELECT collection_id, id, name, field_type, nullable, is_unique, default_value, \
                description, agent_hint \
         FROM ochna_fields ORDER BY collection_id, position",
    )
    .fetch_all(&mut *conn)
    .await?;
    for r in &field_rows {
        let cid: Uuid = r.try_get("collection_id")?;
        if let Some(&i) = index.get(&cid) {
            collections[i].fields.push(field_from_row(r)?);
        }
    }
    Ok(SchemaSnapshot::new(version, collections))
}

/// Load one collection by name through an open transaction/connection.
pub async fn load_collection(conn: &mut PgConnection, name: &str) -> Result<Option<CollectionDef>> {
    let Some(row) = sqlx::query(
        "SELECT id, name, description, agent_hint, mode, infer_attributes, max_attributes, workflow \
         FROM ochna_collections WHERE name = $1",
    )
    .bind(name)
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };
    let mut def = collection_from_row(&row)?;
    let id = def.id;
    let rows = sqlx::query(
        "SELECT id, name, field_type, nullable, is_unique, default_value, description, agent_hint \
         FROM ochna_fields WHERE collection_id = $1 ORDER BY position",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    def.fields = rows
        .iter()
        .map(field_from_row)
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(def))
}

/// Bump the single global version counter and return the new version.
/// Callers hold the DDL advisory lock, so this is strictly monotonic.
pub async fn bump_version(conn: &mut PgConnection) -> Result<i64> {
    let v: i64 = sqlx::query_scalar(
        "UPDATE ochna_schema_counter SET version = version + 1 RETURNING version",
    )
    .fetch_one(conn)
    .await?;
    Ok(v)
}

pub async fn insert_version(
    conn: &mut PgConnection,
    version: i64,
    diff: &serde_json::Value,
    node_id: &str,
) -> Result<()> {
    sqlx::query("INSERT INTO ochna_schema_versions (version, diff, node_id) VALUES ($1, $2, $3)")
        .bind(version)
        .bind(diff)
        .bind(node_id)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn insert_collection(
    conn: &mut PgConnection,
    def: &CollectionDef,
    version: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO ochna_collections \
           (id, name, table_name, created_version, updated_version, mode, infer_attributes, \
            max_attributes, description, agent_hint, workflow) \
         VALUES ($1, $2, $3, $4, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(def.id)
    .bind(&def.name)
    .bind(def.table_name())
    .bind(version)
    .bind(def.mode.as_str())
    .bind(def.flex.infer_attributes)
    .bind(i32::try_from(def.flex.max_attributes).unwrap_or(i32::MAX))
    .bind(&def.description)
    .bind(&def.agent_hint)
    .bind(def.workflow.as_str())
    .execute(conn)
    .await?;
    Ok(())
}

/// Record that a collection changed in `version` and store its annotations.
pub async fn touch_collection(
    conn: &mut PgConnection,
    def: &CollectionDef,
    version: i64,
) -> Result<()> {
    sqlx::query(
        "UPDATE ochna_collections SET updated_version = $2, description = $3, agent_hint = $4, \
                workflow = $5, mode = $6 \
         WHERE id = $1",
    )
    .bind(def.id)
    .bind(version)
    .bind(&def.description)
    .bind(&def.agent_hint)
    .bind(def.workflow.as_str())
    .bind(def.mode.as_str())
    .execute(conn)
    .await?;
    Ok(())
}

/// Store the flex settings of a collection.
pub async fn update_flex_settings(conn: &mut PgConnection, def: &CollectionDef) -> Result<()> {
    sqlx::query(
        "UPDATE ochna_collections SET infer_attributes = $2, max_attributes = $3 WHERE id = $1",
    )
    .bind(def.id)
    .bind(def.flex.infer_attributes)
    .bind(i32::try_from(def.flex.max_attributes).unwrap_or(i32::MAX))
    .bind(&def.description)
    .bind(&def.agent_hint)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn delete_collection(conn: &mut PgConnection, id: Uuid) -> Result<()> {
    // ochna_fields rows go with it (ON DELETE CASCADE).
    sqlx::query("DELETE FROM ochna_collections WHERE id = $1")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Make the registry's fields for a collection equal `fields`: delete rows
/// that are gone first (frees names for re-use), then upsert the rest.
pub async fn sync_fields(
    conn: &mut PgConnection,
    collection_id: Uuid,
    fields: &[FieldDef],
) -> Result<()> {
    let keep: Vec<Uuid> = fields.iter().map(|f| f.id).collect();
    sqlx::query("DELETE FROM ochna_fields WHERE collection_id = $1 AND NOT (id = ANY($2))")
        .bind(collection_id)
        .bind(&keep)
        .execute(&mut *conn)
        .await?;
    for (pos, f) in fields.iter().enumerate() {
        let default: Option<serde_json::Value> = f
            .default
            .clone()
            .filter(|d| !d.is_null())
            .map(serde_json::Value::from);
        let pos = i32::try_from(pos).map_err(|_| Error::Internal("too many fields".into()))?;
        sqlx::query(
            "INSERT INTO ochna_fields \
               (id, collection_id, name, position, field_type, nullable, is_unique, default_value, \
                description, agent_hint) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
             ON CONFLICT (id) DO UPDATE SET \
               name = EXCLUDED.name, position = EXCLUDED.position, field_type = EXCLUDED.field_type, \
               nullable = EXCLUDED.nullable, is_unique = EXCLUDED.is_unique, \
               default_value = EXCLUDED.default_value, description = EXCLUDED.description, \
               agent_hint = EXCLUDED.agent_hint",
        )
        .bind(f.id)
        .bind(collection_id)
        .bind(&f.name)
        .bind(pos)
        .bind(f.field_type.as_str())
        .bind(f.nullable)
        .bind(f.unique)
        .bind(default)
        .bind(&f.description)
        .bind(&f.agent_hint)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

pub async fn insert_journal(
    conn: &mut PgConnection,
    version: i64,
    seq: i32,
    operation: &str,
    class: &str,
    sql_text: &str,
    node_id: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO ochna_migrations (version, seq, operation, class, sql_text, node_id) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(version)
    .bind(seq)
    .bind(operation)
    .bind(class)
    .bind(sql_text)
    .bind(node_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Version counter read through an open transaction (sees our own bump).
pub async fn current_version_conn(conn: &mut PgConnection) -> Result<i64> {
    let v: i64 = sqlx::query_scalar("SELECT version FROM ochna_schema_counter")
        .fetch_one(conn)
        .await?;
    Ok(v)
}
