//! The content workflow at the enforcement point (ADR-013): who sees
//! unpublished items, and publish / unpublish / schedule with the `publish`
//! permission, plus the scheduler's claim-and-apply step.
//!
//! Everything here is a method of [`Enforcer`] (a child module of
//! `enforce.rs`, so it shares its private helpers): REST, GraphQL, SOAP, MCP
//! and change sets reach it through the same functions, and every state change
//! is an ordinary `UpdateOp` through `ochna-query` inside one transaction
//! together with its activity and revision rows.

use chrono::{DateTime, SecondsFormat, Utc};
use ochna_schema::workflow::{
    ARCHIVED, DRAFT, PUBLISH_AT, PUBLISHED, PUBLISHED_AT, STATUS, UNPUBLISH_AT,
};

use super::{
    versions::{Step, Transition, is_versioned, transition},
    *,
};

/// The activity action recorded for a step.
fn activity_of(op: &WorkflowOp) -> &'static str {
    match op {
        WorkflowOp::Publish { .. } => ochna_audit::actions::ITEM_PUBLISH,
        WorkflowOp::Unpublish { .. } => ochna_audit::actions::ITEM_UNPUBLISH,
        WorkflowOp::Schedule { .. } => ochna_audit::actions::ITEM_SCHEDULE,
    }
}

/// What one scheduler pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScheduleRun {
    pub published: u64,
    pub unpublished: u64,
}

impl ScheduleRun {
    pub fn total(self) -> u64 {
        self.published + self.unpublished
    }
}

/// Most items one scheduler transaction claims.
pub const MAX_SCHEDULE_BATCH: u32 = 1000;

pub(super) fn not_enabled(collection: &str) -> ApiError {
    ApiError::http(
        StatusCode::UNPROCESSABLE_ENTITY,
        "workflow_not_enabled",
        format!(
            "'{collection}' has no content workflow: turn it on with \"workflow\": \"draft_publish\" on the collection"
        ),
    )
}

impl Enforcer {
    // --------------------------------------------------------- visibility

    /// The extra filter a read of `collection` gets, or `None` for no
    /// restriction.
    ///
    /// Published items (and legacy rows without a status) are visible to
    /// everyone who may read the collection. Draft and archived items are
    /// visible to administrators and to whoever holds `create`, `update` or
    /// `publish` on the collection, within the row filter of those
    /// permissions: a role with an unrestricted editing permission sees every
    /// draft, one limited to its own items sees its own drafts. Everybody
    /// else (the Public role, read-only roles) sees published items only.
    pub(super) fn visibility(
        &self,
        who: &Accountability,
        snapshot: &SchemaSnapshot,
        collection: &str,
    ) -> Result<Option<Filter>, ApiError> {
        let Some(def) = snapshot.collection(collection).filter(|c| c.has_workflow()) else {
            return Ok(None);
        };
        if who.is_effective_admin() {
            return Ok(None);
        }
        let stored = |v: &Value| {
            Filter::from_json(v)
                .map_err(|e| ApiError::internal(format!("stored permission filter: {e}")))
        };
        let policy = self.auth.policy().snapshot();
        let mut branches = vec![
            Filter::from_json(&json!({ (STATUS): PUBLISHED }))?,
            // Only flex rows can lack a status (written before the workflow
            // was turned on): they have always been visible.
            Filter::from_json(&json!({ (STATUS): { "_null": true } }))?,
        ];
        for action in [Action::Create, Action::Update, Action::Publish] {
            if let Some(p) = policy.resolve(who, &def.name, action) {
                match p.filter {
                    None => return Ok(None),
                    Some(f) => branches.push(stored(&f)?),
                }
            }
        }
        let filter = Filter::Or(branches);
        Ok(if filter.is_empty() {
            None
        } else {
            Some(filter)
        })
    }

    // ------------------------------------------------- publish / unpublish

