//! [`FlexStore`]: the storage API of the Flex service.
//!
//! * `execute` / `execute_in` run the shared Operation IR
//!   ([`ochna_query::Operation`]) with a [`Scope`], exactly like the typed
//!   `ochna_query::execute`, so the enforcement point can treat both stores alike.
//! * the registry API (`create_collection`, `define_attribute`,
//!   `alter_attribute`, `retire_attribute`, ...) manages collections and
//!   attributes, versioned (see [`AttributeVersion`]).
//!
//! Consistency: every write is one PostgreSQL transaction covering the entity,
//! its value rows and the JSONB projection. Writers take a `FOR SHARE` lock on
//! the collection row and compare its `schema_version` with their cached
//! registry; registry changes take `FOR UPDATE` on the same row, so a change of
//! an attribute's type can never interleave with a write that still believes in
//! the old definition. Reads are plain statements and may use a cached
//! registry for up to the configured TTL (invalidated at once by
//! `LISTEN/NOTIFY` when [`FlexStore::listen`] is running).

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use ochna_query::{
    Bind, CreateOp, DeleteOp, MAX_BATCH, Operation, Output, QueryError, ReadOp, Record, Result,
    Scope, Target, UpdateOp, VarContext, bind_all,
    coerce::{Mode, coerce},
};
use ochna_schema::{FieldType, ident};
use serde_json::{Map, Value as Json};
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Row, postgres::PgRow};
use uuid::Uuid;

use crate::{
    compile::{Cx, OutField, ReadPlan, SYSTEM, ts_text},
    registry::{AttributeDef, AttributeVersion, Cache, CollectionMeta, load, parse_type},
    value::{ValueBatches, bind_to_json, infer_type, render_expr, table},
};

/// `LISTEN/NOTIFY` channel announcing a registry change (payload: collection name).
pub const REGISTRY_CHANNEL: &str = "ochna_flex_registry";

/// Options of a new collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectionOptions {
    /// Define unknown attributes from written values (otherwise reject them).
    pub infer_attributes: bool,
    /// Maintain the JSONB projection (fast whole-entity reads, write amplification).
    pub projection: bool,
}

impl Default for CollectionOptions {
    fn default() -> Self {
        CollectionOptions {
            infer_attributes: true,
            projection: true,
        }
    }
}

/// A declared attribute.
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeSpec {
    pub name: String,
    pub value_type: FieldType,
    pub required: bool,
    /// Values must be distinct within the collection (see ADR-018).
    pub unique: bool,
    pub default: Option<Json>,
}

impl AttributeSpec {
    pub fn new(name: impl Into<String>, value_type: FieldType) -> Self {
        AttributeSpec {
            name: name.into(),
            value_type,
            required: false,
            unique: false,
            default: None,
        }
    }
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }
    pub fn unique(mut self) -> Self {
        self.unique = true;
        self
    }
    pub fn with_default(mut self, v: Json) -> Self {
        self.default = Some(v);
        self
    }
}

/// A change of an existing attribute; `None` leaves a property alone.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AttributePatch {
    pub name: Option<String>,
    pub value_type: Option<FieldType>,
    pub required: Option<bool>,
    pub unique: Option<bool>,
    /// `Some(None)` removes the default.
    pub default: Option<Option<Json>>,
}

struct Inner {
    pool: PgPool,
    cache: Cache,
    /// Longest an inference transaction waits for the collection lock, in ms.
    inference_lock_timeout_ms: AtomicU64,
    /// Whether the flex database is believed reachable (see
    /// [`FlexStore::is_available`]).
    available: AtomicBool,
}

#[derive(Clone)]
pub struct FlexStore {
    inner: Arc<Inner>,
}

fn invalid_op(msg: impl Into<String>) -> QueryError {
    QueryError::InvalidOperation(msg.into())
}

fn attr_name_ok(name: &str) -> Result<()> {
    ident::validate_field_name(name).map_err(|e| invalid_op(format!("attribute name: {e}")))
}

impl FlexStore {
    /// `registry_ttl`: how long a read trusts a cached registry (see module docs).
    pub fn new(pool: PgPool, registry_ttl: Duration) -> Self {
        FlexStore {
            inner: Arc::new(Inner {
                pool,
                cache: Cache::new(registry_ttl),
                inference_lock_timeout_ms: AtomicU64::new(5000),
                available: AtomicBool::new(true),
            }),
        }
    }

    /// Whether the flex database is believed reachable. Requests are failed
    /// at once (instead of waiting for a pooled connection) while it is not.
    /// Starts `true`; flipped by [`set_available`](Self::set_available) (the
    /// server does so when a connection fails) and restored by
    /// [`spawn_health_probe`](Self::spawn_health_probe).
    pub fn is_available(&self) -> bool {
        self.inner.available.load(Ordering::Relaxed)
    }

    pub fn set_available(&self, available: bool) {
        let was = self.inner.available.swap(available, Ordering::Relaxed);
        if was && !available {
            tracing::warn!("flex database unreachable: flex requests fail fast until it answers");
        } else if !was && available {
            tracing::info!("flex database reachable again");
        }
    }

