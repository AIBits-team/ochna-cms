//! Content versions at the enforcement point (ADR-017).
//!
//! For a typed collection with the `draft_publish` workflow, an `update` of a
//! **published** item does not change the published row: it is validated
//! exactly like an update (permission, field allow-list, presets, types,
//! unique constraints, the post-write row filter and `validation`) and then
//! stored as a pending draft version in `ochna_item_drafts`
//! ([`ochna_audit::versions`]). Readers never see it. Publishing the item (a
//! person, a change set, or the scheduler at `publish_at`) applies the draft
//! to the published row in the transaction that logs it; discarding deletes
//! it; unpublishing folds it into the item (which goes back to draft).
//!
//! Every function here runs on the caller's connection, in the transaction
//! that first locks the item's published row (`SELECT ... FOR UPDATE`), which
//! serialises everybody who touches one item's draft: REST, GraphQL, SOAP,
//! MCP, change sets and the scheduler on any node.

use ochna_audit::versions::{self, DraftVersion};
use ochna_schema::{
    CollectionDef,
    workflow::{self as wf, DRAFT, PUBLISH_AT, PUBLISHED, PUBLISHED_AT, STATUS, UNPUBLISH_AT},
};
use serde_json::Map;

use super::*;
use crate::audit::audit_error;

/// Name of the savepoint a draft save is validated in (and rolled back to).
const DRY_RUN: &str = "ochna_draft_dry_run";

/// The result of an `update` that may have produced a draft version.
#[derive(Debug, Clone, Default)]
pub struct Updated {
    /// The items as the caller may read them: for items that were saved as a
    /// draft version, the draft (published item with the pending changes).
    pub rows: Vec<Record>,
    /// The version token of the draft saved by a single-item update; `None`
    /// when the item was written directly (not published, or no workflow).
    pub draft_version: Option<i64>,
}

/// A publish or an unpublish.
#[derive(Debug, Clone, Copy)]
pub(super) enum Step {
    Publish,
    Unpublish { archive: bool },
}

/// What a transition needs besides the connection.
pub(super) struct Transition<'a> {
    pub snapshot: &'a Arc<SchemaSnapshot>,
    pub backend: &'a Backend,
    pub audit: &'a AuditService,
    /// Row filter of the permission, and the projection of the returned rows.
    pub scope: Scope,
    pub vars: VarContext,
    pub who: &'a Accountability,
    /// Record as this actor instead of `who` (the scheduler is `system`).
    pub actor: Option<Actor>,
    pub change_set: Option<Uuid>,
}

pub(super) fn version_conflict(expected: i64, current: i64) -> ApiError {
    let what = if current == 0 {
        "there is no pending version now".to_string()
    } else {
        format!("the pending version is {current}")
    };
    ApiError::http(
        StatusCode::CONFLICT,
        "version_conflict",
        format!(
            "you expected pending version {expected} but {what}: it was saved, published or discarded by someone else; reload the item and try again"
        ),
    )
    .with_details(json!({ "expected": expected, "current": current }))
}

fn draft_invalid(collection: &str, id: Uuid, e: &QueryError) -> ApiError {
    ApiError::http(
        StatusCode::UNPROCESSABLE_ENTITY,
        "draft_invalid",
        format!(
            "the pending version of {collection}/{id} cannot be applied: {e}; save a corrected version, or discard it"
        ),
    )
    .with_details(json!({ "item": id, "cause": e.code() }))
}

fn target_filter(t: &Target) -> Result<Filter, ApiError> {
    Ok(match t {
        Target::Id(id) => Filter::from_json(&json!({ "id": id.to_string() }))?,
        Target::Ids(ids) => Filter::from_json(&json!({ "id": { "_in": ids } }))?,
        Target::Filter(f) => f.clone(),
    })
}

impl Enforcer {
    // ------------------------------------------------------- permissions

