//! Flex collections in the server: the connection to the flex database, the
//! mirror of schema changes into flex attributes, and the startup repair.
//!
//! The main registry (`ochna_collections` / `ochna_fields`) stays the source of
//! truth for a flex collection's *declared* fields; each declared field is
//! mirrored as an attribute of the same name in the flex database
//! (ADR-008, `docs/flex.md`). The mirror runs inside the registry transaction
//! (see [`ochna_schema::FlexHook`]), so a flex change that is refused rolls the
//! registry change back.

use std::sync::Arc;

use ochna_core::{Error, Result};
use std::time::Duration;

use ochna_flex::{AttributePatch, AttributeSpec, CollectionOptions, FlexConfig, FlexStore};
use ochna_query::QueryError;
use ochna_schema::{
    Change, CollectionDef, FieldDef, FlexHook, HookFuture, SchemaService, SchemaSnapshot,
    WorkflowMode, workflow,
};
use serde_json::Value as Json;
use tracing::{info, warn};

/// The node's connection to the flex database.
pub struct FlexRuntime {
    store: FlexStore,
    /// Apply the flex migrations when (re)connecting.
    migrate: bool,
}

/// How often the flex database is probed once it is up.
const HEALTH_INTERVAL: Duration = Duration::from_secs(1);

impl FlexRuntime {
    /// Open the flex pool (lazily, so the node starts even when the flex
    /// database is down), apply the migrations, start the registry listener
    /// (a registry change made by any node clears this node's cache at once)
    /// and repair what `schema` declares. When the database cannot be
    /// reached the node does **not** fail: flex requests answer `503
    /// flex_unavailable` and the same steps are retried in the background
    /// until they succeed. Typed collections never depend on this.
    pub async fn connect(cfg: &FlexConfig, schema: &SchemaService) -> Result<Arc<FlexRuntime>> {
        let pool = ochna_flex::lazy_pool(cfg)?;
        let store = FlexStore::new(pool, cfg.registry_ttl);
        let rt = Arc::new(FlexRuntime {
            store,
            migrate: cfg.migrate,
        });
        match rt.bring_up(schema).await {
            Ok(()) => {
                rt.store.set_available(true);
                rt.store.spawn_health_probe(HEALTH_INTERVAL);
            }
            Err(e) => {
                warn!(error = %e, "flex database not usable yet; flex collections answer 503 until it is");
                rt.store.set_available(false);
                let (rt, schema) = (rt.clone(), schema.clone());
                tokio::spawn(async move {
                    let mut delay = Duration::from_millis(500);
                    loop {
                        tokio::time::sleep(delay).await;
                        delay = (delay * 2).min(Duration::from_secs(5));
                        match rt.bring_up(&schema).await {
                            Ok(()) => {
                                rt.store.set_available(true);
                                rt.store.spawn_health_probe(HEALTH_INTERVAL);
                                return;
                            }
                            Err(e) => warn!(error = %e, "flex database still not usable"),
                        }
                    }
                });
            }
        }
        Ok(rt)
    }

