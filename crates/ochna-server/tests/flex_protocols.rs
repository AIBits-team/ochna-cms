//! GraphQL, SOAP and OpenAPI on a flex collection. These adapters are generated
//! from the schema snapshot and go through the same enforcement point as REST,
//! so a flex collection should behave like a typed one. Each test runs the same
//! operations against a typed and a flex collection with the same fields and
//! the same permissions and compares the answers.

mod common;

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, StatusCode},
};
use common::*;
use ochna_query::{Filter, SortSpec};
use ochna_schema::SchemaSnapshot;
use ochna_soap::{
    Call, Fault, ListArgs, Reply, SoapVersion,
    client::parse_response,
    parity::{self, HttpReply, HttpRequest, Outcome, Transport},
};
use serde_json::{Value, json};
use uuid::Uuid;

const FIELDS: &str = r#"[
    {"name": "title", "type": "string", "nullable": false},
    {"name": "body", "type": "text"},
    {"name": "views", "type": "integer", "nullable": false, "default": 0},
    {"name": "owner", "type": "uuid"},
    {"name": "status", "type": "string"},
    {"name": "price", "type": "decimal"},
    {"name": "meta", "type": "json"}
]"#;

/// `ptyped` and `pflex`, same fields; an `author` role with row/field scopes
/// on both; one author user.
async fn setup() -> (Env, String, Client) {
    let env = Env::with_flex().await;
    let fields: Value = serde_json::from_str(FIELDS).unwrap();
    env.collection("ptyped", fields.clone()).await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "pflex", "mode": "flex", "fields": fields}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let role = env.role("author").await;
    let mut perms = Vec::new();
    for c in ["ptyped", "pflex"] {
        perms.extend([
            json!({"collection": c, "action": "read", "fields": ["title", "views", "status", "owner"],
                   "filter": {"owner": "$CURRENT_USER"}}),
            json!({"collection": c, "action": "create", "fields": ["title", "status"],
                   "presets": {"owner": "$CURRENT_USER"}, "filter": {"owner": "$CURRENT_USER"},
                   "validation": {"status": {"_in": ["draft", "review"]}}}),
            json!({"collection": c, "action": "update", "fields": ["title", "status"],
                   "filter": {"owner": "$CURRENT_USER"},
                   "validation": {"status": {"_in": ["draft", "review"]}}}),
            json!({"collection": c, "action": "delete",
                   "filter": {"owner": "$CURRENT_USER", "status": "draft"}}),
        ]);
    }
    env.permissions(&role, Value::Array(perms)).await;
    let (alice_id, alice) = env.user("alice", Some(&role)).await;
    (env, alice_id, alice)
}