    /// Check the database every `interval` with a trivial query and keep
    /// [`is_available`](Self::is_available) current. The task ends when the
    /// store is dropped.
    pub fn spawn_health_probe(&self, interval: Duration) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                let Some(inner) = weak.upgrade() else { return };
                let probe = tokio::time::timeout(
                    Duration::from_millis(1500),
                    sqlx::query("SELECT 1").execute(&inner.pool),
                )
                .await;
                let ok = matches!(probe, Ok(Ok(_)));
                let store = FlexStore { inner };
                // a failed probe never overrides a bring-up that is still running
                if ok != store.is_available() {
                    store.set_available(ok);
                }
            }
        })
    }

    /// How long a write that has to define inferred attributes waits for the
    /// collection lock (default 5 s) before failing with a `conflict`.
    ///
    /// Inference runs in its own short transaction. If the caller of
    /// [`FlexStore::execute_in`] already holds the collection lock through an
    /// earlier write in the same transaction, that transaction can never get
    /// it, so the wait must be bounded; define attributes up front with
    /// [`FlexStore::define_attribute`] to avoid it.
    pub fn set_inference_lock_timeout(&self, d: Duration) {
        let ms = u64::try_from(d.as_millis()).unwrap_or(u64::MAX).max(1);
        self.inner
            .inference_lock_timeout_ms
            .store(ms, Ordering::Relaxed);
    }

    pub fn pool(&self) -> &PgPool {
        &self.inner.pool
    }

    /// Spawn a task that clears cached registry entries when any node changes
    /// the registry (`LISTEN`). The task ends when the store is dropped.
    pub async fn listen(&self) -> Result<tokio::task::JoinHandle<()>> {
        let mut l = sqlx::postgres::PgListener::connect_with(&self.inner.pool).await?;
        l.listen(REGISTRY_CHANNEL).await?;
        let weak = Arc::downgrade(&self.inner);
        Ok(tokio::spawn(async move {
            loop {
                let msg = l.try_recv().await;
                let Some(inner) = weak.upgrade() else { return };
                match msg {
                    Ok(Some(n)) => inner.cache.invalidate(n.payload()),
                    // Reconnected under us: notifications may have been missed.
                    Ok(None) => inner.cache.clear(),
                    Err(e) => {
                        // The connection was lost; notifications may be missed.
                        tracing::warn!("flex registry listener: {e}");
                        inner.cache.clear();
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            }
        }))
    }

    // ------------------------------------------------------------------
    // registry reads
    // ------------------------------------------------------------------

    /// The collection's registry (cached, see the module docs).
    pub async fn registry(&self, collection: &str) -> Result<Arc<CollectionMeta>> {
        if let Some(m) = self.inner.cache.get(collection, false) {
            return Ok(m);
        }
        let mut conn = self.inner.pool.acquire().await?;
        self.load_meta(&mut conn, collection).await
    }

    /// The collection's registry read from the database, bypassing (and
    /// refreshing) the cache.
    pub async fn fresh_registry(&self, collection: &str) -> Result<Arc<CollectionMeta>> {
        let mut conn = self.inner.pool.acquire().await?;
        self.load_meta(&mut conn, collection).await
    }

    async fn load_meta(&self, conn: &mut PgConnection, name: &str) -> Result<Arc<CollectionMeta>> {
        let meta = load(conn, name)
            .await?
            .ok_or_else(|| QueryError::UnknownCollection(name.to_string()))?;
        let meta = Arc::new(meta);
        self.inner.cache.put(Arc::clone(&meta));
        Ok(meta)
    }

    pub async fn collections(&self) -> Result<Vec<String>> {
        Ok(
            sqlx::query_scalar("SELECT name FROM flex_collections ORDER BY name")
                .fetch_all(&self.inner.pool)
                .await?,
        )
    }

    /// Every version of an attribute, oldest first. Finds retired attributes too
    /// (the most recent one of that name).
    pub async fn attribute_history(
        &self,
        collection: &str,
        name: &str,
    ) -> Result<Vec<AttributeVersion>> {
        let id: Option<i32> = sqlx::query_scalar(
            "SELECT id FROM flex_attributes WHERE collection = $1 AND name = $2 \
             ORDER BY retired_at IS NULL DESC, id DESC LIMIT 1",
        )
        .bind(collection)
        .bind(name)
        .fetch_optional(&self.inner.pool)
        .await?;
        let Some(id) = id else {
            return Err(QueryError::UnknownField {
                collection: collection.to_string(),
                field: name.to_string(),
            });
        };
        let rows = sqlx::query(
            "SELECT version, name, value_type, required, is_unique, default_value, change \
             FROM flex_attribute_versions WHERE attribute_id = $1 ORDER BY version",
        )
        .bind(id)
        .fetch_all(&self.inner.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(AttributeVersion {
                    version: r.try_get("version")?,
                    name: r.try_get("name")?,
                    value_type: parse_type(&r.try_get::<String, _>("value_type")?)?,
                    required: r.try_get("required")?,
                    unique: r.try_get("is_unique")?,
                    default: r.try_get("default_value")?,
                    change: r.try_get("change")?,
                })
            })
            .collect()
    }

    // ------------------------------------------------------------------
    // registry changes
    // ------------------------------------------------------------------

    pub async fn create_collection(
        &self,
        name: &str,
        opts: CollectionOptions,
    ) -> Result<Arc<CollectionMeta>> {
        ident::validate_collection_name(name)
            .map_err(|e| invalid_op(format!("collection name: {e}")))?;
        let r = sqlx::query(
            "INSERT INTO flex_collections (name, infer_attributes, projection) VALUES ($1, $2, $3)",
        )
        .bind(name)
        .bind(opts.infer_attributes)
        .bind(opts.projection)
        .execute(&self.inner.pool)
        .await;
        match r {
            Ok(_) => {}
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("23505") => {
                return Err(QueryError::Conflict {
                    constraint: None,
                    message: format!("flex collection '{name}' already exists"),
                });
            }
            Err(e) => return Err(e.into()),
        }
        self.inner.cache.invalidate(name);
        self.registry(name).await
    }

    /// Change whether writes infer unknown attributes and the attribute cap of
    /// an existing collection. `None` leaves a setting alone. Lowering the cap
    /// below the number of live attributes is a `Conflict`.
    pub async fn update_collection(
        &self,
        name: &str,
        infer_attributes: Option<bool>,
        max_attributes: Option<u32>,
    ) -> Result<()> {
        if max_attributes.is_some_and(|m| m == 0 || m > 1000) {
            return Err(invalid_op("max_attributes must be between 1 and 1000"));
        }
        let mut tx = self.inner.pool.begin().await?;
        let meta = self.lock_collection(&mut tx, name).await?;
        if let Some(m) = max_attributes
            && (m as usize) < meta.attributes.len()
        {
            return Err(QueryError::Conflict {
                constraint: None,
                message: format!(
                    "'{name}' has {} attributes, more than the requested limit {m}",
                    meta.attributes.len()
                ),
            });
        }
        let infer = infer_attributes.unwrap_or(meta.infer_attributes);
        let max = max_attributes.unwrap_or(meta.max_attributes);
        if infer == meta.infer_attributes && max == meta.max_attributes {
            return Ok(());
        }
        sqlx::query(
            "UPDATE flex_collections SET infer_attributes = $2, max_attributes = $3 WHERE name = $1",
        )
        .bind(name)
        .bind(infer)
        .bind(i32::try_from(max).unwrap_or(i32::MAX))
        .execute(&mut *tx)
        .await?;
        self.bump(&mut tx, name).await?;
        tx.commit().await?;
        self.inner.cache.invalidate(name);
        Ok(())
    }

    /// Delete the collection, its attributes and every entity (irreversible).
    pub async fn drop_collection(&self, name: &str) -> Result<()> {
        let mut tx = self.inner.pool.begin().await?;
        let meta = self.lock_collection(&mut tx, name).await?;
        // The unique indexes live on the shared value tables: they do not go
        // away with the rows.
        for a in meta.attributes.values().filter(|a| a.unique) {
            drop_unique_index(&mut tx, a.id).await?;
        }
        sqlx::query("DELETE FROM flex_entities WHERE collection = $1")
            .bind(name)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM flex_collections WHERE name = $1")
            .bind(name)
            .execute(&mut *tx)
            .await?;
        self.notify(&mut tx, name).await?;
        tx.commit().await?;
        self.inner.cache.invalidate(name);
        Ok(())
    }

    /// Declare an attribute. Fails with `Conflict` when a live attribute of that
    /// name exists.
    pub async fn define_attribute(
        &self,
        collection: &str,
        spec: AttributeSpec,
    ) -> Result<AttributeDef> {
        let mut tx = self.inner.pool.begin().await?;
        let meta = self.lock_collection(&mut tx, collection).await?;
        let def = self.insert_attribute(&mut tx, &meta, &spec, false).await?;
        self.bump(&mut tx, collection).await?;
        tx.commit().await?;
        self.inner.cache.invalidate(collection);
        Ok(def)
    }

    /// Change an attribute's name, type, `required` flag or default. Existing
    /// values are converted in the same transaction when the type changes; the
    /// attribute's version is incremented once per call.
    ///
    /// Type changes allowed (anything else is refused): `string`/`text` to and
    /// from each other and to every scalar type (values must parse); every
    /// scalar to `string`/`text`; `integer`/`bigint` to each other (range
    /// checked) and to `decimal`; `decimal` to `integer`/`bigint` when every
    /// value is integral. `json` can neither be left nor entered.
    pub async fn alter_attribute(
        &self,
        collection: &str,
        name: &str,
        patch: AttributePatch,
    ) -> Result<AttributeDef> {
        let mut tx = self.inner.pool.begin().await?;
        let meta = self.lock_collection(&mut tx, collection).await?;
        let cur = meta
            .attribute(name)
            .cloned()
            .ok_or_else(|| QueryError::UnknownField {
                collection: collection.to_string(),
                field: name.to_string(),
            })?;
        let mut next = cur.clone();
        let mut changes: Vec<&str> = Vec::new();

        if let Some(new_name) = patch.name.filter(|n| *n != cur.name) {
            attr_name_ok(&new_name)?;
            if meta.attribute(&new_name).is_some() {
                return Err(QueryError::Conflict {
                    constraint: None,
                    message: format!("attribute '{new_name}' already exists"),
                });
            }
            if meta.projection {
                sqlx::query(
                    "UPDATE flex_entities SET doc = (doc - $2::text) || jsonb_build_object($3::text, doc -> $2::text) \
                     WHERE collection = $1 AND doc ? $2::text",
                )
                .bind(collection)
                .bind(&cur.name)
                .bind(&new_name)
                .execute(&mut *tx)
                .await?;
            }
            next.name = new_name;
            changes.push("rename");
        }
        let type_changes = patch.value_type.filter(|t| *t != cur.value_type);
        if type_changes.is_some() && cur.unique {
            // The index belongs to the old value table; it is rebuilt on the new one.
            drop_unique_index(&mut tx, cur.id).await?;
        }
        if let Some(to) = type_changes {
            convert_values(&mut tx, &cur, to, meta.projection, &next.name).await?;
            next.value_type = to;
            changes.push("type");
        }
        if let Some(u) = patch.unique.filter(|u| *u != cur.unique) {
            next.unique = u;
            changes.push("unique");
        }
        if let Some(d) = patch.default {
            if d != next.default {
                changes.push("default");
            }
            next.default = d;
        }
        if let Some(r) = patch.required.filter(|r| *r != cur.required) {
            next.required = r;
            changes.push("required");
        }
        // The (possibly new) default must fit the (possibly new) type.
        if let Some(d) = next.default.as_ref().filter(|d| !d.is_null()) {
            coerce(next.value_type, &next.name, d, Mode::Write).map_err(|e| {
                invalid_op(format!(
                    "the default of '{}' does not fit type {}: {e}",
                    next.name, next.value_type
                ))
            })?;
        }
        if next.required && (changes.contains(&"required") || changes.contains(&"default")) {
            ensure_required_satisfiable(&mut tx, &meta, &next).await?;
        }
        if changes.is_empty() {
            return Ok(cur);
        }
        // After the values and the required backfill are final, so duplicates
        // introduced by a conversion or a default are caught here.
        if next.unique && (!cur.unique || type_changes.is_some()) {
            create_unique_index(&mut tx, &next).await?;
        } else if !next.unique && cur.unique && type_changes.is_none() {
            drop_unique_index(&mut tx, cur.id).await?;
        }
        next.version += 1;
        sqlx::query(
            "UPDATE flex_attributes SET name = $2, value_type = $3, required = $4, \
             default_value = $5, version = $6, is_unique = $7, updated_at = now() WHERE id = $1",
        )
        .bind(next.id)
        .bind(&next.name)
        .bind(next.value_type.as_str())
        .bind(next.required)
        .bind(&next.default)
        .bind(next.version)
        .bind(next.unique)
        .execute(&mut *tx)
        .await?;
        write_version(&mut tx, &next, &changes.join(",")).await?;
        self.bump(&mut tx, collection).await?;
        tx.commit().await?;
        self.inner.cache.invalidate(collection);
        Ok(next)
    }

    /// Remove an attribute and its values. Its history stays; the name becomes
    /// free for a new attribute (with a new id).
    pub async fn retire_attribute(&self, collection: &str, name: &str) -> Result<()> {
        let mut tx = self.inner.pool.begin().await?;
        let meta = self.lock_collection(&mut tx, collection).await?;
        let cur = meta
            .attribute(name)
            .cloned()
            .ok_or_else(|| QueryError::UnknownField {
                collection: collection.to_string(),
                field: name.to_string(),
            })?;
        if cur.unique {
            drop_unique_index(&mut tx, cur.id).await?;
        }
        sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM {} WHERE attr_id = $1",
            table(cur.value_type)
        )))
        .bind(cur.id)
        .execute(&mut *tx)
        .await?;
        if meta.projection {
            sqlx::query("UPDATE flex_entities SET doc = doc - $2::text WHERE collection = $1 AND doc ? $2::text")
                .bind(collection)
                .bind(&cur.name)
                .execute(&mut *tx)
                .await?;
        }
        let mut next = cur;
        next.version += 1;
        sqlx::query(
            "UPDATE flex_attributes SET retired_at = now(), updated_at = now(), version = $2 WHERE id = $1",
        )
        .bind(next.id)
        .bind(next.version)
        .execute(&mut *tx)
        .await?;
        write_version(&mut tx, &next, "retired").await?;
        self.bump(&mut tx, collection).await?;
        tx.commit().await?;
        self.inner.cache.invalidate(collection);
        Ok(())
    }

    /// Create the unique index of every unique attribute of `collection` that
    /// lacks one (a registry that was restored without its indexes, or a
    /// mirror that did not complete) and return how many were created. It never
    /// drops anything. Fails with `Conflict` if the stored values already
    /// contain duplicates.
    pub async fn ensure_unique_indexes(&self, collection: &str) -> Result<usize> {
        let mut tx = self.inner.pool.begin().await?;
        let meta = self.lock_collection(&mut tx, collection).await?;
        let existing: Vec<String> =
            sqlx::query_scalar("SELECT indexname::text FROM pg_indexes WHERE indexname LIKE 'flex\\_u\\_%'")
                .fetch_all(&mut *tx)
                .await?;
        let mut made = 0;
        for a in meta.attributes.values().filter(|a| a.unique) {
            if !existing.contains(&unique_index_name(a.id)) {
                create_unique_index(&mut tx, a).await?;
                made += 1;
            }
        }
        tx.commit().await?;
        Ok(made)
    }

    /// Switch the JSONB projection on (building it for every entity) or off
    /// (dropping it). Also repairs a projection that is out of step.
    pub async fn set_projection(&self, collection: &str, enabled: bool) -> Result<()> {
        let mut tx = self.inner.pool.begin().await?;
        let meta = self.lock_collection(&mut tx, collection).await?;
        sqlx::query("UPDATE flex_collections SET projection = $2 WHERE name = $1")
            .bind(collection)
            .bind(enabled)
            .execute(&mut *tx)
            .await?;
        if enabled {
            let parts: Vec<String> = FieldType::ALL
                .iter()
                .filter(|t| meta.attributes.values().any(|a| a.value_type == **t))
                .map(|t| {
                    format!(
                        "SELECT a.name AS k, {} AS val FROM {} v JOIN flex_attributes a ON a.id = v.attr_id \
                         WHERE v.entity_id = e.id AND a.retired_at IS NULL",
                        render_expr(*t, "v.value"),
                        table(*t)
                    )
                })
                .collect();
            let doc = if parts.is_empty() {
                "'{}'::jsonb".to_string()
            } else {
                format!(
                    "COALESCE((SELECT jsonb_object_agg(x.k, x.val) FROM ({}) x), '{{}}'::jsonb)",
                    parts.join(" UNION ALL ")
                )
            };
            sqlx::query(AssertSqlSafe(format!(
                "UPDATE flex_entities e SET doc = {doc} WHERE e.collection = $1"
            )))
            .bind(collection)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query("UPDATE flex_entities SET doc = NULL WHERE collection = $1")
                .bind(collection)
                .execute(&mut *tx)
                .await?;
        }
        self.bump(&mut tx, collection).await?;
        tx.commit().await?;
        self.inner.cache.invalidate(collection);
        Ok(())
    }

    /// Start moving a whole collection out of the flex database (promotion to a
    /// typed collection, ADR-018): lock the collection's registry row
    /// `FOR UPDATE` in a transaction that the returned [`Promotion`] keeps
    /// open. Writers (`FOR SHARE`) and registry changes wait until it is
    /// [finished](Promotion::finish) or [aborted](Promotion::abort); readers are
    /// not blocked. Fails with `Conflict` when the lock is not obtained within
    /// `lock_timeout` (a long-running writer).
    pub async fn begin_promotion(
        &self,
        collection: &str,
        lock_timeout: Duration,
    ) -> Result<Promotion> {
        let mut tx = self.inner.pool.begin().await?;
        sqlx::query(AssertSqlSafe(format!(
            "SET LOCAL lock_timeout = '{}ms'",
            lock_timeout.as_millis().max(1)
        )))
        .execute(&mut *tx)
        .await?;
        let meta = match self.lock_collection(&mut tx, collection).await {
            Err(QueryError::Database(sqlx::Error::Database(e)))
                if e.code().as_deref() == Some("55P03") =>
            {
                return Err(QueryError::Conflict {
                    constraint: None,
                    message: format!(
                        "cannot lock '{collection}' for promotion: a write or a registry change is holding it; retry"
                    ),
                });
            }
            other => other?,
        };
        sqlx::query("SET LOCAL lock_timeout = 0")
            .execute(&mut *tx)
            .await?;
        self.inner.cache.invalidate(collection);
        Ok(Promotion {
            tx,
            meta: Arc::new(meta),
            store: self.clone(),
            last: None,
        })
    }

    // ----- helpers -----

    /// Lock the collection row for a registry change and load its registry.
    async fn lock_collection(&self, conn: &mut PgConnection, name: &str) -> Result<CollectionMeta> {
        let locked: Option<i64> = sqlx::query_scalar(
            "SELECT schema_version FROM flex_collections WHERE name = $1 FOR UPDATE",
        )
        .bind(name)
        .fetch_optional(&mut *conn)
        .await?;
        if locked.is_none() {
            return Err(QueryError::UnknownCollection(name.to_string()));
        }
        load(conn, name)
            .await?
            .ok_or_else(|| QueryError::UnknownCollection(name.to_string()))
    }

    async fn bump(&self, conn: &mut PgConnection, name: &str) -> Result<()> {
        sqlx::query(
            "UPDATE flex_collections SET schema_version = schema_version + 1 WHERE name = $1",
        )
        .bind(name)
        .execute(&mut *conn)
        .await?;
        self.notify(conn, name).await
    }

    /// `NOTIFY` is queued until the transaction commits.
    async fn notify(&self, conn: &mut PgConnection, name: &str) -> Result<()> {
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(REGISTRY_CHANNEL)
            .bind(name)
            .execute(conn)
            .await?;
        Ok(())
    }

    async fn insert_attribute(
        &self,
        conn: &mut PgConnection,
        meta: &CollectionMeta,
        spec: &AttributeSpec,
        inferred: bool,
    ) -> Result<AttributeDef> {
        attr_name_ok(&spec.name)?;
        if meta.attribute(&spec.name).is_some() {
            return Err(QueryError::Conflict {
                constraint: None,
                message: format!("attribute '{}' already exists", spec.name),
            });
        }
        if let Some(d) = spec.default.as_ref().filter(|d| !d.is_null()) {
            coerce(spec.value_type, &spec.name, d, Mode::Write)?;
        }
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM flex_attributes WHERE collection = $1 AND retired_at IS NULL",
        )
        .bind(&meta.name)
        .fetch_one(&mut *conn)
        .await?;
        if live >= i64::from(meta.max_attributes) {
            return Err(QueryError::LimitExceeded(format!(
                "collection '{}' already has {live} attributes, its limit is {} (max_attributes); \
                 cannot define '{}'",
                meta.name, meta.max_attributes, spec.name
            )));
        }
        let default = spec.default.clone().filter(|d| !d.is_null());
        let id: i32 = sqlx::query_scalar(
            "INSERT INTO flex_attributes (collection, name, value_type, required, is_unique, default_value, inferred) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
        )
        .bind(&meta.name)
        .bind(&spec.name)
        .bind(spec.value_type.as_str())
        .bind(spec.required)
        .bind(spec.unique)
        .bind(&default)
        .bind(inferred)
        .fetch_one(&mut *conn)
        .await?;
        let def = AttributeDef {
            id,
            name: spec.name.clone(),
            value_type: spec.value_type,
            required: spec.required,
            unique: spec.unique,
            default,
            version: 1,
            inferred,
        };
        write_version(conn, &def, if inferred { "inferred" } else { "defined" }).await?;
        if def.required {
            ensure_required_satisfiable(conn, meta, &def).await?;
        }
        if def.unique {
            create_unique_index(conn, &def).await?;
        }
        Ok(def)
    }

    /// Define attributes inferred from written values, in their own short
    /// transaction (see [`FlexStore::execute`]). Attributes that appeared in the
    /// meantime keep their type.
    async fn define_inferred(
        &self,
        collection: &str,
        wanted: BTreeMap<String, FieldType>,
    ) -> Result<()> {
        let mut tx = self.inner.pool.begin().await?;
        let ms = self.inner.inference_lock_timeout_ms.load(Ordering::Relaxed);
        sqlx::query(AssertSqlSafe(format!("SET LOCAL lock_timeout = '{ms}ms'")))
            .execute(&mut *tx)
            .await?;
        let meta = match self.lock_collection(&mut tx, collection).await {
            Err(QueryError::Database(sqlx::Error::Database(e)))
                if e.code().as_deref() == Some("55P03") =>
            {
                return Err(QueryError::Conflict {
                    constraint: None,
                    message: format!(
                        "the attribute registry of '{collection}' is locked (by this \
                         transaction or a registry change); define the attributes first"
                    ),
                });
            }
            other => other?,
        };
        let mut changed = false;
        for (name, ty) in wanted {
            if meta.attribute(&name).is_some() {
                continue;
            }
            self.insert_attribute(&mut tx, &meta, &AttributeSpec::new(name, ty), true)
                .await?;
            changed = true;
        }
        if changed {
            self.bump(&mut tx, collection).await?;
        }
        tx.commit().await?;
        self.inner.cache.invalidate(collection);
        Ok(())
    }

    // ------------------------------------------------------------------
    // operations
    // ------------------------------------------------------------------

    /// Run `op`; reads and each write get their own transaction (a multi-item
    /// create is atomic). The flex counterpart of `ochna_query::execute`.
    pub async fn execute(&self, op: Operation, scope: Scope, vars: VarContext) -> Result<Output> {
        match op {
            Operation::Read(r) => self.read(r, scope, vars).await,
            op => {
                self.ensure_inferred(&op, &scope, &vars).await?;
                let mut tx = self.inner.pool.begin().await?;
                let out = self.write(&mut tx, op, &scope, &vars).await?;
                tx.commit().await?;
                Ok(out)
            }
        }
    }

    /// Like [`FlexStore::execute`] on a connection or transaction owned by the
    /// caller (`&mut *tx`); nothing is committed here. Attributes inferred from
    /// the written values are defined in a separate short transaction and stay
    /// defined if the caller rolls back (definitions are additive and idempotent).
    pub async fn execute_in(
        &self,
        conn: &mut PgConnection,
        op: Operation,
        scope: Scope,
        vars: VarContext,
    ) -> Result<Output> {
        match op {
            Operation::Read(r) => {
                let meta = match self.inner.cache.get(&r.collection, false) {
                    Some(m) => m,
                    None => self.load_meta(conn, &r.collection).await?,
                };
                let cx = Cx {
                    meta: &meta,
                    scope: &scope,
                    vars: &vars,
                };
                let plan = cx.read(&r)?;
                run_read(conn, &meta, &plan).await
            }
            op => {
                self.ensure_inferred(&op, &scope, &vars).await?;
                self.write(conn, op, &scope, &vars).await
            }
        }
    }

    async fn read(&self, op: ReadOp, scope: Scope, vars: VarContext) -> Result<Output> {
        let meta = self.registry(&op.collection).await?;
        let cx = Cx {
            meta: &meta,
            scope: &scope,
            vars: &vars,
        };
        let plan = cx.read(&op)?;
        if plan.count.is_some() || !meta.projection {
            // Rows (assembled from several tables) and count from one snapshot.
            let mut tx = self
                .inner
                .pool
                .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .await?;
            let out = run_read(&mut tx, &meta, &plan).await?;
            tx.commit().await?;
            Ok(out)
        } else {
            let mut conn = self.inner.pool.acquire().await?;
            run_read(&mut conn, &meta, &plan).await
        }
    }

    /// Define attributes that the write mentions but the registry lacks, when
    /// the collection infers attributes. Runs before the write transaction.
    async fn ensure_inferred(
        &self,
        op: &Operation,
        scope: &Scope,
        vars: &VarContext,
    ) -> Result<()> {
        if matches!(op, Operation::Read(_) | Operation::Delete(_)) {
            return Ok(());
        }
        let name = op.collection();
        let meta = self.registry(name).await?;
        if !meta.infer_attributes {
            return Ok(());
        }
        let mut wanted: BTreeMap<String, FieldType> = BTreeMap::new();
        let mut consider = |k: &str, v: &Json| {
            if meta.attributes.contains_key(k) || SYSTEM.iter().any(|(s, _)| *s == k) {
                return;
            }
            let writable = scope
                .writable_fields
                .as_ref()
                .is_none_or(|l| l.iter().any(|f| f == k));
            if let (true, Some(t)) = (writable, infer_type(v)) {
                wanted.entry(k.to_string()).or_insert(t);
            }
        };
        match op {
            Operation::Create(c) => c
                .items
                .iter()
                .for_each(|r| r.iter().for_each(|(k, v)| consider(k, v))),
            Operation::Update(u) => u.patch.iter().for_each(|(k, v)| consider(k, v)),
            _ => {}
        }
        for (k, v) in &scope.presets {
            if let Ok(v) = vars.resolve(v) {
                consider(k, &v);
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        self.define_inferred(name, wanted).await
    }

    /// The registry as of the moment the collection row is locked `FOR SHARE`.
    async fn fenced_meta(
        &self,
        conn: &mut PgConnection,
        name: &str,
    ) -> Result<Arc<CollectionMeta>> {
        let version: Option<i64> = sqlx::query_scalar(
            "SELECT schema_version FROM flex_collections WHERE name = $1 FOR SHARE",
        )
        .bind(name)
        .fetch_optional(&mut *conn)
        .await?;
        let version = version.ok_or_else(|| QueryError::UnknownCollection(name.to_string()))?;
        if let Some(m) = self.inner.cache.get(name, true)
            && m.schema_version == version
        {
            return Ok(m);
        }
        self.load_meta(conn, name).await
    }

    async fn write(
        &self,
        conn: &mut PgConnection,
        op: Operation,
        scope: &Scope,
        vars: &VarContext,
    ) -> Result<Output> {
        let meta = self.fenced_meta(conn, op.collection()).await?;
        let cx = Cx {
            meta: &meta,
            scope,
            vars,
        };
        let rows = match &op {
            Operation::Create(o) => create(conn, &cx, o).await,
            Operation::Update(o) => update(conn, &cx, o).await,
            Operation::Delete(o) => delete(conn, &cx, o).await,
            Operation::Read(_) => unreachable!("reads do not take the write path"),
        }
        .map_err(|e| typed_constraint_name(&meta, e))?;
        Ok(Output {
            rows,
            total_count: None,
        })
    }
}

/// A collection locked for promotion to a typed collection (see
/// [`FlexStore::begin_promotion`]). Dropping it without [`finish`](Self::finish)
/// rolls the transaction back and releases the lock.
pub struct Promotion {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    meta: Arc<CollectionMeta>,
    store: FlexStore,
    /// Keyset cursor of [`Promotion::next_batch`].
    last: Option<Uuid>,
}

impl Promotion {
    /// The registry as of the lock (nothing can change it while it is held).
    pub fn meta(&self) -> &CollectionMeta {
        &self.meta
    }

    /// Number of entities in the collection.
    pub async fn count(&mut self) -> Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM flex_entities WHERE collection = $1")
                .bind(&self.meta.name)
                .fetch_one(&mut *self.tx)
                .await?,
        )
    }

    /// The next up-to-`limit` entities in id order, as canonical records
    /// (`id`, `created_at`, `updated_at` and one key per attribute that has a
    /// value); empty when everything was read.
    pub async fn next_batch(&mut self, limit: u32) -> Result<Vec<Record>> {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM flex_entities WHERE collection = $1 AND ($2::uuid IS NULL OR id > $2) \
             ORDER BY id LIMIT $3",
        )
        .bind(&self.meta.name)
        .bind(self.last)
        .bind(i64::from(limit.max(1)))
        .fetch_all(&mut *self.tx)
        .await?;
        let Some(last) = ids.last() else {
            return Ok(Vec::new());
        };
        self.last = Some(*last);
        let scope = Scope::default();
        let vars = VarContext::anonymous();
        let cx = Cx {
            meta: &self.meta,
            scope: &scope,
            vars: &vars,
        };
        load_rows(&mut self.tx, &cx, &ids).await
    }

    /// The collection now lives elsewhere and committed there: delete it from
    /// the flex database (entities, values, attributes, unique indexes) and
    /// commit, which also lets the writers that waited fail with
    /// `UnknownCollection`.
    pub async fn finish(mut self) -> Result<()> {
        let name = self.meta.name.clone();
        for a in self.meta.attributes.values().filter(|a| a.unique) {
            drop_unique_index(&mut self.tx, a.id).await?;
        }
        sqlx::query("DELETE FROM flex_entities WHERE collection = $1")
            .bind(&name)
            .execute(&mut *self.tx)
            .await?;
        sqlx::query("DELETE FROM flex_collections WHERE name = $1")
            .bind(&name)
            .execute(&mut *self.tx)
            .await?;
        self.store.notify(&mut self.tx, &name).await?;
        self.tx.commit().await?;
        self.store.inner.cache.invalidate(&name);
        Ok(())
    }

    /// Give up: roll back and release the lock. Nothing changed.
    pub async fn abort(self) -> Result<()> {
        self.tx.rollback().await?;
        Ok(())
    }
}