    /// The rows an editor may reach: the union of the row filters of the
    /// caller's `update` and `publish` permissions on `collection` (`None`: no
    /// restriction). Fails when the caller holds neither. Reading, discarding
    /// and describing a pending version need one of the two.
    pub(super) fn editor_filter(
        &self,
        who: &Accountability,
        collection: &str,
    ) -> Result<Option<Filter>, ApiError> {
        if who.is_effective_admin() {
            return Ok(None);
        }
        let policy = self.auth.policy().snapshot();
        let mut branches = Vec::new();
        for action in [Action::Update, Action::Publish] {
            if let Some(p) = policy.resolve(who, collection, action) {
                match p.filter {
                    None => return Ok(None),
                    Some(f) => branches.push(Filter::from_json(&f).map_err(|e| {
                        ApiError::internal(format!("stored permission filter: {e}"))
                    })?),
                }
            }
        }
        if branches.is_empty() {
            return Err(if who.is_anonymous() {
                ApiError::Unauthenticated
            } else {
                ApiError::forbidden(format!(
                    "pending versions of '{collection}' are visible to those who may update or publish its items"
                ))
            });
        }
        Ok(Some(Filter::Or(branches)))
    }

    /// Whether the caller may see and discard pending versions of
    /// `collection` at all (holds `update` or `publish` on it).
    pub fn authorize_editor(&self, who: &Accountability, collection: &str) -> Result<(), ApiError> {
        self.editor_filter(who, collection).map(|_| ())
    }

    /// Context for operations on pending versions: the caller's `update`
    /// permission (or `publish`) with the union row filter.
    fn editor_ctx(&self, who: &Accountability, collection: &str) -> Result<Ctx, ApiError> {
        let snapshot = self.schema.snapshot();
        let mut cx = match self.prepare_with(snapshot.clone(), who, collection, Action::Update) {
            Ok(c) => c,
            Err(first) => self
                .prepare_with(snapshot, who, collection, Action::Publish)
                .map_err(|_| first)?,
        };
        check_versioned(&cx, collection)?;
        cx.scope.filter = self.editor_filter(who, collection)?;
        Ok(cx)
    }

    // ------------------------------------------------------------- reads

    /// Make a read an editor's read of drafts: limited to the rows the
    /// caller may update or publish.
    pub(super) fn restrict_to_editors(
        &self,
        cx: &mut Ctx,
        who: &Accountability,
        collection: &str,
    ) -> Result<(), ApiError> {
        check_versioned(cx, collection)?;
        if let Some(f) = self.editor_filter(who, collection)? {
            cx.scope.filter = Some(match cx.scope.filter.take() {
                Some(s) => Filter::And(vec![s, f]),
                None => f,
            });
        }
        Ok(())
    }

    /// Put the pending versions over the published rows just read.
    pub(super) async fn overlay_drafts(
        &self,
        collection: &str,
        rows: &mut [Record],
    ) -> Result<(), ApiError> {
        let ids: Vec<Uuid> = rows
            .iter()
            .filter_map(|r| r.get("id").and_then(Value::as_str))
            .filter_map(|s| Uuid::parse_str(s).ok())
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let mut conn = self.schema.pool().acquire().await.map_err(db_error)?;
        let drafts = versions::get_drafts(&mut conn, collection, &ids)
            .await
            .map_err(audit_error)?;
        for r in rows {
            let draft = r
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
                .and_then(|id| drafts.get(&id));
            if let Some(d) = draft {
                versions::overlay(r, d);
            }
        }
        Ok(())
    }