    /// Resolve the `publish` permission and check what only the workflow
    /// knows: that the collection has one, and that an agent's autonomy level
    /// reaches `publish`.
    fn prepare_workflow(
        &self,
        snapshot: Arc<SchemaSnapshot>,
        who: &Accountability,
        collection: &str,
        op: &WorkflowOp,
        direct: bool,
    ) -> Result<Ctx, ApiError> {
        let cx = self.prepare_with(snapshot, who, collection, Action::Publish)?;
        let def = cx
            .snapshot
            .collection(collection)
            .ok_or_else(|| ApiError::Query(QueryError::UnknownCollection(collection.into())))?;
        if !def.has_workflow() {
            return Err(not_enabled(collection));
        }
        // A direct call is limited by the agent's autonomy level. A change
        // set is not: its own decision (level, or a person's approval) has
        // already answered whether this publish may happen.
        if direct
            && let Some(level) = who.autonomy
            && !level.allows(ochna_auth::AutonomyLevel::Publish)
        {
            return Err(ApiError::http(
                StatusCode::FORBIDDEN,
                "autonomy_too_low",
                format!(
                    "this agent's autonomy level is '{level}': publishing needs level 'publish'; propose a change set with a publish operation instead"
                ),
            ));
        }
        if matches!(op, WorkflowOp::Schedule { .. }) && matches!(cx.backend, Backend::Flex(_)) {
            return Err(ApiError::http(
                StatusCode::NOT_IMPLEMENTED,
                "not_supported",
                format!(
                    "'{collection}' is a flex collection: scheduled publishing is not supported there yet"
                ),
            ));
        }
        Ok(cx)
    }

    /// For flex collections (which have no draft versions): rows the step
    /// would not change stay untouched, and so are not logged.
    fn with_precondition(cx: &mut Ctx, op: &WorkflowOp) -> Result<(), ApiError> {
        let precondition = match op {
            WorkflowOp::Publish { .. } => Some(json!({ (STATUS): { "_neq": PUBLISHED } })),
            WorkflowOp::Unpublish { .. } => Some(json!({ (STATUS): PUBLISHED })),
            WorkflowOp::Schedule { .. } => None,
        };
        if let Some(p) = precondition {
            let p = Filter::from_json(&p)?;
            cx.scope.filter = Some(match cx.scope.filter.take() {
                Some(f) => Filter::And(vec![f, p]),
                None => p,
            });
        }
        if matches!(op, WorkflowOp::Publish { .. }) {
            cx.scope.presets.insert(PUBLISHED_AT.into(), json!("$NOW"));
        }
        Ok(())
    }

    /// Publish, unpublish or schedule the items `target` selects, as `who`.
    /// Returns the items that changed (as `who` may read them). Targeting one
    /// item that is already in the requested state returns it unchanged.
    pub async fn workflow(
        &self,
        who: &Accountability,
        collection: &str,
        target: Target,
        op: WorkflowOp,
    ) -> Result<Vec<Record>, ApiError> {
        let mut cx = self.prepare_workflow(self.schema.snapshot(), who, collection, &op, true)?;
        let mut tx = cx.backend.begin().await?;
        // Typed collections: publishing applies a pending draft version,
        // unpublishing folds it in (ADR-017).
        if !matches!(op, WorkflowOp::Schedule { .. }) && is_versioned(&cx, collection) {
            let mut rows = self
                .workflow_versioned(&mut tx, &cx, who, collection, &target, &op, None)
                .await?;
            if rows.is_empty()
                && let Target::Id(id) = target
            {
                // Idempotence: nothing changed, show the item.
                rows = current_row(&mut tx, &cx, collection, id).await?;
            }
            tx.commit().await.map_err(db_error)?;
            return Ok(rows);
        }
        Self::with_precondition(&mut cx, &op)?;
        let applied = apply(&mut tx, &cx, who, collection, target.clone(), &op).await?;
        let mut rows = applied.rows.clone();
        if let Some(w) = applied.write(who, collection, None, None, &op) {
            match &cx.backend {
                Backend::Typed(_) => {
                    record_items(&self.audit, &mut tx, w).await?;
                    tx.commit().await.map_err(db_error)?;
                }
                Backend::Flex(_) => {
                    let mut log = self.audit.pool().begin().await.map_err(db_error)?;
                    record_items(&self.audit, &mut log, w).await?;
                    tx.commit().await.map_err(db_error)?;
                    log.commit().await.map_err(db_error)?;
                }
            }
        } else {
            // Nothing changed. For one item that is idempotence, not an
            // error: return it if the caller may see it.
            if let Target::Id(id) = target {
                rows = current_row(&mut tx, &cx, collection, id).await?;
            }
            tx.commit().await.map_err(db_error)?;
        }
        Ok(rows)
    }