// ----------------------------------------------------------------------
// registry helpers
// ----------------------------------------------------------------------

async fn write_version(conn: &mut PgConnection, a: &AttributeDef, change: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO flex_attribute_versions (attribute_id, version, name, value_type, required, is_unique, default_value, change) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(a.id)
    .bind(a.version)
    .bind(&a.name)
    .bind(a.value_type.as_str())
    .bind(a.required)
    .bind(a.unique)
    .bind(&a.default)
    .bind(change)
    .execute(conn)
    .await?;
    Ok(())
}

/// Name of the partial unique index that enforces a unique attribute (the
/// attribute's stable id, so a rename never touches it).
pub(crate) fn unique_index_name(attr_id: i32) -> String {
    format!("flex_u_{attr_id}")
}

/// The attribute id a `flex_u_<id>` constraint name belongs to.
fn unique_index_attr(constraint: &str) -> Option<i32> {
    constraint.strip_prefix("flex_u_")?.parse().ok()
}

/// How long a registry change waits for a lock on a value table (building an
/// index needs a `SHARE` lock, which waits for running writers) before it
/// gives up with `Conflict`.
const INDEX_LOCK_TIMEOUT: &str = "5s";

/// Create the partial unique index of `a` on its value table, in the caller's
/// transaction. Existing duplicates refuse the change (`Conflict`).
async fn create_unique_index(conn: &mut PgConnection, a: &AttributeDef) -> Result<()> {
    sqlx::query(AssertSqlSafe(format!(
        "SET LOCAL lock_timeout = '{INDEX_LOCK_TIMEOUT}'"
    )))
    .execute(&mut *conn)
    .await?;
    // `a.id` is an integer from the registry; the table name is a constant.
    let sql = format!(
        "CREATE UNIQUE INDEX {} ON {} (value) WHERE attr_id = {}",
        unique_index_name(a.id),
        table(a.value_type),
        a.id
    );
    match sqlx::query(AssertSqlSafe(sql)).execute(&mut *conn).await {
        Ok(_) => Ok(()),
        Err(sqlx::Error::Database(e)) => match e.code().as_deref() {
            Some("23505") => Err(QueryError::Conflict {
                constraint: None,
                message: format!(
                    "cannot make '{}' unique: existing values contain duplicates",
                    a.name
                ),
            }),
            // program_limit_exceeded: a value too large for a btree entry
            Some("54000") => Err(QueryError::InvalidValue {
                field: a.name.clone(),
                message: "an existing value is too large to be unique (a btree entry holds at most about 2.7 kB)".into(),
            }),
            Some("55P03") => Err(QueryError::Conflict {
                constraint: None,
                message: format!(
                    "cannot make '{}' unique now: writers hold the value table; retry",
                    a.name
                ),
            }),
            _ => Err(sqlx::Error::Database(e).into()),
        },
        Err(e) => Err(e.into()),
    }
}

