//! A parity helper: run the same *logical* operation through REST and through
//! GraphQL and compare what comes back.
//!
//! The helper is transport-agnostic. A [`LogicalOp`] says what to do ("list
//! `article` where ..."); [`Parity`] renders it as a REST request and as a
//! GraphQL request, a [`Transport`] (in-process router, or HTTP against a live
//! server) sends both, and [`Outcome`]s are normalised to the same shape so
//! they can be compared: the rows, the total count, or the error code and
//! status. The cross-protocol conformance suite builds on this.
//!
//! ```no_run
//! # use ochna_graphql::parity::{ListOp, LogicalOp, Parity, Transport};
//! # use serde_json::json;
//! # async fn demo(transport: &dyn Transport, snapshot: ochna_schema::SchemaSnapshot) {
//! let parity = Parity::new(snapshot);
//! let op = LogicalOp::List(ListOp {
//!     collection: "article".into(),
//!     fields: parity.all_fields("article"),
//!     filter: Some(json!({"title": {"_icontains": "rust"}})),
//!     ..ListOp::default()
//! });
//! // Panics with both outcomes when REST and GraphQL differ.
//! let outcome = parity.assert_same(transport, &op).await;
//! # let _ = outcome;
//! # }
//! ```
//!
//! What is normalised (so that protocol idioms do not count as differences):
//!
//! * a `get` of a missing or invisible item is REST `404 not_found` and
//!   GraphQL `null`: both become `Ok(null)`;
//! * `delete` and bulk `delete` answer `204` in REST and the deleted item /
//!   a count in GraphQL: both become `Ok(null)` (the effect is compared by
//!   the follow-up reads a test makes);
//! * GraphQL cannot say "every readable field", so every operation names its
//!   `fields`; REST write responses (which always carry all readable fields)
//!   are projected onto them.
//!
//! A GraphQL response with any error is an error outcome: the code and status
//! of the first error (`extensions.code`, `extensions.status`).

use async_trait::async_trait;
use ochna_query::{SortSpec, WorkflowOp};
use ochna_schema::SchemaSnapshot;
use serde_json::{Map, Value as Json, json};

use crate::names::Names;

/// A REST request, transport independent.
#[derive(Debug, Clone, PartialEq)]
pub struct RestRequest {
    /// `GET`, `POST`, `PATCH`, `DELETE`.
    pub method: String,
    /// Path and query string, percent-encoded.
    pub path: String,
    pub body: Option<Json>,
}

/// What REST answered.
#[derive(Debug, Clone, PartialEq)]
pub struct RestReply {
    pub status: u16,
    /// The JSON body (`Null` for an empty one).
    pub body: Json,
}

/// A GraphQL request.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphqlRequest {
    pub query: String,
    pub variables: Json,
}

/// How a request reaches a server, with whatever credentials the caller
/// carries. Implemented by tests (an in-process router) and by the conformance
/// suite (HTTP).
#[async_trait]
pub trait Transport: Send + Sync {
    async fn rest(&self, req: RestRequest) -> RestReply;
    /// The full response body: `{"data": ..., "errors"?: [...]}`.
    async fn graphql(&self, req: GraphqlRequest) -> Json;
}

#[derive(Debug, Clone, Default)]
pub struct ListOp {
    pub collection: String,
    /// Fields to select (required: GraphQL has no "all readable").
    pub fields: Vec<String>,
    pub filter: Option<Json>,
    pub sort: Vec<SortSpec>,
    pub limit: Option<u32>,
    pub offset: Option<u64>,
    pub total_count: bool,
}

/// Which rows a bulk update or delete applies to.
#[derive(Debug, Clone)]
pub enum BulkTarget {
    Keys(Vec<String>),
    Filter(Json),
}

