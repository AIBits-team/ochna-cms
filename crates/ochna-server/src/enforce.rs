//! The single enforcement point between the REST adapter and `ochna-query`
//! (ADR-003).
//!
//! Every item operation passes through [`Enforcer`]: it resolves the caller's
//! permission for `(collection, action)`, turns it into a [`Scope`], runs the
//! operation and, for writes, performs the post-write checks (the permission's
//! row filter and its `validation` expression) **inside the same transaction**
//! as the write, rolling everything back when a check fails. Adapters never
//! talk to `ochna-query` directly.
//!
//! Each collection has a storage backend chosen by its mode: typed collections
//! run through `ochna_query` on the main pool, flex collections through
//! `ochna_flex::FlexStore` on the flex pool. Both take the same [`Operation`],
//! [`Scope`] and [`VarContext`] and return the same [`Output`] and
//! [`QueryError`] codes, so everything else here (permission resolution, the
//! post-write checks, error mapping) is shared and identical for both.

use std::{collections::HashMap, sync::Arc};

use axum::http::StatusCode;
use ochna_audit::{Actor, AuditService};
use ochna_auth::{Accountability, Action, AuthService, PolicySnapshot, ResolvedPermission};
use ochna_flex::FlexStore;
use ochna_query::{
    CreateOp, DeleteOp, FieldSelector, Filter, Operation, Output, QueryError, ReadOp, Record,
    Scope, SortSpec, Target, UpdateOp, VarContext,
};
use ochna_schema::{CollectionMode, SchemaService, SchemaSnapshot};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    audit::{ItemWrite, record_items},
    error::ApiError,
};

mod versions;
mod workflow;

pub use ochna_query::{ItemVersion, WorkflowOp};
pub use versions::Updated;
pub use workflow::{MAX_SCHEDULE_BATCH, ScheduleRun};

/// System columns a client may never set.
pub const RESERVED_FIELDS: [&str; 3] = ["id", "created_at", "updated_at"];

/// Parameters of a list request, already parsed.
#[derive(Debug, Default)]
pub struct ReadParams {
    pub fields: Option<Vec<String>>,
    pub filter: Option<Filter>,
    pub sort: Vec<SortSpec>,
    pub limit: Option<u32>,
    pub offset: u64,
    pub total_count: bool,
    /// `Draft` shows the pending draft versions of items that have one (for
    /// callers who may update or publish them, ADR-017).
    pub version: ItemVersion,
}

#[derive(Clone)]
pub struct Enforcer {
    schema: SchemaService,
    auth: AuthService,
    audit: AuditService,
    /// The flex store, when the server has a flex database configured.
    flex: Option<FlexStore>,
}

/// Where a collection's items live.
#[derive(Clone)]
enum Backend {
    Typed(PgPool),
    Flex(FlexStore),
}

impl Backend {
    async fn begin(&self) -> Result<Transaction<'static, Postgres>, ApiError> {
        let pool = match self {
            Backend::Typed(p) => p,
            Backend::Flex(f) => f.pool(),
        };
        pool.begin().await.map_err(|e| {
            self.note_failure(&e);
            db_error(e)
        })
    }

    /// A connection failure on the flex database makes later flex requests
    /// fail at once (until the health probe sees it answer again).
    fn note_failure(&self, e: &sqlx::Error) {
        if let Backend::Flex(f) = self
            && ochna_db::is_unavailable(e)
        {
            f.set_available(false);
        }
    }

    /// Run `op` in its own statement(s) (reads).
    async fn run(
        &self,
        snapshot: &SchemaSnapshot,
        op: Operation,
        scope: Scope,
        vars: VarContext,
    ) -> Result<Output, QueryError> {
        match self {
            Backend::Typed(pool) => ochna_query::execute(pool, snapshot, op, scope, vars).await,
            Backend::Flex(flex) => {
                let r = flex.execute(op, scope, vars).await;
                if let Err(QueryError::Database(e)) = &r {
                    self.note_failure(e);
                }
                r
            }
        }
    }

    /// Run `op` on the caller's connection or transaction.
    async fn run_in(
        &self,
        conn: &mut PgConnection,
        snapshot: &SchemaSnapshot,
        op: Operation,
        scope: Scope,
        vars: VarContext,
    ) -> Result<Output, QueryError> {
        match self {
            Backend::Typed(_) => ochna_query::execute_in(conn, snapshot, op, scope, vars).await,
            Backend::Flex(flex) => flex.execute_in(conn, op, scope, vars).await,
        }
    }
}

