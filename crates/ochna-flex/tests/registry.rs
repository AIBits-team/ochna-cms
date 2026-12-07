//! The versioned attribute registry: definition, alteration, history,
//! retirement and cross-node cache behaviour.

mod common;

use std::time::Duration;

use common::*;
use ochna_flex::{AttributePatch, AttributeSpec, CollectionOptions};
use ochna_schema::FieldType;
use serde_json::json;

fn patch() -> AttributePatch {
    AttributePatch::default()
}

async fn schema_version(db: &TestDb, c: &str) -> i64 {
    sqlx::query_scalar("SELECT schema_version FROM flex_collections WHERE name = $1")
        .bind(c)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn definition_history_and_versions() {
    let db = TestDb::create().await;
    db.collection(
        "c",
        CollectionOptions {
            infer_attributes: false,
            projection: true,
        },
    )
    .await;
    let v0 = schema_version(&db, "c").await;
    let a = db
        .store
        .define_attribute("c", AttributeSpec::new("age", FieldType::String))
        .await
        .unwrap();
    assert_eq!(a.version, 1);
    assert!(
        schema_version(&db, "c").await > v0,
        "the collection version moves"
    );

    // defining it twice is a conflict; so are bad names
    let e = db
        .store
        .define_attribute("c", AttributeSpec::new("age", FieldType::Integer))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "conflict");
    for bad in ["Age", "id", "created_at", "select", "a b", ""] {
        let e = db
            .store
            .define_attribute("c", AttributeSpec::new(bad, FieldType::String))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "invalid_operation", "{bad}");
    }
    let e = db
        .store
        .define_attribute("ghost", AttributeSpec::new("x", FieldType::String))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "unknown_collection");

    db.ok(json!({"op": "create", "collection": "c", "items": [{"age": "41"}, {"age": "7"}]}))
        .await;

    // type change string -> integer converts the stored values
    let b = db
        .store
        .alter_attribute(
            "c",
            "age",
            AttributePatch {
                value_type: Some(FieldType::Integer),
                ..patch()
            },
        )
        .await
        .unwrap();
    assert_eq!((b.version, b.value_type), (2, FieldType::Integer));
    assert_eq!(b.id, a.id, "identity survives");
    assert_eq!(db.count("flex_v_string").await, 0);
    assert_eq!(db.count("flex_v_integer").await, 2);
    let out = db
        .ok(json!({"op": "read", "collection": "c", "sort": [{"field": "age"}], "fields": ["age"]}))
        .await;
    assert_eq!(out.rows[0]["age"], 7, "now a number, in the projection too");
    assert_eq!(out.rows[1]["age"], 41);
    let out = db
        .ok(json!({"op": "read", "collection": "c", "filter": {"age": {"_gt": 10}}, "total_count": true}))
        .await;
    assert_eq!(out.total_count, Some(1));

    // rename + required + default in one change: one version
    let c = db
        .store
        .alter_attribute(
            "c",
            "age",
            AttributePatch {
                name: Some("years".into()),
                required: Some(true),
                default: Some(Some(json!(18))),
                ..patch()
            },
        )
        .await
        .unwrap();
    assert_eq!((c.version, c.name.as_str()), (3, "years"));
    // the old name is gone, the data followed the rename
    let e = db
        .run(json!({"op": "read", "collection": "c", "filter": {"age": 1}}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "unknown_field");
    let out = db
        .ok(json!({"op": "read", "collection": "c", "filter": {"years": 41}, "fields": ["years"]}))
        .await;
    assert_eq!(out.rows.len(), 1);
    // the default now fills in on create
    let out = db
        .ok(json!({"op": "create", "collection": "c", "items": [{}]}))
        .await;
    assert_eq!(out.rows[0]["years"], 18);

    // a change that changes nothing does not bump the version
    let same = db
        .store
        .alter_attribute("c", "years", patch())
        .await
        .unwrap();
    assert_eq!(same.version, 3);
    let same = db
        .store
        .alter_attribute(
            "c",
            "years",
            AttributePatch {
                value_type: Some(FieldType::Integer),
                required: Some(true),
                ..patch()
            },
        )
        .await
        .unwrap();
    assert_eq!(same.version, 3);

    db.store.retire_attribute("c", "years").await.unwrap();
    let hist = db.store.attribute_history("c", "years").await.unwrap();
    let summary: Vec<(i32, &str, FieldType, &str)> = hist
        .iter()
        .map(|h| (h.version, h.name.as_str(), h.value_type, h.change.as_str()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (1, "age", FieldType::String, "defined"),
            (2, "age", FieldType::Integer, "type"),
            (3, "years", FieldType::Integer, "rename,default,required"),
            (4, "years", FieldType::Integer, "retired"),
        ]
    );
    assert_eq!(hist[2].default, Some(json!(18)));
    assert!(hist[2].required && !hist[0].required);

    // retiring removed the values and the projection key, and freed the name
    assert_eq!(db.count("flex_v_integer").await, 0);
    let out = db.ok(json!({"op": "read", "collection": "c"})).await;
    assert!(out.rows.iter().all(|r| !r.contains_key("years")));
    let docs: i64 = db
        .count("flex_entities WHERE doc ? 'years' OR doc ? 'age'")
        .await;
    assert_eq!(docs, 0);
    let again = db
        .store
        .define_attribute("c", AttributeSpec::new("years", FieldType::String))
        .await
        .unwrap();
    assert_ne!(again.id, a.id, "a reused name is a new attribute");
    assert_eq!(again.version, 1);
    let out = db
        .ok(json!({"op": "read", "collection": "c", "fields": ["years"]}))
        .await;
    assert!(out.rows.iter().all(|r| r["years"].is_null()));
    // the retired attribute's history is still reachable only until a live one takes the name
    let live = db.store.attribute_history("c", "years").await.unwrap();
    assert_eq!(live.len(), 1);
    let e = db.store.retire_attribute("c", "nope").await.unwrap_err();
    assert_eq!(e.code(), "unknown_field");
    db.cleanup().await;
}