#[derive(Debug, Clone)]
pub enum LogicalOp {
    List(ListOp),
    Get {
        collection: String,
        id: String,
        fields: Vec<String>,
    },
    Create {
        collection: String,
        fields: Vec<String>,
        data: Json,
    },
    CreateMany {
        collection: String,
        fields: Vec<String>,
        data: Vec<Json>,
    },
    Update {
        collection: String,
        id: String,
        fields: Vec<String>,
        data: Json,
    },
    UpdateMany {
        collection: String,
        fields: Vec<String>,
        target: BulkTarget,
        data: Json,
    },
    Delete {
        collection: String,
        id: String,
    },
    DeleteMany {
        collection: String,
        target: BulkTarget,
    },
    /// Publish, unpublish or schedule one item of a collection with a content
    /// workflow (ADR-013). Answers the item, like an update.
    Workflow {
        collection: String,
        id: String,
        fields: Vec<String>,
        step: WorkflowOp,
    },
    /// `get` of the draft version (`?version=draft`, `version: DRAFT`; ADR-017).
    GetDraft {
        collection: String,
        id: String,
        fields: Vec<String>,
    },
    /// `list` of the draft versions.
    ListDraft(ListOp),
    /// `update` of one item with an optimistic check on its pending draft
    /// version (`expected_draft_version`; `Some(0)` expects none).
    UpdateExpect {
        collection: String,
        id: String,
        fields: Vec<String>,
        data: Json,
        expected_draft_version: Option<i64>,
    },
    /// What is pending on an item.
    DraftInfo {
        collection: String,
        id: String,
    },
    /// Discard the pending draft version of an item; answers the item.
    DiscardDraft {
        collection: String,
        id: String,
        fields: Vec<String>,
        expected_draft_version: Option<i64>,
    },
}

/// The normalised result of an operation.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Ok {
        /// The rows (an array), the row, or `null`.
        data: Json,
        total_count: Option<u64>,
    },
    Err {
        code: String,
        status: u16,
    },
}

/// Both outcomes of one operation.
#[derive(Debug, Clone)]
pub struct Comparison {
    pub rest: Outcome,
    pub graphql: Outcome,
}

impl Comparison {
    pub fn same(&self) -> bool {
        self.rest == self.graphql
    }
}

/// Renders operations for both protocols against one schema snapshot.
pub struct Parity {
    snapshot: SchemaSnapshot,
    names: Names,
}

impl Parity {
    pub fn new(snapshot: SchemaSnapshot) -> Self {
        let names = Names::for_snapshot(&snapshot);
        Parity { snapshot, names }
    }

    /// `id`, `created_at`, `updated_at` and every field of `collection`.
    pub fn all_fields(&self, collection: &str) -> Vec<String> {
        let mut out: Vec<String> = ochna_schema::ident::SYSTEM_COLUMNS
            .iter()
            .map(|s| s.to_string())
            .collect();
        if let Some(c) = self.snapshot.collection(collection) {
            out.extend(c.fields.iter().map(|f| f.name.clone()));
        }
        out
    }

    fn n(&self, collection: &str) -> &crate::names::CollectionNames {
        self.names
            .get(collection)
            .unwrap_or_else(|| panic!("parity: unknown collection '{collection}'"))
    }

    // ------------------------------------------------------------- REST