/// Everything resolved for one operation.
struct Ctx {
    snapshot: Arc<SchemaSnapshot>,
    backend: Backend,
    perm: ResolvedPermission,
    scope: Scope,
    vars: VarContext,
}

impl Enforcer {
    pub fn new(schema: SchemaService, auth: AuthService) -> Self {
        let audit = AuditService::new(schema.pool().clone());
        Enforcer {
            schema,
            auth,
            audit,
            flex: None,
        }
    }

    /// Serve flex collections from this store.
    /// The activity log this enforcer records writes in.
    pub fn audit(&self) -> &AuditService {
        &self.audit
    }

    pub fn with_flex(mut self, flex: Option<FlexStore>) -> Self {
        self.flex = flex;
        self
    }

    /// Check that the caller may attempt `action` on `collection` at all
    /// (used by requests that turn out to be no-ops, such as an empty key list).
    pub fn authorize(
        &self,
        who: &Accountability,
        collection: &str,
        action: Action,
    ) -> Result<(), ApiError> {
        self.prepare(who, collection, action).map(|_| ())
    }

    /// The fields `who` may read in `collection` (`None` = every field), or
    /// the error a read would fail with. Adapters that *describe* the data
    /// model (the MCP server) use it so they show exactly what a read would
    /// return; the decision is made here, not in the adapter.
    pub fn readable_fields(
        &self,
        who: &Accountability,
        collection: &str,
    ) -> Result<Option<Vec<String>>, ApiError> {
        Ok(self
            .prepare(who, collection, Action::Read)?
            .scope
            .readable_fields)
    }

    // ------------------------------------------------------------- reads

    pub async fn read(
        &self,
        who: &Accountability,
        collection: &str,
        p: ReadParams,
    ) -> Result<Output, ApiError> {
        let mut cx = self.prepare(who, collection, Action::Read)?;
        // Collections with a content workflow show unpublished items only to
        // those who may create, edit or publish them (ADR-013).
        if let Some(visible) = self.visibility(who, &cx.snapshot, collection)? {
            cx.scope.filter = Some(match cx.scope.filter.take() {
                Some(f) => Filter::And(vec![f, visible]),
                None => visible,
            });
        }
        let draft = p.version == ItemVersion::Draft;
        if draft {
            self.restrict_to_editors(&mut cx, who, collection)?;
        }
        let mut op = ReadOp::new(collection);
        let mut strip_id = false;
        op.fields = p.fields.map(|f| {
            let mut sel: Vec<FieldSelector> = f.into_iter().map(FieldSelector::Field).collect();
            // The pending versions are found by id.
            if draft && !sel.contains(&FieldSelector::field("id")) {
                sel.push(FieldSelector::field("id"));
                strip_id = true;
            }
            sel
        });
        op.filter = p.filter;
        op.sort = p.sort;
        if let Some(l) = p.limit {
            op.limit = l;
        }
        op.offset = p.offset;
        op.total_count = p.total_count;
        let mut out = cx
            .backend
            .run(&cx.snapshot, Operation::Read(op), cx.scope, cx.vars)
            .await
            .map_err(|e| map_query(who, e))?;
        if draft {
            self.overlay_drafts(collection, &mut out.rows).await?;
            if strip_id {
                for r in &mut out.rows {
                    r.remove("id");
                }
            }
        }
        Ok(out)
    }

    /// One item; `404` when missing or not visible.
    pub async fn get(
        &self,
        who: &Accountability,
        collection: &str,
        id: Uuid,
        fields: Option<Vec<String>>,
    ) -> Result<Record, ApiError> {
        self.get_version(who, collection, id, fields, ItemVersion::Published)
            .await
    }

