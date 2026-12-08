//! Parity helper: run the same logical operation through the REST adapter and
//! the SOAP adapter and compare what comes back.
//!
//! The helper knows both wire formats but owns no HTTP client: callers
//! implement [`Transport`] (an in-process router in the server tests, a real
//! HTTP client for a deployed node) and hand one transport per protocol, each
//! carrying its own credentials. A logical operation is a [`Call`], the same
//! type the SOAP adapter decodes requests into.
//!
//! ```text
//! let snapshot = node.service.snapshot();
//! let report = ochna_soap::parity::run(&rest, &soap, &snapshot, &call, SoapVersion::V11).await;
//! report.assert_equal();            // panics with both outcomes when they differ
//! ```
//!
//! What is compared ([`Outcome`]): the rows (full JSON, so field restrictions
//! and presets show), the total count, and for failures the REST error code
//! and HTTP status (a SOAP fault carries both in its `OchnaFault` detail).
//! Deletes compare as success or failure only: REST answers `204` without a
//! count.

use std::future::Future;

use ochna_query::{ItemVersion, Target, WorkflowOp, ir::Record};
use ochna_schema::SchemaSnapshot;
use serde_json::{Value, json};

use crate::{
    call::{Call, ListArgs, Reply},
    client::parse_response,
    encode::request_envelope,
    names::SoapVersion,
};

/// An HTTP request, as plain data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    /// Path and query, for example `/items/article?limit=5`.
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// An HTTP response, as plain data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpReply {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Sends requests to one node as one caller.
pub trait Transport {
    fn send(&self, request: HttpRequest) -> impl Future<Output = HttpReply> + Send;
}

/// The protocol-independent result of an operation.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Rows {
        rows: Vec<Record>,
        total_count: Option<u64>,
    },
    /// A delete that succeeded.
    Deleted,
    /// The error: the REST code and the REST HTTP status.
    Failed { status: u16, code: String },
}

/// Both outcomes of one operation.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub rest: Outcome,
    pub soap: Outcome,
}

impl Report {
    /// `Ok` when REST and SOAP agree, otherwise a description of the difference.
    pub fn compare(&self) -> Result<(), String> {
        if self.rest == self.soap {
            Ok(())
        } else {
            Err(format!(
                "REST and SOAP disagree\n  REST: {:?}\n  SOAP: {:?}",
                self.rest, self.soap
            ))
        }
    }

    /// Panic with both outcomes when they differ.
    pub fn assert_equal(&self) {
        if let Err(e) = self.compare() {
            panic!("{e}");
        }
    }
}

/// Run `call` through both protocols and report both outcomes. Writes are
/// executed twice (once per protocol): use [`rest_outcome`] and
/// [`soap_outcome`] separately when the second run would see different data.
pub async fn run<R: Transport, S: Transport>(
    rest: &R,
    soap: &S,
    snapshot: &SchemaSnapshot,
    call: &Call,
    version: SoapVersion,
) -> Report {
    let r = rest.send(rest_request(call)).await;
    let s = soap.send(soap_request(snapshot, call, version)).await;
    Report {
        rest: rest_outcome(call, &r),
        soap: soap_outcome(snapshot, call, &s),
    }
}

// ------------------------------------------------------------------ REST