    /// What is pending on one item: the version token, who saved it and when,
    /// and which fields it changes (those the caller may read). `404` when
    /// the item has no pending version, is not visible to the caller, or the
    /// caller may neither update nor publish it.
    pub async fn draft_info(
        &self,
        who: &Accountability,
        collection: &str,
        id: Uuid,
    ) -> Result<Record, ApiError> {
        // Same visibility as reading the draft.
        let row = self
            .get_version(who, collection, id, Some(vec![]), ItemVersion::Draft)
            .await?;
        let _ = row;
        let readable = self.readable_fields(who, collection)?;
        let mut conn = self.schema.pool().acquire().await.map_err(db_error)?;
        let draft = versions::get_drafts(&mut conn, collection, &[id])
            .await
            .map_err(audit_error)?
            .remove(&id)
            .ok_or_else(|| {
                ApiError::http(
                    StatusCode::NOT_FOUND,
                    "not_found",
                    "this item has no pending draft version",
                )
            })?;
        let mut changed: Vec<&String> = draft
            .patch
            .keys()
            .filter(|k| readable.as_ref().is_none_or(|r| r.contains(k)))
            .collect();
        changed.sort();
        let at = |t: chrono::DateTime<chrono::Utc>| {
            Value::String(t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
        };
        let mut out = Record::new();
        out.insert("id".into(), json!(id.to_string()));
        out.insert("version".into(), json!(draft.version));
        out.insert("created_at".into(), at(draft.created_at));
        out.insert("updated_at".into(), at(draft.updated_at));
        out.insert("created_by".into(), json!(draft.created_by.id.to_string()));
        out.insert("updated_by".into(), json!(draft.updated_by.id.to_string()));
        out.insert("changed_fields".into(), json!(changed));
        Ok(out)
    }

    // ------------------------------------------------------------ writes

    /// The write path of a typed collection with a workflow: updates of
    /// published items become draft versions, deletes also remove the
    /// pending version. Everything on the caller's transaction.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn write_versioned(
        &self,
        conn: &mut PgConnection,
        cx: &Ctx,
        who: &Accountability,
        collection: &str,
        action: Action,
        op: Operation,
        expected: Option<i64>,
        change_set: Option<Uuid>,
    ) -> Result<(Output, Option<i64>), ApiError> {
        match op {
            Operation::Update(u) => {
                if expected.is_some() && !matches!(u.target, Target::Id(_)) {
                    return Err(ApiError::invalid_operation(
                        "expected_draft_version applies to updating one item",
                    ));
                }
                reject_managed(&cx.snapshot, &Operation::Update(u.clone()))?;
                let ids = resolve_ids(conn, cx, collection, &u.target).await?;
                if ids.is_empty() {
                    return Ok((
                        Output {
                            rows: vec![],
                            total_count: None,
                        },
                        None,
                    ));
                }
                let def = def_of(cx, collection)?;
                let locked = lock_rows(conn, def, &ids).await?;
                let (published, others): (Vec<_>, Vec<_>) =
                    locked.into_iter().partition(|(_, s)| s == PUBLISHED);
                let published: Vec<Uuid> = published.into_iter().map(|(i, _)| i).collect();
                let others: Vec<Uuid> = others.into_iter().map(|(i, _)| i).collect();
                let mut rows = Vec::new();
                if !others.is_empty() {
                    let op = Operation::Update(UpdateOp {
                        collection: collection.to_string(),
                        target: Target::Ids(others),
                        patch: u.patch.clone(),
                    });
                    rows = self
                        .write_logged(&mut *conn, cx, who, collection, action, op, change_set)
                        .await?
                        .rows;
                }
                let mut draft_version = None;
                if !published.is_empty() {
                    let (drafted, version) = self
                        .save_drafts(
                            &mut *conn, cx, who, collection, &published, &u.patch, expected,
                            change_set,
                        )
                        .await?;
                    rows.extend(drafted);
                    draft_version = version;
                } else if let Some(n) = expected
                    && n != 0
                {
                    return Err(version_conflict(n, 0));
                }
                Ok((
                    Output {
                        rows,
                        total_count: None,
                    },
                    draft_version,
                ))
            }
            Operation::Delete(_) => {
                let out = self
                    .write_logged(&mut *conn, cx, who, collection, action, op, change_set)
                    .await?;
                let ids = row_ids(&out.rows)?;
                versions::delete_drafts(conn, collection, &ids)
                    .await
                    .map_err(audit_error)?;
                Ok((out, None))
            }
            other => Ok((
                self.write_logged(&mut *conn, cx, who, collection, action, other, change_set)
                    .await?,
                None,
            )),
        }
    }