    /// One item in the given version (ADR-017): `Draft` is the item with its
    /// pending draft version applied.
    pub async fn get_version(
        &self,
        who: &Accountability,
        collection: &str,
        id: Uuid,
        fields: Option<Vec<String>>,
        version: ItemVersion,
    ) -> Result<Record, ApiError> {
        let filter = Filter::from_json(&json!({ "id": id.to_string() }))?;
        let out = self
            .read(
                who,
                collection,
                ReadParams {
                    fields,
                    filter: Some(filter),
                    limit: Some(1),
                    version,
                    ..Default::default()
                },
            )
            .await?;
        out.rows.into_iter().next().ok_or_else(not_found_item)
    }

    // ------------------------------------------------------------ writes

    pub async fn create(
        &self,
        who: &Accountability,
        collection: &str,
        items: Vec<Record>,
    ) -> Result<Vec<Record>, ApiError> {
        for item in &items {
            reject_reserved(item)?;
        }
        let op = Operation::Create(CreateOp {
            collection: collection.to_string(),
            items,
        });
        Ok(self
            .write(who, collection, Action::Create, op, None)
            .await?
            .0
            .rows)
    }

    /// Update items. On a collection with a content workflow, a published
    /// item is not changed: the update is saved as its pending draft version
    /// (ADR-017) and the returned row is that draft.
    pub async fn update(
        &self,
        who: &Accountability,
        collection: &str,
        target: Target,
        patch: Record,
    ) -> Result<Vec<Record>, ApiError> {
        Ok(self
            .update_with(who, collection, target, patch, None)
            .await?
            .rows)
    }

    /// [`update`](Self::update) that also checks, for one item,
    /// `expected_draft_version` against the item's pending version (`0`: no
    /// pending version) and reports the version a saved draft got.
    pub async fn update_with(
        &self,
        who: &Accountability,
        collection: &str,
        target: Target,
        patch: Record,
        expected_draft_version: Option<i64>,
    ) -> Result<Updated, ApiError> {
        reject_reserved(&patch)?;
        let op = Operation::Update(UpdateOp {
            collection: collection.to_string(),
            target,
            patch,
        });
        let (out, draft_version) = self
            .write(
                who,
                collection,
                Action::Update,
                op,
                expected_draft_version,
            )
            .await?;
        Ok(Updated {
            rows: out.rows,
            draft_version,
        })
    }

    pub async fn delete(
        &self,
        who: &Accountability,
        collection: &str,
        target: Target,
    ) -> Result<Vec<Record>, ApiError> {
        let op = Operation::Delete(DeleteOp {
            collection: collection.to_string(),
            target,
        });
        Ok(self
            .write(who, collection, Action::Delete, op, None)
            .await?
            .0
            .rows)
    }

