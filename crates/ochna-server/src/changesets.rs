//! Glue between `ochna-changeset` and this server: the enforcement point as
//! the change sets' [`ItemGate`], and error mapping.
//!
//! Item writes of a change set run through [`Enforcer::write_in`], the same
//! code as a REST write (scope, field allow-list, presets, post-write row
//! filter and validation checks), with the author's accountability, inside
//! the change set's transaction.

use std::sync::Arc;

use async_trait::async_trait;
use axum::{http::StatusCode, response::IntoResponse};
use ochna_audit::{ActivityRecord, Actor};
use ochna_auth::{Accountability, Action};
use ochna_changeset::{ChangeSetError, Event, GateError, ItemGate, ItemWrite};
use ochna_query::{CreateOp, DeleteOp, Operation, Record, Target, UpdateOp};
use ochna_schema::{ApplyHook, Change, ChangeReport, SchemaSnapshot};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::{
    audit::SchemaAudit,
    enforce::{Enforcer, WorkflowOp, reject_reserved},
    error::ApiError,
};

#[async_trait]
impl ItemGate for Enforcer {
    fn check(
        &self,
        who: &Accountability,
        collection: &str,
        action: Action,
        fields: &[String],
    ) -> Result<(), String> {
        self.check_fields(who, collection, action, fields)
    }

    async fn write(
        &self,
        conn: &mut PgConnection,
        snapshot: Arc<SchemaSnapshot>,
        who: &Accountability,
        write: ItemWrite,
        change_set: Option<Uuid>,
    ) -> Result<Vec<Record>, GateError> {
        if let ItemWrite::Publish {
            collection,
            key,
            unpublish,
        } = write
        {
            let op = if unpublish {
                WorkflowOp::Unpublish { archive: false }
            } else {
                WorkflowOp::Publish {
                    expected_draft_version: None,
                }
            };
            return match self
                .workflow_in(
                    conn,
                    snapshot,
                    who,
                    &collection,
                    Target::Id(key),
                    op,
                    change_set,
                )
                .await
            {
                Ok(rows) => Ok(rows),
                Err(e) => Err(gate_error(e).await),
            };
        }
        let (collection, action, op) = match write {
            ItemWrite::Create { collection, data } => {
                reject_reserved(&data).map_err(gate_error_sync)?;
                let op = Operation::Create(CreateOp {
                    collection: collection.clone(),
                    items: vec![data],
                });
                (collection, Action::Create, op)
            }
            ItemWrite::Update {
                collection,
                key,
                data,
            } => {
                reject_reserved(&data).map_err(gate_error_sync)?;
                let op = Operation::Update(UpdateOp {
                    collection: collection.clone(),
                    target: Target::Id(key),
                    patch: data,
                });
                (collection, Action::Update, op)
            }
            ItemWrite::Delete { collection, key } => {
                let op = Operation::Delete(DeleteOp {
                    collection: collection.clone(),
                    target: Target::Id(key),
                });
                (collection, Action::Delete, op)
            }
            ItemWrite::Publish { .. } => unreachable!("handled above"),
        };
        match self
            .write_in(conn, snapshot, who, &collection, action, op, change_set)
            .await
        {
            Ok(out) => Ok(out.rows),
            Err(e) => Err(gate_error(e).await),
        }
    }

    async fn schema_applied(
        &self,
        conn: &mut PgConnection,
        who: &Accountability,
        change_set: Uuid,
        change: &Change,
        report: &ChangeReport,
    ) -> Result<(), GateError> {
        SchemaAudit {
            audit: self.audit(),
            who,
            change_set: Some(change_set),
        }
        .after_apply(conn, change, report)
        .await
        .map_err(|e| GateError {
            status: 500,
            code: "internal_error".into(),
            message: format!("activity log: {e}"),
        })
    }

