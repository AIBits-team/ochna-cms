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
    encode::operation_document,
    names::{NS_ENV11, TNS},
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
                ..Default::default()
            },
        ),
        list("thing", ListArgs::default()),
        Call::Get {
            collection: "thing".into(),
            id,
            fields: Some(vec!["label".into()]),
            version: Default::default(),
        },
        Call::Create {
            collection: "thing".into(),
            items: vec![item.clone(), rec(json!({"label": "y"}))],
        },
        Call::Update {
            collection: "thing".into(),
            id,
            patch: rec(json!({"note": null, "qty": 2})),
            expected_draft_version: None,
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
                version: Default::default(),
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
                version: Default::default(),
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
                expected_draft_version: None,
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
                version: Default::default(),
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

// ------------------------------------------------------- permission parity

#[derive(Clone, Copy, Debug)]
enum Proto {
    Rest,
    Soap(SoapVersion),
}

/// One caller driving a scenario over one protocol; every step is logged in
/// a form that does not depend on the protocol or on who the caller is.
struct Actor<'a> {
    env: &'a Env,
    client: Client,
    proto: Proto,
    me: String,
    other: String,
    log: Vec<(String, Value)>,
}

impl<'a> Actor<'a> {
    fn new(env: &'a Env, client: Client, proto: Proto, me: &str, other: &str) -> Self {
        Actor {
            env,
            client,
            proto,
            me: me.into(),
            other: other.into(),
            log: Vec::new(),
        }
    }

    /// Execute and log. Returns the raw outcome (with real ids).
    async fn step(&mut self, label: &str, call: Call) -> Outcome {
        let wire = Wire(self.client.clone());
        let out = match self.proto {
            Proto::Rest => {
                parity::rest_outcome(&call, &wire.send(parity::rest_request(&call)).await)
            }
            Proto::Soap(v) => {
                let snap = snapshot(self.env);
                parity::soap_outcome(
                    &snap,
                    &call,
                    &wire.send(parity::soap_request(&snap, &call, v)).await,
                )
            }
        };
        let logged = self.normalise(&out);
        self.log.push((label.to_string(), logged));
        out
    }

    fn normalise(&self, out: &Outcome) -> Value {
        fn walk(v: &mut Value, me: &str, other: &str) {
            match v {
                Value::String(s) if s == me => *s = "$ME".into(),
                Value::String(s) if s == other => *s = "$OTHER".into(),
                Value::Array(a) => a.iter_mut().for_each(|x| walk(x, me, other)),
                Value::Object(o) => o.values_mut().for_each(|x| walk(x, me, other)),
                _ => {}
            }
        }
        let mut v = match out {
            Outcome::Rows { rows, total_count } => {
                json!({"rows": bare(rows), "total_count": total_count})
            }
            Outcome::Deleted => json!("deleted"),
            Outcome::Failed { status, code } => json!({"status": status, "code": code}),
        };
        walk(&mut v, &self.me, &self.other);
        v
    }

    async fn expect_failure(&mut self, label: &str, call: Call, status: u16, code: &str) {
        let out = self.step(label, call).await;
        assert_eq!(out, failed(status, code), "{label} ({:?})", self.proto);
    }
}

fn article_create(items: Value) -> Call {
    Call::Create {
        collection: "article".into(),
        items: items
            .as_array()
            .unwrap()
            .iter()
            .map(|v| rec(v.clone()))
            .collect(),
    }
}

fn article_list(f: Option<Value>) -> Call {
    list(
        "article",
        ListArgs {
            filter: f.map(filter),
            sort: vec![SortSpec::asc("title")],
            total_count: true,
            ..Default::default()
        },
    )
}

fn ids_of(o: &Outcome) -> Vec<Uuid> {
    rows(o)
        .iter()
        .map(|r| uuid(r["id"].as_str().unwrap()))
        .collect()
}