    /// Run a write in one transaction together with its post-write checks.
    async fn write(
        &self,
        who: &Accountability,
        collection: &str,
        action: Action,
        op: Operation,
        expected_draft_version: Option<i64>,
    ) -> Result<(Output, Option<i64>), ApiError> {
        let cx = self.prepare(who, collection, action)?;
        if versions::is_versioned(&cx, collection)
            && matches!(action, Action::Update | Action::Delete)
        {
            let mut tx = cx.backend.begin().await?;
            let r = self
                .write_versioned(
                    &mut tx,
                    &cx,
                    who,
                    collection,
                    action,
                    op,
                    expected_draft_version,
                    None,
                )
                .await?;
            tx.commit().await.map_err(db_error)?;
            return Ok(r);
        }
        if expected_draft_version.is_some() {
            return Err(ApiError::invalid_operation(format!(
                "'{collection}' has no draft versions: expected_draft_version does not apply"
            )));
        }
        // Fields this write sets, for the activity log's delta.
        let mut touched: Vec<String> = match &op {
            Operation::Update(u) => u.patch.keys().cloned().collect(),
            _ => Vec::new(),
        };
        touched.extend(cx.scope.presets.keys().cloned());
        touched.sort();
        touched.dedup();
        let mut tx = cx.backend.begin().await?;
        let out = run_write(&mut tx, &cx, who, collection, action, op).await?;
        if out.rows.is_empty() {
            tx.commit().await.map_err(db_error)?;
            return Ok((out, None));
        }
        // Record the write in the activity log (ADR-009). The full rows are
        // read on the write's own transaction (they include what the caller
        // may not read).
        let ids = row_ids(&out.rows)?;
        let full = if action == Action::Delete {
            HashMap::new()
        } else {
            full_rows(
                &cx.backend,
                &mut tx,
                &cx.snapshot,
                &cx.vars,
                collection,
                &ids,
            )
            .await
            .map_err(|e| map_query(who, e))?
        };
        let w = ItemWrite {
            who,
            collection,
            action,
            ids: &ids,
            touched,
            full,
            change_set: None,
            actor: None,
            workflow: None,
            before: HashMap::new(),
            extra: HashMap::new(),
        };
        match &cx.backend {
            // Typed items live in the main database: the log is written in
            // the same transaction and commits or rolls back with the write.
            Backend::Typed(_) => {
                record_items(&self.audit, &mut tx, w).await?;
                // Dropping `tx` on any error above rolls everything back.
                tx.commit().await.map_err(db_error)?;
            }
            // Flex items live in another database. The log rows are written
            // (uncommitted) first, the flex write commits, then the log: a
            // failed or rolled-back write leaves no log; only a lost
            // connection between the two commits can lose a log entry.
            Backend::Flex(_) => {
                let mut log = self.audit.pool().begin().await.map_err(db_error)?;
                record_items(&self.audit, &mut log, w).await?;
                tx.commit().await.map_err(db_error)?;
                log.commit().await.map_err(db_error)?;
            }
        }
        Ok((out, None))
    }

    /// Run a write and its post-write checks on a transaction owned by the
    /// caller, compiled against `snapshot`. Nothing is committed here. Used by
    /// change sets, whose writes share one transaction (on the main pool) with
    /// schema changes, so `snapshot` may hold uncommitted collections and
    /// fields. Flex collections live in another database and cannot join that
    /// transaction, so they are refused here. The caller's system-column check
    /// ([`reject_reserved`]) is its own business. `change_set` is recorded
    /// with the write in the activity log.
    #[allow(clippy::too_many_arguments)]
    pub async fn write_in(
        &self,
        conn: &mut PgConnection,
        snapshot: Arc<SchemaSnapshot>,
        who: &Accountability,
        collection: &str,
        action: Action,
        op: Operation,
        change_set: Option<Uuid>,
    ) -> Result<Output, ApiError> {
        let cx = self.prepare_with(snapshot, who, collection, action)?;
        if matches!(cx.backend, Backend::Flex(_)) {
            return Err(ApiError::http(
                StatusCode::NOT_IMPLEMENTED,
                "not_supported",
                format!(
                    "'{collection}' is a flex collection; change sets cannot write flex collections yet"
                ),
            ));
        }
        // Updates of published items of a workflow collection become draft
        // versions here too (ADR-017).
        if versions::is_versioned(&cx, collection)
            && matches!(action, Action::Update | Action::Delete)
        {
            return Ok(self
                .write_versioned(conn, &cx, who, collection, action, op, None, change_set)
                .await?
                .0);
        }
        self.write_logged(conn, &cx, who, collection, action, op, change_set)
            .await
    }