    pub fn rest_request(&self, op: &LogicalOp) -> RestRequest {
        let req = |method: &str, path: String, body: Option<Json>| RestRequest {
            method: method.into(),
            path,
            body,
        };
        match op {
            LogicalOp::List(l) | LogicalOp::ListDraft(l) => {
                let mut q = vec![format!("fields={}", enc(&l.fields.join(",")))];
                if let Some(f) = &l.filter {
                    q.push(format!("filter={}", enc(&f.to_string())));
                }
                if !l.sort.is_empty() {
                    let sort: Vec<String> = l
                        .sort
                        .iter()
                        .map(|s| format!("{}{}", if s.desc { "-" } else { "" }, s.field))
                        .collect();
                    q.push(format!("sort={}", enc(&sort.join(","))));
                }
                if let Some(n) = l.limit {
                    q.push(format!("limit={n}"));
                }
                if let Some(n) = l.offset {
                    q.push(format!("offset={n}"));
                }
                if l.total_count {
                    q.push("meta=total_count".into());
                }
                if matches!(op, LogicalOp::ListDraft(_)) {
                    q.push("version=draft".into());
                }
                req(
                    "GET",
                    format!("/items/{}?{}", l.collection, q.join("&")),
                    None,
                )
            }
            LogicalOp::GetDraft {
                collection,
                id,
                fields,
            } => req(
                "GET",
                format!(
                    "/items/{collection}/{}?fields={}&version=draft",
                    enc(id),
                    enc(&fields.join(","))
                ),
                None,
            ),
            LogicalOp::UpdateExpect {
                collection,
                id,
                data,
                expected_draft_version,
                ..
            } => req(
                "PATCH",
                format!(
                    "/items/{collection}/{}{}",
                    enc(id),
                    expected_query(*expected_draft_version)
                ),
                Some(data.clone()),
            ),
            LogicalOp::DraftInfo { collection, id } => req(
                "GET",
                format!("/items/{collection}/{}/draft", enc(id)),
                None,
            ),
            LogicalOp::DiscardDraft {
                collection,
                id,
                expected_draft_version,
                ..
            } => req(
                "DELETE",
                format!(
                    "/items/{collection}/{}/draft{}",
                    enc(id),
                    expected_query(*expected_draft_version)
                ),
                None,
            ),
            LogicalOp::Get {
                collection,
                id,
                fields,
            } => req(
                "GET",
                format!(
                    "/items/{collection}/{}?fields={}",
                    enc(id),
                    enc(&fields.join(","))
                ),
                None,
            ),
            LogicalOp::Create {
                collection, data, ..
            } => req("POST", format!("/items/{collection}"), Some(data.clone())),
            LogicalOp::CreateMany {
                collection, data, ..
            } => req(
                "POST",
                format!("/items/{collection}"),
                Some(Json::Array(data.clone())),
            ),
            LogicalOp::Update {
                collection,
                id,
                data,
                ..
            } => req(
                "PATCH",
                format!("/items/{collection}/{}", enc(id)),
                Some(data.clone()),
            ),
            LogicalOp::UpdateMany {
                collection,
                target,
                data,
                ..
            } => {
                let mut body = target_json(target);
                body["data"] = data.clone();
                req("PATCH", format!("/items/{collection}"), Some(body))
            }
            LogicalOp::Delete { collection, id } => {
                req("DELETE", format!("/items/{collection}/{}", enc(id)), None)
            }
            LogicalOp::DeleteMany { collection, target } => req(
                "DELETE",
                format!("/items/{collection}"),
                Some(target_json(target)),
            ),
            LogicalOp::Workflow {
                collection,
                id,
                step,
                ..
            } => {
                let id = enc(id);
                match step {
                    WorkflowOp::Publish {
                        expected_draft_version,
                    } => req(
                        "POST",
                        format!(
                            "/items/{collection}/{id}/publish{}",
                            expected_query(*expected_draft_version)
                        ),
                        None,
                    ),
                    WorkflowOp::Unpublish { archive } => req(
                        "POST",
                        format!(
                            "/items/{collection}/{id}/unpublish{}",
                            if *archive { "?to=archived" } else { "" }
                        ),
                        None,
                    ),
                    WorkflowOp::Schedule {
                        publish_at,
                        unpublish_at,
                    } => {
                        let mut body = Map::new();
                        for (k, v) in [("publish_at", publish_at), ("unpublish_at", unpublish_at)] {
                            match v {
                                None => {}
                                Some(None) => {
                                    body.insert(k.into(), Json::Null);
                                }
                                Some(Some(t)) => {
                                    body.insert(k.into(), json!(t));
                                }
                            }
                        }
                        req(
                            "PUT",
                            format!("/items/{collection}/{id}/schedule"),
                            Some(Json::Object(body)),
                        )
                    }
                }
            }
        }
    }

    // ---------------------------------------------------------- GraphQL