async fn drop_unique_index(conn: &mut PgConnection, attr_id: i32) -> Result<()> {
    sqlx::query(AssertSqlSafe(format!(
        "SET LOCAL lock_timeout = '{INDEX_LOCK_TIMEOUT}'"
    )))
    .execute(&mut *conn)
    .await?;
    sqlx::query(AssertSqlSafe(format!(
        "DROP INDEX IF EXISTS {}",
        unique_index_name(attr_id)
    )))
    .execute(conn)
    .await?;
    Ok(())
}

/// Report a unique violation on the same constraint name a typed collection
/// uses (`c_<collection>_<field>_key`), so clients see one contract.
fn typed_constraint_name(meta: &CollectionMeta, e: QueryError) -> QueryError {
    match e {
        QueryError::Conflict {
            constraint: Some(c),
            message,
        } => {
            let named = unique_index_attr(&c)
                .and_then(|id| meta.attributes.values().find(|a| a.id == id))
                .map(|a| ident::index_name(&ident::table_name(&meta.name), &a.name, "key"));
            QueryError::Conflict {
                constraint: named.or(Some(c)),
                message,
            }
        }
        other => other,
    }
}

/// A required attribute must have a value on every existing entity: backfill
/// the default, or refuse when there is none and entities lack the value.
async fn ensure_required_satisfiable(
    conn: &mut PgConnection,
    meta: &CollectionMeta,
    a: &AttributeDef,
) -> Result<()> {
    let tbl = table(a.value_type);
    if let Some(d) = a.default.as_ref().filter(|d| !d.is_null()) {
        let bind = coerce(a.value_type, &a.name, d, Mode::Write)?;
        let pg = pg_cast(a.value_type);
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {tbl} (entity_id, attr_id, value) \
             SELECT e.id, $2, CAST($3 AS {pg}) FROM flex_entities e WHERE e.collection = $1 \
             ON CONFLICT (entity_id, attr_id) DO NOTHING"
        )))
        .bind(&meta.name)
        .bind(a.id)
        .bind(bind_text(&bind))
        .execute(&mut *conn)
        .await?;
        if meta.projection {
            sqlx::query(
                "UPDATE flex_entities SET doc = COALESCE(doc, '{}'::jsonb) || jsonb_build_object($2::text, $3::jsonb) \
                 WHERE collection = $1 AND NOT (COALESCE(doc, '{}'::jsonb) ? $2::text)",
            )
            .bind(&meta.name)
            .bind(&a.name)
            .bind(bind_to_json(&bind))
            .execute(&mut *conn)
            .await?;
        }
        return Ok(());
    }
    let missing: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM flex_entities e WHERE e.collection = $1 \
         AND NOT EXISTS (SELECT 1 FROM {tbl} v WHERE v.entity_id = e.id AND v.attr_id = $2)"
    )))
    .bind(&meta.name)
    .bind(a.id)
    .fetch_one(conn)
    .await?;
    if missing > 0 {
        return Err(QueryError::Conflict {
            constraint: None,
            message: format!(
                "cannot make '{}' required: {missing} entities have no value and the attribute has no default",
                a.name
            ),
        });
    }
    Ok(())
}