#[tokio::test]
async fn type_changes_convert_or_refuse_atomically() {
    for projection in [true, false] {
        let db = TestDb::create().await;
        db.collection(
            "c",
            CollectionOptions {
                infer_attributes: false,
                projection,
            },
        )
        .await;
        db.attrs(
            "c",
            &[
                ("s", FieldType::String),
                ("i", FieldType::Integer),
                ("d", FieldType::Decimal),
                ("b", FieldType::Bigint),
                ("j", FieldType::Json),
                ("f", FieldType::Boolean),
                ("ts", FieldType::Timestamp),
                ("u", FieldType::Uuid),
            ],
        )
        .await;
        let u = uuid::Uuid::new_v4();
        db.ok(json!({"op": "create", "collection": "c", "items": [
            {"s": "12", "i": 5, "d": "2.50", "b": 3000000000_i64, "j": {"a": 1}, "f": true,
             "ts": "2026-01-02T03:04:05Z", "u": u},
            {"s": "abc", "i": -7, "d": "3", "b": 1}
        ]}))
        .await;
        let alter = |name: &'static str, ty: FieldType| {
            let db = &db;
            async move {
                db.store
                    .alter_attribute(
                        "c",
                        name,
                        AttributePatch {
                            value_type: Some(ty),
                            ..patch()
                        },
                    )
                    .await
            }
        };
        // values that do not parse refuse the change and change nothing
        let e = alter("s", FieldType::Integer).await.unwrap_err();
        assert_eq!(e.code(), "conflict", "projection={projection}: {e}");
        let meta = db.store.registry("c").await.unwrap();
        assert_eq!(meta.attribute("s").unwrap().value_type, FieldType::String);
        assert_eq!(meta.attribute("s").unwrap().version, 1);
        assert_eq!(db.count("flex_v_string").await, 2);
        assert_eq!(
            db.count(
                "flex_v_integer WHERE attr_id = (SELECT id FROM flex_attributes WHERE name = 's')"
            )
            .await,
            0
        );
        // fractional decimals cannot become integers; whole ones can
        assert_eq!(
            alter("d", FieldType::Integer).await.unwrap_err().code(),
            "conflict"
        );
        // out-of-range bigint -> integer
        assert_eq!(
            alter("b", FieldType::Integer).await.unwrap_err().code(),
            "conflict"
        );
        // json can neither be left nor entered
        assert_eq!(
            alter("j", FieldType::Text).await.unwrap_err().code(),
            "invalid_operation"
        );
        assert_eq!(
            alter("s", FieldType::Json).await.unwrap_err().code(),
            "invalid_operation"
        );
        assert_eq!(
            alter("f", FieldType::Integer).await.unwrap_err().code(),
            "invalid_operation"
        );
        assert_eq!(
            alter("ts", FieldType::Integer).await.unwrap_err().code(),
            "invalid_operation"
        );

        // allowed conversions
        alter("i", FieldType::Bigint).await.unwrap();
        alter("i", FieldType::Decimal).await.unwrap();
        alter("f", FieldType::String).await.unwrap();
        alter("ts", FieldType::Text).await.unwrap();
        alter("u", FieldType::String).await.unwrap();
        alter("b", FieldType::Decimal).await.unwrap();
        let out = db
            .ok(
                json!({"op": "read", "collection": "c", "sort": [{"field": "i"}],
                       "fields": ["i", "f", "ts", "u", "b", "d"]}),
            )
            .await;
        assert_eq!(out.rows[0]["i"], "-7");
        assert_eq!(out.rows[1]["i"], "5");
        assert_eq!(out.rows[1]["f"], "true");
        assert_eq!(out.rows[1]["ts"], "2026-01-02T03:04:05.000000Z");
        assert_eq!(out.rows[1]["u"], u.to_string());
        assert_eq!(out.rows[1]["b"], "3000000000");
        // decimal 3 / 2.50: strings in a typed filter keep working after the change
        let n = db
            .ok(json!({"op": "read", "collection": "c", "filter": {"i": {"_gt": 0}}, "total_count": true}))
            .await
            .total_count;
        assert_eq!(n, Some(1));
        // decimal that is integral converts after fixing the fraction
        db.ok(json!({"op": "update", "collection": "c", "target": {"filter": {"d": "2.50"}}, "patch": {"d": "2"}}))
            .await;
        alter("d", FieldType::Integer).await.unwrap();
        let out = db
            .ok(json!({"op": "read", "collection": "c", "sort": [{"field": "d"}], "fields": ["d"]}))
            .await;
        assert_eq!(out.rows[0]["d"], 2);
        assert_eq!(out.rows[1]["d"], 3);
        db.cleanup().await;
    }
}