    pub fn graphql_request(&self, op: &LogicalOp) -> GraphqlRequest {
        let sel = |fields: &[String]| fields.join(" ");
        match op {
            LogicalOp::List(l) | LogicalOp::ListDraft(l) => {
                let n = self.n(&l.collection);
                let version = if matches!(op, LogicalOp::ListDraft(_)) {
                    ", version: DRAFT"
                } else {
                    ""
                };
                let mut vars = Map::new();
                if let Some(f) = &l.filter {
                    vars.insert("filter".into(), f.clone());
                }
                if !l.sort.is_empty() {
                    vars.insert(
                        "sort".into(),
                        l.sort
                            .iter()
                            .map(|s| {
                                json!({"field": s.field, "direction": if s.desc { "DESC" } else { "ASC" }})
                            })
                            .collect(),
                    );
                }
                if let Some(v) = l.limit {
                    vars.insert("limit".into(), json!(v));
                }
                if let Some(v) = l.offset {
                    vars.insert("offset".into(), json!(v));
                }
                let query = format!(
                    "query($filter: {f}, $sort: [{s}!], $limit: Int, $offset: Int) {{ {list}(filter: $filter, sort: $sort, limit: $limit, offset: $offset{version}) {{ items {{ {fields} }}{count} }} }}",
                    f = n.filter,
                    s = n.sort,
                    list = n.list,
                    fields = sel(&l.fields),
                    count = if l.total_count { " total_count" } else { "" },
                );
                GraphqlRequest {
                    query,
                    variables: Json::Object(vars),
                }
            }
            LogicalOp::Get {
                collection,
                id,
                fields,
            } => {
                let n = self.n(collection);
                GraphqlRequest {
                    query: format!(
                        "query($id: UUID!) {{ {}(id: $id) {{ {} }} }}",
                        n.get,
                        sel(fields)
                    ),
                    variables: json!({ "id": id }),
                }
            }
            LogicalOp::GetDraft {
                collection,
                id,
                fields,
            } => {
                let n = self.n(collection);
                GraphqlRequest {
                    query: format!(
                        "query($id: UUID!) {{ {}(id: $id, version: DRAFT) {{ {} }} }}",
                        n.get,
                        sel(fields)
                    ),
                    variables: json!({ "id": id }),
                }
            }
            LogicalOp::UpdateExpect {
                collection,
                id,
                fields,
                data,
                expected_draft_version,
            } => {
                let n = self.n(collection);
                GraphqlRequest {
                    query: format!(
                        "mutation($id: UUID!, $data: {}!, $expected: BigInt) {{ {}(id: $id, data: $data, expected_draft_version: $expected) {{ {} }} }}",
                        n.update_input,
                        n.update,
                        sel(fields)
                    ),
                    variables: json!({ "id": id, "data": data, "expected": expected_draft_version }),
                }
            }
            LogicalOp::DraftInfo { collection, id } => GraphqlRequest {
                query: format!(
                    "query($id: UUID!) {{ {}(id: $id) {{ id version created_at updated_at created_by updated_by changed_fields }} }}",
                    self.draft_root(collection)
                ),
                variables: json!({ "id": id }),
            },
            LogicalOp::DiscardDraft {
                collection,
                id,
                fields,
                expected_draft_version,
            } => GraphqlRequest {
                query: format!(
                    "mutation($id: UUID!, $expected: BigInt) {{ {}(id: $id, expected_draft_version: $expected) {{ {} }} }}",
                    self.discard_root(collection),
                    sel(fields)
                ),
                variables: json!({ "id": id, "expected": expected_draft_version }),
            },
            LogicalOp::Create {
                collection,
                fields,
                data,
            } => {
                let n = self.n(collection);
                GraphqlRequest {
                    query: format!(
                        "mutation($data: {}!) {{ {}(data: $data) {{ {} }} }}",
                        n.create_input,
                        n.create,
                        sel(fields)
                    ),
                    variables: json!({ "data": data }),
                }
            }
            LogicalOp::CreateMany {
                collection,
                fields,
                data,
            } => {
                let n = self.n(collection);
                GraphqlRequest {
                    query: format!(
                        "mutation($data: [{}!]!) {{ {}(data: $data) {{ {} }} }}",
                        n.create_input,
                        n.create_many,
                        sel(fields)
                    ),
                    variables: json!({ "data": data }),
                }
            }
            LogicalOp::Update {
                collection,
                id,
                fields,
                data,
            } => {
                let n = self.n(collection);
                GraphqlRequest {
                    query: format!(
                        "mutation($id: UUID!, $data: {}!) {{ {}(id: $id, data: $data) {{ {} }} }}",
                        n.update_input,
                        n.update,
                        sel(fields)
                    ),
                    variables: json!({ "id": id, "data": data }),
                }
            }
            LogicalOp::UpdateMany {
                collection,
                fields,
                target,
                data,
            } => {
                let n = self.n(collection);
                let mut vars = json!({ "data": data });
                vars[target_key(target)] = target_value(target);
                GraphqlRequest {
                    query: format!(
                        "mutation($keys: [UUID!], $filter: {}, $data: {}!) {{ {}(keys: $keys, filter: $filter, data: $data) {{ {} }} }}",
                        n.filter,
                        n.update_input,
                        n.update_many,
                        sel(fields)
                    ),
                    variables: vars,
                }
            }
            LogicalOp::Delete { collection, id } => {
                let n = self.n(collection);
                GraphqlRequest {
                    query: format!("mutation($id: UUID!) {{ {}(id: $id) {{ id }} }}", n.delete),
                    variables: json!({ "id": id }),
                }
            }
            LogicalOp::DeleteMany { collection, target } => {
                let n = self.n(collection);
                let mut vars = json!({});
                vars[target_key(target)] = target_value(target);
                GraphqlRequest {
                    query: format!(
                        "mutation($keys: [UUID!], $filter: {}) {{ {}(keys: $keys, filter: $filter) }}",
                        n.filter, n.delete_many
                    ),
                    variables: vars,
                }
            }
            LogicalOp::Workflow {
                collection,
                id,
                fields,
                step,
            } => {
                let root = self.workflow_root(collection, step);
                let (decl, args, vars) = match step {
                    WorkflowOp::Publish {
                        expected_draft_version,
                    } => (
                        ", $expected: BigInt".to_string(),
                        ", expected_draft_version: $expected".to_string(),
                        json!({ "id": id, "expected": expected_draft_version }),
                    ),
                    WorkflowOp::Unpublish { archive } => (
                        ", $archive: Boolean".to_string(),
                        ", archive: $archive".to_string(),
                        json!({ "id": id, "archive": archive }),
                    ),
                    WorkflowOp::Schedule {
                        publish_at,
                        unpublish_at,
                    } => {
                        // An absent variable leaves the date alone, `null` clears it.
                        let mut vars = json!({ "id": id });
                        let (mut decl, mut args) = (String::new(), String::new());
                        for (k, v) in [("publish_at", publish_at), ("unpublish_at", unpublish_at)] {
                            if let Some(v) = v {
                                decl.push_str(&format!(", ${k}: DateTime"));
                                args.push_str(&format!(", {k}: ${k}"));
                                vars[k] = json!(v);
                            }
                        }
                        (decl, args, vars)
                    }
                };
                GraphqlRequest {
                    query: format!(
                        "mutation($id: UUID!{decl}) {{ {root}(id: $id{args}) {{ {} }} }}",
                        sel(fields)
                    ),
                    variables: vars,
                }
            }
        }
    }