    /// Save `patch` as the draft version of the published items `ids`.
    ///
    /// The patch is first run as a real update inside a savepoint, with the
    /// caller's permission, so it is rejected exactly as an update would be
    /// (field allow-list, types, constraints, row filter, `validation`); the
    /// values it produced are what is stored, then the savepoint is rolled
    /// back and the published rows stay as they were.
    #[allow(clippy::too_many_arguments)]
    async fn save_drafts(
        &self,
        conn: &mut PgConnection,
        cx: &Ctx,
        who: &Accountability,
        collection: &str,
        ids: &[Uuid],
        patch: &Record,
        expected: Option<i64>,
        change_set: Option<Uuid>,
    ) -> Result<(Vec<Record>, Option<i64>), ApiError> {
        let existing = versions::get_drafts(conn, collection, ids)
            .await
            .map_err(audit_error)?;
        if let Some(n) = expected {
            let current = ids
                .first()
                .and_then(|id| existing.get(id))
                .map_or(0, |d| d.version);
            if current != n {
                return Err(version_conflict(n, current));
            }
        }
        let pre = full_rows(&cx.backend, conn, &cx.snapshot, &cx.vars, collection, ids)
            .await
            .map_err(|e| map_query(who, e))?;

        sqlx::query(sqlx::AssertSqlSafe(format!("SAVEPOINT {DRY_RUN}")))
            .execute(&mut *conn)
            .await
            .map_err(db_error)?;
        let dry = async {
            let op = Operation::Update(UpdateOp {
                collection: collection.to_string(),
                target: Target::Ids(ids.to_vec()),
                patch: patch.clone(),
            });
            let out = run_write(&mut *conn, cx, who, collection, Action::Update, op).await?;
            let written = row_ids(&out.rows)?;
            let after = full_rows(
                &cx.backend,
                &mut *conn,
                &cx.snapshot,
                &cx.vars,
                collection,
                &written,
            )
            .await
            .map_err(|e| map_query(who, e))?;
            Ok::<_, ApiError>((out, after))
        }
        .await;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ROLLBACK TO SAVEPOINT {DRY_RUN}"
        )))
        .execute(&mut *conn)
        .await
        .map_err(db_error)?;
        sqlx::query(sqlx::AssertSqlSafe(format!("RELEASE SAVEPOINT {DRY_RUN}")))
            .execute(&mut *conn)
            .await
            .map_err(db_error)?;
        let (out, after) = dry?;

        let mut touched: Vec<String> = patch.keys().cloned().collect();
        touched.extend(cx.scope.presets.keys().cloned());
        touched.sort();
        touched.dedup();

        let by = Actor::from_accountability(who);
        let mut saved = Vec::new();
        let mut full = HashMap::new();
        let mut before = HashMap::new();
        let mut extra = HashMap::new();
        let mut rows = out.rows;
        let mut last_version = None;
        for row in &mut rows {
            let id = row_ids(std::slice::from_ref(row))?[0];
            let key = id.to_string();
            let (Some(live), Some(written)) = (pre.get(&key), after.get(&key)) else {
                continue;
            };
            // What this save changes, as the values the update produced.
            let mut merged: Map<String, Value> = existing
                .get(&id)
                .map(|d| d.patch.clone())
                .unwrap_or_default();
            for k in &touched {
                if let Some(v) = written.get(k) {
                    merged.insert(k.clone(), v.clone());
                }
            }
            let version = versions::save_draft(conn, collection, id, &merged, by)
                .await
                .map_err(audit_error)?;
            last_version = Some(version);
            // The item as it was (live, or with the earlier draft) and as it
            // is now, for the revision.
            let snapshot_of = |patch: &Map<String, Value>| {
                let mut r = live.clone();
                for (k, v) in patch {
                    if r.contains_key(k) {
                        r.insert(k.clone(), v.clone());
                    }
                }
                if let Some(u) = written.get("updated_at") {
                    r.insert("updated_at".into(), u.clone());
                }
                r
            };
            before.insert(
                key.clone(),
                snapshot_of(
                    &existing
                        .get(&id)
                        .map(|d| d.patch.clone())
                        .unwrap_or_default(),
                ),
            );
            full.insert(key.clone(), snapshot_of(&merged));
            extra.insert(key.clone(), json!({ "draft_version": version }));
            // The returned row: the update's result (published + this
            // patch) plus the fields of an earlier draft this save did not
            // touch.
            if let Some(d) = existing.get(&id) {
                for (k, v) in &d.patch {
                    if !touched.contains(k) && row.contains_key(k) {
                        row.insert(k.clone(), v.clone());
                    }
                }
            }
            if let Some(u) = written.get("updated_at")
                && row.contains_key("updated_at")
            {
                row.insert("updated_at".into(), u.clone());
            }
            saved.push(id);
        }
        record_items(
            &self.audit,
            conn,
            ItemWrite {
                who,
                collection,
                action: Action::Update,
                ids: &saved,
                touched,
                full,
                change_set,
                actor: None,
                workflow: Some(ochna_audit::actions::ITEM_DRAFT),
                before,
                extra,
            },
        )
        .await?;
        let single = if ids.len() == 1 { last_version } else { None };
        Ok((rows, single))
    }

    /// Discard the pending version of one item: the published item stays as
    /// it is. Needs `update` or `publish` on the item. Idempotent: an item
    /// without a pending version is returned as it is (unless
    /// `expected_draft_version` says otherwise). Returns the published item.
    pub async fn discard_draft(
        &self,
        who: &Accountability,
        collection: &str,
        id: Uuid,
        expected: Option<i64>,
    ) -> Result<Record, ApiError> {
        let cx = self.editor_ctx(who, collection)?;
        let def = def_of(&cx, collection)?;
        let mut tx = cx.backend.begin().await?;
        let ids = resolve_ids(&mut tx, &cx, collection, &Target::Id(id)).await?;
        if ids.is_empty() {
            return Err(not_found_item());
        }
        lock_rows(&mut tx, def, &ids).await?;
        let drafts = versions::get_drafts(&mut tx, collection, &ids)
            .await
            .map_err(audit_error)?;
        let current = drafts.get(&id).map_or(0, |d| d.version);
        if let Some(n) = expected
            && n != current
        {
            return Err(version_conflict(n, current));
        }
        if let Some(draft) = drafts.get(&id) {
            let pre = full_rows(
                &cx.backend,
                &mut tx,
                &cx.snapshot,
                &cx.vars,
                collection,
                &ids,
            )
            .await
            .map_err(|e| map_query(who, e))?;
            let key = id.to_string();
            let live = pre
                .get(&key)
                .cloned()
                .ok_or_else(|| ApiError::internal("locked row vanished"))?;
            let mut before_row = live.clone();
            for (k, v) in &draft.patch {
                if before_row.contains_key(k) {
                    before_row.insert(k.clone(), v.clone());
                }
            }
            versions::delete_drafts(&mut tx, collection, &ids)
                .await
                .map_err(audit_error)?;
            // A publication scheduled for the draft goes with it.
            let mut full = pre;
            let mut touched = Vec::new();
            if live.get(STATUS).and_then(Value::as_str) == Some(PUBLISHED)
                && live.get(PUBLISH_AT).is_some_and(|v| !v.is_null())
            {
                let mut patch = Record::new();
                patch.insert(PUBLISH_AT.into(), Value::Null);
                let out = ochna_query::execute_in(
                    &mut tx,
                    &cx.snapshot,
                    Operation::Update(UpdateOp {
                        collection: collection.to_string(),
                        target: Target::Ids(ids.clone()),
                        patch,
                    }),
                    Scope::unrestricted(),
                    cx.vars.clone(),
                )
                .await
                .map_err(ApiError::Query)?;
                let changed = row_ids(&out.rows)?;
                full = full_rows(
                    &cx.backend,
                    &mut tx,
                    &cx.snapshot,
                    &cx.vars,
                    collection,
                    &changed,
                )
                .await
                .map_err(ApiError::Query)?;
                touched.push(PUBLISH_AT.to_string());
            }
            record_items(
                &self.audit,
                &mut tx,
                ItemWrite {
                    who,
                    collection,
                    action: Action::Update,
                    ids: &ids,
                    touched,
                    full,
                    change_set: None,
                    actor: None,
                    workflow: Some(ochna_audit::actions::ITEM_DRAFT_DISCARD),
                    before: HashMap::from([(key.clone(), before_row)]),
                    extra: HashMap::from([(key, json!({ "draft_version": draft.version }))]),
                },
            )
            .await?;
        }
        tx.commit().await.map_err(db_error)?;
        // The published item, as the caller may read it.
        self.get(who, collection, id, None).await
    }

    // ------------------------------------------------- publish / unpublish

    /// Publish or unpublish items of a typed workflow collection on the
    /// caller's transaction (see [`transition`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn workflow_versioned(
        &self,
        conn: &mut PgConnection,
        cx: &Ctx,
        who: &Accountability,
        collection: &str,
        target: &Target,
        op: &WorkflowOp,
        change_set: Option<Uuid>,
    ) -> Result<Vec<Record>, ApiError> {
        let (step, expected) = match op {
            WorkflowOp::Publish {
                expected_draft_version,
            } => (Step::Publish, *expected_draft_version),
            WorkflowOp::Unpublish { archive } => (Step::Unpublish { archive: *archive }, None),
            WorkflowOp::Schedule { .. } => {
                return Err(ApiError::internal("schedule is not a transition"));
            }
        };
        if expected.is_some() && !matches!(target, Target::Id(_)) {
            return Err(ApiError::invalid_operation(
                "expected_draft_version applies to publishing one item",
            ));
        }
        let ids = resolve_ids(conn, cx, collection, target).await?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let t = Transition {
            snapshot: &cx.snapshot,
            backend: &cx.backend,
            audit: &self.audit,
            scope: cx.scope.clone(),
            vars: cx.vars.clone(),
            who,
            actor: None,
            change_set,
        };
        transition(conn, &t, collection, &ids, step, expected).await
    }
}

