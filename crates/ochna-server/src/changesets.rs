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
use ochna_auth::{Accountability, Action};
use ochna_changeset::{ChangeSetError, GateError, ItemGate, ItemWrite};
use ochna_query::{CreateOp, DeleteOp, Operation, Record, Target, UpdateOp};
use ochna_schema::SchemaSnapshot;
use serde_json::{Value, json};
use sqlx::PgConnection;

use crate::{
    enforce::{Enforcer, reject_reserved},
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
    ) -> Result<Vec<Record>, GateError> {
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
        };
        match self
            .write_in(conn, snapshot, who, &collection, action, op)
            .await
        {
            Ok(out) => Ok(out.rows),
            Err(e) => Err(gate_error(e).await),
        }
    }
}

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