    /// [`workflow`](Self::workflow) on a transaction owned by the caller
    /// (change sets), compiled against `snapshot`. Returns only the items
    /// that really changed.
    #[allow(clippy::too_many_arguments)]
    pub async fn workflow_in(
        &self,
        conn: &mut PgConnection,
        snapshot: Arc<SchemaSnapshot>,
        who: &Accountability,
        collection: &str,
        target: Target,
        op: WorkflowOp,
        change_set: Option<Uuid>,
    ) -> Result<Vec<Record>, ApiError> {
        let mut cx = self.prepare_workflow(snapshot, who, collection, &op, false)?;
        if matches!(cx.backend, Backend::Flex(_)) {
            return Err(ApiError::http(
                StatusCode::NOT_IMPLEMENTED,
                "not_supported",
                format!(
                    "'{collection}' is a flex collection; change sets cannot write flex collections yet"
                ),
            ));
        }
        if !matches!(op, WorkflowOp::Schedule { .. }) {
            return self
                .workflow_versioned(conn, &cx, who, collection, &target, &op, change_set)
                .await;
        }
        Self::with_precondition(&mut cx, &op)?;
        let applied = apply(&mut *conn, &cx, who, collection, target, &op).await?;
        if let Some(w) = applied.write(who, collection, change_set, None, &op) {
            record_items(&self.audit, &mut *conn, w).await?;
        }
        Ok(applied.rows)
    }

    // ---------------------------------------------------------- scheduler

    /// One scheduler pass: publish the drafts whose `publish_at` is due and
    /// unpublish the published items whose `unpublish_at` is due, as of
    /// `as_of` (the real clock in the server; tests pass their own).
    ///
    /// Safe to run on every node at once without a leader: due items are
    /// claimed with `SELECT ... FOR UPDATE SKIP LOCKED` in the transaction
    /// that changes them, so a node that finds an item locked by another one
    /// skips it, and an item that was already handled no longer matches. Each
    /// item is therefore published exactly once, and its activity entry and
    /// revision (actor `system`) commit with the change. Flex collections are
    /// not scheduled. At most `batch` items are claimed per transaction.
    pub async fn run_scheduled(
        &self,
        as_of: DateTime<Utc>,
        batch: u32,
    ) -> Result<ScheduleRun, ApiError> {
        let batch = batch.clamp(1, MAX_SCHEDULE_BATCH);
        let snapshot = self.schema.snapshot();
        let mut run = ScheduleRun::default();
        for def in snapshot
            .collections
            .values()
            .filter(|c| c.has_workflow() && !c.is_flex())
        {
            for publish in [true, false] {
                loop {
                    let n = self
                        .claim_and_apply(&snapshot, &def.name, publish, as_of, batch)
                        .await?;
                    if publish {
                        run.published += n;
                    } else {
                        run.unpublished += n;
                    }
                    if n < u64::from(batch) {
                        break;
                    }
                }
            }
        }
        Ok(run)
    }