fn percent(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn json_request(method: &str, path: String, body: Option<Value>) -> HttpRequest {
    HttpRequest {
        method: method.into(),
        path,
        headers: body
            .iter()
            .map(|_| ("content-type".to_string(), "application/json".to_string()))
            .collect(),
        body: body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
    }
}

fn csv_fields(fields: &[String]) -> String {
    percent(&fields.join(","))
}

/// The REST request for `call`.
pub fn rest_request(call: &Call) -> HttpRequest {
    let c = call.collection();
    match call {
        Call::List { args, .. } => {
            json_request("GET", format!("/items/{c}{}", list_query(args)), None)
        }
        Call::Get {
            id,
            fields,
            version,
            ..
        } => {
            let mut q = Vec::new();
            if let Some(f) = fields {
                q.push(format!("fields={}", csv_fields(f)));
            }
            if *version == ItemVersion::Draft {
                q.push("version=draft".to_string());
            }
            json_request("GET", format!("/items/{c}/{id}{}", query_string(&q)), None)
        }
        Call::Draft { id, .. } => json_request("GET", format!("/items/{c}/{id}/draft"), None),
        Call::Discard {
            id,
            expected_draft_version,
            ..
        } => json_request(
            "DELETE",
            format!(
                "/items/{c}/{id}/draft{}",
                expected_query(*expected_draft_version)
            ),
            None,
        ),
        Call::Create { items, .. } => json_request(
            "POST",
            format!("/items/{c}"),
            Some(Value::Array(
                items.iter().cloned().map(Value::Object).collect(),
            )),
        ),
        Call::Update {
            id,
            patch,
            expected_draft_version,
            ..
        } => json_request(
            "PATCH",
            format!("/items/{c}/{id}{}", expected_query(*expected_draft_version)),
            Some(Value::Object(patch.clone())),
        ),
        Call::Delete { id, .. } => json_request("DELETE", format!("/items/{c}/{id}"), None),
        Call::BulkUpdate { target, patch, .. } => {
            let mut body = target_json(target.as_ref());
            body["data"] = Value::Object(patch.clone());
            json_request("PATCH", format!("/items/{c}"), Some(body))
        }
        Call::BulkDelete { target, .. } => json_request(
            "DELETE",
            format!("/items/{c}"),
            Some(target_json(target.as_ref())),
        ),
        Call::Workflow { id, op, .. } => match op {
            WorkflowOp::Publish {
                expected_draft_version,
            } => json_request(
                "POST",
                format!(
                    "/items/{c}/{id}/publish{}",
                    expected_query(*expected_draft_version)
                ),
                None,
            ),
            WorkflowOp::Unpublish { archive } => json_request(
                "POST",
                format!(
                    "/items/{c}/{id}/unpublish{}",
                    if *archive { "?to=archived" } else { "" }
                ),
                None,
            ),
            WorkflowOp::Schedule {
                publish_at,
                unpublish_at,
            } => {
                let mut body = serde_json::Map::new();
                for (k, v) in [("publish_at", publish_at), ("unpublish_at", unpublish_at)] {
                    match v {
                        None => {}
                        Some(None) => {
                            body.insert(k.into(), Value::Null);
                        }
                        Some(Some(t)) => {
                            body.insert(k.into(), json!(t));
                        }
                    }
                }
                json_request(
                    "PUT",
                    format!("/items/{c}/{id}/schedule"),
                    Some(Value::Object(body)),
                )
            }
        },
    }
}

fn query_string(q: &[String]) -> String {
    if q.is_empty() {
        String::new()
    } else {
        format!("?{}", q.join("&"))
    }
}

fn expected_query(expected: Option<i64>) -> String {
    expected
        .map(|n| format!("?expected_draft_version={n}"))
        .unwrap_or_default()
}

fn target_json(target: Option<&Target>) -> Value {
    match target {
        None => json!({ "keys": [] }),
        Some(Target::Ids(ids)) => json!({ "keys": ids }),
        Some(Target::Id(id)) => json!({ "keys": [id] }),
        Some(Target::Filter(f)) => json!({ "filter": f.to_json() }),
    }
}

fn list_query(a: &ListArgs) -> String {
    let mut q: Vec<String> = Vec::new();
    if let Some(f) = &a.fields {
        q.push(format!("fields={}", csv_fields(f)));
    }
    if let Some(f) = &a.filter {
        q.push(format!("filter={}", percent(&f.to_json().to_string())));
    }
    if !a.sort.is_empty() {
        let keys: Vec<String> = a
            .sort
            .iter()
            .map(|s| format!("{}{}", if s.desc { "-" } else { "" }, s.field))
            .collect();
        q.push(format!("sort={}", percent(&keys.join(","))));
    }
    if let Some(l) = a.limit {
        q.push(format!("limit={l}"));
    }
    if a.offset > 0 {
        q.push(format!("offset={}", a.offset));
    }
    if a.total_count {
        q.push("meta=total_count".into());
    }
    if a.version == ItemVersion::Draft {
        q.push("version=draft".into());
    }
    query_string(&q)
}

/// Read a REST response to `call` as an [`Outcome`].
pub fn rest_outcome(call: &Call, reply: &HttpReply) -> Outcome {
    let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    if !(200..300).contains(&reply.status) {
        return Outcome::Failed {
            status: reply.status,
            code: body["error"]["code"]
                .as_str()
                .unwrap_or("<none>")
                .to_string(),
        };
    }
    if matches!(call, Call::Delete { .. } | Call::BulkDelete { .. }) {
        return Outcome::Deleted;
    }
    let rows = match &body["data"] {
        Value::Array(list) => list.iter().filter_map(|r| r.as_object().cloned()).collect(),
        Value::Object(row) => vec![row.clone()],
        _ => Vec::new(),
    };
    Outcome::Rows {
        rows,
        total_count: body["meta"]["total_count"].as_u64(),
    }
}

// ------------------------------------------------------------------ SOAP

/// The SOAP request for `call`.
pub fn soap_request(snapshot: &SchemaSnapshot, call: &Call, version: SoapVersion) -> HttpRequest {
    let mut headers = vec![(
        "content-type".to_string(),
        version.content_type().to_string(),
    )];
    if version == SoapVersion::V11 {
        headers.push(("soapaction".into(), "\"\"".into()));
    }
    HttpRequest {
        method: "POST".into(),
        path: "/soap".into(),
        headers,
        body: request_envelope(snapshot, call, version).into_bytes(),
    }
}

/// Read a SOAP response to `call` as an [`Outcome`].
pub fn soap_outcome(snapshot: &SchemaSnapshot, call: &Call, reply: &HttpReply) -> Outcome {
    match parse_response(snapshot, call.collection(), &reply.body) {
        Ok(Reply::Rows { rows, total_count }) => Outcome::Rows { rows, total_count },
        Ok(Reply::Deleted(_)) => Outcome::Deleted,
        Ok(Reply::Draft(info)) => Outcome::Rows {
            rows: vec![info],
            total_count: None,
        },
        Err(f) => Outcome::Failed {
            status: f.status,
            code: f.code,
        },
    }
}

#[cfg(test)]
mod tests {
    use ochna_query::{Filter, SortSpec};
    use uuid::Uuid;

    use super::*;

    #[test]
    fn rest_requests_mirror_the_items_api() {
        let list = rest_request(&Call::List {
            collection: "article".into(),
            args: ListArgs {
                fields: Some(vec!["title".into(), "views".into()]),
                filter: Some(Filter::from_json(&json!({"views": {"_gt": 1}})).unwrap()),
                sort: vec![SortSpec::desc("views"), SortSpec::asc("title")],
                limit: Some(5),
                offset: 10,
                total_count: true,
                version: ItemVersion::Published,
            },
        });
        assert_eq!(list.method, "GET");
        assert_eq!(
            list.path,
            "/items/article?fields=title%2Cviews&filter=%7B%22views%22%3A%7B%22_gt%22%3A1%7D%7D\
             &sort=-views%2Ctitle&limit=5&offset=10&meta=total_count"
        );
        let id = Uuid::nil();
        let del = rest_request(&Call::BulkDelete {
            collection: "article".into(),
            target: None,
        });
        assert_eq!(
            (del.method.as_str(), del.path.as_str()),
            ("DELETE", "/items/article")
        );
        assert_eq!(del.body, br#"{"keys":[]}"#);
        let get = rest_request(&Call::Get {
            collection: "article".into(),
            id,
            fields: None,
            version: ItemVersion::Published,
        });
        assert_eq!(get.path, format!("/items/article/{id}"));
    }

    #[test]
    fn outcomes_compare_rows_and_errors() {
        let call = Call::Delete {
            collection: "a".into(),
            id: Uuid::nil(),
        };
        let ok = HttpReply {
            status: 204,
            body: vec![],
        };
        assert_eq!(rest_outcome(&call, &ok), Outcome::Deleted);
        let err = HttpReply {
            status: 403,
            body: br#"{"error":{"code":"forbidden","message":"x"}}"#.to_vec(),
        };
        assert_eq!(
            rest_outcome(&call, &err),
            Outcome::Failed {
                status: 403,
                code: "forbidden".into()
            }
        );
        let report = Report {
            rest: Outcome::Deleted,
            soap: Outcome::Failed {
                status: 403,
                code: "forbidden".into(),
            },
        };
        assert!(report.compare().unwrap_err().contains("disagree"));
    }
}