#[tokio::test]
async fn making_an_attribute_required() {
    let db = TestDb::create().await;
    db.collection("c", CollectionOptions::default()).await;
    db.attrs("c", &[("a", FieldType::String), ("b", FieldType::String)])
        .await;
    db.ok(json!({"op": "create", "collection": "c", "items": [{"a": "x"}, {"a": "y", "b": "z"}]}))
        .await;
    // some entities lack b and there is no default: refused, nothing changes
    let e = db
        .store
        .alter_attribute(
            "c",
            "b",
            AttributePatch {
                required: Some(true),
                ..patch()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "conflict");
    assert!(
        !db.store
            .registry("c")
            .await
            .unwrap()
            .attribute("b")
            .unwrap()
            .required
    );
    // with a default the existing entities are backfilled (value rows and projection)
    db.store
        .alter_attribute(
            "c",
            "b",
            AttributePatch {
                required: Some(true),
                default: Some(Some(json!("dflt"))),
                ..patch()
            },
        )
        .await
        .unwrap();
    let out = db
        .ok(json!({"op": "read", "collection": "c", "sort": [{"field": "a"}], "fields": ["a", "b"]}))
        .await;
    assert_eq!(out.rows[0]["b"], "dflt");
    assert_eq!(out.rows[1]["b"], "z", "an existing value is kept");
    // a required attribute without default cannot be defined on a non-empty collection
    let e = db
        .store
        .define_attribute("c", AttributeSpec::new("c", FieldType::String).required())
        .await
        .unwrap_err();
    assert_eq!(e.code(), "conflict");
    let meta = db.store.registry("c").await.unwrap();
    assert!(
        meta.attribute("c").is_none(),
        "the failed definition rolled back"
    );
    // ... but can with a default
    db.store
        .define_attribute(
            "c",
            AttributeSpec::new("c", FieldType::Integer)
                .required()
                .with_default(json!(1)),
        )
        .await
        .unwrap();
    let out = db
        .ok(json!({"op": "read", "collection": "c", "filter": {"c": 1}, "total_count": true}))
        .await;
    assert_eq!(out.total_count, Some(2));
    // a default that no longer fits after a type change must be replaced in the same call
    let e = db
        .store
        .alter_attribute(
            "c",
            "b",
            AttributePatch {
                value_type: Some(FieldType::Uuid),
                ..patch()
            },
        )
        .await
        .unwrap_err();
    assert!(
        e.code() == "conflict" || e.code() == "invalid_operation",
        "{e}"
    );
    db.cleanup().await;
}

#[tokio::test]
async fn rename_conflicts_and_collection_lifecycle() {
    let db = TestDb::create().await;
    db.collection("c", CollectionOptions::default()).await;
    db.attrs("c", &[("a", FieldType::String), ("b", FieldType::String)])
        .await;
    let e = db
        .store
        .alter_attribute(
            "c",
            "a",
            AttributePatch {
                name: Some("b".into()),
                ..patch()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "conflict");
    let e = db
        .store
        .alter_attribute(
            "c",
            "a",
            AttributePatch {
                name: Some("Bad Name".into()),
                ..patch()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_operation");
    // collection names
    let e = db
        .store
        .create_collection("c", CollectionOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.code(), "conflict");
    let e = db
        .store
        .create_collection("Bad", CollectionOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_operation");
    db.ok(json!({"op": "create", "collection": "c", "items": [{"a": "x", "b": "y"}]}))
        .await;
    assert_eq!(db.store.collections().await.unwrap(), vec!["c".to_string()]);
    db.store.drop_collection("c").await.unwrap();
    assert!(db.store.collections().await.unwrap().is_empty());
    assert_eq!(db.count("flex_entities").await, 0);
    assert_eq!(db.count("flex_v_string").await, 0);
    assert_eq!(db.count("flex_attributes").await, 0);
    let e = db
        .run(json!({"op": "read", "collection": "c"}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "unknown_collection");
    db.cleanup().await;
}

#[tokio::test]
async fn a_second_node_notices_registry_changes() {
    let db = TestDb::create().await;
    db.collection("c", CollectionOptions::default()).await;
    db.attrs("c", &[("a", FieldType::String)]).await;

    // node B caches for an hour: only LISTEN/NOTIFY can refresh it in time
    let b = db.second_store(Duration::from_secs(3600));
    let listener = b.listen().await.unwrap();
    assert!(b.registry("c").await.unwrap().attribute("n").is_none());

    db.store
        .define_attribute("c", AttributeSpec::new("n", FieldType::Integer))
        .await
        .unwrap();
    let mut seen = false;
    for _ in 0..40 {
        if b.registry("c").await.unwrap().attribute("n").is_some() {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(seen, "node B did not see the new attribute within 2 s");
    // the listener owns a pooled connection; release it so the pool can close
    listener.abort();
    let _ = listener.await;
    db.cleanup().await;
}

#[tokio::test]
async fn a_stale_node_cannot_write_with_an_old_definition() {
    let db = TestDb::create().await;
    db.collection(
        "c",
        CollectionOptions {
            infer_attributes: false,
            projection: true,
        },
    )
    .await;
    db.attrs("c", &[("v", FieldType::String)]).await;
    // node B (no listener, caches for an hour) has seen the string definition
    let b = db.second_store(Duration::from_secs(3600));
    assert_eq!(
        b.registry("c")
            .await
            .unwrap()
            .attribute("v")
            .unwrap()
            .value_type,
        FieldType::String
    );
    db.store
        .alter_attribute(
            "c",
            "v",
            AttributePatch {
                value_type: Some(FieldType::Integer),
                ..patch()
            },
        )
        .await
        .unwrap();
    // B's write is fenced by schema_version, reloads, and uses the integer type
    let op = |v: serde_json::Value| {
        serde_json::from_value(json!({"op": "create", "collection": "c", "items": [{"v": v}]}))
            .unwrap()
    };
    let out = b
        .execute(op(json!(5)), Default::default(), Default::default())
        .await
        .unwrap();
    assert_eq!(out.rows[0]["v"], 5);
    let e = b
        .execute(op(json!("five")), Default::default(), Default::default())
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_value");
    assert_eq!(
        db.count("flex_v_string").await,
        0,
        "nothing in the old table"
    );
    assert_eq!(db.count("flex_v_integer").await, 1);
    db.cleanup().await;
}

#[tokio::test]
async fn the_attribute_cap_counts_declared_and_inferred_attributes() {
    let db = TestDb::create().await;
    db.collection(
        "c",
        CollectionOptions {
            infer_attributes: true,
            projection: true,
        },
    )
    .await;
    db.store
        .update_collection("c", None, Some(3))
        .await
        .unwrap();
    db.attrs("c", &[("a", FieldType::String)]).await;
    // an inferred attribute counts, up to the cap
    db.ok(json!({"op": "create", "collection": "c", "items": [{"a": "x", "b": 1, "c": true}]}))
        .await;
    let e = db
        .run(json!({"op": "create", "collection": "c", "items": [{"d": 1}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "limit_exceeded", "{e}");
    assert_eq!(db.count("flex_entities").await, 1, "nothing was written");
    let e = db
        .store
        .define_attribute("c", AttributeSpec::new("e", FieldType::String))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "limit_exceeded");
    // a retired attribute frees its slot
    db.store.retire_attribute("c", "b").await.unwrap();
    db.store
        .define_attribute("c", AttributeSpec::new("e", FieldType::String))
        .await
        .unwrap();
    // the cap cannot go below what exists, nor outside 1..=1000
    let e = db
        .store
        .update_collection("c", None, Some(2))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "conflict");
    for bad in [0, 1001] {
        let e = db
            .store
            .update_collection("c", None, Some(bad))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "invalid_operation", "{bad}");
    }
    db.store
        .update_collection("c", None, Some(1000))
        .await
        .unwrap();
    assert_eq!(db.store.registry("c").await.unwrap().max_attributes, 1000);
    // turning inference off and on changes the registry version
    let v = schema_version(&db, "c").await;
    db.store
        .update_collection("c", Some(false), None)
        .await
        .unwrap();
    assert!(schema_version(&db, "c").await > v);
    assert!(!db.store.registry("c").await.unwrap().infer_attributes);
    db.cleanup().await;
}