    /// The root field of a workflow step. A collection without a workflow has
    /// none: the conventional name is used, which the server then refuses.
    fn workflow_root(&self, collection: &str, step: &WorkflowOp) -> String {
        let w = self.n(collection).workflow.as_ref();
        match step {
            WorkflowOp::Publish { .. } => {
                w.map_or_else(|| format!("publish_{collection}"), |w| w.publish.clone())
            }
            WorkflowOp::Unpublish { .. } => w.map_or_else(
                || format!("unpublish_{collection}"),
                |w| w.unpublish.clone(),
            ),
            WorkflowOp::Schedule { .. } => {
                w.map_or_else(|| format!("schedule_{collection}"), |w| w.schedule.clone())
            }
        }
    }

    fn draft_root(&self, collection: &str) -> String {
        self.n(collection)
            .workflow
            .as_ref()
            .map_or_else(|| format!("{collection}_draft"), |w| w.draft.clone())
    }

    fn discard_root(&self, collection: &str) -> String {
        self.n(collection).workflow.as_ref().map_or_else(
            || format!("discard_draft_{collection}"),
            |w| w.discard.clone(),
        )
    }

    // ---------------------------------------------------- normalisation

    /// Normalise a REST reply for `op`.
    pub fn rest_outcome(&self, op: &LogicalOp, reply: &RestReply) -> Outcome {
        if reply.status >= 400 {
            let code = reply.body["error"]["code"]
                .as_str()
                .unwrap_or("<no error code>")
                .to_string();
            // A missing / invisible item is `null` in GraphQL.
            if matches!(op, LogicalOp::Get { .. } | LogicalOp::GetDraft { .. })
                && reply.status == 404
                && code == "not_found"
            {
                return Outcome::Ok {
                    data: Json::Null,
                    total_count: None,
                };
            }
            return Outcome::Err {
                code,
                status: reply.status,
            };
        }
        let project = |row: &Json, fields: &[String]| -> Json {
            let mut m = Map::new();
            for f in fields {
                if let Some(v) = row.get(f) {
                    m.insert(f.clone(), v.clone());
                }
            }
            Json::Object(m)
        };
        let data = &reply.body["data"];
        let (data, total_count) = match op {
            LogicalOp::List(_)
            | LogicalOp::Get { .. }
            | LogicalOp::ListDraft(_)
            | LogicalOp::GetDraft { .. }
            | LogicalOp::DraftInfo { .. } => {
                (data.clone(), reply.body["meta"]["total_count"].as_u64())
            }
            LogicalOp::Create { fields, .. }
            | LogicalOp::Update { fields, .. }
            | LogicalOp::UpdateExpect { fields, .. }
            | LogicalOp::DiscardDraft { fields, .. }
            | LogicalOp::Workflow { fields, .. } => (project(data, fields), None),
            LogicalOp::CreateMany { fields, .. } | LogicalOp::UpdateMany { fields, .. } => (
                Json::Array(
                    data.as_array()
                        .map(|rows| rows.iter().map(|r| project(r, fields)).collect())
                        .unwrap_or_default(),
                ),
                None,
            ),
            LogicalOp::Delete { .. } | LogicalOp::DeleteMany { .. } => (Json::Null, None),
        };
        Outcome::Ok { data, total_count }
    }

