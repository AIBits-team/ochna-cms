//! Executing the operations of a change set on one transaction, for a dry
//! run (`Trial`: every operation in a savepoint, failures recorded, the caller
//! rolls the transaction back) or for real (`Apply`: the first failure aborts).
//! Both capture the before-state and build inverses.

use std::sync::Arc;

use ochna_auth::{Accountability, Action};
use ochna_query::{
    Bind, Filter, Operation, ReadOp, Record, Scope, VarContext, bind_all,
    coerce::{Mode as CoerceMode, coerce},
    execute_in,
};
use ochna_schema::{
    ApplyOptions, CollectionDef, FieldDef, FieldType, OpClass, SchemaService, SchemaSnapshot,
    ident::{quote_ident, table_name},
    store,
};
use serde_json::{Value as Json, json};
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

use crate::{
    error::{ChangeSetError, GateError},
    gate::{ItemGate, ItemWrite},
    op::{ChangeOp, CollectionPatchJson, FieldPatchJson, SchemaOp},
    plan::{OpPlan, PermissionVerdict, StepPreview},
};

/// Largest number of rows whose values are kept in an inverse (rows of a
/// dropped collection, values of a dropped field). Beyond that the operation
/// is irreversible and the plan says so.
pub const MAX_INVERSE_ROWS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Trial,
    Apply,
}

pub(crate) struct Outcome {
    pub plan: OpPlan,
    pub inverse: Option<Vec<ChangeOp>>,
}

/// Why one operation failed.
#[derive(Debug, Clone)]
pub(crate) struct OpFailure {
    pub code: String,
    pub message: String,
}

