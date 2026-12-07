//! The SOAP adapter against a real PostgreSQL: WSDL generation and access,
//! every operation in SOAP 1.1 and 1.2, filters, paging, the permission
//! matrix compared with REST, faults, hostile input and live schema changes.

mod common;

use std::{
    process::{Command, Stdio},
    sync::Arc,
};

use axum::{
    body::Body,
    http::{Method, StatusCode},
};
use common::*;
use ochna_query::{Filter, SortSpec, Target};
use ochna_schema::SchemaSnapshot;
use ochna_soap::{
    Call, Fault, ListArgs, Reply, SoapVersion,
    client::parse_response,
    encode::{operation_document, request_envelope},
    names::{NS_ENV11, NS_ENV12, TNS},
    parity::{self, HttpReply, HttpRequest, Outcome, Transport},
    wsdl::{ENDPOINT_PLACEHOLDER, generate_wsdl, generate_xsd, render_endpoint},
    xml,
};
use serde_json::{Value, json};
use uuid::Uuid;

const BOTH: [SoapVersion; 2] = [SoapVersion::V11, SoapVersion::V12];

// ------------------------------------------------------------------ helpers

/// A caller as an HTTP transport for the parity helper.
struct Wire(Client);

impl Transport for Wire {
    fn send(&self, req: HttpRequest) -> impl std::future::Future<Output = HttpReply> + Send {
        async move {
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
}

fn snapshot(env: &Env) -> Arc<SchemaSnapshot> {
    env.node.service.snapshot()
}

/// Run `call` as `who` over SOAP.
async fn soap(env: &Env, who: &Client, call: &Call, v: SoapVersion) -> Result<Reply, Fault> {
    let snap = snapshot(env);
    let req = parity::soap_request(&snap, call, v);
    let reply = Wire(who.clone()).send(req).await;
    parse_response(&snap, call.collection(), &reply.body)
}

/// Run `call` through REST and through SOAP 1.1 and 1.2 as `who`, assert the
/// outcomes agree and return the (common) outcome. Only for operations that
/// can be repeated: reads, and writes that fail.
async fn agree(env: &Env, who: &Client, call: &Call) -> Outcome {
    let snap = snapshot(env);
    let wire = Wire(who.clone());
    let mut first = None;
    for v in BOTH {
        let report = parity::run(&wire, &wire, &snap, call, v).await;
        if let Err(e) = report.compare() {
            panic!("{call:?}\n{v:?}: {e}");
        }
        first.get_or_insert(report.rest);
    }
    first.unwrap()
}

fn failed(status: u16, code: &str) -> Outcome {
    Outcome::Failed {
        status,
        code: code.to_string(),
    }
}

fn rows(o: &Outcome) -> &[ochna_query::Record] {
    match o {
        Outcome::Rows { rows, .. } => rows,
        other => panic!("expected rows, got {other:?}"),
    }
}

fn list(collection: &str, args: ListArgs) -> Call {
    Call::List {
        collection: collection.into(),
        args,
    }
}

fn filter(v: Value) -> Filter {
    Filter::from_json(&v).unwrap()
}

fn rec(v: Value) -> ochna_query::Record {
    v.as_object().cloned().unwrap()
}

fn uuid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap()
}

/// Rows without the columns the server fills in.
fn bare(rows: &[ochna_query::Record]) -> Vec<Value> {
    rows.iter()
        .map(|r| {
            let mut r = r.clone();
            for k in ["id", "created_at", "updated_at"] {
                r.remove(k);
            }
            Value::Object(r)
        })
        .collect()
}

/// Post a hand-written body.
async fn post_raw(client: &Client, content_type: &str, body: impl Into<Vec<u8>>) -> Reply2 {
    let r = client
        .request(
            Method::POST,
            "/soap",
            &[("content-type", content_type)],
            Body::from(body.into()),
        )
        .await;
    Reply2 {
        status: r.status,
        content_type: r
            .headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string(),
        www_authenticate: r
            .headers
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
        text: String::from_utf8_lossy(&r.body).into_owned(),
    }
}

struct Reply2 {
    status: StatusCode,
    content_type: String,
    www_authenticate: Option<String>,
    text: String,
}

impl Reply2 {
    fn fault(&self) -> Fault {
        match parse_response(&SchemaSnapshot::default(), "x", self.text.as_bytes()) {
            Err(f) => f,
            Ok(r) => panic!("expected a fault, got {r:?}: {}", self.text),
        }
    }
}

fn envelope(v: SoapVersion, header: &str, body: &str) -> String {
    let ns = v.envelope_ns();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><e:Envelope xmlns:e="{ns}">{header}<e:Body>{body}</e:Body></e:Envelope>"#
    )
}