    async fn claim_and_apply(
        &self,
        snapshot: &Arc<SchemaSnapshot>,
        collection: &str,
        publish: bool,
        as_of: DateTime<Utc>,
        batch: u32,
    ) -> Result<u64, ApiError> {
        let def = snapshot
            .collection(collection)
            .ok_or_else(|| ApiError::internal("scheduled collection vanished"))?;
        let quote = ochna_schema::ident::quote_ident;
        // Identifiers come from the validated registry, values are bound.
        // Publishing claims drafts that are due and published items whose
        // pending draft version is due (ADR-017); unpublishing claims
        // published items.
        let sql = if publish {
            format!(
                "SELECT t.\"id\" FROM {t} t WHERE t.{d} <= $2::timestamptz AND \
                 (t.{s} = $1 OR (t.{s} = '{published}' AND EXISTS ( \
                    SELECT 1 FROM ochna_item_drafts v \
                    WHERE v.collection = $4 AND v.item_key = t.\"id\"))) \
                 ORDER BY t.{d}, t.\"id\" LIMIT $3 FOR UPDATE OF t SKIP LOCKED",
                t = quote(&def.table_name()),
                s = quote(STATUS),
                d = quote(PUBLISH_AT),
                published = PUBLISHED,
            )
        } else {
            format!(
                "SELECT t.\"id\" FROM {t} t WHERE t.{s} = $1 AND t.{d} <= $2::timestamptz AND $4::text IS NOT NULL \
                 ORDER BY t.{d}, t.\"id\" LIMIT $3 FOR UPDATE OF t SKIP LOCKED",
                t = quote(&def.table_name()),
                s = quote(STATUS),
                d = quote(UNPUBLISH_AT),
            )
        };
        let status = if publish { DRAFT } else { PUBLISHED };
        let mut tx = self.schema.pool().begin().await.map_err(db_error)?;
        let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(status)
            .bind(as_of.to_rfc3339_opts(SecondsFormat::Micros, true))
            .bind(i64::from(batch))
            .bind(collection)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_error)?;
        if ids.is_empty() {
            return Ok(0);
        }
        let mut vars = VarContext::anonymous();
        vars.now = as_of;
        let who = Accountability::anonymous();
        let backend = Backend::Typed(self.schema.pool().clone());
        let t = Transition {
            snapshot,
            backend: &backend,
            audit: &self.audit,
            scope: Scope::unrestricted(),
            vars,
            who: &who,
            actor: Some(Actor::system()),
            change_set: None,
        };
        let step = if publish {
            Step::Publish
        } else {
            Step::Unpublish { archive: false }
        };
        let rows = transition(&mut tx, &t, collection, &ids, step, None).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(rows.len() as u64)
    }
}

/// A workflow write that changed something, with what the log needs.
struct Applied {
    rows: Vec<Record>,
    ids: Vec<Uuid>,
    touched: Vec<String>,
    full: HashMap<String, Record>,
}

impl Applied {
    /// The log entry for the step; `None` when nothing changed.
    fn write<'a>(
        &'a self,
        who: &'a Accountability,
        collection: &'a str,
        change_set: Option<Uuid>,
        actor: Option<Actor>,
        op: &WorkflowOp,
    ) -> Option<ItemWrite<'a>> {
        if self.ids.is_empty() {
            return None;
        }
        Some(ItemWrite {
            who,
            collection,
            action: Action::Update,
            ids: &self.ids,
            touched: self.touched.clone(),
            full: self.full.clone(),
            change_set,
            actor,
            workflow: Some(activity_of(op)),
            before: HashMap::new(),
            extra: HashMap::new(),
        })
    }
}

/// Run `op` on `target` on the caller's transaction: the `UpdateOp` itself
/// and, for a schedule, the checks that need the written row.
async fn apply(
    conn: &mut PgConnection,
    cx: &Ctx,
    who: &Accountability,
    collection: &str,
    target: Target,
    op: &WorkflowOp,
) -> Result<Applied, ApiError> {
    let patch = patch_of(op)?;
    let mut touched: Vec<String> = patch.keys().cloned().collect();
    touched.extend(cx.scope.presets.keys().cloned());
    touched.sort();
    touched.dedup();
    let out = cx
        .backend
        .run_in(
            &mut *conn,
            &cx.snapshot,
            Operation::Update(UpdateOp {
                collection: collection.to_string(),
                target,
                patch,
            }),
            cx.scope.clone(),
            cx.vars.clone(),
        )
        .await
        .map_err(|e| map_query(who, e))?;
    if out.rows.is_empty() {
        return Ok(Applied {
            rows: out.rows,
            ids: Vec::new(),
            touched,
            full: HashMap::new(),
        });
    }
    let ids = row_ids(&out.rows)?;
    let full = full_rows(
        &cx.backend,
        &mut *conn,
        &cx.snapshot,
        &cx.vars,
        collection,
        &ids,
    )
    .await
    .map_err(|e| map_query(who, e))?;
    if matches!(op, WorkflowOp::Schedule { .. }) {
        // Only typed collections are scheduled (checked by the caller).
        let drafts = ochna_audit::versions::get_drafts(conn, collection, &ids)
            .await
            .map_err(crate::audit::audit_error)?;
        for (key, row) in &full {
            let has_draft = Uuid::parse_str(key)
                .ok()
                .is_some_and(|id| drafts.contains_key(&id));
            check_schedule(row, has_draft)?;
        }
    }
    Ok(Applied {
        rows: out.rows,
        ids,
        touched,
        full,
    })
}