impl OpFailure {
    fn new(code: &str, message: impl Into<String>) -> Self {
        OpFailure {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for OpFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl From<GateError> for OpFailure {
    fn from(e: GateError) -> Self {
        OpFailure {
            code: e.code,
            message: e.message,
        }
    }
}

impl From<ochna_core::Error> for OpFailure {
    fn from(e: ochna_core::Error) -> Self {
        let code = e.code();
        let message = match e {
            ochna_core::Error::Database(d) => d.to_string(),
            other => other.to_string(),
        };
        OpFailure::new(code, message)
    }
}

impl From<ochna_query::QueryError> for OpFailure {
    fn from(e: ochna_query::QueryError) -> Self {
        OpFailure::new(e.code(), e.to_string())
    }
}

impl From<sqlx::Error> for OpFailure {
    fn from(e: sqlx::Error) -> Self {
        OpFailure::from(ochna_core::Error::from(e))
    }
}

pub(crate) struct Executor<'a> {
    pub schema: &'a SchemaService,
    pub gate: &'a dyn ItemGate,
    /// The author: every operation runs with this scope, except operations
    /// whose verdict says an approver is needed (see [`Self::approver`]).
    pub who: &'a Accountability,
    /// The person approving the apply, if any. The service has already
    /// checked that they may approve this set (an administrator, or a
    /// designated approver whose ability covers its risk class, ADR-015);
    /// they supply the rights for operations the author may only propose.
    pub approver: Option<&'a Accountability>,
    /// The set being applied (`None` in a dry run): recorded with every
    /// write in the activity log.
    pub change_set: Option<Uuid>,
    /// The set is an undo: it only reverses what was already approved, so a
    /// person without administrator rights may carry schema operations in
    /// it like an agent may (an approver's authority applies them).
    pub is_undo: bool,
}

/// A person (not an agent) with administrator rights.
pub(crate) fn is_human_admin(who: &Accountability) -> bool {
    !who.is_agent() && who.is_effective_admin()
}

const SAVEPOINT: &str = "ochna_change_op";

impl Executor<'_> {
    /// Run `ops` on `conn`. In `Trial` mode failures are recorded in the
    /// returned plans; in `Apply` mode the first failure is returned as
    /// [`ChangeSetError::ApplyFailed`] (the caller rolls back).
    pub async fn run(
        &self,
        conn: &mut PgConnection,
        ops: &[ChangeOp],
        mode: Mode,
    ) -> Result<Vec<Outcome>, ChangeSetError> {
        let mut snapshot = Arc::new(store::load_snapshot_in(conn).await?);
        let mut out = Vec::with_capacity(ops.len());
        for (seq, op) in ops.iter().enumerate() {
            let mut plan = OpPlan {
                seq,
                kind: op.kind(),
                draft: op.is_draft(),
                summary: op.summary(),
                class: static_class(op),
                affected_rows: 0,
                permission: self.verdict(op),
                error: None,
                warnings: Vec::new(),
                reversible: false,
                steps: Vec::new(),
            };
            if mode == Mode::Apply
                && plan.permission.allowed
                && plan.permission.needs_approver
                && self.approver.is_none()
            {
                return Err(ChangeSetError::ApplyFailed {
                    seq: Some(seq),
                    code: "forbidden".into(),
                    message: format!(
                        "operation {seq} needs a person's approval: {}",
                        plan.permission.reason.clone().unwrap_or_default()
                    ),
                });
            }
            if !plan.permission.allowed {
                if mode == Mode::Apply {
                    return Err(ChangeSetError::ApplyFailed {
                        seq: Some(seq),
                        code: "forbidden".into(),
                        message: plan.permission.reason.clone().unwrap_or_default(),
                    });
                }
                out.push(Outcome {
                    plan,
                    inverse: None,
                });
                continue;
            }
            if let ChangeOp::Permission { .. } = op {
                let what = "permission changes";
                if mode == Mode::Apply {
                    return Err(ChangeSetError::NotSupported(format!(
                        "operation {seq}: applying {what} through a change set is not supported yet"
                    )));
                }
                plan.warnings.push(format!(
                    "applying {what} through a change set is not supported yet"
                ));
                out.push(Outcome {
                    plan,
                    inverse: None,
                });
                continue;
            }

            if mode == Mode::Trial {
                savepoint(conn, "SAVEPOINT").await?;
            }
            let result = self.exec_one(conn, &snapshot, op, &mut plan).await;
            match result {
                Ok((inverse, schema_changed)) => {
                    if mode == Mode::Trial {
                        savepoint(conn, "RELEASE SAVEPOINT").await?;
                    }
                    plan.reversible = inverse.is_some();
                    if inverse.is_none() && plan.warnings.is_empty() {
                        plan.warnings.push(format!(
                            "irreversible: more than {MAX_INVERSE_ROWS} rows would have to be kept to undo this"
                        ));
                    }
                    if schema_changed {
                        snapshot = Arc::new(store::load_snapshot_in(conn).await?);
                    }
                    out.push(Outcome { plan, inverse });
                }
                Err(f) => {
                    if mode == Mode::Apply {
                        return Err(ChangeSetError::ApplyFailed {
                            seq: Some(seq),
                            code: f.code,
                            message: f.message,
                        });
                    }
                    savepoint(conn, "ROLLBACK TO SAVEPOINT").await?;
                    savepoint(conn, "RELEASE SAVEPOINT").await?;
                    plan.error = Some(f.to_string());
                    out.push(Outcome {
                        plan,
                        inverse: None,
                    });
                }
            }
        }
        Ok(out)
    }

    /// The author's permission for one operation.
    fn verdict(&self, op: &ChangeOp) -> PermissionVerdict {
        let admin = self.who.is_effective_admin();
        let admin_only = |what: &str| {
            if admin {
                PermissionVerdict::allowed()
            } else {
                PermissionVerdict::denied(format!("{what} need(s) an administrator"))
            }
        };
        let check = |collection: &str, action: Action, data: Option<&Record>| {
            let fields: Vec<String> = data
                .map(|d| d.keys().cloned().collect())
                .unwrap_or_default();
            match self.gate.check(self.who, collection, action, &fields) {
                Ok(()) => PermissionVerdict::allowed(),
                Err(reason) => PermissionVerdict::denied(reason),
            }
        };
        match op {
            // An agent may propose schema changes without administrator
            // rights; a human administrator's approval applies them (ADR-012
            // amendment). Everyone else needs the rights themselves.
            ChangeOp::Schema(_) if !admin && (self.who.is_agent() || self.is_undo) => {
                PermissionVerdict::approver_needed(
                    "schema changes need an administrator: the author is not one, so the \
                     approval of a person who may approve this change applies them",
                )
            }
            ChangeOp::Schema(_) => admin_only("schema changes"),
            ChangeOp::ItemRestore { .. } => admin_only("restoring a row with its system columns"),
            ChangeOp::Permission { .. } => admin_only("permission changes"),
            ChangeOp::ItemCreate {
                collection, data, ..
            } => check(collection, Action::Create, Some(data)),
            ChangeOp::ItemUpdate {
                collection, data, ..
            } => check(collection, Action::Update, Some(data)),
            ChangeOp::ItemDelete { collection, .. } => check(collection, Action::Delete, None),
            ChangeOp::Publish { collection, .. } => check(collection, Action::Publish, None),
        }
    }

    /// Execute one operation. Returns its inverse (`None` = irreversible) and
    /// whether the schema changed.
    async fn exec_one(
        &self,
        conn: &mut PgConnection,
        snapshot: &Arc<SchemaSnapshot>,
        op: &ChangeOp,
        plan: &mut OpPlan,
    ) -> Result<(Option<Vec<ChangeOp>>, bool), OpFailure> {
        match op {
            ChangeOp::Schema(s) => {
                let inverse = self.exec_schema(conn, snapshot, s, plan).await?;
                Ok((inverse, true))
            }
            ChangeOp::ItemCreate {
                collection, data, ..
            } => {
                let rows = self
                    .gate
                    .write(
                        conn,
                        snapshot.clone(),
                        self.who,
                        ItemWrite::Create {
                            collection: collection.clone(),
                            data: data.clone(),
                        },
                        self.change_set,
                    )
                    .await?;
                plan.affected_rows = rows.len() as u64;
                let id = row_id(rows.first())?;
                Ok((
                    Some(vec![ChangeOp::ItemDelete {
                        collection: collection.clone(),
                        key: id,
                    }]),
                    false,
                ))
            }
            ChangeOp::ItemUpdate {
                collection,
                key,
                data,
                ..
            } => {
                let fields: Vec<String> = data.keys().cloned().collect();
                let before = read_row(conn, snapshot, collection, *key, Some(&fields))
                    .await?
                    .ok_or_else(|| item_not_found(collection, *key))?;
                let rows = self
                    .gate
                    .write(
                        conn,
                        snapshot.clone(),
                        self.who,
                        ItemWrite::Update {
                            collection: collection.clone(),
                            key: *key,
                            data: data.clone(),
                        },
                        self.change_set,
                    )
                    .await?;
                if rows.is_empty() {
                    return Err(not_visible(collection, *key));
                }
                plan.affected_rows = rows.len() as u64;
                let previous: Record = before
                    .into_iter()
                    .filter(|(k, _)| data.contains_key(k))
                    .collect();
                Ok((
                    Some(vec![ChangeOp::ItemUpdate {
                        collection: collection.clone(),
                        key: *key,
                        data: previous,
                        draft: false,
                    }]),
                    false,
                ))
            }
            ChangeOp::ItemDelete { collection, key } => {
                let before = read_row(conn, snapshot, collection, *key, None)
                    .await?
                    .ok_or_else(|| item_not_found(collection, *key))?;
                let rows = self
                    .gate
                    .write(
                        conn,
                        snapshot.clone(),
                        self.who,
                        ItemWrite::Delete {
                            collection: collection.clone(),
                            key: *key,
                        },
                        self.change_set,
                    )
                    .await?;
                if rows.is_empty() {
                    return Err(not_visible(collection, *key));
                }
                plan.affected_rows = rows.len() as u64;
                Ok((
                    Some(vec![ChangeOp::ItemRestore {
                        collection: collection.clone(),
                        data: before,
                    }]),
                    false,
                ))
            }
            ChangeOp::ItemRestore { collection, data } => {
                let id = restore_row(conn, snapshot, collection, data).await?;
                plan.affected_rows = 1;
                Ok((
                    Some(vec![ChangeOp::ItemDelete {
                        collection: collection.clone(),
                        key: id,
                    }]),
                    false,
                ))
            }
            ChangeOp::Publish {
                collection,
                key,
                unpublish,
            } => {
                // Publishing an item that is already published applies its
                // pending draft version (ADR-017), which has no inverse here.
                let status = read_row(
                    conn,
                    snapshot,
                    collection,
                    *key,
                    Some(&["status".to_string()]),
                )
                .await?
                .and_then(|r| r.get("status").and_then(Json::as_str).map(str::to_string));
                let publishes_a_draft = !*unpublish && status.as_deref() == Some("published");
                let rows = self
                    .gate
                    .write(
                        conn,
                        snapshot.clone(),
                        self.who,
                        ItemWrite::Publish {
                            collection: collection.clone(),
                            key: *key,
                            unpublish: *unpublish,
                        },
                        self.change_set,
                    )
                    .await?;
                if rows.is_empty() {
                    return Err(OpFailure::new(
                        "not_found",
                        format!(
                            "item {key} of '{collection}' is not visible to the author or is already {}",
                            if *unpublish {
                                "not published"
                            } else {
                                "published"
                            }
                        ),
                    ));
                }
                plan.affected_rows = rows.len() as u64;
                if publishes_a_draft {
                    plan.warnings.push(
                        "irreversible: this publishes the pending draft version of an item that is already published; the previous published content is in its revisions"
                            .to_string(),
                    );
                    return Ok((None, false));
                }
                // Undo goes back to the other state (an unpublish to
                // `archived` is not expressible here, so it undoes to draft).
                Ok((
                    Some(vec![ChangeOp::Publish {
                        collection: collection.clone(),
                        key: *key,
                        unpublish: !*unpublish,
                    }]),
                    false,
                ))
            }
            ChangeOp::Permission { .. } => {
                Err(OpFailure::new("not_supported", "not supported yet"))
            }
        }
    }

    async fn exec_schema(
        &self,
        conn: &mut PgConnection,
        snapshot: &Arc<SchemaSnapshot>,
        s: &SchemaOp,
        plan: &mut OpPlan,
    ) -> Result<Option<Vec<ChangeOp>>, OpFailure> {
        let before = snapshot.collection(s.collection()).cloned();
        let rows = match &before {
            Some(c) => count_rows(conn, &c.name).await?,
            None => 0,
        };
        // Capture what an inverse needs BEFORE the change runs.
        let inverse = match (s, &before) {
            (SchemaOp::CreateCollection { name, .. }, _) => {
                Some(vec![ChangeOp::Schema(SchemaOp::DropCollection {
                    collection: name.clone(),
                })])
            }
            (SchemaOp::UpdateCollection { collection, patch }, Some(c)) => {
                Some(vec![ChangeOp::Schema(SchemaOp::UpdateCollection {
                    collection: collection.clone(),
                    patch: CollectionPatchJson {
                        description: patch.description.as_ref().map(|_| c.description.clone()),
                        agent_hint: patch.agent_hint.as_ref().map(|_| c.agent_hint.clone()),
                        workflow: patch.workflow.map(|_| c.workflow),
                    },
                })])
            }
            (SchemaOp::AddField { collection, field }, _) => {
                Some(vec![ChangeOp::Schema(SchemaOp::DropField {
                    collection: collection.clone(),
                    field: field.name.clone(),
                })])
            }
            (SchemaOp::DropCollection { .. }, Some(c)) => {
                inverse_of_drop_collection(conn, snapshot, c).await?
            }
            (SchemaOp::DropField { field, .. }, Some(c)) => match c.field(field) {
                Some(f) => inverse_of_drop_field(conn, snapshot, c, f).await?,
                None => None, // the schema service reports the error below
            },
            (
                SchemaOp::UpdateField {
                    collection,
                    field,
                    patch,
                },
                Some(c),
            ) => c
                .field(field)
                .map(|old| vec![inverse_of_update_field(collection, old, patch)]),
            (_, None) => None,
        };

        let change = s.to_change();
        let report = self
            .schema
            .apply_in(
                conn,
                &change,
                ApplyOptions {
                    dry_run: false,
                    // The change set's decision is the confirmation.
                    confirm: true,
                },
            )
            .await?;
        // Record the change in the activity log on the same transaction
        // (applies only; a dry run is rolled back anyway).
        if report.applied
            && let Some(id) = self.change_set
        {
            self.gate
                .schema_applied(conn, self.who, id, &change, &report)
                .await?;
        }
        plan.class = report.class;
        plan.affected_rows = if matches!(s, SchemaOp::CreateCollection { .. }) {
            0
        } else {
            rows
        };
        plan.steps = report
            .operations
            .iter()
            .map(|o| StepPreview {
                kind: o.kind.clone(),
                class: o.class,
                description: o.description.clone(),
                sql: o.sql.clone(),
            })
            .collect();
        if !report.applied {
            plan.warnings
                .push("no change: the schema already looks like this".into());
            return Ok(Some(Vec::new()));
        }
        Ok(inverse)
    }
}

/// Class known without running anything (schema operations get the
/// planner's class once they run; this is the conservative fallback for a
/// schema operation that fails in the dry run).
pub(crate) fn static_class(op: &ChangeOp) -> OpClass {
    match op {
        ChangeOp::ItemDelete { .. } => OpClass::Destructive,
        ChangeOp::Schema(SchemaOp::DropCollection { .. } | SchemaOp::DropField { .. }) => {
            OpClass::Destructive
        }
        ChangeOp::Schema(SchemaOp::UpdateField { .. }) => OpClass::Rewrite,
        _ => OpClass::Instant,
    }
}

async fn savepoint(conn: &mut PgConnection, verb: &str) -> Result<(), ChangeSetError> {
    // Fixed strings only.
    sqlx::query(AssertSqlSafe(format!("{verb} {SAVEPOINT}")))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

fn item_not_found(collection: &str, key: Uuid) -> OpFailure {
    OpFailure::new(
        "not_found",
        format!("item {key} of '{collection}' does not exist"),
    )
}

fn not_visible(collection: &str, key: Uuid) -> OpFailure {
    OpFailure::new(
        "not_found",
        format!("item {key} of '{collection}' is not visible to the author"),
    )
}

fn row_id(row: Option<&Record>) -> Result<Uuid, OpFailure> {
    row.and_then(|r| r.get("id"))
        .and_then(Json::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| OpFailure::new("internal_error", "written row without id"))
}

/// Rows of a collection's table. The name was validated by the registry.
async fn count_rows(conn: &mut PgConnection, collection: &str) -> Result<u64, OpFailure> {
    let sql = format!(
        "SELECT count(*) FROM {}",
        quote_ident(&table_name(collection))
    );
    let n: i64 = sqlx::query_scalar(AssertSqlSafe(sql))
        .fetch_one(&mut *conn)
        .await?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// Read one row with no permission scope (system read for the before-state),
/// after locking it so it cannot change before the write.
async fn read_row(
    conn: &mut PgConnection,
    snapshot: &SchemaSnapshot,
    collection: &str,
    key: Uuid,
    fields: Option<&[String]>,
) -> Result<Option<Record>, OpFailure> {
    if snapshot.collection(collection).is_none() {
        return Err(OpFailure::new(
            "unknown_collection",
            format!("collection '{collection}' does not exist"),
        ));
    }
    let lock = format!(
        "SELECT 1 FROM {} WHERE id = $1 FOR UPDATE",
        quote_ident(&table_name(collection))
    );
    sqlx::query(AssertSqlSafe(lock))
        .bind(key)
        .execute(&mut *conn)
        .await?;
    let mut op = ReadOp::new(collection);
    op.filter = Some(Filter::from_json(&json!({ "id": key.to_string() }))?);
    op.limit = 1;
    if let Some(f) = fields {
        let mut sel: Vec<_> = f
            .iter()
            .filter(|n| {
                snapshot
                    .collection(collection)
                    .and_then(|c| c.field(n))
                    .is_some()
            })
            .map(|n| ochna_query::FieldSelector::Field(n.clone()))
            .collect();
        sel.push(ochna_query::FieldSelector::field("id"));
        op.fields = Some(sel);
    }
    let out = execute_in(
        conn,
        snapshot,
        Operation::Read(op),
        Scope::unrestricted(),
        VarContext::anonymous(),
    )
    .await?;
    Ok(out.rows.into_iter().next())
}

/// Up to `MAX_INVERSE_ROWS` rows (system read); `None` if there are more.
async fn read_all(
    conn: &mut PgConnection,
    snapshot: &SchemaSnapshot,
    collection: &str,
    filter: Option<Filter>,
    fields: Option<Vec<String>>,
) -> Result<Option<Vec<Record>>, OpFailure> {
    let mut op = ReadOp::new(collection);
    op.filter = filter;
    op.limit = MAX_INVERSE_ROWS as u32;
    op.total_count = true;
    op.sort = vec![ochna_query::SortSpec::asc("created_at")];
    op.fields = fields.map(|f| {
        f.into_iter()
            .map(ochna_query::FieldSelector::Field)
            .collect()
    });
    let out = execute_in(
        conn,
        snapshot,
        Operation::Read(op),
        Scope::unrestricted(),
        VarContext::anonymous(),
    )
    .await?;
    if out.total_count.unwrap_or(0) as usize > MAX_INVERSE_ROWS {
        return Ok(None);
    }
    Ok(Some(out.rows))
}

fn without_id(f: &FieldDef) -> FieldDef {
    FieldDef {
        id: Uuid::nil(),
        ..f.clone()
    }
}

async fn inverse_of_drop_collection(
    conn: &mut PgConnection,
    snapshot: &SchemaSnapshot,
    c: &CollectionDef,
) -> Result<Option<Vec<ChangeOp>>, OpFailure> {
    let Some(rows) = read_all(conn, snapshot, &c.name, None, None).await? else {
        return Ok(None);
    };
    let mut inv = vec![ChangeOp::Schema(SchemaOp::CreateCollection {
        name: c.name.clone(),
        fields: c.fields.iter().map(without_id).collect(),
        description: c.description.clone(),
        agent_hint: c.agent_hint.clone(),
        workflow: c.workflow,
    })];
    inv.extend(rows.into_iter().map(|data| ChangeOp::ItemRestore {
        collection: c.name.clone(),
        data,
    }));
    Ok(Some(inv))
}

/// Re-add the field as nullable without default, put the non-null values
/// back, then restore NOT NULL / default (adding a NOT NULL column to a
/// populated table would fail, and a default would fill rows that were NULL).
async fn inverse_of_drop_field(
    conn: &mut PgConnection,
    snapshot: &SchemaSnapshot,
    c: &CollectionDef,
    f: &FieldDef,
) -> Result<Option<Vec<ChangeOp>>, OpFailure> {
    let filter = Filter::from_json(&json!({ f.name.clone(): { "_nnull": true } }))?;
    let Some(rows) = read_all(
        conn,
        snapshot,
        &c.name,
        Some(filter),
        Some(vec!["id".into(), f.name.clone()]),
    )
    .await?
    else {
        return Ok(None);
    };
    let mut relaxed = without_id(f);
    relaxed.nullable = true;
    relaxed.default = None;
    let mut inv = vec![ChangeOp::Schema(SchemaOp::AddField {
        collection: c.name.clone(),
        field: relaxed,
    })];
    for r in rows {
        let Some(id) = r
            .get("id")
            .and_then(Json::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
        else {
            continue;
        };
        let mut data = Record::new();
        data.insert(
            f.name.clone(),
            r.get(&f.name).cloned().unwrap_or(Json::Null),
        );
        inv.push(ChangeOp::ItemUpdate {
            collection: c.name.clone(),
            key: id,
            data,
            draft: false,
        });
    }
    if !f.nullable || f.default.is_some() {
        inv.push(ChangeOp::Schema(SchemaOp::UpdateField {
            collection: c.name.clone(),
            field: f.name.clone(),
            patch: FieldPatchJson {
                nullable: (!f.nullable).then_some(false),
                default: f.default.clone().map(Some),
                ..Default::default()
            },
        }));
    }
    Ok(Some(inv))
}

/// The patch that puts every attribute the patch touches back.
fn inverse_of_update_field(collection: &str, old: &FieldDef, patch: &FieldPatchJson) -> ChangeOp {
    let new_name = patch.name.clone().unwrap_or_else(|| old.name.clone());
    let type_changed = patch.field_type.is_some_and(|t| t != old.field_type);
    let inv = FieldPatchJson {
        name: (new_name != old.name).then(|| old.name.clone()),
        field_type: type_changed.then_some(old.field_type),
        nullable: patch
            .nullable
            .filter(|n| *n != old.nullable)
            .map(|_| old.nullable),
        unique: patch
            .unique
            .filter(|u| *u != old.unique)
            .map(|_| old.unique),
        // A type change may drop the default; put it back explicitly.
        default: (patch.default.is_some() || type_changed).then(|| old.default.clone()),
        description: patch.description.as_ref().map(|_| old.description.clone()),
        agent_hint: patch.agent_hint.as_ref().map(|_| old.agent_hint.clone()),
    };
    ChangeOp::Schema(SchemaOp::UpdateField {
        collection: collection.to_string(),
        field: new_name,
        patch: inv,
    })
}

/// Insert a whole row, system columns included. Identifiers come from the
/// snapshot (validated names, quoted), values go through `ochna-query`'s
/// coercion and are bound, never interpolated.
async fn restore_row(
    conn: &mut PgConnection,
    snapshot: &SchemaSnapshot,
    collection: &str,
    data: &Record,
) -> Result<Uuid, OpFailure> {
    let coll = snapshot.collection(collection).ok_or_else(|| {
        OpFailure::new(
            "unknown_collection",
            format!("collection '{collection}' does not exist"),
        )
    })?;
    let id = row_id(Some(data))
        .map_err(|_| OpFailure::new("invalid_value", "a restored row needs its 'id'"))?;
    let mut cols = Vec::with_capacity(data.len());
    let mut binds: Vec<Bind> = Vec::with_capacity(data.len());
    for (k, v) in data {
        let ty = match k.as_str() {
            "id" => FieldType::Uuid,
            "created_at" | "updated_at" => FieldType::Timestamp,
            f => match coll.field(f) {
                Some(def) => def.field_type,
                None => {
                    return Err(OpFailure::new(
                        "unknown_field",
                        format!("'{collection}' has no field '{f}'"),
                    ));
                }
            },
        };
        let bind = if v.is_null() {
            Bind::Null(ty)
        } else {
            coerce(ty, k, v, CoerceMode::Write)?
        };
        cols.push(quote_ident(k));
        binds.push(bind);
    }
    let placeholders: Vec<String> = binds
        .iter()
        .enumerate()
        .map(|(i, b)| b.placeholder(i + 1))
        .collect();
    let sql = format!(
        "INSERT INTO {} ({}) VALUES ({})",
        quote_ident(&table_name(collection)),
        cols.join(", "),
        placeholders.join(", ")
    );
    bind_all(&sql, &binds).execute(&mut *conn).await?;
    Ok(id)
}