/// Publish or unpublish the items `ids`, which the caller has selected
/// within its permission. Locks them (`FOR UPDATE`), then, in this
/// transaction:
///
/// * **publish**: an item that is not published becomes published; a
///   published item with a pending draft version gets the draft applied
///   (and `published_at` moves to now); a published item without one is left
///   alone. Either way a pending `publish_at` is consumed.
/// * **unpublish**: a published item goes back to `draft` (or `archived`),
///   with its pending draft version, if any, folded into it, so the latest
///   edits are not lost.
///
/// The pending versions applied are deleted; activity and revisions are
/// recorded with the previous published state as the revision's baseline.
/// With `expected`, the one item's pending version must be exactly that
/// (`0`: none), otherwise `409 version_conflict`, before anything is written.
pub(super) async fn transition(
    conn: &mut PgConnection,
    t: &Transition<'_>,
    collection: &str,
    ids: &[Uuid],
    step: Step,
    expected: Option<i64>,
) -> Result<Vec<Record>, ApiError> {
    let def = t
        .snapshot
        .collection(collection)
        .ok_or_else(|| ApiError::Query(QueryError::UnknownCollection(collection.into())))?;
    let locked = lock_rows(conn, def, ids).await?;
    let ids: Vec<Uuid> = locked.iter().map(|(i, _)| *i).collect();
    let drafts = versions::get_drafts(conn, collection, &ids)
        .await
        .map_err(audit_error)?;
    if let (Some(n), [id]) = (expected, ids.as_slice()) {
        let current = drafts.get(id).map_or(0, |d| d.version);
        if current != n {
            return Err(version_conflict(n, current));
        }
    }
    let mut plain: Vec<Uuid> = Vec::new();
    let mut folded: Vec<(Uuid, &DraftVersion)> = Vec::new();
    for (id, status) in &locked {
        let published = status == PUBLISHED;
        let applies = match step {
            Step::Publish => !published || drafts.contains_key(id),
            Step::Unpublish { .. } => published,
        };
        if !applies {
            continue;
        }
        match drafts.get(id) {
            Some(d) => folded.push((*id, d)),
            None => plain.push(*id),
        }
    }
    if plain.is_empty() && folded.is_empty() {
        return Ok(Vec::new());
    }
    let changing: Vec<Uuid> = plain
        .iter()
        .copied()
        .chain(folded.iter().map(|(i, _)| *i))
        .collect();
    let pre = full_rows(t.backend, conn, t.snapshot, &t.vars, collection, &changing)
        .await
        .map_err(ApiError::Query)?;

    let mut status_patch = Record::new();
    let mut scope = t.scope.clone();
    let action = match step {
        Step::Publish => {
            status_patch.insert(STATUS.into(), json!(PUBLISHED));
            status_patch.insert(PUBLISH_AT.into(), Value::Null);
            scope.presets.insert(PUBLISHED_AT.into(), json!("$NOW"));
            ochna_audit::actions::ITEM_PUBLISH
        }
        Step::Unpublish { archive } => {
            status_patch.insert(
                STATUS.into(),
                json!(if archive { wf::ARCHIVED } else { DRAFT }),
            );
            status_patch.insert(UNPUBLISH_AT.into(), Value::Null);
            ochna_audit::actions::ITEM_UNPUBLISH
        }
    };

    let mut rows = Vec::new();
    let mut touched: Vec<String> = status_patch
        .keys()
        .cloned()
        .chain(scope.presets.keys().cloned())
        .collect();
    let mut applied_drafts: Vec<Uuid> = Vec::new();
    if !plain.is_empty() {
        let out = ochna_query::execute_in(
            conn,
            t.snapshot,
            Operation::Update(UpdateOp {
                collection: collection.to_string(),
                target: Target::Ids(plain.clone()),
                patch: status_patch.clone(),
            }),
            scope.clone(),
            t.vars.clone(),
        )
        .await
        .map_err(|e| map_query(t.who, e))?;
        rows.extend(out.rows);
    }
    let mut extra = HashMap::new();
    for (id, draft) in &folded {
        let mut patch = clean_patch(def, &draft.patch);
        touched.extend(patch.keys().cloned());
        patch.extend(status_patch.clone());
        let out = ochna_query::execute_in(
            conn,
            t.snapshot,
            Operation::Update(UpdateOp {
                collection: collection.to_string(),
                target: Target::Ids(vec![*id]),
                patch,
            }),
            scope.clone(),
            t.vars.clone(),
        )
        .await
        .map_err(|e| match e {
            QueryError::Database(_) | QueryError::Internal(_) => map_query(t.who, e),
            other => draft_invalid(collection, *id, &other),
        })?;
        if !out.rows.is_empty() {
            applied_drafts.push(*id);
            extra.insert(
                id.to_string(),
                json!({ "draft_version": draft.version, "from_draft": true }),
            );
        }
        rows.extend(out.rows);
    }
    if !applied_drafts.is_empty() {
        versions::delete_drafts(conn, collection, &applied_drafts)
            .await
            .map_err(audit_error)?;
    }
    if rows.is_empty() {
        return Ok(rows);
    }
    touched.sort();
    touched.dedup();
    let changed = row_ids(&rows)?;
    let full = full_rows(t.backend, conn, t.snapshot, &t.vars, collection, &changed)
        .await
        .map_err(ApiError::Query)?;
    // Items that had a pending version are compared with their published
    // state before the change, not with the last revision (which may be a
    // draft save).
    let before: HashMap<String, Record> = applied_drafts
        .iter()
        .filter_map(|i| pre.get(&i.to_string()).map(|r| (i.to_string(), r.clone())))
        .collect();
    record_items(
        t.audit,
        conn,
        ItemWrite {
            who: t.who,
            collection,
            action: Action::Update,
            ids: &changed,
            touched,
            full,
            change_set: t.change_set,
            actor: t.actor,
            workflow: Some(action),
            before,
            extra,
        },
    )
    .await?;
    Ok(rows)
}