fn pg_cast(ty: FieldType) -> &'static str {
    match ty {
        FieldType::String | FieldType::Text => "text",
        FieldType::Integer => "integer",
        FieldType::Bigint => "bigint",
        FieldType::Boolean => "boolean",
        FieldType::Decimal => "numeric",
        FieldType::Timestamp => "timestamptz",
        FieldType::Uuid => "uuid",
        FieldType::Json => "jsonb",
    }
}

fn bind_text(b: &Bind) -> String {
    match b {
        Bind::Text(s) | Bind::Numeric(s) | Bind::Timestamp(s) => s.clone(),
        Bind::I64(i) => i.to_string(),
        Bind::Bool(v) => v.to_string(),
        Bind::Uuid(u) => u.to_string(),
        Bind::Json(j) => j.to_string(),
        Bind::UuidArray(_) | Bind::Null(_) => String::new(),
    }
}

/// The SQL expression converting a stored `from` value (column `value`) into
/// the `to` type, or `None` when that type change is not allowed.
fn conversion(from: FieldType, to: FieldType) -> Option<String> {
    use FieldType::*;
    let text_of = |t: FieldType| match t {
        Timestamp => Some(ts_text("value")),
        Json => None,
        String | Text => Some("value".to_string()),
        _ => Some("value::text".to_string()),
    };
    match (from, to) {
        (Json, _) | (_, Json) => None,
        (_, String | Text) => text_of(from),
        (String | Text, Integer | Bigint | Decimal | Boolean | Timestamp | Uuid) => {
            Some(format!("value::{}", pg_cast(to)))
        }
        (Integer | Bigint, Integer | Bigint | Decimal) => Some(format!("value::{}", pg_cast(to))),
        (Decimal, Integer | Bigint) => Some(format!("value::{}", pg_cast(to))),
        _ => None,
    }
}