    async fn event(
        &self,
        conn: &mut PgConnection,
        who: &Accountability,
        change_set: Uuid,
        event: Event,
        summary: Value,
    ) -> Result<(), GateError> {
        let activity = ActivityRecord::new(Actor::from_accountability(who), event.action())
            .item(CHANGE_SET_COLLECTION, change_set.to_string())
            .change_set(Some(change_set))
            .ip(who.ip.clone())
            .summary(summary);
        self.audit()
            .record(conn, activity, None)
            .await
            .map(|_| ())
            .map_err(|e| GateError {
                status: 500,
                code: "internal_error".into(),
                message: format!("activity log: {e}"),
            })
    }
}

/// The pseudo collection under which change set lifecycle activities are
/// keyed (`item_key` = the change set id).
pub const CHANGE_SET_COLLECTION: &str = "$change_sets";

/// The REST error envelope of an [`ApiError`], as a [`GateError`]: exactly
/// what a REST client would have seen for the same write.
pub async fn gate_error(e: ApiError) -> GateError {
    let resp = e.into_response();
    let status = resp.status().as_u16();
    let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    GateError {
        status,
        code: v["error"]["code"]
            .as_str()
            .unwrap_or("internal_error")
            .to_string(),
        message: v["error"]["message"]
            .as_str()
            .unwrap_or("internal error")
            .to_string(),
    }
}

/// [`gate_error`] for the errors raised before any I/O (always `Http`).
fn gate_error_sync(e: ApiError) -> GateError {
    match e {
        ApiError::Http {
            status,
            code,
            message,
            ..
        } => GateError {
            status: status.as_u16(),
            code: code.to_string(),
            message,
        },
        other => GateError {
            status: 400,
            code: "invalid_request".into(),
            message: format!("{other:?}"),
        },
    }
}

impl From<ChangeSetError> for ApiError {
    fn from(e: ChangeSetError) -> Self {
        let code = e.code();
        match e {
            ChangeSetError::Validation(m) => {
                ApiError::http(StatusCode::UNPROCESSABLE_ENTITY, code, m)
            }
            ChangeSetError::NotFound(m) => ApiError::http(StatusCode::NOT_FOUND, code, m),
            ChangeSetError::Forbidden(m) => ApiError::http(StatusCode::FORBIDDEN, code, m),
            ChangeSetError::ApprovalDenied { message, .. } => {
                ApiError::http(StatusCode::FORBIDDEN, code, message)
            }
            ChangeSetError::InvalidState(m) => ApiError::http(StatusCode::CONFLICT, code, m),
            ChangeSetError::Conflict { message, plan } => {
                ApiError::http(StatusCode::CONFLICT, code, message)
                    .with_details(json!({ "plan": plan }))
            }
            ChangeSetError::ApplyFailed {
                seq,
                code: c,
                message,
            } => ApiError::http(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                format!("the change set was not applied (everything was rolled back): {message}"),
            )
            .with_details(json!({ "seq": seq, "cause": c })),
            ChangeSetError::NotSupported(m) => ApiError::http(StatusCode::NOT_IMPLEMENTED, code, m),
            ChangeSetError::Database(d) => ApiError::Domain(ochna_core::Error::Database(d)),
            ChangeSetError::Internal(m) => ApiError::internal(m),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_actions_match_the_audit_constants() {
        use ochna_audit::actions;
        assert_eq!(Event::Propose.action(), actions::CHANGE_SET_PROPOSE);
        assert_eq!(Event::Approve.action(), actions::CHANGE_SET_APPROVE);
        assert_eq!(Event::Reject.action(), actions::CHANGE_SET_REJECT);
        assert_eq!(Event::Apply.action(), actions::CHANGE_SET_APPLY);
        assert_eq!(Event::Undo.action(), actions::CHANGE_SET_UNDO);
        for e in [
            Event::Propose,
            Event::Approve,
            Event::Reject,
            Event::Apply,
            Event::Undo,
        ] {
            assert!(ochna_audit::valid_action(e.action()));
        }
    }
}