/// The patch of a step (validated: schedule times are RFC 3339 and future).
fn patch_of(op: &WorkflowOp) -> Result<Record, ApiError> {
    let mut patch = Record::new();
    match op {
        WorkflowOp::Publish { .. } => {
            patch.insert(STATUS.into(), json!(PUBLISHED));
            // A pending schedule is consumed by publishing now.
            patch.insert(PUBLISH_AT.into(), Value::Null);
        }
        WorkflowOp::Unpublish { archive } => {
            patch.insert(
                STATUS.into(),
                json!(if *archive { ARCHIVED } else { DRAFT }),
            );
            patch.insert(UNPUBLISH_AT.into(), Value::Null);
        }
        WorkflowOp::Schedule {
            publish_at,
            unpublish_at,
        } => {
            if publish_at.is_none() && unpublish_at.is_none() {
                return Err(ApiError::invalid_operation(
                    "nothing to schedule: give publish_at and/or unpublish_at (null clears one)",
                ));
            }
            for (field, v) in [(PUBLISH_AT, publish_at), (UNPUBLISH_AT, unpublish_at)] {
                match v {
                    None => {}
                    Some(None) => {
                        patch.insert(field.into(), Value::Null);
                    }
                    Some(Some(t)) => {
                        let at = parse_future(field, t)?;
                        patch.insert(
                            field.into(),
                            json!(at.to_rfc3339_opts(SecondsFormat::Micros, true)),
                        );
                    }
                }
            }
        }
    }
    Ok(patch)
}

fn parse_future(field: &str, raw: &str) -> Result<DateTime<Utc>, ApiError> {
    let at = DateTime::parse_from_rfc3339(raw)
        .map_err(|_| {
            ApiError::invalid_value(
                field,
                format!("{field} must be an RFC 3339 timestamp, for example 2027-01-31T09:00:00Z"),
            )
        })?
        .with_timezone(&Utc);
    if at <= Utc::now() {
        return Err(ApiError::invalid_value(
            field,
            format!("{field} must lie in the future"),
        ));
    }
    Ok(at)
}

/// What a schedule has to satisfy once the row is written: consistent with
/// the item's status and ordered.
fn check_schedule(row: &Record, has_draft: bool) -> Result<(), ApiError> {
    let status = row.get(STATUS).and_then(Value::as_str);
    let at = |f: &str| {
        row.get(f)
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
    };
    let (publish_at, unpublish_at) = (at(PUBLISH_AT), at(UNPUBLISH_AT));
    // A published item has something to publish only while it has a
    // pending draft version (ADR-017).
    if publish_at.is_some() && status == Some(PUBLISHED) && !has_draft {
        return Err(ApiError::http(
            StatusCode::CONFLICT,
            "invalid_state",
            "an item that is already published has nothing to publish: save a draft version of it first (update it), or schedule only its unpublish_at",
        ));
    }
    if let (Some(p), Some(u)) = (publish_at, unpublish_at)
        && u <= p
    {
        return Err(ApiError::invalid_value(
            UNPUBLISH_AT,
            "unpublish_at must be after publish_at",
        ));
    }
    Ok(())
}

/// The item as the caller may see it, for an idempotent no-op.
async fn current_row(
    conn: &mut PgConnection,
    cx: &Ctx,
    collection: &str,
    id: Uuid,
) -> Result<Vec<Record>, ApiError> {
    let mut op = ReadOp::new(collection);
    op.filter = Some(Filter::from_json(&json!({ "id": id.to_string() }))?);
    op.limit = 1;
    // The permission's own row filter, without the step's precondition.
    let mut scope = cx.scope.clone();
    scope.filter = cx.perm.filter.as_ref().map(Filter::from_json).transpose()?;
    let rows = cx
        .backend
        .run_in(
            conn,
            &cx.snapshot,
            Operation::Read(op),
            scope,
            cx.vars.clone(),
        )
        .await
        .map_err(ApiError::Query)?
        .rows;
    Ok(rows)
}