async fn convert_values(
    conn: &mut PgConnection,
    cur: &AttributeDef,
    to: FieldType,
    projection: bool,
    name: &str,
) -> Result<()> {
    let from = cur.value_type;
    let expr = conversion(from, to).ok_or_else(|| {
        invalid_op(format!(
            "cannot change the type of '{name}' from {from} to {to}"
        ))
    })?;
    if from == FieldType::Decimal {
        let frac: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM flex_v_decimal WHERE attr_id = $1 AND value <> trunc(value))",
        )
        .bind(cur.id)
        .fetch_one(&mut *conn)
        .await?;
        if frac {
            return Err(QueryError::Conflict {
                constraint: None,
                message: format!(
                    "existing values of '{name}' have fractions and cannot become {to}"
                ),
            });
        }
    }
    let refuse = |e: QueryError| match e {
        QueryError::InvalidValue { message, .. } => QueryError::Conflict {
            constraint: None,
            message: format!("existing values of '{name}' cannot be converted to {to}: {message}"),
        },
        other => other,
    };
    sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO {} (entity_id, attr_id, value) SELECT entity_id, attr_id, {expr} FROM {} WHERE attr_id = $1",
        table(to),
        table(from)
    )))
    .bind(cur.id)
    .execute(&mut *conn)
    .await
    .map_err(|e| refuse(e.into()))?;
    sqlx::query(AssertSqlSafe(format!(
        "DELETE FROM {} WHERE attr_id = $1",
        table(from)
    )))
    .bind(cur.id)
    .execute(&mut *conn)
    .await?;
    if projection {
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE flex_entities e SET doc = jsonb_set(e.doc, ARRAY[$2]::text[], {}) \
             FROM {} v WHERE v.attr_id = $1 AND v.entity_id = e.id",
            render_expr(to, "v.value"),
            table(to)
        )))
        .bind(cur.id)
        .bind(name)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