/// The "author" scenario of `permissions.rs`, played over one protocol.
async fn author_scenario(a: &mut Actor<'_>, foil_draft: Uuid, foil_review: Uuid) {
    let me = a.me.clone();
    let other = a.other.clone();
    let out = a
        .step(
            "create",
            article_create(json!([{"title": "mine", "status": "draft"}])),
        )
        .await;
    assert_eq!(
        rows(&out)[0]["owner"],
        json!(me),
        "the preset sets the owner ({:?})",
        a.proto
    );
    let mine = ids_of(&out)[0];

    a.expect_failure(
        "forged owner",
        article_create(json!([{"title": "forged", "status": "draft", "owner": other}])),
        403,
        "field_not_allowed",
    )
    .await;
    a.expect_failure(
        "unwritable field",
        article_create(json!([{"title": "t", "views": 9}])),
        403,
        "field_not_allowed",
    )
    .await;
    a.expect_failure(
        "validation: published",
        article_create(json!([{"title": "x", "status": "published"}])),
        400,
        "validation_failed",
    )
    .await;
    a.expect_failure(
        "validation: no status",
        article_create(json!([{"title": "x"}])),
        400,
        "validation_failed",
    )
    .await;
    a.expect_failure(
        "batch with one bad row",
        article_create(json!([
            {"title": "ok1", "status": "draft"}, {"title": "ok2", "status": "review"},
            {"title": "bad", "status": "published"}
        ])),
        400,
        "validation_failed",
    )
    .await;
    let out = a
        .step(
            "good batch",
            article_create(json!([
                {"title": "ok1", "status": "draft"}, {"title": "ok2", "status": "review"}
            ])),
        )
        .await;
    let ok2 = ids_of(&out)[1];

    // visibility: only her rows, whatever the client filter says
    let out = a.step("list", article_list(None)).await;
    assert_eq!(rows(&out).len(), 3, "mine, ok1, ok2 only");
    a.step(
        "get foreign row",
        Call::Get {
            collection: "article".into(),
            id: foil_draft,
            fields: None,
            version: Default::default(),
        },
    )
    .await;
    assert_eq!(
        a.step(
            "get foreign row again",
            Call::Get {
                collection: "article".into(),
                id: foil_draft,
                fields: None,
                version: Default::default(),
            }
        )
        .await,
        failed(404, "not_found")
    );
    let out = a
        .step(
            "filter on other owner",
            article_list(Some(json!({"owner": other}))),
        )
        .await;
    assert!(rows(&out).is_empty());
    let out = a
        .step(
            "or filter cannot widen",
            article_list(Some(json!({"_or": [{"owner": other}, {"title": "mine"}]}))),
        )
        .await;
    assert_eq!(rows(&out).len(), 1);

    // update
    a.step(
        "update own",
        Call::Update {
            collection: "article".into(),
            id: mine,
            patch: rec(json!({"title": "mine v2"})),
            expected_draft_version: None,
        },
    )
    .await;
    a.expect_failure(
        "update foreign",
        Call::Update {
            collection: "article".into(),
            id: foil_draft,
            patch: rec(json!({"title": "stolen"})),
            expected_draft_version: None,
        },
        404,
        "not_found",
    )
    .await;
    a.expect_failure(
        "update owner",
        Call::Update {
            collection: "article".into(),
            id: mine,
            patch: rec(json!({"owner": me})),
            expected_draft_version: None,
        },
        403,
        "field_not_allowed",
    )
    .await;
    a.expect_failure(
        "update views",
        Call::Update {
            collection: "article".into(),
            id: mine,
            patch: rec(json!({"views": 1})),
            expected_draft_version: None,
        },
        403,
        "field_not_allowed",
    )
    .await;
    a.expect_failure(
        "update to published",
        Call::Update {
            collection: "article".into(),
            id: mine,
            patch: rec(json!({"status": "published"})),
            expected_draft_version: None,
        },
        400,
        "validation_failed",
    )
    .await;
    a.expect_failure(
        "update system column",
        Call::Update {
            collection: "article".into(),
            id: mine,
            patch: rec(json!({"id": mine.to_string()})),
            expected_draft_version: None,
        },
        400,
        "invalid_value",
    )
    .await;
    a.expect_failure(
        "update unknown field",
        Call::Update {
            collection: "article".into(),
            id: mine,
            patch: rec(json!({"nope": "x"})),
            expected_draft_version: None,
        },
        422,
        "unknown_field",
    )
    .await;

    // bulk update
    let out = a
        .step(
            "bulk by keys skips foreign rows",
            Call::BulkUpdate {
                collection: "article".into(),
                target: Some(Target::Ids(vec![mine, foil_draft])),
                patch: rec(json!({"body": "edited"})),
            },
        )
        .await;
    assert_eq!(rows(&out).len(), 1);
    a.expect_failure(
        "bulk empty filter",
        Call::BulkUpdate {
            collection: "article".into(),
            target: Some(Target::Filter(filter(json!({})))),
            patch: rec(json!({"body": "all"})),
        },
        400,
        "invalid_operation",
    )
    .await;
    a.expect_failure(
        "bulk match-all filter",
        Call::BulkUpdate {
            collection: "article".into(),
            target: Some(Target::Filter(filter(json!({"_and": []})))),
            patch: rec(json!({"body": "all"})),
        },
        400,
        "invalid_operation",
    )
    .await;
    let out = a
        .step(
            "bulk by filter is scoped",
            Call::BulkUpdate {
                collection: "article".into(),
                target: Some(Target::Filter(filter(json!({"status": "draft"})))),
                patch: rec(json!({"body": "drafts"})),
            },
        )
        .await;
    assert_eq!(rows(&out).len(), 2, "mine and ok1");
    a.expect_failure(
        "bulk validation is all or nothing",
        Call::BulkUpdate {
            collection: "article".into(),
            target: Some(Target::Filter(filter(json!({"status": "draft"})))),
            patch: rec(json!({"status": "published"})),
        },
        400,
        "validation_failed",
    )
    .await;
    a.step(
        "nothing was published",
        article_list(Some(json!({"status": "published"}))),
    )
    .await;
    a.step(
        "empty key list",
        Call::BulkUpdate {
            collection: "article".into(),
            target: None,
            patch: rec(json!({"body": "x"})),
        },
    )
    .await;

    // delete: only own drafts
    a.expect_failure(
        "delete foreign",
        Call::Delete {
            collection: "article".into(),
            id: foil_draft,
        },
        404,
        "not_found",
    )
    .await;
    a.expect_failure(
        "delete a review item",
        Call::Delete {
            collection: "article".into(),
            id: ok2,
        },
        404,
        "not_found",
    )
    .await;
    a.expect_failure(
        "bulk delete empty filter",
        Call::BulkDelete {
            collection: "article".into(),
            target: Some(Target::Filter(filter(json!({})))),
        },
        400,
        "invalid_operation",
    )
    .await;
    assert_eq!(
        a.step(
            "bulk delete by keys",
            Call::BulkDelete {
                collection: "article".into(),
                target: Some(Target::Ids(vec![mine, ok2, foil_draft, foil_review])),
            }
        )
        .await,
        Outcome::Deleted
    );
    let out = a.step("list after delete", article_list(None)).await;
    assert_eq!(
        rows(&out).len(),
        2,
        "only mine was deletable: ok1 was not named, ok2 is in review"
    );
    a.step(
        "bulk delete by filter",
        Call::BulkDelete {
            collection: "article".into(),
            target: Some(Target::Filter(filter(json!({"views": {"_gte": 0}})))),
        },
    )
    .await;
    let out = a.step("list at the end", article_list(None)).await;
    assert_eq!(
        rows(&out).len(),
        1,
        "ok2 (review) survives: outside the delete scope"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn author_permissions_give_the_same_outcomes_over_rest_and_soap() {
    let env = Env::new().await;
    env.article_collection().await;
    let role = env.role("author").await;
    env.permissions(
        &role,
        json!([
            {"collection": "article", "action": "read", "filter": {"owner": "$CURRENT_USER"}},
            {"collection": "article", "action": "create", "fields": ["title", "body", "status"],
             "presets": {"owner": "$CURRENT_USER"}, "filter": {"owner": "$CURRENT_USER"},
             "validation": {"status": {"_in": ["draft", "review"]}}},
            {"collection": "article", "action": "update", "fields": ["title", "body", "status"],
             "filter": {"owner": "$CURRENT_USER"},
             "validation": {"status": {"_in": ["draft", "review"]}}},
            {"collection": "article", "action": "delete",
             "filter": {"owner": "$CURRENT_USER", "status": "draft"}},
        ]),
    )
    .await;
    let (foil, _) = env.user("foil", Some(&role)).await;
    let foil_draft = uuid(
        &env.article(json!({"title": "foil draft", "status": "draft", "owner": foil}))
            .await,
    );
    let foil_review = uuid(
        &env.article(json!({"title": "foil review", "status": "review", "owner": foil}))
            .await,
    );

    let mut transcripts = Vec::new();
    for proto in [
        Proto::Rest,
        Proto::Soap(SoapVersion::V11),
        Proto::Soap(SoapVersion::V12),
    ] {
        let (me, client) = env.user("author", Some(&role)).await;
        let mut actor = Actor::new(&env, client, proto, &me, &foil);
        author_scenario(&mut actor, foil_draft, foil_review).await;
        transcripts.push((proto, actor.log));
    }
    let (_, rest) = &transcripts[0];
    assert!(rest.len() > 30, "the scenario ran: {} steps", rest.len());
    for (proto, log) in &transcripts[1..] {
        for ((l1, o1), (l2, o2)) in rest.iter().zip(log) {
            assert_eq!(l1, l2);
            assert_eq!(o1, o2, "step '{l1}': REST and {proto:?} differ");
        }
        assert_eq!(rest.len(), log.len());
    }
    // the foil's rows were never touched
    assert_eq!(
        env.article_count().await,
        2 + 3,
        "foil's two plus one surviving review item per actor"
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn field_restrictions_scope_checks_and_public_access_agree_with_rest() {
    let env = Env::new().await;
    env.article_collection().await;
    let published = env
        .article(json!({"title": "pub", "status": "published", "secret": "s1", "views": 3}))
        .await;
    let draft = env
        .article(json!({"title": "draft", "status": "draft", "secret": "s2"}))
        .await;
    let (published, draft) = (uuid(&published), uuid(&draft));

    // reader: some fields of some rows
    let viewer = env.role("viewer").await;
    env.permissions(
        &viewer,
        json!([{"collection": "article", "action": "read",
        "fields": ["title", "views"], "filter": {"status": "published"}}]),
    )
    .await;
    let (_, v) = env.user("viewer", Some(&viewer)).await;
    let out = agree(&env, &v, &article_list(None)).await;
    assert_eq!(bare(rows(&out)), [json!({"title": "pub", "views": 3})]);
    assert!(
        matches!(
            out,
            Outcome::Rows {
                total_count: Some(1),
                ..
            }
        ),
        "the count follows the permission"
    );
    assert_eq!(
        agree(
            &env,
            &v,
            &Call::Get {
                collection: "article".into(),
                id: draft,
                fields: None,
                version: Default::default(),
            }
        )
        .await,
        failed(404, "not_found")
    );
    agree(
        &env,
        &v,
        &Call::Get {
            collection: "article".into(),
            id: published,
            fields: None,
            version: Default::default(),
        },
    )
    .await;
    for call in [
        list(
            "article",
            ListArgs {
                fields: Some(vec!["secret".into()]),
                ..Default::default()
            },
        ),
        article_list(Some(json!({"secret": "s1"}))),
        list(
            "article",
            ListArgs {
                sort: vec![SortSpec::asc("secret")],
                ..Default::default()
            },
        ),
        Call::Get {
            collection: "article".into(),
            id: published,
            fields: Some(vec!["title".into(), "status".into()]),
            version: Default::default(),
        },
    ] {
        assert_eq!(
            agree(&env, &v, &call).await,
            failed(403, "field_not_allowed"),
            "{call:?}"
        );
    }
    // a viewer may not write at all
    for call in [
        article_create(json!([{"title": "x"}])),
        Call::Update {
            collection: "article".into(),
            id: published,
            patch: rec(json!({"title": "x"})),
            expected_draft_version: None,
        },
        Call::Delete {
            collection: "article".into(),
            id: published,
        },
        Call::BulkDelete {
            collection: "article".into(),
            target: None,
        },
        Call::BulkUpdate {
            collection: "article".into(),
            target: None,
            patch: rec(json!({"title": "x"})),
        },
    ] {
        assert_eq!(
            agree(&env, &v, &call).await,
            failed(403, "forbidden"),
            "{call:?}"
        );
    }

    // anonymous and users without permissions; the Public role applies to both
    let anon = env.anon.clone();
    for call in [
        article_list(None),
        Call::Get {
            collection: "article".into(),
            id: published,
            fields: None,
            version: Default::default(),
        },
        article_create(json!([{"title": "x"}])),
        Call::Delete {
            collection: "article".into(),
            id: published,
        },
        Call::BulkDelete {
            collection: "article".into(),
            target: None,
        },
        list("nothing", ListArgs::default()),
    ] {
        assert_eq!(
            agree(&env, &anon, &call).await,
            failed(401, "unauthenticated"),
            "{call:?}"
        );
    }
    let empty = env.role("empty").await;
    let (_, with_role) = env.user("empty", Some(&empty)).await;
    let (_, roleless) = env.user("roleless", None).await;
    assert_eq!(
        agree(&env, &with_role, &article_list(None)).await,
        failed(403, "forbidden")
    );
    assert_eq!(
        agree(&env, &roleless, &article_list(None)).await,
        failed(403, "forbidden")
    );
    // an unknown collection is indistinguishable from a forbidden one for callers without permission
    assert_eq!(
        agree(&env, &with_role, &list("nothing", ListArgs::default())).await,
        failed(403, "forbidden")
    );
    assert_eq!(
        agree(
            &env,
            &env.admin.clone(),
            &list("nothing", ListArgs::default())
        )
        .await,
        failed(404, "unknown_collection")
    );
    env.permissions("public", json!([{"collection": "article", "action": "read", "fields": ["title"], "filter": {"status": "published"}}])).await;
    for who in [&anon, &roleless] {
        let out = agree(&env, who, &article_list(None)).await;
        assert_eq!(bare(rows(&out)), [json!({"title": "pub"})]);
    }
    assert_eq!(
        agree(&env, &anon, &article_create(json!([{"title": "x"}]))).await,
        failed(401, "unauthenticated")
    );
    env.permissions(
        "public",
        json!([{"collection": "article", "action": "read", "filter": {"owner": "$CURRENT_ROLE"}}]),
    )
    .await;
    assert_eq!(
        agree(&env, &roleless, &article_list(None)).await,
        failed(403, "unresolved_variable")
    );
    assert_eq!(
        agree(&env, &anon, &article_list(None)).await,
        failed(401, "unauthenticated")
    );

    // post-write scope check: a row the caller could not read back may not be produced
    let scoped = env.role("scoped").await;
    env.permissions(&scoped, json!([
        {"collection": "article", "action": "read", "fields": ["title", "owner"], "filter": {"owner": "$CURRENT_USER"}},
        {"collection": "article", "action": "create", "fields": ["title", "owner"], "filter": {"owner": "$CURRENT_USER"}},
        {"collection": "article", "action": "update", "fields": ["title", "owner"], "filter": {"owner": "$CURRENT_USER"}},
    ])).await;
    let (me, s) = env.user("scoped", Some(&scoped)).await;
    let before = env.article_count().await;
    let elsewhere = Uuid::new_v4().to_string();
    assert_eq!(
        agree(
            &env,
            &s,
            &article_create(json!([{"title": "away", "owner": elsewhere}]))
        )
        .await,
        failed(403, "forbidden")
    );
    assert_eq!(env.article_count().await, before, "rolled back");
    // writing within the scope, over both protocols
    for v in BOTH {
        let Reply::Rows { rows: made, .. } = soap(
            &env,
            &s,
            &article_create(json!([{"title": format!("home {v:?}"), "owner": me}])),
            v,
        )
        .await
        .unwrap() else {
            panic!()
        };
        let id = uuid(made[0]["id"].as_str().unwrap());
        // moving it out of scope is refused and rolled back
        let moved = Call::Update {
            collection: "article".into(),
            id,
            patch: rec(json!({"owner": elsewhere})),
            expected_draft_version: None,
        };
        assert_eq!(agree(&env, &s, &moved).await, failed(403, "forbidden"));
        let moved_bulk = Call::BulkUpdate {
            collection: "article".into(),
            target: Some(Target::Ids(vec![id])),
            patch: rec(json!({"owner": elsewhere})),
        };
        assert_eq!(agree(&env, &s, &moved_bulk).await, failed(403, "forbidden"));
        let still = agree(
            &env,
            &s,
            &Call::Get {
                collection: "article".into(),
                id,
                fields: None,
                version: Default::default(),
            },
        )
        .await;
        assert_eq!(rows(&still)[0]["owner"], json!(me));
        // no read permission on the other columns: they stay out of the response
        assert!(!rows(&still)[0].contains_key("status"));
    }
    // a role that may create but not read gets only the system columns back
    let blind = env.role("blind").await;
    env.permissions(
        &blind,
        json!([{"collection": "article", "action": "create"}]),
    )
    .await;
    let (_, b) = env.user("blind", Some(&blind)).await;
    for v in BOTH {
        let Reply::Rows { rows: made, .. } =
            soap(&env, &b, &article_create(json!([{"title": "blind"}])), v)
                .await
                .unwrap()
        else {
            panic!()
        };
        let mut keys: Vec<&String> = made[0].keys().collect();
        keys.sort();
        assert_eq!(keys, ["created_at", "id", "updated_at"]);
    }
    let (s, body) = b.post("/items/article", json!({"title": "blind"})).await;
    assert_eq!(s, StatusCode::CREATED);
    assert_eq!(body["data"].as_object().unwrap().len(), 3);
    env.cleanup().await;
}

// ------------------------------------------------------------------ faults

#[tokio::test(flavor = "multi_thread")]
async fn faults_carry_the_rest_codes_in_both_dialects() {
    let env = Env::new().await;
    env.article_collection().await;
    let admin = env.admin.clone();

    for v in BOTH {
        let wrap = |op: &str| envelope(v, "", op);
        // an invalid value names the field
        let r = post_raw(
            &admin,
            content_type(v),
            wrap(&format!(r#"<create_article xmlns="{TNS}"><item><title>t</title><views>many</views></item></create_article>"#)),
        )
        .await;
        let f = r.fault();
        assert_eq!(
            (f.status, f.code.as_str(), f.field()),
            (400, "invalid_value", Some("views")),
            "{}",
            r.text
        );
        assert_eq!(r.status, StatusCode::from_u16(f.http_status(v)).unwrap());
        assert_eq!(r.content_type, v.content_type());
        match v {
            SoapVersion::V11 => {
                assert!(
                    r.text.contains("<faultcode>soap:Client</faultcode>"),
                    "{}",
                    r.text
                );
                assert!(r.text.contains("<faultstring>"));
            }
            SoapVersion::V12 => {
                assert!(
                    r.text.contains("<env:Value>env:Sender</env:Value>"),
                    "{}",
                    r.text
                );
                assert!(
                    r.text.contains("<env:Value>o:invalid_value</env:Value>"),
                    "the REST code is the subcode"
                );
            }
        }
        // missing required field, from the query layer
        let r = post_raw(
            &admin,
            content_type(v),
            wrap(&format!(
                r#"<create_article xmlns="{TNS}"><item><body>x</body></item></create_article>"#
            )),
        )
        .await;
        assert_eq!(
            (r.fault().status, r.fault().code),
            (422, "missing_field".into())
        );
        // unknown field in an item
        let r = post_raw(&admin, content_type(v), wrap(&format!(r#"<create_article xmlns="{TNS}"><item><title>t</title><nope>1</nope></item></create_article>"#))).await;
        assert_eq!(
            (r.fault().status, r.fault().code),
            (422, "unknown_field".into())
        );
        // unknown collection, unknown operation
        let r = post_raw(
            &admin,
            content_type(v),
            wrap(&format!(r#"<list_ghost xmlns="{TNS}"/>"#)),
        )
        .await;
        assert_eq!(
            (r.fault().status, r.fault().code),
            (404, "unknown_collection".into())
        );
        let r = post_raw(
            &admin,
            content_type(v),
            wrap(&format!(r#"<explode_article xmlns="{TNS}"/>"#)),
        )
        .await;
        assert_eq!(r.fault().code, "unknown_operation");
        // a response element is not an operation
        let r = post_raw(
            &admin,
            content_type(v),
            wrap(&format!(r#"<list_articleResponse xmlns="{TNS}"/>"#)),
        )
        .await;
        assert_eq!(r.fault().status / 100, 4, "{}", r.text);
        // not found
        let r = post_raw(
            &admin,
            content_type(v),
            wrap(&format!(
                r#"<get_article xmlns="{TNS}"><id>{}</id></get_article>"#,
                Uuid::new_v4()
            )),
        )
        .await;
        assert_eq!(
            (r.fault().status, r.fault().code),
            (404, "not_found".into())
        );
        let r = post_raw(
            &admin,
            content_type(v),
            wrap(&format!(
                r#"<get_article xmlns="{TNS}"><id>nope</id></get_article>"#
            )),
        )
        .await;
        assert_eq!(
            (
                r.fault().status,
                r.fault().code,
                r.fault().field().map(str::to_string)
            ),
            (400, "invalid_value".into(), Some("id".into()))
        );
        // structure problems
        for (what, body) in [
            ("missing id", format!(r#"<get_article xmlns="{TNS}"/>"#)),
            (
                "unexpected element",
                format!(
                    r#"<get_article xmlns="{TNS}"><id>{}</id><bogus/></get_article>"#,
                    Uuid::new_v4()
                ),
            ),
            (
                "duplicate element",
                format!(
                    r#"<get_article xmlns="{TNS}"><id>{0}</id><id>{0}</id></get_article>"#,
                    Uuid::new_v4()
                ),
            ),
            (
                "wrong namespace",
                r#"<get_article xmlns="urn:other"/>"#.to_string(),
            ),
            (
                "unqualified child",
                format!(
                    r#"<get_article xmlns="{TNS}"><id xmlns="">{}</id></get_article>"#,
                    Uuid::new_v4()
                ),
            ),
            (
                "bad limit",
                format!(r#"<list_article xmlns="{TNS}"><limit>-1</limit></list_article>"#),
            ),
            (
                "bad boolean",
                format!(
                    r#"<list_article xmlns="{TNS}"><totalCount>maybe</totalCount></list_article>"#
                ),
            ),
            (
                "duplicate field",
                format!(
                    r#"<create_article xmlns="{TNS}"><item><title>a</title><title>b</title></item></create_article>"#
                ),
            ),
        ] {
            let r = post_raw(&admin, content_type(v), wrap(&body)).await;
            let f = r.fault();
            assert_eq!(
                (f.status, f.code.as_str()),
                (400, "invalid_request"),
                "{what}: {}",
                r.text
            );
            assert_eq!(f.class(), ochna_soap::fault::FaultClass::Sender);
        }
        // bulk needs exactly one of keys / filter
        let r = post_raw(
            &admin,
            content_type(v),
            wrap(&format!(r#"<bulkDelete_article xmlns="{TNS}"/>"#)),
        )
        .await;
        assert_eq!(
            (r.fault().status, r.fault().code),
            (400, "invalid_operation".into())
        );
        // a conflict, with the same redaction as REST
        let item = format!("<item><title>a</title><slug>same{v:?}</slug></item>");
        let ok = post_raw(
            &admin,
            content_type(v),
            wrap(&format!(
                r#"<create_article xmlns="{TNS}">{item}</create_article>"#
            )),
        )
        .await;
        assert_eq!(ok.status, StatusCode::OK, "{}", ok.text);
        let r = post_raw(
            &admin,
            content_type(v),
            wrap(&format!(
                r#"<create_article xmlns="{TNS}">{item}</create_article>"#
            )),
        )
        .await;
        assert_eq!((r.fault().status, r.fault().code), (409, "conflict".into()));
        assert!(
            !r.text.contains(&format!("same{v:?}")),
            "the clashing value is not leaked: {}",
            r.text
        );
    }

    // a fault is a SOAP 1.1 / 1.2 document a parser accepts
    let r = post_raw(
        &admin,
        "text/xml",
        envelope(
            SoapVersion::V11,
            "",
            &format!(r#"<list_ghost xmlns="{TNS}"/>"#),
        ),
    )
    .await;
    let doc = xml::parse(r.text.as_bytes(), &big_limits()).unwrap();
    assert!(doc.is(NS_ENV11, "Envelope") && doc.children[0].children[0].is(NS_ENV11, "Fault"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn soap_level_faults_and_content_types() {
    let env = Env::new().await;
    env.article_collection().await;
    let admin = env.admin.clone();
    let op = format!(r#"<list_article xmlns="{TNS}"/>"#);

    // not an envelope / wrong SOAP version / not XML
    let r = post_raw(&admin, "text/xml", "<hello/>").await;
    assert_eq!(
        (r.status, r.fault().code),
        (StatusCode::INTERNAL_SERVER_ERROR, "invalid_request".into())
    );
    let r = post_raw(
        &admin,
        "text/xml",
        r#"<e:Envelope xmlns:e="urn:nope"><e:Body/></e:Envelope>"#,
    )
    .await;
    assert_eq!(r.fault().code, "version_mismatch");
    assert!(r.text.contains("soap:VersionMismatch"));
    let r = post_raw(
        &admin,
        "application/soap+xml",
        r#"<e:Envelope xmlns:e="urn:nope"><e:Body/></e:Envelope>"#,
    )
    .await;
    assert!(r.text.contains("env:VersionMismatch"), "{}", r.text);
    let r = post_raw(&admin, "text/xml", "not xml at all").await;
    assert_eq!(r.fault().code, "invalid_request");
    let r = post_raw(&admin, "text/xml", envelope(SoapVersion::V11, "", "")).await;
    assert_eq!(r.fault().code, "invalid_request");
    let r = post_raw(
        &admin,
        "text/xml",
        envelope(SoapVersion::V11, "", &format!("{op}{op}")),
    )
    .await;
    assert_eq!(r.fault().code, "invalid_request");

    // content types: both dialects, charset, anything else is refused
    for ct in [
        "text/xml",
        "text/xml; charset=utf-8",
        "text/xml;charset=\"UTF-8\"",
        "application/xml",
        "TEXT/XML",
    ] {
        let r = post_raw(&admin, ct, envelope(SoapVersion::V11, "", &op)).await;
        assert_eq!(r.status, StatusCode::OK, "{ct}: {}", r.text);
        assert_eq!(
            r.content_type,
            SoapVersion::V11.content_type(),
            "the answer follows the envelope"
        );
    }
    let r = post_raw(
        &admin,
        "application/soap+xml; charset=utf-8; action=\"urn:x\"",
        envelope(SoapVersion::V12, "", &op),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.content_type, SoapVersion::V12.content_type());
    // a 1.2 envelope sent as text/xml is still understood and answered as 1.2
    let r = post_raw(&admin, "text/xml", envelope(SoapVersion::V12, "", &op)).await;
    assert_eq!(
        (r.status, r.content_type.as_str()),
        (StatusCode::OK, SoapVersion::V12.content_type())
    );
    for ct in ["application/json", "text/plain", ""] {
        let r = post_raw(&admin, ct, envelope(SoapVersion::V11, "", &op)).await;
        assert_eq!(r.fault().code, "invalid_request", "{ct:?}");
    }
    let r = post_raw(
        &admin,
        "text/xml; charset=iso-8859-1",
        envelope(SoapVersion::V11, "", &op),
    )
    .await;
    assert_eq!(r.fault().code, "invalid_request");
    // the SOAPAction header is not needed and not trusted
    let r = admin
        .request(
            Method::POST,
            "/soap",
            &[
                ("content-type", "text/xml"),
                ("soapaction", "\"urn:other#delete_article\""),
            ],
            Body::from(envelope(SoapVersion::V11, "", &op)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);

    // headers: mustUnderstand and WS-Security are refused loudly
    let must = r#"<e:Header><x:h xmlns:x="urn:x" e:mustUnderstand="1"/></e:Header>"#;
    let r = post_raw(&admin, "text/xml", envelope(SoapVersion::V11, must, &op)).await;
    assert_eq!(r.fault().code, "must_understand");
    assert!(r.text.contains("soap:MustUnderstand"));
    let must12 = r#"<e:Header><x:h xmlns:x="urn:x" e:mustUnderstand="true"/></e:Header>"#;
    let r = post_raw(
        &admin,
        "application/soap+xml",
        envelope(SoapVersion::V12, must12, &op),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.text.contains("env:MustUnderstand"), "{}", r.text);
    let wsse = format!(
        r#"<e:Header><wsse:Security xmlns:wsse="{}" e:mustUnderstand="1"><wsse:UsernameToken><wsse:Username>a</wsse:Username><wsse:Password>b</wsse:Password></wsse:UsernameToken></wsse:Security></e:Header>"#,
        ochna_soap::names::NS_WSSE
    );
    let r = post_raw(
        &env.anon,
        "text/xml",
        envelope(SoapVersion::V11, &wsse, &op),
    )
    .await;
    let f = r.fault();
    assert_eq!(f.code, "must_understand");
    assert!(f.message.contains("Authorization: Bearer"), "{}", f.message);
    // a harmless header is ignored
    let ok = r#"<e:Header><x:trace xmlns:x="urn:x">1</x:trace></e:Header>"#;
    let r = post_raw(&admin, "text/xml", envelope(SoapVersion::V11, ok, &op)).await;
    assert_eq!(r.status, StatusCode::OK);

    // other methods on /soap
    let (s, b) = admin.put("/soap", json!({})).await;
    assert_eq!(
        (s, b["error"]["code"].as_str()),
        (StatusCode::METHOD_NOT_ALLOWED, Some("method_not_allowed"))
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn authentication_uses_the_authorization_header() {
    let env = Env::new().await;
    env.article_collection().await;
    let op = format!(r#"<list_article xmlns="{TNS}"/>"#);
    let (admin_id, _) = {
        let (s, b) = env.admin.get("/users/me").await;
        assert_eq!(s, StatusCode::OK);
        (b["data"]["id"].as_str().unwrap().to_string(), ())
    };

    // a bad token is a 401 fault, never an anonymous call
    for v in BOTH {
        let bad = Client::bearer(&env.node, "not-a-token");
        let r = post_raw(&bad, content_type(v), envelope(v, "", &op)).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text);
        assert_eq!(r.fault().code, "token_invalid");
        assert!(r.www_authenticate.as_deref().unwrap().starts_with("Bearer"));
    }
    // a valid API token works like a JWT
    let (s, b) = env
        .admin
        .post("/tokens", json!({"name": "soap", "user_id": admin_id}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let pat = Client::bearer(&env.node, b["data"]["token"].as_str().unwrap());
    let r = post_raw(&pat, "text/xml", envelope(SoapVersion::V11, "", &op)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    // no header: anonymous, and without a Public permission that is a 401 fault
    let r = post_raw(&env.anon, "text/xml", envelope(SoapVersion::V11, "", &op)).await;
    assert_eq!(
        (r.status, r.fault().code),
        (StatusCode::UNAUTHORIZED, "unauthenticated".into())
    );
    // ... unless the Public role may read
    env.permissions(
        "public",
        json!([{"collection": "article", "action": "read", "fields": ["title"]}]),
    )
    .await;
    let r = post_raw(&env.anon, "text/xml", envelope(SoapVersion::V11, "", &op)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    env.cleanup().await;
}

// ------------------------------------------------------------ hostile input

#[tokio::test(flavor = "multi_thread")]
async fn xxe_entities_dtds_and_oversized_input_are_refused() {
    let env = Env::new().await;
    env.article_collection().await;
    let admin = env.admin.clone();
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    let secret_marker = passwd.lines().next().unwrap_or("root:").to_string();

    for v in BOTH {
        let ns = v.envelope_ns();
        let stored = env.article_count().await;
        // external entity, in text and in an attribute
        let xxe = format!(
            r#"<?xml version="1.0"?><!DOCTYPE e [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>
<e:Envelope xmlns:e="{ns}"><e:Body><create_article xmlns="{TNS}"><item><title>&xxe;</title></item></create_article></e:Body></e:Envelope>"#
        );
        let r = post_raw(&admin, content_type(v), xxe).await;
        assert_eq!(r.fault().code, "invalid_request", "{}", r.text);
        assert!(
            !r.text.contains(&secret_marker),
            "no file content in the answer"
        );
        assert_eq!(env.article_count().await, stored, "nothing was stored");
        // parameter entities and external DTDs
        for dtd in [
            r#"<!DOCTYPE e SYSTEM "http://127.0.0.1:9/evil.dtd">"#,
            r#"<!DOCTYPE e [<!ENTITY % p SYSTEM "file:///etc/passwd"> %p;]>"#,
            r#"<!DOCTYPE e [<!ELEMENT e ANY>]>"#,
        ] {
            let doc = format!(
                r#"<?xml version="1.0"?>{dtd}<e:Envelope xmlns:e="{ns}"><e:Body><list_article xmlns="{TNS}"/></e:Body></e:Envelope>"#
            );
            let r = post_raw(&admin, content_type(v), doc).await;
            assert_eq!(r.fault().code, "invalid_request", "{dtd}: {}", r.text);
        }
        // billion laughs: refused at the DOCTYPE, instantly and cheaply
        let mut bomb = String::from(r#"<?xml version="1.0"?><!DOCTYPE lolz [<!ENTITY lol "lol">"#);
        let mut prev = "lol".to_string();
        for i in 1..=9 {
            let name = format!("lol{i}");
            bomb.push_str(&format!(
                r#"<!ENTITY {name} "{}">"#,
                format!("&{prev};").repeat(10)
            ));
            prev = name;
        }
        bomb.push_str(&format!(r#"]><e:Envelope xmlns:e="{ns}"><e:Body><create_article xmlns="{TNS}"><item><title>&{prev};</title></item></create_article></e:Body></e:Envelope>"#));
        let started = std::time::Instant::now();
        let r = post_raw(&admin, content_type(v), bomb).await;
        assert_eq!(r.fault().code, "invalid_request");
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(r.text.len() < 2000, "no expansion in the answer");
        // undeclared entity references and processing instructions
        for body in [
            format!(
                r#"<create_article xmlns="{TNS}"><item><title>&nbsp;</title></item></create_article>"#
            ),
            format!(r#"<?xml-stylesheet href="x"?><list_article xmlns="{TNS}"/>"#),
            format!(r#"<list_article xmlns="{TNS}"><?pi x?></list_article>"#),
        ] {
            let r = post_raw(&admin, content_type(v), envelope(v, "", &body)).await;
            assert_eq!(r.fault().code, "invalid_request", "{body}");
        }
        // the predefined entities and character references are fine
        let ok = format!(
            r#"<create_article xmlns="{TNS}"><item><title>a &amp; b &lt;c&gt; &#x41;&#66; &quot;q&quot; &apos;</title></item></create_article>"#
        );
        let r = post_raw(&admin, content_type(v), envelope(v, "", &ok)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert!(r.text.contains("a &amp; b &lt;c&gt; AB"), "{}", r.text);
        // other encodings
        let latin = r#"<?xml version="1.0" encoding="ISO-8859-1"?><e/>"#;
        assert_eq!(
            post_raw(&admin, content_type(v), latin).await.fault().code,
            "invalid_request"
        );
        // CDATA is fine, control characters are not
        let cdata = format!(
            r#"<create_article xmlns="{TNS}"><item><title><![CDATA[<raw & text>]]></title></item></create_article>"#
        );
        let r = post_raw(&admin, content_type(v), envelope(v, "", &cdata)).await;
        assert!(r.text.contains("&lt;raw &amp; text&gt;"), "{}", r.text);
        let ctl = format!(
            r#"<create_article xmlns="{TNS}"><item><title>a&#1;b</title></item></create_article>"#
        );
        assert_eq!(
            post_raw(&admin, content_type(v), envelope(v, "", &ctl))
                .await
                .fault()
                .code,
            "invalid_request"
        );
    }

    // size, depth, element and attribute limits
    let big = envelope(
        SoapVersion::V11,
        "",
        &format!(
            r#"<create_article xmlns="{TNS}"><item><title>{}</title></item></create_article>"#,
            "x".repeat(2 << 20)
        ),
    );
    let r = post_raw(&admin, "text/xml", big).await;
    assert_eq!(
        (r.status, r.fault().status, r.fault().code),
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            413,
            "payload_too_large".into()
        )
    );
    let deep = format!("{}{}", "<a>".repeat(200), "</a>".repeat(200));
    let r = post_raw(&admin, "text/xml", envelope(SoapVersion::V11, "", &deep)).await;
    assert_eq!(r.fault().status, 413, "{}", r.text);
    let wide = format!(
        "<list_article xmlns=\"{TNS}\"><filter>{}</filter></list_article>",
        "<_and/>".repeat(60_000)
    );
    assert_eq!(
        post_raw(&admin, "text/xml", envelope(SoapVersion::V11, "", &wide))
            .await
            .fault()
            .status,
        413
    );
    let attrs: String = (0..100).map(|i| format!(" a{i}=\"1\"")).collect();
    let r = post_raw(
        &admin,
        "text/xml",
        envelope(
            SoapVersion::V11,
            "",
            &format!("<list_article xmlns=\"{TNS}\"{attrs}/>"),
        ),
    )
    .await;
    assert_eq!(r.fault().status, 413);
    // a filter nested deeper than the filter language allows
    let nested = format!("{}{}", "<_not>".repeat(30), "</_not>".repeat(30));
    let r = post_raw(
        &admin,
        "text/xml",
        envelope(
            SoapVersion::V11,
            "",
            &format!("<list_article xmlns=\"{TNS}\"><filter>{nested}</filter></list_article>"),
        ),
    )
    .await;
    assert_eq!(
        (r.fault().status, r.fault().code),
        (400, "filter_too_deep".into()),
        "{}",
        r.text
    );
    // too many values in an _in list
    let values: String = (0..1001).map(|i| format!("<value>{i}</value>")).collect();
    let r = post_raw(&admin, "text/xml", envelope(SoapVersion::V11, "", &format!("<list_article xmlns=\"{TNS}\"><filter><views><_in>{values}</_in></views></filter></list_article>"))).await;
    assert_eq!(r.fault().code, "limit_exceeded", "{}", r.text);
    // the body is not read for a caller that failed authentication
    let bad = Client::bearer(&env.node, "nope");
    let r = post_raw(&bad, "text/xml", vec![b'x'; 8 << 20]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_and_switches_come_from_the_configuration() {
    let mut opts = test_options();
    opts.soap.limits.max_body_bytes = 1500;
    opts.soap.limits.max_depth = 6;
    opts.soap.endpoint_url = Some("https://cms.example.com/api/soap".into());
    let env = Env::with_options(opts).await;
    env.article_collection().await;
    let op = format!(r#"<list_article xmlns="{TNS}"/>"#);
    let r = post_raw(&env.admin, "text/xml", envelope(SoapVersion::V11, "", &op)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let long = format!(
        r#"<create_article xmlns="{TNS}"><item><title>{}</title></item></create_article>"#,
        "x".repeat(2000)
    );
    let r = post_raw(
        &env.admin,
        "text/xml",
        envelope(SoapVersion::V11, "", &long),
    )
    .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    let deep = format!(
        "<list_article xmlns=\"{TNS}\"><filter><_not><_not><_not/></_not></_not></filter></list_article>"
    );
    let r = post_raw(
        &env.admin,
        "text/xml",
        envelope(SoapVersion::V11, "", &deep),
    )
    .await;
    assert_eq!(r.fault().status, 413, "{}", r.text);
    // the WSDL advertises the configured address whatever Host says
    let w = env
        .admin
        .request(
            Method::GET,
            "/soap?wsdl",
            &[("host", "internal:8080")],
            Body::empty(),
        )
        .await;
    let text = String::from_utf8(w.body).unwrap();
    assert!(text.contains(r#"location="https://cms.example.com/api/soap""#));
    assert!(!text.contains("internal:8080"));
    env.cleanup().await;

    // switched off: the endpoint does not exist
    let mut opts = test_options();
    opts.soap.enabled = false;
    let env = Env::with_options(opts).await;
    let r = post_raw(&env.admin, "text/xml", envelope(SoapVersion::V11, "", &op)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let (s, b) = env.admin.get("/soap?wsdl").await;
    assert_eq!(
        (s, b["error"]["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    // REST is unaffected
    assert_eq!(env.admin.get("/health").await.0, StatusCode::OK);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_schema_change_shows_up_in_the_wsdl_and_the_operations_without_a_restart() {
    let env = Env::new().await;
    env.collection(
        "note",
        json!([{"name": "title", "type": "string", "nullable": false}]),
    )
    .await;
    let wsdl = || async {
        let r = env
            .admin
            .request(Method::GET, "/soap?wsdl", &[("host", "h")], Body::empty())
            .await;
        assert_eq!(r.status, StatusCode::OK);
        String::from_utf8(r.body).unwrap()
    };
    let before = wsdl().await;
    assert!(before.contains("name=\"list_note\"") && !before.contains("name=\"list_memo\""));
    assert!(!before.contains("name=\"rating\""));
    assert_eq!(before, wsdl().await, "stable within a version");
    let v_before = snapshot(&env).version;

    // a new field
    let (s, b) = env
        .admin
        .post(
            "/schema/collections/note/fields",
            json!({"name": "rating", "type": "integer"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let after = wsdl().await;
    assert_ne!(before, after);
    assert!(after.contains("name=\"rating\""));
    assert!(after.contains(&format!("schema version {}", snapshot(&env).version)));
    assert!(snapshot(&env).version > v_before);
    let call = Call::Create {
        collection: "note".into(),
        items: vec![rec(json!({"title": "t", "rating": 4}))],
    };
    let Reply::Rows { rows: made, .. } = soap(&env, &env.admin, &call, SoapVersion::V11)
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(made[0]["rating"], json!(4));
    // ... filterable at once
    let f = list(
        "note",
        ListArgs {
            filter: Some(filter(json!({"rating": {"_gte": 4}}))),
            ..Default::default()
        },
    );
    assert_eq!(rows(&agree(&env, &env.admin, &f).await).len(), 1);

    // a new collection gets its operations
    env.collection("memo", json!([{"name": "text", "type": "text"}]))
        .await;
    let after = wsdl().await;
    assert!(after.contains("name=\"list_memo\"") && after.contains("name=\"bulkDelete_memo\""));
    let memo = Call::Create {
        collection: "memo".into(),
        items: vec![rec(json!({"text": "hi"}))],
    };
    soap(&env, &env.admin, &memo, SoapVersion::V12)
        .await
        .unwrap();

    // a dropped field disappears from the schema and the operation refuses it
    let (s, _) = env
        .admin
        .delete("/schema/collections/note/fields/rating?confirm=true")
        .await;
    assert!(s.is_success(), "{s}");
    assert!(!wsdl().await.contains("name=\"rating\""));
    let err = soap(&env, &env.admin, &call, SoapVersion::V11)
        .await
        .unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (422, "unknown_field"));
    // a dropped collection disappears
    let (s, _) = env
        .admin
        .delete("/schema/collections/memo?confirm=true")
        .await;
    assert!(s.is_success(), "{s}");
    assert!(!wsdl().await.contains("name=\"list_memo\""));
    let err = soap(&env, &env.admin, &memo, SoapVersion::V11)
        .await
        .unwrap_err();
    assert_eq!(err.code, "unknown_collection");
    env.cleanup().await;
}

/// A schema change on one node reaches another node's WSDL without a restart.
#[tokio::test(flavor = "multi_thread")]
async fn another_node_serves_the_new_wsdl_after_a_schema_change() {
    let db = TestDb::create().await;
    let n1 = db.node("n1").await;
    let n2 = db.node("n2").await;
    let a1 = Client::admin(&n1).await;
    let a2 = Client::login(&n2, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let wsdl = |c: Client| async move {
        let r = c
            .request(Method::GET, "/soap?wsdl", &[], Body::empty())
            .await;
        String::from_utf8(r.body).unwrap()
    };
    assert!(!wsdl(a2.clone()).await.contains("list_gadget"));
    let (s, b) = a1
        .post(
            "/schema/collections",
            json!({"name": "gadget", "fields": [{"name": "model", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let seen = wait_until(std::time::Duration::from_secs(5), || {
        let a2 = a2.clone();
        async move { wsdl(a2).await.contains("list_gadget") }
    })
    .await;
    assert!(seen.is_some(), "node 2 never served the new operation");
    drop((n1, n2));
    db.cleanup().await;
}

// ------------------------------------------------- content workflow (ADR-013)

#[tokio::test(flavor = "multi_thread")]
async fn soap_workflow_operations_exist_only_for_opted_in_collections_and_agree_with_rest() {
    let env = Env::new().await;
    env.article_collection().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "post", "workflow": "draft_publish",
                   "fields": [{"name": "title", "type": "string", "nullable": false}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let perms = |actions: &[&str]| {
        Value::Array(
            actions
                .iter()
                .map(|a| json!({"collection": "post", "action": a}))
                .collect(),
        )
    };
    env.permissions("public", perms(&["read"])).await;
    let writer_role = env.role("writer").await;
    env.permissions(&writer_role, perms(&["read", "create", "update"]))
        .await;
    let editor_role = env.role("editor").await;
    env.permissions(
        &editor_role,
        perms(&["read", "create", "update", "publish"]),
    )
    .await;
    let (_, writer) = env.user("writer", Some(&writer_role)).await;
    let (_, editor) = env.user("editor", Some(&editor_role)).await;

    // the WSDL has the three verbs for `post` only
    let (s, _) = env.admin.get("/soap?wsdl").await;
    assert_eq!(s, StatusCode::OK);
    let wsdl = generate_wsdl(&snapshot(&env), ENDPOINT_PLACEHOLDER);
    for op in ["publish_post", "unpublish_post", "schedule_post"] {
        assert!(wsdl.contains(&format!("name=\"{op}\"")), "{op}");
    }
    assert!(!wsdl.contains("publish_article") && !wsdl.contains("schedule_article"));

    let (s, b) = env
        .admin
        .post("/items/post", json!({"title": "first"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let id = uuid(b["data"]["id"].as_str().unwrap());
    let publish = Call::Workflow {
        collection: "post".into(),
        id,
        op: ochna_query::WorkflowOp::Publish {
            expected_draft_version: None,
        },
    };

    // drafts are hidden from the public in SOAP as in REST
    let list_all = list("post", ListArgs::default());
    let o = agree(&env, &env.anon, &list_all).await;
    assert!(rows(&o).is_empty());
    let o = agree(&env, &writer, &list_all).await;
    assert_eq!(rows(&o).len(), 1);

    // the writer cannot publish; REST and SOAP say the same
    let o = agree(&env, &writer, &publish).await;
    assert_eq!(o, failed(403, "forbidden"));
    let o = agree(&env, &env.anon, &publish).await;
    assert_eq!(o, failed(401, "unauthenticated"));

    // the editor publishes in SOAP 1.1 and 1.2 (idempotent, so repeatable)
    for v in BOTH {
        let reply = soap(&env, &editor, &publish, v).await.expect("publish");
        let Reply::Rows { rows, .. } = reply else {
            panic!("expected rows")
        };
        assert_eq!(rows[0]["status"], "published", "{v:?}");
    }
    let o = agree(&env, &env.anon, &list_all).await;
    assert_eq!(rows(&o).len(), 1);

    // unpublish to archived, schedule in the past is refused identically
    let archive = Call::Workflow {
        collection: "post".into(),
        id,
        op: ochna_query::WorkflowOp::Unpublish { archive: true },
    };
    let reply = soap(&env, &editor, &archive, SoapVersion::V12)
        .await
        .expect("unpublish");
    let Reply::Rows { rows, .. } = reply else {
        panic!("expected rows")
    };
    assert_eq!(rows[0]["status"], "archived");
    let past = Call::Workflow {
        collection: "post".into(),
        id,
        op: ochna_query::WorkflowOp::Schedule {
            publish_at: Some(Some("2001-01-01T00:00:00Z".into())),
            unpublish_at: None,
        },
    };
    let o = agree(&env, &editor, &past).await;
    assert_eq!(o, failed(400, "invalid_value"));
    env.cleanup().await;
}