    /// A write with its post-write checks and its activity entry and
    /// revision, on the caller's transaction (typed collections).
    #[allow(clippy::too_many_arguments)]
    async fn write_logged(
        &self,
        conn: &mut PgConnection,
        cx: &Ctx,
        who: &Accountability,
        collection: &str,
        action: Action,
        op: Operation,
        change_set: Option<Uuid>,
    ) -> Result<Output, ApiError> {
        let mut touched: Vec<String> = match &op {
            Operation::Update(u) => u.patch.keys().cloned().collect(),
            _ => Vec::new(),
        };
        touched.extend(cx.scope.presets.keys().cloned());
        touched.sort();
        touched.dedup();
        let out = run_write(&mut *conn, cx, who, collection, action, op).await?;
        if out.rows.is_empty() {
            return Ok(out);
        }
        // Record the write in the activity log (ADR-009) on the caller's
        // transaction, so it commits or rolls back with the change set.
        let ids = row_ids(&out.rows)?;
        let full = if action == Action::Delete {
            HashMap::new()
        } else {
            full_rows(
                &cx.backend,
                &mut *conn,
                &cx.snapshot,
                &cx.vars,
                collection,
                &ids,
            )
            .await
            .map_err(|e| map_query(who, e))?
        };
        let w = ItemWrite {
            who,
            collection,
            action,
            ids: &ids,
            touched,
            full,
            change_set,
            actor: None,
            workflow: None,
            before: HashMap::new(),
            extra: HashMap::new(),
        };
        record_items(&self.audit, &mut *conn, w).await?;
        Ok(out)
    }

    /// Whether `who` may perform `action` on `collection` writing `fields`:
    /// the same permission resolution and field allow-list as a write, without
    /// running anything. `Err` carries a reason for a person to read.
    pub fn check_fields(
        &self,
        who: &Accountability,
        collection: &str,
        action: Action,
        fields: &[String],
    ) -> Result<(), String> {
        let policy = self.auth.policy().snapshot();
        let perm = policy
            .resolve(who, collection, action)
            .ok_or_else(|| format!("no permission to {action} items of '{collection}'"))?;
        for f in fields {
            if RESERVED_FIELDS.contains(&f.as_str()) {
                return Err(format!(
                    "field '{f}' is managed by the server and cannot be set"
                ));
            }
            if !perm.allows_field(f) {
                return Err(format!(
                    "no permission to write field '{f}' of '{collection}' ({action})"
                ));
            }
        }
        Ok(())
    }

    // ------------------------------------------------------ permissions

    /// Resolve the permission and build the scope. One policy snapshot per
    /// request, so all checks of the request agree.
    fn prepare(
        &self,
        who: &Accountability,
        collection: &str,
        action: Action,
    ) -> Result<Ctx, ApiError> {
        self.prepare_with(self.schema.snapshot(), who, collection, action)
    }

    /// [`prepare`](Self::prepare) against a given snapshot.
    fn prepare_with(
        &self,
        snapshot: Arc<SchemaSnapshot>,
        who: &Accountability,
        collection: &str,
        action: Action,
    ) -> Result<Ctx, ApiError> {
        let policy = self.auth.policy().snapshot();
        let perm = policy.resolve(who, collection, action).ok_or_else(|| {
            if who.is_anonymous() {
                ApiError::Unauthenticated
            } else {
                ApiError::forbidden(format!(
                    "you do not have permission to {action} items of '{collection}'"
                ))
            }
        })?;
        let scope = build_scope(&policy, who, collection, action, &perm)?;
        let vars = if who.is_anonymous() {
            VarContext::anonymous()
        } else {
            VarContext::for_user(who.user_id, who.role_id)
        };
        let backend = self.backend(&snapshot, collection)?;
        Ok(Ctx {
            snapshot,
            backend,
            perm,
            scope,
            vars,
        })
    }
}

impl Enforcer {
    /// The backend of `collection`. An unknown collection is served by the
    /// typed backend, which answers `404 unknown_collection` as it always did.
    fn backend(&self, snapshot: &SchemaSnapshot, collection: &str) -> Result<Backend, ApiError> {
        match snapshot.collection(collection).map(|c| c.mode) {
            Some(CollectionMode::Flex) => match &self.flex {
                Some(f) if !f.is_available() => Err(ApiError::http(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "flex_unavailable",
                    format!(
                        "'{collection}' is a flex collection and the flex database is unreachable right now, retry shortly"
                    ),
                )),
                Some(f) => Ok(Backend::Flex(f.clone())),
                None => Err(ApiError::http(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "flex_unavailable",
                    format!(
                        "'{collection}' is a flex collection but this server has no flex database (OCHNA_FLEX_DATABASE_URL)"
                    ),
                )),
            },
            _ => Ok(Backend::Typed(self.schema.pool().clone())),
        }
    }
}