// ----------------------------------------------------------------------
// reading rows
// ----------------------------------------------------------------------

async fn run_read(
    conn: &mut PgConnection,
    meta: &CollectionMeta,
    plan: &ReadPlan,
) -> Result<Output> {
    let rows = bind_all(&plan.sql, &plan.binds)
        .fetch_all(&mut *conn)
        .await?;
    let rows = decode_rows(conn, meta, &plan.out, rows).await?;
    let total_count = match &plan.count {
        Some((sql, binds)) => {
            let n: i64 = bind_all(sql, binds)
                .fetch_one(&mut *conn)
                .await?
                .try_get(0)?;
            Some(u64::try_from(n).unwrap_or(0))
        }
        None => None,
    };
    Ok(Output { rows, total_count })
}

/// Rows of `SELECT e.id, created_at, updated_at, e.doc` to records. Without a
/// projection the attribute values are assembled from the value tables.
async fn decode_rows(
    conn: &mut PgConnection,
    meta: &CollectionMeta,
    out: &[OutField],
    rows: Vec<PgRow>,
) -> Result<Vec<Record>> {
    let attrs: Vec<&AttributeDef> = out
        .iter()
        .filter_map(|f| match f {
            OutField::Attr(a) => Some(a),
            _ => None,
        })
        .collect();
    let mut assembled = if meta.projection || attrs.is_empty() {
        BTreeMap::new()
    } else {
        let ids = rows
            .iter()
            .map(|r| r.try_get::<Uuid, _>("id"))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        assemble(conn, &ids, &attrs).await?
    };
    let mut records = Vec::with_capacity(rows.len());
    for r in &rows {
        let id: Uuid = r.try_get("id")?;
        let doc: Map<String, Json> = if meta.projection {
            match r.try_get::<Option<Json>, _>("doc")? {
                Some(Json::Object(m)) => m,
                _ => Map::new(),
            }
        } else {
            assembled.remove(&id).unwrap_or_default()
        };
        let mut rec = Record::new();
        for f in out {
            match f {
                OutField::Id => {
                    rec.insert("id".into(), Json::String(id.to_string()));
                }
                OutField::CreatedAt => {
                    rec.insert("created_at".into(), Json::String(r.try_get("created_at")?));
                }
                OutField::UpdatedAt => {
                    rec.insert("updated_at".into(), Json::String(r.try_get("updated_at")?));
                }
                OutField::Attr(a) => {
                    rec.insert(
                        a.name.clone(),
                        doc.get(&a.name).cloned().unwrap_or(Json::Null),
                    );
                }
            }
        }
        records.push(rec);
    }
    Ok(records)
}

/// Attribute values of `ids` read from the value tables, one `UNION ALL`
/// branch per type that is needed.
async fn assemble(
    conn: &mut PgConnection,
    ids: &[Uuid],
    attrs: &[&AttributeDef],
) -> Result<BTreeMap<Uuid, Map<String, Json>>> {
    let mut branches = Vec::new();
    let mut attr_lists: Vec<Vec<i32>> = Vec::new();
    for ty in FieldType::ALL {
        let list: Vec<i32> = attrs
            .iter()
            .filter(|a| a.value_type == ty)
            .map(|a| a.id)
            .collect();
        if list.is_empty() {
            continue;
        }
        attr_lists.push(list);
        branches.push(format!(
            "SELECT entity_id, attr_id, {} AS val FROM {} v WHERE v.entity_id = ANY($1) AND v.attr_id = ANY(${})",
            render_expr(ty, "v.value"),
            table(ty),
            attr_lists.len() + 1
        ));
    }
    let mut q = sqlx::query(AssertSqlSafe(branches.join(" UNION ALL "))).bind(ids);
    for l in &attr_lists {
        q = q.bind(l.as_slice());
    }
    let names: BTreeMap<i32, &str> = attrs.iter().map(|a| (a.id, a.name.as_str())).collect();
    let mut out: BTreeMap<Uuid, Map<String, Json>> = BTreeMap::new();
    for r in q.fetch_all(conn).await? {
        let id: Uuid = r.try_get("entity_id")?;
        let attr: i32 = r.try_get("attr_id")?;
        let val: Json = r.try_get("val")?;
        if let Some(n) = names.get(&attr) {
            out.entry(id).or_default().insert((*n).to_string(), val);
        }
    }
    Ok(out)
}

/// Entities by id, in id order, as records of the readable fields.
async fn load_rows(conn: &mut PgConnection, cx: &Cx<'_>, ids: &[Uuid]) -> Result<Vec<Record>> {
    let sql = format!(
        "SELECT e.id, {} AS created_at, {} AS updated_at, e.doc FROM flex_entities e \
         WHERE e.id = ANY($1) ORDER BY e.id",
        ts_text("e.created_at"),
        ts_text("e.updated_at")
    );
    let rows = sqlx::query(AssertSqlSafe(sql))
        .bind(ids)
        .fetch_all(&mut *conn)
        .await?;
    decode_rows(conn, cx.meta, &cx.readable_out(), rows).await
}

// ----------------------------------------------------------------------
// writing
// ----------------------------------------------------------------------

