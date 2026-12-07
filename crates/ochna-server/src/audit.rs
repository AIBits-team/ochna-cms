//! Recording item writes in the activity log ([`ochna_audit`], ADR-009).
//!
//! Called by the enforcement point ([`crate::enforce`]) inside the write's own
//! transaction, after the post-write checks passed, so every protocol (REST,
//! GraphQL, SOAP) is covered by one code path and a rolled-back write leaves
//! no log. Schema changes are recorded through [`SchemaAudit`], an
//! [`ApplyHook`] that runs inside the schema change's transaction.
//!
//! Bulk writes record **one activity and one revision per item** (so item
//! history and per-item filters stay exact), in three statements per batch;
//! each activity's summary carries `bulk: n` when the write touched more than
//! one item. There is no cap beyond the write's own limits: a filter-targeted
//! bulk update already returns (and therefore holds) every row it changed.

use std::collections::HashMap;

use ochna_audit::{
    ActivityRecord, Actor, AuditService, RevisionRecord, SCHEMA_COLLECTION, actions, delta, pick,
};
use ochna_auth::{Accountability, Action};
use ochna_query::{Filter, Operation, QueryError, ReadOp, Record, Scope, VarContext, execute_in};
use ochna_schema::{ApplyHook, Change, ChangeReport, SchemaSnapshot};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::{enforce::RESERVED_FIELDS, error::ApiError};

/// Map an audit failure: the client sees `internal error`, the log the cause.
pub fn audit_error(e: ochna_audit::AuditError) -> ApiError {
    ApiError::internal(format!("activity log: {e}"))
}

/// Everything needed to record one item write.
pub struct ItemWrite<'a> {
    pub who: &'a Accountability,
    pub collection: &'a str,
    pub action: Action,
    /// Ids of the rows the write touched.
    pub ids: &'a [Uuid],
    /// Fields the write set (patch keys plus presets), for the delta of an
    /// update whose item has no earlier revision.
    pub touched: Vec<String>,
}

/// Record `w` on `conn` (the write's transaction).
pub async fn record_items(
    audit: &AuditService,
    conn: &mut PgConnection,
    snapshot: &SchemaSnapshot,
    vars: &VarContext,
    w: ItemWrite<'_>,
) -> Result<(), ApiError> {
    if w.ids.is_empty() {
        return Ok(());
    }
    let action = match w.action {
        Action::Create => actions::ITEM_CREATE,
        Action::Update => actions::ITEM_UPDATE,
        Action::Delete => actions::ITEM_DELETE,
        Action::Read => return Ok(()),
    };
    let keys: Vec<String> = w.ids.iter().map(Uuid::to_string).collect();

    // The full rows as written (the write's own result is limited to what the
    // caller may read; the revision keeps everything).
    let full = if w.action == Action::Delete {
        HashMap::new()
    } else {
        full_rows(conn, snapshot, vars, w.collection, w.ids)
            .await
            .map_err(ApiError::Query)?
    };
    let previous = if w.action == Action::Update {
        audit
            .latest_data(conn, w.collection, &keys)
            .await
            .map_err(audit_error)?
    } else {
        HashMap::new()
    };

    let actor = Actor::from_accountability(w.who);
    let bulk = keys.len();
    let mut entries = Vec::with_capacity(bulk);
    for key in keys {
        let (data, change) = match w.action {
            Action::Delete => (None, None),
            _ => {
                let row = full.get(&key).ok_or_else(|| {
                    ApiError::internal(format!("written row {key} not visible to its transaction"))
                })?;
                let d = match (w.action, previous.get(&key)) {
                    (Action::Update, None) => pick(row, &w.touched),
                    (_, prev) => delta(prev, row, &RESERVED_FIELDS),
                };
                (Some(Value::Object(row.clone())), Some(d))
            }
        };
        let mut summary = json!({});
        if let Some(d) = &change {
            summary["fields"] = json!(d.keys().collect::<Vec<_>>());
        }
        if bulk > 1 {
            summary["bulk"] = json!(bulk);
        }
        let activity = ActivityRecord::new(actor, action)
            .item(w.collection, key.clone())
            .ip(w.who.ip.clone())
            .summary(summary);
        let revision = RevisionRecord {
            collection: w.collection.to_string(),
            item_key: key,
            data,
            delta: change.map(Value::Object),
        };
        entries.push((activity, Some(revision)));
    }
    audit
        .record_batch(conn, entries)
        .await
        .map_err(audit_error)?;
    Ok(())
}

/// Every column of the rows `ids`, keyed by id, read without any scope.
async fn full_rows(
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
        let rows = execute_in(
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

/// Records an applied schema change as `schema.apply` with a revision of the
/// collection definition under the `$schema` pseudo collection.
pub struct SchemaAudit<'a> {
    pub audit: &'a AuditService,
    pub who: &'a Accountability,
}

impl ApplyHook for SchemaAudit<'_> {
    async fn after_apply(
        &self,
        tx: &mut PgConnection,
        change: &Change,
        report: &ChangeReport,
    ) -> ochna_core::Result<()> {
        let name = match change {
            Change::CreateCollection(def) => def.name.clone(),
            Change::DropCollection { collection }
            | Change::AddField { collection, .. }
            | Change::UpdateField { collection, .. }
            | Change::DropField { collection, .. } => collection.clone(),
        };
        let data = match &report.collection {
            Some(def) => Some(
                serde_json::to_value(def)
                    .map_err(|e| ochna_core::Error::Internal(e.to_string()))?,
            ),
            None => None,
        };
        let operations: Vec<Value> = report
            .operations
            .iter()
            .map(|o| json!({ "kind": o.kind, "class": o.class.as_str(), "description": o.description }))
            .collect();
        let summary = json!({
            "change": change.name(),
            "schema_version": report.version,
            "class": report.class.as_str(),
            "operations": report.operations.iter().map(|o| o.kind.clone()).collect::<Vec<_>>(),
        });
        let activity =
            ActivityRecord::new(Actor::from_accountability(self.who), actions::SCHEMA_APPLY)
                .item(SCHEMA_COLLECTION, name.clone())
                .ip(self.who.ip.clone())
                .summary(summary);
        let revision = RevisionRecord {
            collection: SCHEMA_COLLECTION.to_string(),
            item_key: name,
            data,
            delta: Some(json!({ "change": change.name(), "operations": operations })),
        };
        self.audit
            .record(tx, activity, Some(revision))
            .await
            .map_err(|e| match e {
                ochna_audit::AuditError::Database(d) => ochna_core::Error::from(d),
                other => ochna_core::Error::Internal(other.to_string()),
            })?;
        Ok(())
    }
}