/// A draft's patch with what cannot be written any more removed (a field that
/// was dropped, the managed workflow fields, system columns).
fn clean_patch(def: &CollectionDef, patch: &Map<String, Value>) -> Record {
    patch
        .iter()
        .filter(|(k, _)| {
            def.field(k).is_some() && !wf::is_managed(k) && !RESERVED_FIELDS.contains(&k.as_str())
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn def_of<'a>(cx: &'a Ctx, collection: &str) -> Result<&'a CollectionDef, ApiError> {
    cx.snapshot
        .collection(collection)
        .ok_or_else(|| ApiError::Query(QueryError::UnknownCollection(collection.into())))
}

/// Pending versions exist for typed collections with a workflow.
pub(super) fn is_versioned(cx: &Ctx, collection: &str) -> bool {
    matches!(cx.backend, Backend::Typed(_))
        && cx
            .snapshot
            .collection(collection)
            .is_some_and(|c| c.has_workflow())
}

/// The error for asking for a draft version of a collection that has none.
fn check_versioned(cx: &Ctx, collection: &str) -> Result<(), ApiError> {
    let def = def_of(cx, collection)?;
    if !def.has_workflow() {
        return Err(super::workflow::not_enabled(collection));
    }
    if matches!(cx.backend, Backend::Flex(_)) {
        return Err(ApiError::http(
            StatusCode::NOT_IMPLEMENTED,
            "not_supported",
            format!(
                "'{collection}' is a flex collection: draft versions are not supported there yet"
            ),
        ));
    }
    Ok(())
}

/// The ids `target` selects within the permission's row filter (at most
/// `MAX_BATCH`: a bigger selection is refused).
async fn resolve_ids(
    conn: &mut PgConnection,
    cx: &Ctx,
    collection: &str,
    target: &Target,
) -> Result<Vec<Uuid>, ApiError> {
    if let Target::Ids(ids) = target
        && ids.len() > ochna_query::MAX_BATCH
    {
        return Err(ApiError::Query(QueryError::LimitExceeded(format!(
            "at most {} ids are allowed",
            ochna_query::MAX_BATCH
        ))));
    }
    let mut op = ReadOp::new(collection);
    op.filter = Some(target_filter(target)?);
    op.fields = Some(vec![FieldSelector::field("id")]);
    op.limit = ochna_query::MAX_LIMIT;
    op.total_count = true;
    let scope = Scope {
        filter: cx.scope.filter.clone(),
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
        .await
        .map_err(ApiError::Query)?;
    if out.total_count.unwrap_or(0) > ochna_query::MAX_BATCH as u64 {
        return Err(ApiError::Query(QueryError::LimitExceeded(format!(
            "a collection with a content workflow handles at most {} items per request",
            ochna_query::MAX_BATCH
        ))));
    }
    row_ids(&out.rows)
}

/// Lock the published rows `ids` (in id order, so concurrent requests cannot
/// deadlock) and return their ids and current statuses.
pub(super) async fn lock_rows(
    conn: &mut PgConnection,
    def: &CollectionDef,
    ids: &[Uuid],
) -> Result<Vec<(Uuid, String)>, ApiError> {
    let sql = format!(
        "SELECT \"id\", {s} FROM {t} WHERE \"id\" = ANY($1) ORDER BY \"id\" FOR UPDATE",
        t = ochna_schema::ident::quote_ident(&def.table_name()),
        s = ochna_schema::ident::quote_ident(STATUS),
    );
    sqlx::query_as::<_, (Uuid, String)>(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .fetch_all(&mut *conn)
        .await
        .map_err(db_error)
}