fn content_type(v: SoapVersion) -> &'static str {
    v.content_type()
}

/// A collection with one field of every type.
async fn thing_collection(env: &Env) {
    env.collection(
        "thing",
        json!([
            {"name": "label", "type": "string", "nullable": false},
            {"name": "note", "type": "text"},
            {"name": "qty", "type": "integer"},
            {"name": "big", "type": "bigint"},
            {"name": "ok", "type": "boolean"},
            {"name": "price", "type": "decimal"},
            {"name": "at", "type": "timestamp"},
            {"name": "ref", "type": "uuid"},
            {"name": "meta", "type": "json"},
            {"name": "code", "type": "string", "unique": true},
        ]),
    )
    .await;
}

fn xmllint_available() -> bool {
    Command::new("xmllint")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

/// `xmllint --schema`: Ok(()) when `doc` is valid against `xsd`.
fn xmllint(
    dir: &std::path::Path,
    name: &str,
    xsd: &std::path::Path,
    doc: &str,
) -> Result<(), String> {
    let path = dir.join(name);
    std::fs::write(&path, doc).unwrap();
    let out = Command::new("xmllint")
        .arg("--noout")
        .arg("--schema")
        .arg(xsd)
        .arg(&path)
        .output()
        .unwrap();
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

// -------------------------------------------------------------------- WSDL

#[tokio::test(flavor = "multi_thread")]
async fn wsdl_needs_app_access_and_describes_the_live_schema() {
    let env = Env::new().await;
    env.article_collection().await;
    thing_collection(&env).await;

    // same access rule as /schema
    let wsdl_of = |c: &Client| {
        let c = c.clone();
        async move {
            c.request(
                Method::GET,
                "/soap?wsdl",
                &[("host", "cms.test:8080")],
                Body::empty(),
            )
            .await
        }
    };
    assert_eq!(wsdl_of(&env.anon).await.status, StatusCode::UNAUTHORIZED);
    let plain_role = env.role("plain").await; // app_access false
    let (_, plain) = env.user("plain", Some(&plain_role)).await;
    assert_eq!(wsdl_of(&plain).await.status, StatusCode::FORBIDDEN);
    let (s, _) = env.admin.get("/soap").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "GET without ?wsdl");

    let served = wsdl_of(&env.admin).await;
    assert_eq!(served.status, StatusCode::OK);
    assert!(
        served.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/xml")
    );
    let text = String::from_utf8(served.body).unwrap();
    // exactly what the generator produces for the live snapshot, with the address of the Host header
    let expected = render_endpoint(
        &generate_wsdl(&snapshot(&env), ENDPOINT_PLACEHOLDER),
        "http://cms.test:8080/soap",
    );
    assert_eq!(text, expected);

    // well-formed, both bindings, every collection has its operations
    let doc = xml::parse(text.as_bytes(), &big_limits()).unwrap();
    assert_eq!(doc.local, "definitions");
    for op in [
        "list_article",
        "get_article",
        "create_article",
        "update_article",
        "delete_article",
        "bulkUpdate_article",
        "bulkDelete_article",
        "list_thing",
    ] {
        assert!(text.contains(&format!("name=\"{op}\"")), "{op}");
    }
    assert_eq!(text.matches("<soap:address").count(), 1);
    assert_eq!(text.matches("<soap12:address").count(), 1);
    env.cleanup().await;
}

fn big_limits() -> ochna_soap::Limits {
    ochna_soap::Limits {
        max_body_bytes: 64 << 20,
        max_depth: 64,
        max_elements: 5_000_000,
        max_attributes: 64,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn generated_schema_validates_the_requests_clients_send() {
    if !xmllint_available() {
        eprintln!("xmllint is not installed: schema validation of sample messages not run");
        return;
    }
    let env = Env::new().await;
    thing_collection(&env).await;
    let snap = snapshot(&env);
    let dir = std::env::temp_dir().join(format!("ochna-soap-xsd-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let xsd = dir.join("ochna.xsd");
    std::fs::write(&xsd, generate_xsd(&snap)).unwrap();

    let id = Uuid::new_v4();
    let item = rec(json!({
        "label": "x", "note": null, "qty": 5, "big": 9007199254740993_i64, "ok": true,
        "price": "12.50", "at": "2026-01-02T03:04:05Z", "ref": id.to_string(),
        "meta": {"a": [1, 2]}, "code": "c1"
    }));
    let f = filter(json!({
        "_or": [
            {"label": {"_icontains": "a", "_between": ["a", "z"]}, "qty": {"_in": [1, 2], "_gte": 1}},
            {"_not": {"ok": true}},
            {"note": null, "price": {"_lt": "1.5"}},
            {"meta": {"_contains": {"a": 1}}, "ref": {"_nin": [id.to_string()]}},
        ],
        "at": {"_gt": "2026-01-01T00:00:00Z"},
        "big": {"_neq": null},
        "label": {"_empty": false},
    }));
    let calls = vec![
        list(
            "thing",
            ListArgs {
                fields: Some(vec!["label".into(), "id".into()]),
                filter: Some(f.clone()),
                sort: vec![SortSpec::desc("created_at"), SortSpec::asc("label")],
                limit: Some(10),
                offset: 2,
                total_count: true,
            },
        ),
        list("thing", ListArgs::default()),
        Call::Get {
            collection: "thing".into(),
            id,
            fields: Some(vec!["label".into()]),
        },
        Call::Create {
            collection: "thing".into(),
            items: vec![item.clone(), rec(json!({"label": "y"}))],
        },
        Call::Update {
            collection: "thing".into(),
            id,
            patch: rec(json!({"note": null, "qty": 2})),
        },
        Call::Delete {
            collection: "thing".into(),
            id,
        },
        Call::BulkUpdate {
            collection: "thing".into(),
            target: Some(Target::Ids(vec![id])),
            patch: rec(json!({"ok": false})),
        },
        Call::BulkUpdate {
            collection: "thing".into(),
            target: Some(Target::Filter(f.clone())),
            patch: rec(json!({"ok": false})),
        },
        Call::BulkDelete {
            collection: "thing".into(),
            target: Some(Target::Filter(f)),
        },
        Call::BulkDelete {
            collection: "thing".into(),
            target: None,
        },
    ];
    for (i, call) in calls.iter().enumerate() {
        let doc = operation_document(&snap, call);
        xmllint(&dir, &format!("ok{i}.xml"), &xsd, &doc)
            .unwrap_or_else(|e| panic!("{call:?} should validate:\n{doc}\n{e}"));
    }
    // the validator really validates
    for (i, bad) in [
        // a required field is missing
        format!(r#"<create_thing xmlns="{TNS}"><item><note>x</note></item></create_thing>"#),
        // unknown field
        format!(r#"<create_thing xmlns="{TNS}"><item><label>x</label><nope>1</nope></item></create_thing>"#),
        // a string where an integer belongs
        format!(r#"<update_thing xmlns="{TNS}"><id>{}</id><data><qty>many</qty></data></update_thing>"#, Uuid::new_v4()),
        // an operator the field type does not have
        format!(r#"<list_thing xmlns="{TNS}"><filter><ref><_lt>{}</_lt></ref></filter></list_thing>"#, Uuid::new_v4()),
        // not a field of the collection
        format!(r#"<list_thing xmlns="{TNS}"><fields><field>zzz</field></fields></list_thing>"#),
        // no time zone
        format!(r#"<list_thing xmlns="{TNS}"><filter><at><_gt>2026-01-01T00:00:00</_gt></at></filter></list_thing>"#),
    ]
    .iter()
    .enumerate()
    {
        assert!(
            xmllint(&dir, &format!("bad{i}.xml"), &xsd, bad).is_err(),
            "should be invalid: {bad}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
    env.cleanup().await;
}

// -------------------------------------------------------------- operations

#[tokio::test(flavor = "multi_thread")]
async fn every_operation_works_in_both_soap_versions_with_every_field_type() {
    let env = Env::new().await;
    thing_collection(&env).await;
    let admin = env.admin.clone();
    let tid = Uuid::new_v4().to_string();
    for (n, v) in BOTH.into_iter().enumerate() {
        let tag = format!("v{n}");
        // create: one item, then several (all or none)
        let one = rec(json!({
            "label": format!("one-{tag}"), "note": "n", "qty": 7, "big": 9007199254740993_i64,
            "ok": true, "price": "12.50", "at": "2026-03-04T05:06:07Z", "ref": tid,
            "meta": {"k": [1, null, "x"]}, "code": format!("c1-{tag}")
        }));
        let made = soap(
            &env,
            &admin,
            &Call::Create {
                collection: "thing".into(),
                items: vec![one.clone()],
            },
            v,
        )
        .await
        .unwrap();
        let Reply::Rows {
            rows: created,
            total_count: None,
        } = made
        else {
            panic!()
        };
        assert_eq!(created.len(), 1);
        let row = &created[0];
        // values come back with their types
        assert_eq!(row["label"], json!(format!("one-{tag}")));
        assert_eq!(row["qty"], json!(7));
        assert_eq!(row["big"], json!(9007199254740993_i64));
        assert_eq!(row["ok"], json!(true));
        assert_eq!(row["price"], json!("12.50"));
        assert_eq!(row["ref"], json!(tid));
        assert_eq!(row["meta"], json!({"k": [1, null, "x"]}));
        assert!(row["id"].is_string() && row["created_at"].is_string());
        let id = uuid(row["id"].as_str().unwrap());

        // REST sees exactly what SOAP wrote
        let (s, rest) = env.admin.get(&format!("/items/thing/{id}")).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(rest["data"], Value::Object(row.clone()));

        let two = soap(
            &env,
            &admin,
            &Call::Create {
                collection: "thing".into(),
                items: vec![
                    rec(json!({"label": format!("a-{tag}"), "code": format!("c2-{tag}")})),
                    rec(json!({"label": format!("b-{tag}"), "code": format!("c3-{tag}"), "note": null})),
                ],
            },
            v,
        )
        .await
        .unwrap();
        let Reply::Rows { rows: two, .. } = two else {
            panic!()
        };
        assert_eq!(two.len(), 2);
        assert!(
            two[0]["qty"].is_null() && two[1]["note"].is_null(),
            "unset and NULL come back as nil"
        );
        // all or none: a duplicate unique value rolls the whole call back
        let dup = soap(
            &env,
            &admin,
            &Call::Create {
                collection: "thing".into(),
                items: vec![
                    rec(json!({"label": "lost", "code": format!("fresh-{tag}")})),
                    rec(json!({"label": "dup", "code": format!("c1-{tag}")})),
                ],
            },
            v,
        )
        .await
        .unwrap_err();
        assert_eq!((dup.status, dup.code.as_str()), (409, "conflict"));
        let none = agree(
            &env,
            &admin,
            &list(
                "thing",
                ListArgs {
                    filter: Some(filter(json!({"label": "lost"}))),
                    ..Default::default()
                },
            ),
        )
        .await;
        assert!(rows(&none).is_empty());

        // get, with and without a field selection
        let got = soap(
            &env,
            &admin,
            &Call::Get {
                collection: "thing".into(),
                id,
                fields: None,
            },
            v,
        )
        .await
        .unwrap();
        assert_eq!(
            got,
            Reply::Rows {
                rows: vec![row.clone()],
                total_count: None
            }
        );
        let Reply::Rows { rows: few, .. } = soap(
            &env,
            &admin,
            &Call::Get {
                collection: "thing".into(),
                id,
                fields: Some(vec!["label".into(), "qty".into()]),
            },
            v,
        )
        .await
        .unwrap() else {
            panic!()
        };
        let mut keys: Vec<&String> = few[0].keys().collect();
        keys.sort();
        assert_eq!(keys, ["label", "qty"]);

        // update: change one field, set another to NULL, leave the rest
        let Reply::Rows { rows: upd, .. } = soap(
            &env,
            &admin,
            &Call::Update {
                collection: "thing".into(),
                id,
                patch: rec(json!({"qty": 8, "note": null})),
            },
            v,
        )
        .await
        .unwrap() else {
            panic!()
        };
        assert_eq!(upd[0]["qty"], json!(8));
        assert!(upd[0]["note"].is_null());
        assert_eq!(upd[0]["label"], json!(format!("one-{tag}")));
        assert_ne!(upd[0]["updated_at"], row["updated_at"]);

        // bulk update by keys and by filter
        let ids: Vec<Uuid> = two
            .iter()
            .map(|r| uuid(r["id"].as_str().unwrap()))
            .collect();
        let Reply::Rows { rows: bulk, .. } = soap(
            &env,
            &admin,
            &Call::BulkUpdate {
                collection: "thing".into(),
                target: Some(Target::Ids(ids.clone())),
                patch: rec(json!({"qty": 100})),
            },
            v,
        )
        .await
        .unwrap() else {
            panic!()
        };
        assert_eq!(bulk.len(), 2);
        let Reply::Rows { rows: bulk, .. } = soap(
            &env,
            &admin,
            &Call::BulkUpdate {
                collection: "thing".into(),
                target: Some(Target::Filter(filter(
                    json!({"qty": 100, "label": {"_ends_with": tag}}),
                ))),
                patch: rec(json!({"ok": false})),
            },
            v,
        )
        .await
        .unwrap() else {
            panic!()
        };
        assert_eq!(bulk.len(), 2);
        // an empty key list changes nothing and succeeds
        let nothing = soap(
            &env,
            &admin,
            &Call::BulkUpdate {
                collection: "thing".into(),
                target: None,
                patch: rec(json!({"qty": 1})),
            },
            v,
        )
        .await
        .unwrap();
        assert_eq!(
            nothing,
            Reply::Rows {
                rows: vec![],
                total_count: None
            }
        );

        // delete one, then the rest in bulk
        assert_eq!(
            soap(
                &env,
                &admin,
                &Call::Delete {
                    collection: "thing".into(),
                    id
                },
                v
            )
            .await
            .unwrap(),
            Reply::Deleted(1)
        );
        let again = soap(
            &env,
            &admin,
            &Call::Delete {
                collection: "thing".into(),
                id,
            },
            v,
        )
        .await
        .unwrap_err();
        assert_eq!((again.status, again.code.as_str()), (404, "not_found"));
        assert_eq!(
            soap(
                &env,
                &admin,
                &Call::BulkDelete {
                    collection: "thing".into(),
                    target: Some(Target::Ids(ids[..1].to_vec()))
                },
                v
            )
            .await
            .unwrap(),
            Reply::Deleted(1)
        );
        assert_eq!(
            soap(
                &env,
                &admin,
                &Call::BulkDelete {
                    collection: "thing".into(),
                    target: Some(Target::Filter(filter(
                        json!({"label": {"_ends_with": tag}})
                    ))),
                },
                v
            )
            .await
            .unwrap(),
            Reply::Deleted(1)
        );
        assert_eq!(
            soap(
                &env,
                &admin,
                &Call::BulkDelete {
                    collection: "thing".into(),
                    target: None
                },
                v
            )
            .await
            .unwrap(),
            Reply::Deleted(0)
        );
    }
    env.cleanup().await;
}

/// The REST and SOAP adapters give the same answer to the same questions.
#[tokio::test(flavor = "multi_thread")]
async fn lists_filters_sorting_and_paging_agree_with_rest() {
    let env = Env::new().await;
    thing_collection(&env).await;
    let owner = Uuid::new_v4().to_string();
    let data = [
        json!({"label": "alpha", "note": "Hello World", "qty": 1, "big": 10, "ok": true, "price": "1.50", "at": "2026-01-01T00:00:00Z", "ref": owner, "meta": {"a": 1}, "code": "a"}),
        json!({"label": "beta", "note": "hello there", "qty": 5, "big": 20, "ok": false, "price": "10.00", "at": "2026-02-01T00:00:00Z", "meta": {"a": 2}, "code": "b"}),
        json!({"label": "gamma", "qty": 10, "big": 30, "ok": true, "price": "2.25", "at": "2026-03-01T00:00:00Z", "code": "c"}),
        json!({"label": "delta", "note": "", "qty": 10, "ok": false, "at": "2026-04-01T00:00:00Z", "code": "d"}),
        json!({"label": "epsilon", "qty": 0, "code": "e"}),
    ];
    for d in data {
        let (s, b) = env.admin.post("/items/thing", d).await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
    }
    let admin = env.admin.clone();
    let labels = |o: &Outcome| -> Vec<String> {
        rows(o)
            .iter()
            .map(|r| r["label"].as_str().unwrap().to_string())
            .collect()
    };
    let by = |f: Value| {
        list(
            "thing",
            ListArgs {
                filter: Some(filter(f)),
                sort: vec![SortSpec::asc("label")],
                ..Default::default()
            },
        )
    };

    // (filter, expected labels in label order)
    let cases: Vec<(Value, Vec<&str>)> = vec![
        (
            json!({}),
            vec!["alpha", "beta", "delta", "epsilon", "gamma"],
        ),
        (json!({"label": "beta"}), vec!["beta"]),
        (
            json!({"label": {"_neq": "beta"}}),
            vec!["alpha", "delta", "epsilon", "gamma"],
        ),
        (json!({"qty": {"_gt": 1}}), vec!["beta", "delta", "gamma"]),
        (
            json!({"qty": {"_gte": 5, "_lte": 10}}),
            vec!["beta", "delta", "gamma"],
        ),
        (json!({"qty": {"_lt": 5}}), vec!["alpha", "epsilon"]),
        (json!({"qty": {"_in": [1, 5]}}), vec!["alpha", "beta"]),
        (
            json!({"qty": {"_nin": [1, 5]}}),
            vec!["delta", "epsilon", "gamma"],
        ),
        (json!({"qty": {"_between": [1, 5]}}), vec!["alpha", "beta"]),
        (json!({"big": {"_null": true}}), vec!["delta", "epsilon"]),
        (
            json!({"big": {"_nnull": true}}),
            vec!["alpha", "beta", "gamma"],
        ),
        (json!({"big": null}), vec!["delta", "epsilon"]),
        (json!({"big": {"_eq": null}}), vec!["delta", "epsilon"]),
        (json!({"big": {"_gte": 20}}), vec!["beta", "gamma"]),
        (json!({"ok": true}), vec!["alpha", "gamma"]),
        (
            json!({"ok": {"_neq": true}}),
            vec!["beta", "delta", "epsilon"],
        ),
        (json!({"note": {"_contains": "Hello"}}), vec!["alpha"]),
        (
            json!({"note": {"_icontains": "hello"}}),
            vec!["alpha", "beta"],
        ),
        (json!({"note": {"_starts_with": "hello"}}), vec!["beta"]),
        (
            json!({"note": {"_istarts_with": "hello"}}),
            vec!["alpha", "beta"],
        ),
        (json!({"note": {"_ends_with": "there"}}), vec!["beta"]),
        (
            json!({"note": {"_empty": true}}),
            vec!["delta", "epsilon", "gamma"],
        ),
        (json!({"note": {"_empty": false}}), vec!["alpha", "beta"]),
        (json!({"price": {"_gt": "2"}}), vec!["beta", "gamma"]),
        (
            json!({"price": {"_between": ["1.5", "2.25"]}}),
            vec!["alpha", "gamma"],
        ),
        (
            json!({"at": {"_gt": "2026-02-01T00:00:00Z"}}),
            vec!["delta", "gamma"],
        ),
        (
            json!({"at": {"_lt": "2026-02-01T00:00:00Z"}}),
            vec!["alpha"],
        ),
        (json!({"ref": owner}), vec!["alpha"]),
        (
            json!({"ref": {"_in": [owner, Uuid::new_v4().to_string()]}}),
            vec!["alpha"],
        ),
        (json!({"meta": {"_contains": {"a": 1}}}), vec!["alpha"]),
        (
            json!({"meta": {"_null": true}}),
            vec!["delta", "epsilon", "gamma"],
        ),
        (
            json!({"_and": [{"qty": {"_gte": 5}}, {"ok": false}]}),
            vec!["beta", "delta"],
        ),
        (
            json!({"_or": [{"label": "alpha"}, {"label": "epsilon"}, {"qty": 10}]}),
            vec!["alpha", "delta", "epsilon", "gamma"],
        ),
        (
            json!({"_not": {"qty": {"_gte": 5}}}),
            vec!["alpha", "epsilon"],
        ),
        (
            json!({"_not": {"_or": [{"ok": true}, {"label": "beta"}]}}),
            vec!["delta", "epsilon"],
        ),
        (
            json!({"_or": [{"_and": [{"qty": 10}, {"_not": {"ok": true}}]}, {"label": "alpha"}], "big": {"_nnull": true}}),
            vec!["alpha"],
        ),
        (json!({"label": {"_in": []}}), vec![]),
        (json!({"_or": []}), vec![]),
    ];
    for (f, expected) in cases {
        let outcome = agree(&env, &admin, &by(f.clone())).await;
        assert_eq!(labels(&outcome), expected, "filter {f}");
    }

    // sorting (ties broken by id, so the order is deterministic), limit, offset, total count
    let sorted = |sort: Vec<SortSpec>, limit, offset| {
        list(
            "thing",
            ListArgs {
                sort,
                limit,
                offset,
                total_count: true,
                ..Default::default()
            },
        )
    };
    let o = agree(
        &env,
        &admin,
        &sorted(vec![SortSpec::desc("qty"), SortSpec::asc("label")], None, 0),
    )
    .await;
    assert_eq!(labels(&o), ["delta", "gamma", "beta", "alpha", "epsilon"]);
    assert!(matches!(
        &o,
        Outcome::Rows {
            total_count: Some(5),
            ..
        }
    ));
    let o = agree(
        &env,
        &admin,
        &sorted(vec![SortSpec::asc("label")], Some(2), 1),
    )
    .await;
    assert_eq!(labels(&o), ["beta", "delta"]);
    assert!(
        matches!(
            &o,
            Outcome::Rows {
                total_count: Some(5),
                ..
            }
        ),
        "the count ignores paging"
    );
    let o = agree(&env, &admin, &sorted(vec![], Some(0), 0)).await;
    assert!(rows(&o).is_empty());
    assert!(matches!(
        &o,
        Outcome::Rows {
            total_count: Some(5),
            ..
        }
    ));
    let o = agree(
        &env,
        &admin,
        &sorted(vec![SortSpec::asc("label")], Some(10), 4),
    )
    .await;
    assert_eq!(labels(&o), ["gamma"]);
    let o = agree(
        &env,
        &admin,
        &list(
            "thing",
            ListArgs {
                filter: Some(filter(json!({"qty": {"_gte": 5}}))),
                total_count: true,
                limit: Some(1),
                ..Default::default()
            },
        ),
    )
    .await;
    assert!(matches!(
        &o,
        Outcome::Rows {
            total_count: Some(3),
            ..
        }
    ));

    // field selection
    let o = agree(
        &env,
        &admin,
        &list(
            "thing",
            ListArgs {
                fields: Some(vec!["label".into(), "created_at".into()]),
                sort: vec![SortSpec::asc("label")],
                limit: Some(1),
                ..Default::default()
            },
        ),
    )
    .await;
    let mut keys: Vec<&String> = rows(&o)[0].keys().collect();
    keys.sort();
    assert_eq!(keys, ["created_at", "label"]);

    // errors are the same errors
    for (call, status, code) in [
        (
            list(
                "thing",
                ListArgs {
                    limit: Some(1001),
                    ..Default::default()
                },
            ),
            400,
            "limit_exceeded",
        ),
        (
            list(
                "thing",
                ListArgs {
                    fields: Some(vec!["nope".into()]),
                    ..Default::default()
                },
            ),
            422,
            "unknown_field",
        ),
        (
            list(
                "thing",
                ListArgs {
                    fields: Some(vec![]),
                    ..Default::default()
                },
            ),
            400,
            "invalid_operation",
        ),
        (
            list(
                "thing",
                ListArgs {
                    sort: vec![SortSpec::asc("nope")],
                    ..Default::default()
                },
            ),
            422,
            "unknown_field",
        ),
        (by(json!({"nope": 1})), 422, "unknown_field"),
        (
            by(json!({"qty": {"_icontains": "x"}})),
            400,
            "invalid_operator",
        ),
        (by(json!({"ref": {"_lt": "x"}})), 400, "invalid_operator"),
        (by(json!({"meta": {"_in": ["x"]}})), 400, "invalid_operator"),
        (by(json!({"ref": "not-a-uuid"})), 400, "invalid_value"),
        (
            by(json!({"at": {"_gt": "yesterday"}})),
            400,
            "invalid_value",
        ),
        (
            list("nothing", ListArgs::default()),
            404,
            "unknown_collection",
        ),
        (
            Call::Get {
                collection: "thing".into(),
                id: Uuid::new_v4(),
                fields: None,
            },
            404,
            "not_found",
        ),
    ] {
        assert_eq!(
            agree(&env, &admin, &call).await,
            failed(status, code),
            "{call:?}"
        );
    }
    env.cleanup().await;
}