/// Client values (checked against `writable_fields`) overridden by the scope's
/// presets, resolved to attributes.
fn merged<'a>(cx: &Cx<'a>, client: &Record) -> Result<Vec<(&'a AttributeDef, Json)>> {
    let mut out: Vec<(&'a AttributeDef, Json)> = Vec::new();
    for (k, v) in client {
        // Like the typed path: a name the collection does not know is
        // `unknown_field` whatever the caller may write. (With inference on an
        // unknown name is judged by `writable_fields`, as it defines an attribute.)
        if cx.meta.attribute(k).is_none() && !cx.meta.infer_attributes {
            return Err(QueryError::UnknownField {
                collection: cx.meta.name.clone(),
                field: k.clone(),
            });
        }
        cx.writable(k)?;
        match cx.meta.attribute(k) {
            Some(a) => out.push((a, v.clone())),
            // With inference on, a null for an attribute that does not exist
            // says nothing and is dropped; any other unknown name is an error.
            None if cx.meta.infer_attributes && v.is_null() => {}
            None => {
                return Err(QueryError::UnknownField {
                    collection: cx.meta.name.clone(),
                    field: k.clone(),
                });
            }
        }
    }
    for (k, v) in &cx.scope.presets {
        if SYSTEM.iter().any(|(s, _)| s == k) {
            return Err(invalid_op(format!(
                "preset for system column '{k}' is not allowed"
            )));
        }
        let a = cx
            .meta
            .attribute(k)
            .ok_or_else(|| QueryError::UnknownField {
                collection: cx.meta.name.clone(),
                field: k.clone(),
            })?;
        let v = cx.vars.resolve(v)?;
        out.retain(|(x, _)| x.id != a.id);
        out.push((a, v));
    }
    Ok(out)
}

fn coerce_write(a: &AttributeDef, v: &Json) -> Result<Bind> {
    coerce(a.value_type, &a.name, v, Mode::Write)
}

async fn create(conn: &mut PgConnection, cx: &Cx<'_>, op: &CreateOp) -> Result<Vec<Record>> {
    if op.items.is_empty() {
        return Err(invalid_op("items must contain at least one record"));
    }
    if op.items.len() > MAX_BATCH {
        return Err(QueryError::LimitExceeded(format!(
            "at most {MAX_BATCH} items can be created at once"
        )));
    }
    let meta = cx.meta;
    let ids: Vec<Uuid> = op.items.iter().map(|_| Uuid::new_v4()).collect();
    let mut batches = ValueBatches::default();
    let mut docs: Vec<Option<String>> = Vec::with_capacity(ids.len());
    let mut canon: Vec<Map<String, Json>> = Vec::with_capacity(ids.len());

    for (item, id) in op.items.iter().zip(&ids) {
        let mut vals = merged(cx, item)?;
        // Defaults and required attributes.
        for a in meta.attributes.values() {
            if vals.iter().any(|(x, _)| x.id == a.id) {
                continue;
            }
            match &a.default {
                Some(d) if !d.is_null() => vals.push((a, d.clone())),
                _ if a.required => return Err(QueryError::MissingField(a.name.clone())),
                _ => {}
            }
        }
        let mut doc = Map::new();
        for (a, v) in vals {
            if v.is_null() {
                if a.required {
                    return Err(QueryError::InvalidValue {
                        field: a.name.clone(),
                        message: "must not be null".into(),
                    });
                }
                continue;
            }
            let b = coerce_write(a, &v)?;
            batches.push(a.value_type, *id, a.id, &b);
            doc.insert(a.name.clone(), bind_to_json(&b));
        }
        docs.push(
            meta.projection
                .then(|| Json::Object(doc.clone()).to_string()),
        );
        canon.push(doc);
    }

    let stamps = sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO flex_entities (id, collection, doc) \
         SELECT t.id, $2, t.d::jsonb FROM UNNEST($1::uuid[], $3::text[]) AS t(id, d) \
         RETURNING id, {} AS created_at, {} AS updated_at",
        ts_text("created_at"),
        ts_text("updated_at")
    )))
    .bind(&ids)
    .bind(&meta.name)
    .bind(&docs)
    .fetch_all(&mut *conn)
    .await?;
    batches.write(conn, false).await?;

    let stamps: BTreeMap<Uuid, (String, String)> = stamps
        .iter()
        .map(|r| {
            Ok((
                r.try_get::<Uuid, _>("id")?,
                (r.try_get("created_at")?, r.try_get("updated_at")?),
            ))
        })
        .collect::<std::result::Result<_, sqlx::Error>>()?;
    let out = cx.readable_out();
    Ok(ids
        .iter()
        .zip(canon)
        .map(|(id, doc)| {
            let (c, u) = stamps.get(id).cloned().unwrap_or_default();
            record(&out, *id, c, u, &doc)
        })
        .collect())
}

fn record(
    out: &[OutField],
    id: Uuid,
    created: String,
    updated: String,
    doc: &Map<String, Json>,
) -> Record {
    let mut rec = Record::new();
    for f in out {
        match f {
            OutField::Id => {
                rec.insert("id".into(), Json::String(id.to_string()));
            }
            OutField::CreatedAt => {
                rec.insert("created_at".into(), Json::String(created.clone()));
            }
            OutField::UpdatedAt => {
                rec.insert("updated_at".into(), Json::String(updated.clone()));
            }
            OutField::Attr(a) => {
                rec.insert(
                    a.name.clone(),
                    doc.get(&a.name).cloned().unwrap_or(Json::Null),
                );
            }
        }
    }
    rec
}

async fn target_ids(conn: &mut PgConnection, cx: &Cx<'_>, t: &Target) -> Result<Vec<Uuid>> {
    let (sql, binds) = cx.target_ids(t)?;
    let rows = bind_all(&sql, &binds).fetch_all(conn).await?;
    Ok(rows
        .iter()
        .map(|r| r.try_get::<Uuid, _>("id"))
        .collect::<std::result::Result<_, _>>()?)
}

async fn update(conn: &mut PgConnection, cx: &Cx<'_>, op: &UpdateOp) -> Result<Vec<Record>> {
    let vals = merged(cx, &op.patch)?;
    if vals.is_empty() {
        return Err(invalid_op("patch must change at least one field"));
    }
    // Validate and coerce before touching anything.
    let mut sets: Vec<(&AttributeDef, Bind)> = Vec::new();
    let mut removes: Vec<&AttributeDef> = Vec::new();
    for (a, v) in &vals {
        if v.is_null() {
            if a.required {
                return Err(QueryError::InvalidValue {
                    field: a.name.clone(),
                    message: "must not be null".into(),
                });
            }
            removes.push(a);
        } else {
            sets.push((a, coerce_write(a, v)?));
        }
    }
    let ids = target_ids(conn, cx, &op.target).await?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut batches = ValueBatches::default();
    for (a, b) in &sets {
        for id in &ids {
            batches.push(a.value_type, *id, a.id, b);
        }
    }
    batches.write(conn, true).await?;
    for a in &removes {
        sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM {} WHERE entity_id = ANY($1) AND attr_id = $2",
            table(a.value_type)
        )))
        .bind(&ids)
        .bind(a.id)
        .execute(&mut *conn)
        .await?;
    }

    if cx.meta.projection {
        let set: Map<String, Json> = sets
            .iter()
            .map(|(a, b)| (a.name.clone(), bind_to_json(b)))
            .collect();
        let rm: Vec<&str> = removes.iter().map(|a| a.name.as_str()).collect();
        sqlx::query(
            "UPDATE flex_entities SET doc = (COALESCE(doc, '{}'::jsonb) || $2::jsonb) - $3::text[], \
             updated_at = now(), version = version + 1 WHERE id = ANY($1)",
        )
        .bind(&ids)
        .bind(Json::Object(set).to_string())
        .bind(&rm)
        .execute(&mut *conn)
        .await?;
    } else {
        sqlx::query(
            "UPDATE flex_entities SET updated_at = now(), version = version + 1 WHERE id = ANY($1)",
        )
        .bind(&ids)
        .execute(&mut *conn)
        .await?;
    }
    load_rows(conn, cx, &ids).await
}

async fn delete(conn: &mut PgConnection, cx: &Cx<'_>, op: &DeleteOp) -> Result<Vec<Record>> {
    let ids = target_ids(conn, cx, &op.target).await?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = load_rows(conn, cx, &ids).await?;
    sqlx::query("DELETE FROM flex_entities WHERE id = ANY($1)")
        .bind(&ids)
        .execute(conn)
        .await?;
    Ok(rows)
}