/// The write itself and its post-write checks, on the caller's transaction.
async fn run_write(
    conn: &mut PgConnection,
    cx: &Ctx,
    who: &Accountability,
    collection: &str,
    action: Action,
    op: Operation,
) -> Result<Output, ApiError> {
    let mut op = op;
    reject_managed(&cx.snapshot, &op)?;
    default_status(&cx.snapshot, &mut op);
    let out = cx
        .backend
        .run_in(
            &mut *conn,
            &cx.snapshot,
            op,
            cx.scope.clone(),
            cx.vars.clone(),
        )
        .await
        .map_err(|e| map_query(who, e))?;
    if matches!(action, Action::Create | Action::Update) && !out.rows.is_empty() {
        let ids = row_ids(&out.rows)?;
        check_written(conn, cx, collection, &ids)
            .await
            .map_err(|e| match e {
                CheckError::Query(q) => map_query(who, q),
                CheckError::Api(a) => a,
            })?;
    }
    Ok(out)
}

fn build_scope(
    policy: &PolicySnapshot,
    who: &Accountability,
    collection: &str,
    action: Action,
    perm: &ResolvedPermission,
) -> Result<Scope, ApiError> {
    // What comes back from a write is limited by the *read* permission; a role
    // that cannot read gets only the system columns.
    let readable_fields = if action == Action::Read {
        perm.fields.clone()
    } else {
        match policy.resolve(who, collection, Action::Read) {
            Some(r) => r.fields,
            None => Some(Vec::new()),
        }
    };
    let writes = matches!(action, Action::Create | Action::Update);
    let filter = match perm.filter.as_ref() {
        Some(v) => Some(
            Filter::from_json(v)
                .map_err(|e| ApiError::internal(format!("stored permission filter: {e}")))?,
        ),
        None => None,
    };
    Ok(Scope {
        filter,
        readable_fields,
        writable_fields: if writes { perm.fields.clone() } else { None },
        presets: if writes {
            perm.presets.as_object().cloned().unwrap_or_default()
        } else {
            Record::new()
        },
    })
}

enum CheckError {
    Query(QueryError),
    Api(ApiError),
}

impl From<QueryError> for CheckError {
    fn from(e: QueryError) -> Self {
        CheckError::Query(e)
    }
}

/// The post-write checks: the rows just written (visible to this transaction
/// only) must satisfy the permission's row filter and its `validation`.
async fn check_written(
    conn: &mut PgConnection,
    cx: &Ctx,
    collection: &str,
    ids: &[Uuid],
) -> Result<(), CheckError> {
    let scope_filter = cx.scope.filter.as_ref().filter(|f| !f.is_empty());
    let validation = match cx.perm.validation.as_ref() {
        Some(v) => Some(Filter::from_json(v).map_err(|e| {
            CheckError::Api(ApiError::internal(format!(
                "stored permission validation: {e}"
            )))
        })?),
        None => None,
    }
    .filter(|f| !f.is_empty());
    if scope_filter.is_none() && validation.is_none() {
        return Ok(());
    }
    for chunk in ids.chunks(ochna_query::MAX_BATCH) {
        let id_filter = Filter::from_json(&json!({ "id": { "_in": chunk } }))?;
        if let Some(sf) = scope_filter {
            let n = count(conn, cx, collection, id_filter.clone(), Some(sf.clone())).await?;
            if n != chunk.len() as u64 {
                return Err(CheckError::Api(ApiError::forbidden(
                    "the written data falls outside the rows your permission covers",
                )));
            }
        }
        if let Some(v) = &validation {
            let both = Filter::And(vec![id_filter.clone(), v.clone()]);
            let n = count(conn, cx, collection, both, None).await?;
            if n != chunk.len() as u64 {
                let bad = chunk.len() as u64 - n;
                return Err(CheckError::Api(
                    ApiError::http(
                        StatusCode::BAD_REQUEST,
                        "validation_failed",
                        "the data does not satisfy the validation rule of your permission",
                    )
                    .with_details(json!({ "rows": bad })),
                ));
            }
        }
    }
    Ok(())
}