    /// Migrations, registry listener, repair of an interrupted mirror.
    async fn bring_up(&self, schema: &SchemaService) -> Result<()> {
        if self.migrate {
            ochna_flex::migrate(self.store.pool()).await?;
        } else {
            sqlx::query("SELECT 1").execute(self.store.pool()).await?;
        }
        self.store.listen().await.map_err(map_query)?;
        // Create what a previous, interrupted mirror left out.
        match self.reconcile(&schema.snapshot()).await {
            Err(Error::Database(e)) if ochna_db::is_unavailable(&e) => Err(Error::Database(e)),
            Err(e) => {
                tracing::error!(error = %e, "reconciling flex collections failed");
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    /// Use an existing store (tests, embedding).
    pub fn from_store(store: FlexStore) -> Arc<FlexRuntime> {
        Arc::new(FlexRuntime {
            store,
            migrate: false,
        })
    }

    pub fn store(&self) -> &FlexStore {
        &self.store
    }

    /// Bring the flex database up to what the registry declares, for every flex
    /// collection of `snapshot`: create what is missing (collections,
    /// attributes) and align the settings. Deliberately **non-destructive**:
    /// nothing is retired, retyped or renamed, and a difference in an existing
    /// attribute is only logged. It repairs a mirror that did not complete (for
    /// example when the registry commit failed after the flex side committed,
    /// or the flex database was restored from an older backup).
    pub async fn reconcile(&self, snapshot: &SchemaSnapshot) -> Result<()> {
        for def in snapshot.collections.values().filter(|c| c.is_flex()) {
            self.reconcile_collection(def).await.map_err(map_query)?;
        }
        Ok(())
    }

    async fn reconcile_collection(
        &self,
        def: &CollectionDef,
    ) -> std::result::Result<(), QueryError> {
        let meta = match self.store.fresh_registry(&def.name).await {
            Ok(m) => m,
            Err(QueryError::UnknownCollection(_)) => {
                warn!(collection = %def.name, "flex collection missing in the flex database; creating it");
                create_collection(&self.store, def).await?;
                self.store.fresh_registry(&def.name).await?
            }
            Err(e) => return Err(e),
        };
        if meta.infer_attributes != def.flex.infer_attributes
            || meta.max_attributes != def.flex.max_attributes
        {
            self.store
                .update_collection(
                    &def.name,
                    Some(def.flex.infer_attributes),
                    Some(def.flex.max_attributes),
                )
                .await?;
        }
        // A unique attribute whose index is missing (a flex database restored
        // without it) gets it back; duplicates make that fail and are logged.
        match self.store.ensure_unique_indexes(&def.name).await {
            Ok(0) => {}
            Ok(n) => info!(collection = %def.name, created = n, "recreated missing unique indexes"),
            Err(e @ QueryError::Conflict { .. }) => {
                warn!(collection = %def.name, error = %e, "cannot recreate a unique index");
            }
            Err(e) => return Err(e),
        }
        for f in &def.fields {
            match meta.attribute(&f.name) {
                None => {
                    info!(collection = %def.name, field = %f.name, "defining the missing flex attribute");
                    self.store.define_attribute(&def.name, spec_of(f)).await?;
                }
                Some(a) => {
                    let spec = spec_of(f);
                    if a.value_type != spec.value_type
                        || a.required != spec.required
                        || a.unique != spec.unique
                        || a.default != spec.default
                    {
                        warn!(
                            collection = %def.name,
                            field = %f.name,
                            "flex attribute differs from the declared field; not changed by the startup repair"
                        );
                    }
                }
            }
        }
        Ok(())
    }
}

/// The attribute that mirrors a declared field.
fn spec_of(f: &FieldDef) -> AttributeSpec {
    AttributeSpec {
        name: f.name.clone(),
        value_type: f.field_type,
        required: !f.nullable,
        unique: f.unique,
        default: f.default.clone().filter(|d| !d.is_null()).map(Json::from),
    }
}

fn patch_of(f: &FieldDef) -> AttributePatch {
    let spec = spec_of(f);
    AttributePatch {
        name: None,
        value_type: Some(spec.value_type),
        required: Some(spec.required),
        unique: Some(spec.unique),
        default: Some(spec.default),
    }
}

/// Create the flex collection for `def` with its settings and attributes. A
/// flex collection of that name that already exists is a leftover (the main
/// registry says the name is free), so it is replaced.
async fn create_collection(
    store: &FlexStore,
    def: &CollectionDef,
) -> std::result::Result<(), QueryError> {
    let opts = CollectionOptions {
        infer_attributes: def.flex.infer_attributes,
        projection: true,
    };
    match store.create_collection(&def.name, opts).await {
        Ok(_) => {}
        Err(QueryError::Conflict { .. }) => {
            warn!(collection = %def.name, "replacing a leftover flex collection of the same name");
            store.drop_collection(&def.name).await?;
            store.create_collection(&def.name, opts).await?;
        }
        Err(e) => return Err(e),
    }
    store
        .update_collection(&def.name, None, Some(def.flex.max_attributes))
        .await?;
    for f in &def.fields {
        store.define_attribute(&def.name, spec_of(f)).await?;
    }
    Ok(())
}

/// Define the attribute for `f`, or adopt an existing one of that name (for
/// example one inferred earlier) by aligning it with the declared field.
async fn ensure_attribute(
    store: &FlexStore,
    collection: &str,
    f: &FieldDef,
) -> std::result::Result<(), QueryError> {
    let meta = store.fresh_registry(collection).await?;
    if meta.attribute(&f.name).is_some() {
        store
            .alter_attribute(collection, &f.name, patch_of(f))
            .await?;
    } else {
        store.define_attribute(collection, spec_of(f)).await?;
    }
    Ok(())
}

async fn mirror(
    store: &FlexStore,
    change: &Change,
    new: Option<&CollectionDef>,
) -> std::result::Result<(), QueryError> {
    match change {
        Change::CreateCollection(_) => {
            if let Some(def) = new {
                create_collection(store, def).await?;
            }
        }
        Change::DropCollection { collection } => match store.drop_collection(collection).await {
            // Nothing to drop (never mirrored, or already gone).
            Ok(()) | Err(QueryError::UnknownCollection(_)) => {}
            Err(e) => return Err(e),
        },
        Change::AddField { collection, field } => {
            if let Some(f) = new.and_then(|d| d.field(&field.name)) {
                ensure_attribute(store, collection, f).await?;
            }
        }
        Change::UpdateField {
            collection,
            field,
            patch,
        } => {
            let target = patch.name.as_deref().unwrap_or(field);
            let Some(f) = new.and_then(|d| d.field(target)) else {
                return Ok(());
            };
            let meta = store.fresh_registry(collection).await?;
            if meta.attribute(field).is_some() {
                let mut p = patch_of(f);
                p.name = patch.name.clone();
                store.alter_attribute(collection, field, p).await?;
            } else {
                // The attribute went missing (an interrupted earlier mirror):
                // define it as the registry now declares it.
                ensure_attribute(store, collection, f).await?;
            }
        }
        Change::DropField { collection, field } => {
            match store.retire_attribute(collection, field).await {
                Ok(()) | Err(QueryError::UnknownField { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        Change::UpdateCollection { collection, patch } => {
            // The content workflow (ADR-013) adds or removes its managed
            // attributes. Items that existed before carry no status: they
            // read as published (visibility treats a missing status that way).
            match patch.workflow {
                Some(WorkflowMode::DraftPublish) => {
                    for name in workflow::FIELDS {
                        if let Some(f) = new.and_then(|d| d.field(name)) {
                            let mut f = f.clone();
                            if name == workflow::STATUS {
                                // Required attributes read their default for
                                // items that stored none: those items existed
                                // before the workflow, so they are published.
                                // New items are written as drafts explicitly.
                                f.default =
                                    Some(ochna_core::Value::String(workflow::PUBLISHED.into()));
                            }
                            ensure_attribute(store, collection, &f).await?;
                        }
                    }
                }
                Some(WorkflowMode::None) => {
                    for name in workflow::FIELDS {
                        match store.retire_attribute(collection, name).await {
                            Ok(()) | Err(QueryError::UnknownField { .. }) => {}
                            Err(e) => return Err(e),
                        }
                    }
                }
                None => {}
            }
            if patch.infer_attributes.is_none() && patch.max_attributes.is_none() {
                // Annotations only: registry metadata, nothing to mirror.
                return Ok(());
            }
            store
                .update_collection(collection, patch.infer_attributes, patch.max_attributes)
                .await?;
        }
    }
    Ok(())
}

impl FlexHook for FlexRuntime {
    fn apply<'a>(
        &'a self,
        change: &'a Change,
        _old: Option<&'a CollectionDef>,
        new: Option<&'a CollectionDef>,
    ) -> HookFuture<'a> {
        Box::pin(async move { mirror(&self.store, change, new).await.map_err(map_query) })
    }
}

/// A flex failure as a schema-layer error (so the schema API answers it like
/// any other refused change).
fn map_query(e: QueryError) -> Error {
    match e {
        QueryError::Conflict { message, .. } => Error::conflict(message),
        QueryError::UnknownCollection(_) | QueryError::UnknownField { .. } => {
            Error::not_found(e.to_string())
        }
        QueryError::Database(e) => Error::Database(e),
        QueryError::Internal(m) => Error::Internal(m),
        other => Error::validation(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use ochna_core::Value;
    use ochna_schema::FieldType;

    use super::*;

    #[test]
    fn a_field_maps_to_an_attribute() {
        let mut f = FieldDef::new("views", FieldType::Integer);
        f.nullable = false;
        f.default = Some(Value::from(serde_json::json!(0)));
        let s = spec_of(&f);
        assert_eq!(s.name, "views");
        assert!(s.required);
        assert_eq!(s.default, Some(serde_json::json!(0)));
        let p = patch_of(&f);
        assert_eq!(p.value_type, Some(FieldType::Integer));
        assert_eq!(p.required, Some(true));
        assert_eq!(p.default, Some(Some(serde_json::json!(0))));
        assert!(p.name.is_none());

        let n = spec_of(&FieldDef::new("note", FieldType::Text));
        assert!(!n.required && n.default.is_none());
    }

    #[test]
    fn flex_errors_keep_their_class() {
        assert!(matches!(
            map_query(QueryError::Conflict {
                constraint: None,
                message: "x".into()
            }),
            Error::Conflict(_)
        ));
        assert!(matches!(
            map_query(QueryError::LimitExceeded("x".into())),
            Error::Validation(_)
        ));
        assert!(matches!(
            map_query(QueryError::UnknownCollection("x".into())),
            Error::NotFound(_)
        ));
    }
}