    /// Normalise a GraphQL response body for `op`.
    pub fn graphql_outcome(&self, op: &LogicalOp, body: &Json) -> Outcome {
        if let Some(first) = body["errors"].as_array().and_then(|e| e.first()) {
            return Outcome::Err {
                code: first["extensions"]["code"]
                    .as_str()
                    .unwrap_or("<no error code>")
                    .to_string(),
                status: first["extensions"]["status"]
                    .as_u64()
                    .and_then(|s| u16::try_from(s).ok())
                    .unwrap_or(0),
            };
        }
        let d = &body["data"];
        let (data, total_count) = match op {
            LogicalOp::List(l) | LogicalOp::ListDraft(l) => {
                let page = &d[&self.n(&l.collection).list];
                (page["items"].clone(), page["total_count"].as_u64())
            }
            LogicalOp::Get { collection, .. } | LogicalOp::GetDraft { collection, .. } => {
                (d[&self.n(collection).get].clone(), None)
            }
            LogicalOp::UpdateExpect { collection, .. } => {
                (d[&self.n(collection).update].clone(), None)
            }
            LogicalOp::DraftInfo { collection, .. } => {
                (d[&self.draft_root(collection)].clone(), None)
            }
            LogicalOp::DiscardDraft { collection, .. } => {
                (d[&self.discard_root(collection)].clone(), None)
            }
            LogicalOp::Create { collection, .. } => (d[&self.n(collection).create].clone(), None),
            LogicalOp::CreateMany { collection, .. } => {
                (d[&self.n(collection).create_many].clone(), None)
            }
            LogicalOp::Update { collection, .. } => (d[&self.n(collection).update].clone(), None),
            LogicalOp::UpdateMany { collection, .. } => {
                (d[&self.n(collection).update_many].clone(), None)
            }
            LogicalOp::Delete { .. } | LogicalOp::DeleteMany { .. } => (Json::Null, None),
            LogicalOp::Workflow {
                collection, step, ..
            } => (d[&self.workflow_root(collection, step)].clone(), None),
        };
        Outcome::Ok { data, total_count }
    }

    // ------------------------------------------------------------- run

    /// Run `op` through both protocols.
    pub async fn run(&self, t: &dyn Transport, op: &LogicalOp) -> Comparison {
        let rest = t.rest(self.rest_request(op)).await;
        let graphql = t.graphql(self.graphql_request(op)).await;
        Comparison {
            rest: self.rest_outcome(op, &rest),
            graphql: self.graphql_outcome(op, &graphql),
        }
    }

    /// Like [`Parity::run`] for operations with effects that cannot run twice
    /// on one fixture (a delete, say): REST executes `rest_op` and GraphQL
    /// `graphql_op`, the same logical operation on two equivalent fixtures
    /// (for instance two identical rows).
    pub async fn run_pair(
        &self,
        t: &dyn Transport,
        rest_op: &LogicalOp,
        graphql_op: &LogicalOp,
    ) -> Comparison {
        let rest = t.rest(self.rest_request(rest_op)).await;
        let graphql = t.graphql(self.graphql_request(graphql_op)).await;
        Comparison {
            rest: self.rest_outcome(rest_op, &rest),
            graphql: self.graphql_outcome(graphql_op, &graphql),
        }
    }