/// Replace ids and timestamps so two runs can be compared.
fn norm(v: &Value, coll: &str, ids: &mut Vec<String>) -> Value {
    match v {
        Value::String(s) => {
            if Uuid::parse_str(s).is_ok() {
                let i = ids.iter().position(|x| x == s).unwrap_or_else(|| {
                    ids.push(s.clone());
                    ids.len() - 1
                });
                json!(format!("<id{i}>"))
            } else {
                json!(s.replace(coll, "COLL"))
            }
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| norm(x, coll, ids)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| {
                    let n = if k == "created_at" || k == "updated_at" {
                        json!("<ts>")
                    } else {
                        norm(x, coll, ids)
                    };
                    (k.clone(), n)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

// ------------------------------------------------------------------ GraphQL

async fn gql(c: &Client, q: &str) -> (StatusCode, Value) {
    c.post("/graphql", json!({"query": q})).await
}

fn titles(items: &Value) -> Vec<String> {
    items
        .as_array()
        .unwrap_or_else(|| panic!("not an array: {items}"))
        .iter()
        .map(|r| r["title"].as_str().unwrap_or("<none>").to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn graphql_serves_flex_collections() {
    let (env, alice_id, alice) = setup().await;
    let a = &env.admin;

    // admin: create, list with filter/sort/paging/total, get, update, delete
    let d = gql(
        a,
        r#"mutation { create_pflex_many(data: [
             {title: "one", views: 10, status: "published", price: "1.50", meta: {k: [1]}},
             {title: "two", views: 20, status: "draft"},
             {title: "three", views: 30, status: "draft"}]) { id title views price meta } }"#,
    )
    .await;
    assert_eq!(d.0, StatusCode::OK, "{}", d.1);
    assert!(d.1.get("errors").is_none(), "{}", d.1);
    assert_eq!(
        titles(&d.1["data"]["create_pflex_many"]),
        ["one", "two", "three"]
    );
    assert_eq!(d.1["data"]["create_pflex_many"][0]["price"], "1.50");
    assert_eq!(
        d.1["data"]["create_pflex_many"][0]["meta"],
        json!({"k": [1]})
    );
    let one = d.1["data"]["create_pflex_many"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (s, b) = gql(
        a,
        r#"{ pflex_list(filter: {status: {_eq: "draft"}}, sort: [{field: views, direction: DESC}],
                       limit: 1, offset: 1) { items { title views } total_count } }"#,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(b.get("errors").is_none(), "{b}");
    assert_eq!(titles(&b["data"]["pflex_list"]["items"]), ["two"]);
    assert_eq!(b["data"]["pflex_list"]["total_count"], 2);

    let (_, b) = gql(
        a,
        &format!(r#"{{ pflex(id: "{one}") {{ title status price }} }}"#),
    )
    .await;
    assert_eq!(b["data"]["pflex"]["title"], "one");
    let (_, b) = gql(
        a,
        &format!(
            r#"mutation {{ update_pflex(id: "{one}", data: {{views: 11, status: null}}) {{ views status }} }}"#
        ),
    )
    .await;
    assert_eq!(
        b["data"]["update_pflex"],
        json!({"views": 11, "status": null}),
        "{b}"
    );
    let (_, b) = gql(
        a,
        r#"mutation { update_pflex_many(filter: {status: {_eq: "draft"}}, data: {body: "x"}) { title body } }"#,
    )
    .await;
    assert_eq!(titles(&b["data"]["update_pflex_many"]).len(), 2, "{b}");
    let (_, b) = gql(
        a,
        &format!(r#"mutation {{ delete_pflex(id: "{one}") {{ id }} }}"#),
    )
    .await;
    assert!(b.get("errors").is_none(), "{b}");
    let (_, b) = gql(a, "{ pflex_list { total_count } }").await;
    assert_eq!(b["data"]["pflex_list"]["total_count"], 2);

    // errors have the REST codes
    for (q, code) in [
        (
            r#"mutation { create_pflex(data: {views: 1}) { id } }"#,
            "missing_field",
        ),
        (
            r#"mutation { create_pflex(data: {title: "x", views: null}) { id } }"#,
            "invalid_value",
        ),
        (
            r#"{ pflex_list(limit: 1001) { items { id } } }"#,
            "limit_exceeded",
        ),
    ] {
        let (s, b) = gql(a, q).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["errors"][0]["extensions"]["code"], code, "{q}: {b}");
    }

    // the same operations as the author on the typed and on the flex collection
    // give the same answers (the scope applies to flex as it does to typed)
    let steps = [
        r#"mutation { create_COLL(data: {title: "mine", status: "draft"}) { title owner status } }"#,
        r#"mutation { create_COLL(data: {title: "bad", status: "published"}) { title } }"#,
        r#"mutation { create_COLL(data: {title: "forged", status: "draft", owner: "OWNER"}) { title } }"#,
        r#"mutation { create_COLL(data: {title: "n", status: "draft", views: 5}) { title } }"#,
        r#"mutation { create_COLL_many(data: [{title: "m1", status: "draft"}, {title: "m2", status: "review"}]) { title owner } }"#,
        r#"mutation { create_COLL_many(data: [{title: "m3", status: "draft"}, {title: "m4", status: "published"}]) { title } }"#,
        r#"{ COLL_list(sort: [{field: title}]) { items { title views status owner } total_count } }"#,
        r#"{ COLL_list(filter: {status: {_eq: "draft"}}, sort: [{field: title}]) { items { title } total_count } }"#,
        r#"{ COLL_list { items { title body } } }"#,
        r#"{ COLL_list(filter: {body: {_null: true}}) { items { title } } }"#,
        r#"{ COLL_list(sort: [{field: price}]) { items { title } } }"#,
        r#"mutation { update_COLL_many(filter: {status: {_eq: "draft"}}, data: {status: "review"}) { title status } }"#,
        r#"mutation { update_COLL_many(filter: {status: {_eq: "review"}}, data: {status: "published"}) { title } }"#,
        r#"mutation { update_COLL_many(filter: {status: {_eq: "review"}}, data: {views: 1}) { title } }"#,
        r#"mutation { delete_COLL_many(filter: {status: {_eq: "draft"}}) }"#,
        r#"mutation { delete_COLL_many(filter: {status: {_eq: "review"}}) }"#,
        r#"{ COLL_list(sort: [{field: title}]) { items { title status } total_count } }"#,
    ];
    let (_, left) = a.get("/items/pflex?fields=id").await;
    let keys: Vec<Value> = left["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].clone())
        .collect();
    let (s, b) = a.delete_with("/items/pflex", json!({"keys": keys})).await;
    assert!(s.is_success(), "{s} {b}");
    let mut logs: Vec<Vec<String>> = Vec::new();
    for coll in ["ptyped", "pflex"] {
        let mut ids = vec![alice_id.clone()];
        let mut log = Vec::new();
        for (i, q) in steps.iter().enumerate() {
            let q = q
                .replace("COLL", coll)
                .replace("OWNER", &Uuid::new_v4().to_string());
            let (s, mut b) = gql(&alice, &q).await;
            if q.contains("update_") {
                // the order of rows in a bulk write response is not specified
                if let Some(rows) = b["data"][format!("update_{coll}_many")].as_array_mut() {
                    rows.sort_by_key(|r| r["title"].to_string());
                }
            }
            log.push(format!("{i}: {s} {}", norm(&b, coll, &mut ids)).replace(coll, "COLL"));
        }
        // and what is stored, as the administrator sees it
        let (_, b) = gql(
            a,
            &format!("{{ {coll}_list(sort: [{{field: title}}]) {{ items {{ title status owner views }} total_count }} }}"),
        )
        .await;
        log.push(format!("stored: {}", norm(&b, coll, &mut ids)).replace(coll, "COLL"));
        logs.push(log);
    }
    for (i, (t, f)) in logs[0].iter().zip(&logs[1]).enumerate() {
        assert_eq!(t, f, "step {i} differs between typed and flex");
    }
    let all = logs[0].join("\n");
    assert!(all.contains("validation_failed"), "{all}");
    assert!(all.contains("field_not_allowed"), "{all}");
    env.cleanup().await;
}

// ------------------------------------------------------------------ SOAP

struct Wire(Client);

impl Transport for Wire {
    async fn send(&self, req: HttpRequest) -> HttpReply {
        let headers: Vec<(&str, &str)> = req
            .headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let r = self
            .0
            .request(
                Method::from_bytes(req.method.as_bytes()).unwrap(),
                &req.path,
                &headers,
                Body::from(req.body),
            )
            .await;
        HttpReply {
            status: r.status.as_u16(),
            body: r.body,
        }
    }
}

async fn soap(env: &Env, who: &Client, call: &Call, v: SoapVersion) -> Result<Reply, Fault> {
    let snap: Arc<SchemaSnapshot> = env.node.service.snapshot();
    let req = parity::soap_request(&snap, call, v);
    let reply = Wire(who.clone()).send(req).await;
    parse_response(&snap, call.collection(), &reply.body)
}

fn rec(v: Value) -> ochna_query::Record {
    v.as_object().cloned().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn soap_serves_flex_collections_and_agrees_with_rest() {
    let (env, _alice_id, alice) = setup().await;
    let admin = env.admin.clone();

    // the WSDL has the operations of a flex collection
    let r = admin
        .request(
            Method::GET,
            "/soap?wsdl",
            &[("host", "cms.test")],
            Body::empty(),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let wsdl = String::from_utf8(r.body).unwrap();
    for op in [
        "list_pflex",
        "get_pflex",
        "create_pflex",
        "update_pflex",
        "delete_pflex",
        "bulkUpdate_pflex",
        "bulkDelete_pflex",
    ] {
        assert!(wsdl.contains(&format!("name=\"{op}\"")), "{op}");
    }

    for v in [SoapVersion::V11, SoapVersion::V12] {
        let tag = format!("{v:?}");
        let made = soap(
            &env,
            &admin,
            &Call::Create {
                collection: "pflex".into(),
                items: vec![
                    rec(
                        json!({"title": format!("a-{tag}"), "views": 1, "status": "draft",
                               "price": "2.50", "meta": {"x": [1, 2]}}),
                    ),
                    rec(json!({"title": format!("b-{tag}"), "views": 2, "status": "published"})),
                ],
            },
            v,
        )
        .await
        .unwrap();
        let Reply::Rows { rows, .. } = made else {
            panic!()
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["price"], "2.50");
        assert_eq!(rows[0]["meta"], json!({"x": [1, 2]}));
        let id: Uuid = rows[0]["id"].as_str().unwrap().parse().unwrap();

        // reads agree with REST (filters, sort, paging, total)
        let list = Call::List {
            collection: "pflex".into(),
            args: ListArgs {
                fields: Some(vec!["title".into(), "views".into()]),
                filter: Some(Filter::from_json(&json!({"views": {"_gte": 1}})).unwrap()),
                sort: vec![SortSpec::desc("views"), SortSpec::asc("title")],
                limit: Some(10),
                offset: 0,
                total_count: true,
                ..Default::default()
            },
        };
        let wire = Wire(admin.clone());
        let snap = env.node.service.snapshot();
        let report = parity::run(&wire, &wire, &snap, &list, v).await;
        report.compare().unwrap_or_else(|e| panic!("{v:?}: {e}"));
        match &report.soap {
            Outcome::Rows { rows, total_count } => {
                assert!(!rows.is_empty() && total_count.is_some());
            }
            other => panic!("{other:?}"),
        }
        let get = Call::Get {
            collection: "pflex".into(),
            id,
            fields: None,
            version: Default::default(),
        };
        parity::run(&wire, &wire, &snap, &get, v)
            .await
            .compare()
            .unwrap();

        // update and delete over SOAP, checked through REST
        let up = soap(
            &env,
            &admin,
            &Call::Update {
                collection: "pflex".into(),
                id,
                patch: rec(json!({"views": 99, "body": null})),
                expected_draft_version: None,
            },
            v,
        )
        .await
        .unwrap();
        let Reply::Rows { rows, .. } = up else {
            panic!()
        };
        assert_eq!(rows[0]["views"], 99);
        let (s, b) = admin.get(&format!("/items/pflex/{id}")).await;
        assert_eq!((s, &b["data"]["views"]), (StatusCode::OK, &json!(99)));
        let del = soap(
            &env,
            &admin,
            &Call::Delete {
                collection: "pflex".into(),
                id,
            },
            v,
        )
        .await
        .unwrap();
        assert!(matches!(del, Reply::Deleted(1)));
        assert_eq!(
            admin.get(&format!("/items/pflex/{id}")).await.0,
            StatusCode::NOT_FOUND
        );
    }

    // permissions: the author gets the same outcomes on typed and flex
    let mut logs: Vec<Vec<String>> = Vec::new();
    for coll in ["ptyped", "pflex"] {
        let mut ids = Vec::new();
        let mut log = Vec::new();
        let calls = [
            Call::Create {
                collection: coll.into(),
                items: vec![rec(json!({"title": "mine", "status": "draft"}))],
            },
            Call::Create {
                collection: coll.into(),
                items: vec![rec(json!({"title": "bad", "status": "published"}))],
            },
            Call::Create {
                collection: coll.into(),
                items: vec![rec(json!({"title": "f", "status": "draft", "price": "1"}))],
            },
            Call::List {
                collection: coll.into(),
                args: ListArgs {
                    sort: vec![SortSpec::asc("title")],
                    total_count: true,
                    ..ListArgs::default()
                },
            },
            Call::List {
                collection: coll.into(),
                args: ListArgs {
                    fields: Some(vec!["body".into()]),
                    ..ListArgs::default()
                },
            },
            Call::BulkUpdate {
                collection: coll.into(),
                target: Some(ochna_query::Target::Filter(
                    Filter::from_json(&json!({"status": "draft"})).unwrap(),
                )),
                patch: rec(json!({"status": "published"})),
            },
            Call::BulkDelete {
                collection: coll.into(),
                target: Some(ochna_query::Target::Filter(
                    Filter::from_json(&json!({"status": "draft"})).unwrap(),
                )),
            },
        ];
        for (i, call) in calls.iter().enumerate() {
            let line = match soap(&env, &alice, call, SoapVersion::V12).await {
                Ok(Reply::Rows { rows, total_count }) => format!(
                    "rows {} total {total_count:?}",
                    norm(
                        &Value::Array(rows.into_iter().map(Value::Object).collect()),
                        coll,
                        &mut ids
                    )
                ),
                Ok(Reply::Deleted(n)) => format!("deleted {n}"),
                Ok(Reply::Draft(_)) => "draft".to_string(),
                Err(f) => format!(
                    "fault {} {} {}",
                    f.status,
                    f.code,
                    f.message.replace(coll, "COLL")
                ),
            };
            log.push(format!("{i}: {line}"));
        }
        logs.push(log);
    }
    for (i, (t, f)) in logs[0].iter().zip(&logs[1]).enumerate() {
        assert_eq!(t, f, "step {i} differs between typed and flex");
    }
    let all = logs[0].join("\n");
    assert!(all.contains("fault 403 field_not_allowed"), "{all}");
    assert!(
        all.contains("fault 400 validation_failed") || all.contains("validation_failed"),
        "{all}"
    );
    env.cleanup().await;
}

// ------------------------------------------------------------------ OpenAPI

#[tokio::test(flavor = "multi_thread")]
async fn openapi_describes_flex_collections_like_typed_ones() {
    let (env, _, _) = setup().await;
    let (s, doc) = env.admin.get("/openapi.json").await;
    assert_eq!(s, StatusCode::OK);
    for coll in ["ptyped", "pflex"] {
        for (path, ops) in [
            (
                format!("/items/{coll}"),
                vec!["get", "post", "patch", "delete"],
            ),
            (
                format!("/items/{coll}/{{id}}"),
                vec!["get", "patch", "delete"],
            ),
        ] {
            for op in ops {
                assert!(doc["paths"][&path][op].is_object(), "{op} {path}");
            }
        }
    }
    let schemas = &doc["components"]["schemas"];
    // the component schemas of both collections are identical but for the name
    // and the declared storage mode (`x-ochna-mode`)
    assert_eq!(schemas["ptyped"]["x-ochna-mode"], "typed");
    assert_eq!(schemas["pflex"]["x-ochna-mode"], "flex");
    for suffix in ["", "Create", "Update"] {
        let strip = |mut v: Value, from: &str| {
            if let Some(o) = v.as_object_mut() {
                o.remove("x-ochna-mode");
            }
            v.to_string().replace(from, "X")
        };
        let t = strip(schemas[format!("ptyped{suffix}")].clone(), "ptyped");
        let f = strip(schemas[format!("pflex{suffix}")].clone(), "pflex");
        assert_ne!(t, "null", "ptyped{suffix}");
        assert_eq!(t, f, "schema {suffix}");
    }
    assert_eq!(schemas["pflexCreate"]["required"], json!(["title"]));
    assert_eq!(schemas["pflex"]["properties"]["price"]["format"], "decimal");
    env.cleanup().await;
}