/// Number of rows among `filter` that also satisfy `scope_filter`.
async fn count(
    conn: &mut PgConnection,
    cx: &Ctx,
    collection: &str,
    filter: Filter,
    scope_filter: Option<Filter>,
) -> Result<u64, QueryError> {
    let mut op = ReadOp::new(collection);
    op.filter = Some(filter);
    op.limit = 0;
    op.total_count = true;
    let scope = Scope {
        filter: scope_filter,
        ..Scope::default()
    };
    let out = cx
        .backend
        .run_in(
            conn,
            &cx.snapshot,
            Operation::Read(op),
            scope,
            cx.vars.clone(),
        )
        .await?;
    Ok(out.total_count.unwrap_or(0))
}

fn row_ids(rows: &[Record]) -> Result<Vec<Uuid>, ApiError> {
    rows.iter()
        .map(|r| {
            r.get("id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or_else(|| ApiError::internal("written row without id"))
        })
        .collect()
}

/// `id`, `created_at` and `updated_at` are the server's.
pub fn reject_reserved(item: &Record) -> Result<(), ApiError> {
    for f in RESERVED_FIELDS {
        if item.contains_key(f) {
            return Err(ApiError::invalid_value(
                f,
                format!("field '{f}' is managed by the server and cannot be set"),
            ));
        }
    }
    Ok(())
}

/// The managed workflow fields (`status`, `published_at`, `publish_at`,
/// `unpublish_at`) change only through publish / unpublish / schedule, which
/// need the `publish` permission; `create` and `update` refuse them.
fn reject_managed(snapshot: &SchemaSnapshot, op: &Operation) -> Result<(), ApiError> {
    let Some(def) = snapshot
        .collection(op.collection())
        .filter(|c| c.has_workflow())
    else {
        return Ok(());
    };
    let records: Vec<&Record> = match op {
        Operation::Create(c) => c.items.iter().collect(),
        Operation::Update(u) => vec![&u.patch],
        _ => return Ok(()),
    };
    for r in records {
        if let Some(f) = ochna_schema::workflow::FIELDS
            .into_iter()
            .find(|f| r.contains_key(*f))
        {
            return Err(ApiError::invalid_value(
                f,
                format!(
                    "field '{f}' is managed by the content workflow of '{}': use publish, unpublish or schedule",
                    def.name
                ),
            ));
        }
    }
    Ok(())
}

/// New items of a workflow collection are drafts. Written explicitly rather
/// than left to a column default: a flex collection that got its workflow
/// later reads items without a stored status as published (the status
/// attribute's default is `published` there, see `flex.rs`).
fn default_status(snapshot: &SchemaSnapshot, op: &mut Operation) {
    if !snapshot
        .collection(op.collection())
        .is_some_and(|c| c.has_workflow())
    {
        return;
    }
    if let Operation::Create(c) = op {
        for item in &mut c.items {
            item.insert(
                ochna_schema::workflow::STATUS.into(),
                Value::String(ochna_schema::workflow::DRAFT.into()),
            );
        }
    }
}

fn map_query(who: &Accountability, e: QueryError) -> ApiError {
    match e {
        // A permission that needs `$CURRENT_USER` cannot apply to nobody.
        QueryError::UnresolvedVariable(_) if who.is_anonymous() => ApiError::Unauthenticated,
        other => ApiError::Query(other),
    }
}

fn db_error(e: sqlx::Error) -> ApiError {
    ApiError::Query(QueryError::from(e))
}

pub fn not_found_item() -> ApiError {
    ApiError::http(StatusCode::NOT_FOUND, "not_found", "item not found")
}

/// Every column of the rows `ids`, keyed by id, read without any scope on the
/// write's own connection (for the revision snapshot).
async fn full_rows(
    backend: &Backend,
    conn: &mut PgConnection,
    snapshot: &SchemaSnapshot,
    vars: &VarContext,
    collection: &str,
    ids: &[Uuid],
) -> Result<HashMap<String, Record>, QueryError> {
    let mut out = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(ochna_query::MAX_BATCH) {
        let mut op = ReadOp::new(collection);
        op.filter = Some(Filter::from_json(&json!({ "id": { "_in": chunk } }))?);
        op.limit = chunk.len() as u32;
        let rows = backend
            .run_in(
                conn,
                snapshot,
                Operation::Read(op),
                Scope::unrestricted(),
                vars.clone(),
            )
            .await?
            .rows;
        for row in rows {
            if let Some(id) = row.get("id").and_then(Value::as_str) {
                out.insert(id.to_string(), row);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(v: Value) -> Record {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn system_columns_cannot_be_set() {
        assert!(reject_reserved(&record(json!({"title": "x"}))).is_ok());
        for f in RESERVED_FIELDS {
            let err = reject_reserved(&record(json!({ f: 1 }))).unwrap_err();
            assert!(
                matches!(&err, ApiError::Http { code: "invalid_value", details: Some(d), .. } if d["field"] == f),
                "{f}: {err:?}"
            );
        }
    }

    #[test]
    fn row_ids_requires_ids() {
        let id = Uuid::new_v4();
        let rows = vec![record(json!({"id": id.to_string(), "title": "x"}))];
        assert_eq!(row_ids(&rows).unwrap(), vec![id]);
        assert!(row_ids(&[record(json!({"title": "x"}))]).is_err());
        assert!(row_ids(&[record(json!({"id": "nope"}))]).is_err());
    }

    #[test]
    fn scope_is_built_from_the_permission() {
        let policy = PolicySnapshot::new([]);
        let who = Accountability::anonymous();
        let perm = ResolvedPermission {
            fields: Some(vec!["title".into()]),
            filter: Some(json!({"owner": "$CURRENT_USER"})),
            validation: None,
            presets: json!({"owner": "$CURRENT_USER"}),
        };
        // read: fields apply to reading, presets are not used
        let s = build_scope(&policy, &who, "article", Action::Read, &perm).unwrap();
        assert_eq!(s.readable_fields, Some(vec!["title".into()]));
        assert!(s.writable_fields.is_none() && s.presets.is_empty() && s.filter.is_some());
        // create: fields apply to writing; with no read permission nothing is readable
        let s = build_scope(&policy, &who, "article", Action::Create, &perm).unwrap();
        assert_eq!(s.writable_fields, Some(vec!["title".into()]));
        assert_eq!(s.readable_fields, Some(vec![]));
        assert_eq!(s.presets.len(), 1);
        // delete: neither writable fields nor presets
        let s = build_scope(&policy, &who, "article", Action::Delete, &perm).unwrap();
        assert!(s.writable_fields.is_none() && s.presets.is_empty());
        // a stored filter that does not parse is a server problem, not a client one
        let broken = ResolvedPermission {
            filter: Some(json!({"a": {"_wat": 1}})),
            ..perm
        };
        assert!(matches!(
            build_scope(&policy, &who, "article", Action::Read, &broken),
            Err(ApiError::Http {
                code: "internal_error",
                ..
            })
        ));
    }

    #[test]
    fn unresolved_variable_for_anonymous_means_login() {
        let anon = Accountability::anonymous();
        let e = map_query(
            &anon,
            QueryError::UnresolvedVariable("$CURRENT_USER".into()),
        );
        assert!(matches!(e, ApiError::Unauthenticated));
        let mut user = Accountability::anonymous();
        user.user_id = Uuid::new_v4();
        let e = map_query(
            &user,
            QueryError::UnresolvedVariable("$CURRENT_ROLE".into()),
        );
        assert!(matches!(
            e,
            ApiError::Query(QueryError::UnresolvedVariable(_))
        ));
    }
}