    /// Run `op` through both protocols and panic with both outcomes when they
    /// differ. Returns the (common) outcome.
    ///
    /// Note for operations with effects: both protocols execute the operation,
    /// so a `create` runs twice (REST, then GraphQL). Use [`Parity::run`] with
    /// separate fixtures, or compare effects with follow-up reads.
    pub async fn assert_same(&self, t: &dyn Transport, op: &LogicalOp) -> Outcome {
        let c = self.run(t, op).await;
        assert!(
            c.same(),
            "REST and GraphQL disagree on {op:?}\n  REST:    {:?}\n  GraphQL: {:?}",
            c.rest,
            c.graphql
        );
        c.rest
    }
}

fn target_key(t: &BulkTarget) -> &'static str {
    match t {
        BulkTarget::Keys(_) => "keys",
        BulkTarget::Filter(_) => "filter",
    }
}

fn target_value(t: &BulkTarget) -> Json {
    match t {
        BulkTarget::Keys(k) => json!(k),
        BulkTarget::Filter(f) => f.clone(),
    }
}

fn target_json(t: &BulkTarget) -> Json {
    json!({ target_key(t): target_value(t) })
}

fn expected_query(expected: Option<i64>) -> String {
    expected
        .map(|n| format!("?expected_draft_version={n}"))
        .unwrap_or_default()
}

/// Percent-encode a query-string component.
pub fn enc(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b',' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use ochna_schema::{CollectionDef, FieldDef, FieldType};

    use super::*;

    fn parity() -> Parity {
        Parity::new(SchemaSnapshot::new(
            1,
            [CollectionDef::new(
                "article",
                vec![FieldDef::new("title", FieldType::String)],
            )],
        ))
    }

    #[test]
    fn list_renders_for_both_protocols() {
        let p = parity();
        let op = LogicalOp::List(ListOp {
            collection: "article".into(),
            fields: p.all_fields("article"),
            filter: Some(json!({"title": {"_eq": "a b"}})),
            sort: vec![SortSpec::desc("title")],
            limit: Some(5),
            total_count: true,
            ..ListOp::default()
        });
        let r = p.rest_request(&op);
        assert_eq!(r.method, "GET");
        assert!(
            r.path
                .starts_with("/items/article?fields=id,created_at,updated_at,title&filter="),
            "{}",
            r.path
        );
        assert!(
            r.path.contains("sort=-title")
                && r.path.contains("limit=5")
                && r.path.contains("meta=total_count")
        );
        let g = p.graphql_request(&op);
        assert!(
            g.query.contains("article_list(filter: $filter"),
            "{}",
            g.query
        );
        assert_eq!(g.variables["sort"][0]["direction"], "DESC");
        assert_eq!(g.variables["limit"], 5);
    }

    #[test]
    fn outcomes_normalise() {
        let p = parity();
        let get = LogicalOp::Get {
            collection: "article".into(),
            id: "x".into(),
            fields: vec!["id".into()],
        };
        let rest = p.rest_outcome(
            &get,
            &RestReply {
                status: 404,
                body: json!({"error": {"code": "not_found"}}),
            },
        );
        let gql = p.graphql_outcome(&get, &json!({"data": {"article": null}}));
        assert_eq!(rest, gql);
        let forbidden = p.graphql_outcome(
            &get,
            &json!({"data": null, "errors": [{"message": "m", "extensions": {"code": "forbidden", "status": 403}}]}),
        );
        assert_eq!(
            forbidden,
            Outcome::Err {
                code: "forbidden".into(),
                status: 403
            }
        );
    }

    #[test]
    fn rest_writes_are_projected_onto_the_selected_fields() {
        let p = parity();
        let op = LogicalOp::Create {
            collection: "article".into(),
            fields: vec!["title".into()],
            data: json!({"title": "t"}),
        };
        let o = p.rest_outcome(
            &op,
            &RestReply {
                status: 201,
                body: json!({"data": {"id": "1", "title": "t"}}),
            },
        );
        assert_eq!(
            o,
            Outcome::Ok {
                data: json!({"title": "t"}),
                total_count: None
            }
        );
    }
}
