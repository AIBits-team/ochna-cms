//! CRUD, type round trips, coercion errors, projection modes, bulk operations.

mod common;

use common::*;
use ochna_flex::{AttributeSpec, CollectionOptions};
use ochna_query::QueryError;
use ochna_schema::FieldType;
use serde_json::{Value, json};
use uuid::Uuid;

fn strip(rows: &[serde_json::Map<String, Value>]) -> Vec<Value> {
    rows.iter().map(|r| Value::Object(r.clone())).collect()
}

async fn crud_round_trip(projection: bool) {
    let db = TestDb::create().await;
    db.collection(
        "thing",
        CollectionOptions {
            infer_attributes: false,
            projection,
        },
    )
    .await;
    db.attrs("thing", &all_types()).await;
    let u = Uuid::new_v4();
    let big = "12345678901234567890.123456789012345678";

    let created = db
        .ok(json!({"op": "create", "collection": "thing", "items": [{
            "s": "héllo", "t": "long\ntext", "i": 2147483647, "b": 9223372036854775807_i64,
            "flag": true, "d": big, "ts": "2026-03-04T05:06:07.123456+02:00", "u": u,
            "j": {"a": [1, 2, {"b": null}], "c": "x"}
        }]}))
        .await;
    assert_eq!(created.rows.len(), 1);
    let row = &created.rows[0];
    let id = row["id"].as_str().unwrap().to_string();
    Uuid::parse_str(&id).unwrap();
    assert_eq!(row["s"], "héllo");
    assert_eq!(row["t"], "long\ntext");
    assert_eq!(row["i"], 2147483647);
    assert_eq!(row["b"], 9223372036854775807_i64);
    assert_eq!(row["flag"], true);
    assert_eq!(row["d"], big, "decimal keeps full precision as a string");
    assert_eq!(row["ts"], "2026-03-04T03:06:07.123456Z");
    assert_eq!(row["u"], u.to_string());
    assert_eq!(row["j"], json!({"a": [1, 2, {"b": null}], "c": "x"}));
    assert_eq!(row["created_at"], row["updated_at"]);
    assert!(row["created_at"].as_str().unwrap().ends_with('Z'));

    // reading it back gives exactly what create returned
    let read = db
        .ok(json!({"op": "read", "collection": "thing", "filter": {"id": id}}))
        .await;
    assert_eq!(read.rows, created.rows, "projection={projection}");
    assert!(read.total_count.is_none());

    // update every type, null one
    let u2 = Uuid::new_v4();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let updated = db
        .ok(
            json!({"op": "update", "collection": "thing", "target": {"id": id}, "patch": {
                "s": "new", "t": null, "i": -5, "b": -1, "flag": false, "d": 0.5,
                "ts": "2030-01-01T00:00:00Z", "u": u2, "j": [1, "two", false]
            }}),
        )
        .await;
    let r = &updated.rows[0];
    assert_eq!(r["s"], "new");
    assert_eq!(r["t"], Value::Null);
    assert_eq!(r["i"], -5);
    assert_eq!(r["d"], "0.5");
    assert_eq!(r["ts"], "2030-01-01T00:00:00.000000Z");
    assert_eq!(r["u"], u2.to_string());
    assert_eq!(r["j"], json!([1, "two", false]));
    assert_ne!(r["updated_at"], r["created_at"]);
    let again = db
        .ok(json!({"op": "read", "collection": "thing", "filter": {"id": id}}))
        .await;
    assert_eq!(again.rows, updated.rows);

    // a null value removes the row, it does not store a NULL
    assert_eq!(db.count("flex_v_text").await, 0);

    // delete returns the row that was removed, and removes every value row
    let del = db
        .ok(json!({"op": "delete", "collection": "thing", "target": {"id": id}}))
        .await;
    assert_eq!(del.rows, updated.rows);
    for t in [
        "string",
        "integer",
        "bigint",
        "boolean",
        "decimal",
        "timestamp",
        "uuid",
        "json",
    ] {
        assert_eq!(db.count(&format!("flex_v_{t}")).await, 0, "flex_v_{t}");
    }
    assert_eq!(db.count("flex_entities").await, 0);
    let none = db
        .ok(json!({"op": "read", "collection": "thing", "total_count": true}))
        .await;
    assert!(none.rows.is_empty());
    assert_eq!(none.total_count, Some(0));
    db.cleanup().await;
}

#[tokio::test]
async fn crud_round_trip_with_projection() {
    crud_round_trip(true).await;
}

#[tokio::test]
async fn crud_round_trip_without_projection() {
    crud_round_trip(false).await;
}

#[tokio::test]
async fn projection_matches_the_value_tables() {
    let db = TestDb::create().await;
    db.collection("p", CollectionOptions::default()).await;
    db.attrs("p", &all_types()).await;
    for n in 0..20 {
        db.ok(json!({"op": "create", "collection": "p", "items": [{
            "s": format!("s{n}"), "i": n, "d": format!("{n}.50"), "flag": n % 2 == 0,
            "ts": "2026-01-01T00:00:00Z", "j": {"n": n}
        }]}))
        .await;
    }
    let with = db
        .ok(json!({"op": "read", "collection": "p", "sort": [{"field": "i"}], "limit": 100}))
        .await;
    // switching the projection off makes reads assemble from the value tables
    db.store.set_projection("p", false).await.unwrap();
    assert_eq!(
        db.count("flex_entities WHERE doc IS NOT NULL").await,
        0,
        "projection dropped"
    );
    let without = db
        .ok(json!({"op": "read", "collection": "p", "sort": [{"field": "i"}], "limit": 100}))
        .await;
    assert_eq!(with.rows, without.rows);
    // and back on: rebuilt documents are identical
    db.store.set_projection("p", true).await.unwrap();
    let rebuilt = db
        .ok(json!({"op": "read", "collection": "p", "sort": [{"field": "i"}], "limit": 100}))
        .await;
    assert_eq!(with.rows, rebuilt.rows);
    let docs: i64 = db.count("flex_entities WHERE doc IS NOT NULL").await;
    assert_eq!(docs, 20);
    db.cleanup().await;
}

#[tokio::test]
async fn bulk_create_update_delete() {
    let db = TestDb::create().await;
    db.collection("bulk", CollectionOptions::default()).await;
    db.attrs(
        "bulk",
        &[("n", FieldType::Integer), ("tag", FieldType::String)],
    )
    .await;
    let items: Vec<Value> = (0..500).map(|n| json!({"n": n, "tag": "a"})).collect();
    let created = db
        .ok(json!({"op": "create", "collection": "bulk", "items": items}))
        .await;
    assert_eq!(created.rows.len(), 500);
    assert_eq!(db.count("flex_entities").await, 500);
    assert_eq!(db.count("flex_v_integer").await, 500);

    // bulk update through a filter
    let up = db
        .ok(json!({"op": "update", "collection": "bulk",
            "target": {"filter": {"n": {"_lt": 100}}}, "patch": {"tag": "b", "extra": true}}))
        .await;
    assert_eq!(up.rows.len(), 100);
    assert!(
        up.rows
            .iter()
            .all(|r| r["tag"] == "b" && r["extra"] == true)
    );
    let b = db
        .ok(json!({"op": "read", "collection": "bulk", "filter": {"tag": "b"}, "total_count": true, "limit": 1}))
        .await;
    assert_eq!(b.total_count, Some(100));

    // update by ids
    let ids: Vec<Value> = up.rows.iter().take(3).map(|r| r["id"].clone()).collect();
    let up2 = db
        .ok(json!({"op": "update", "collection": "bulk", "target": {"ids": ids}, "patch": {"n": 1000}}))
        .await;
    assert_eq!(up2.rows.len(), 3);

    // bulk delete through a filter
    let del = db
        .ok(json!({"op": "delete", "collection": "bulk", "target": {"filter": {"tag": "a"}}}))
        .await;
    assert_eq!(del.rows.len(), 400);
    assert_eq!(db.count("flex_entities").await, 100);
    assert_eq!(db.count("flex_v_string").await, 100);

    // an empty filter target is refused (it would match everything)
    let e = db
        .run(json!({"op": "delete", "collection": "bulk", "target": {"filter": {}}}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_operation");
    // too many items
    let many: Vec<Value> = (0..1001).map(|n| json!({"n": n})).collect();
    let e = db
        .run(json!({"op": "create", "collection": "bulk", "items": many}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "limit_exceeded");
    // missing target rows are not an error
    let none = db
        .ok(json!({"op": "update", "collection": "bulk", "target": {"id": Uuid::new_v4()}, "patch": {"n": 1}}))
        .await;
    assert!(none.rows.is_empty());
    db.cleanup().await;
}

#[tokio::test]
async fn type_coercion_errors() {
    let db = TestDb::create().await;
    db.collection(
        "t",
        CollectionOptions {
            infer_attributes: false,
            projection: true,
        },
    )
    .await;
    db.attrs("t", &all_types()).await;
    let bad = |patch: Value| {
        let db = &db;
        async move {
            db.run(json!({"op": "create", "collection": "t", "items": [patch]}))
                .await
                .unwrap_err()
        }
    };
    for (field, value) in [
        ("s", json!(5)),
        ("s", json!("x".repeat(256))),
        ("t", json!("a\u{0}b")),
        ("i", json!("5")),
        ("i", json!(2147483648_i64)),
        ("i", json!(1.5)),
        ("b", json!(u64::MAX)),
        ("flag", json!("true")),
        ("d", json!("1e5")),
        ("d", json!(true)),
        ("ts", json!("yesterday")),
        ("ts", json!("2026-01-01")),
        ("u", json!("nope")),
    ] {
        let e = bad(json!({ field: value })).await;
        assert_eq!(e.code(), "invalid_value", "{field}: {e}");
    }
    // an unknown attribute is refused when inference is off
    let e = bad(json!({"nope": 1})).await;
    assert_eq!(e.code(), "unknown_field");
    // a failed create inserts nothing (atomic), even if the first item was fine
    let e = db
        .run(json!({"op": "create", "collection": "t", "items": [{"i": 1}, {"i": "x"}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_value");
    assert_eq!(db.count("flex_entities").await, 0);
    assert_eq!(db.count("flex_v_integer").await, 0);
    // unknown collection
    let e = db
        .run(json!({"op": "read", "collection": "ghost"}))
        .await
        .unwrap_err();
    assert!(matches!(e, QueryError::UnknownCollection(_)));
    // nested selections are reserved
    let e = db
        .run(json!({"op": "read", "collection": "t", "fields": [{"a": ["b"]}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "not_supported");
    db.cleanup().await;
}

#[tokio::test]
async fn required_defaults_and_inference() {
    let db = TestDb::create().await;
    db.collection("r", CollectionOptions::default()).await;
    db.store
        .define_attribute(
            "r",
            AttributeSpec::new("title", FieldType::String).required(),
        )
        .await
        .unwrap();
    db.store
        .define_attribute(
            "r",
            AttributeSpec::new("status", FieldType::String).with_default(json!("draft")),
        )
        .await
        .unwrap();
    // a default that does not fit the type is refused
    let e = db
        .store
        .define_attribute(
            "r",
            AttributeSpec::new("n", FieldType::Integer).with_default(json!("x")),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_value");

    let e = db
        .run(json!({"op": "create", "collection": "r", "items": [{"status": "x"}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "missing_field");
    let e = db
        .run(json!({"op": "create", "collection": "r", "items": [{"title": null}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_value");

    let ok = db
        .ok(json!({"op": "create", "collection": "r", "items": [
            {"title": "a", "views": 5, "ratio": 1.5, "tags": ["x"], "ok": true, "gone": null}
        ]}))
        .await;
    let row = &ok.rows[0];
    assert_eq!(row["status"], "draft", "default applied");
    assert_eq!(row["views"], 5);
    assert_eq!(row["ratio"], "1.5");
    assert_eq!(row["tags"], json!(["x"]));
    assert_eq!(row["ok"], true);
    assert!(
        row.get("gone").is_none(),
        "a null for an unknown attribute defines nothing"
    );

    // inferred attributes are flagged and typed conservatively
    let meta = db.store.registry("r").await.unwrap();
    let views = meta.attribute("views").unwrap();
    assert!(views.inferred);
    assert_eq!(views.value_type, FieldType::Bigint);
    assert_eq!(
        meta.attribute("ratio").unwrap().value_type,
        FieldType::Decimal
    );
    assert_eq!(meta.attribute("tags").unwrap().value_type, FieldType::Json);
    assert!(!meta.attribute("title").unwrap().inferred);

    // once inferred, the type is fixed: a string for an int attribute is refused
    let e = db
        .run(json!({"op": "create", "collection": "r", "items": [{"title": "b", "views": "many"}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_value");
    // an invalid attribute name cannot be inferred
    let e = db
        .run(json!({"op": "create", "collection": "r", "items": [{"title": "b", "Bad Name": 1}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_operation");
    // system columns cannot be written
    let e = db
        .run(json!({"op": "create", "collection": "r", "items": [{"title": "b", "id": Uuid::new_v4()}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "field_not_allowed");
    // a required attribute cannot be nulled by an update
    let id = row["id"].as_str().unwrap();
    let e = db
        .run(json!({"op": "update", "collection": "r", "target": {"id": id}, "patch": {"title": null}}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_value");
    let _ = strip(&ok.rows);
    db.cleanup().await;
}

#[tokio::test]
async fn text_values_beyond_the_btree_limit() {
    let db = TestDb::create().await;
    db.collection("doc", CollectionOptions::default()).await;
    db.attrs("doc", &[("body", FieldType::Text)]).await;
    // 200 kB of poorly compressible text would break a plain btree index
    let body: String = (0..200_000u32)
        .map(|i| char::from(b'a' + ((i.wrapping_mul(2_654_435_761) >> 7) % 26) as u8))
        .collect();
    let mut other = body.clone();
    other.push('!');
    db.ok(json!({"op": "create", "collection": "doc", "items": [{"body": body}, {"body": other}, {"body": "short"}]}))
        .await;
    let r = db
        .ok(json!({"op": "read", "collection": "doc", "filter": {"body": body}, "total_count": true}))
        .await;
    assert_eq!(r.total_count, Some(1), "exact match, not prefix match");
    let r = db
        .ok(json!({"op": "read", "collection": "doc", "filter": {"body": {"_in": [body, "short"]}}, "total_count": true}))
        .await;
    assert_eq!(r.total_count, Some(2));
    let r = db
        .ok(json!({"op": "read", "collection": "doc", "filter": {"body": {"_neq": body}}, "total_count": true}))
        .await;
    assert_eq!(r.total_count, Some(2));
    db.cleanup().await;
}

/// The single-attribute sort has its own plan (index order, NULL group merged
/// in): check it against a plain Rust sort for a required and an optional
/// attribute, both directions, many window sizes.
#[tokio::test]
async fn single_attribute_sort_pages_match_a_reference_order() {
    let db = TestDb::create().await;
    db.collection("c", CollectionOptions::default()).await;
    db.store
        .define_attribute("c", AttributeSpec::new("r", FieldType::Integer).required())
        .await
        .unwrap();
    db.attrs("c", &[("o", FieldType::Integer)]).await;
    let items: Vec<Value> = (0..45)
        .map(|n| {
            let mut m = json!({"r": n % 6});
            if n % 4 != 0 {
                m["o"] = json!(n % 7);
            }
            m
        })
        .collect();
    db.ok(json!({"op": "create", "collection": "c", "items": items}))
        .await;
    let all = db
        .ok(json!({"op": "read", "collection": "c", "limit": 1000}))
        .await
        .rows;
    assert_eq!(all.len(), 45);
    for attr in ["r", "o"] {
        for desc in [false, true] {
            let mut expect = all.clone(); // already in id order
            expect.sort_by(|a, b| {
                let (x, y) = (a[attr].as_i64(), b[attr].as_i64());
                // NULLs are the largest value, as in PostgreSQL
                let ord = match (x, y) {
                    (None, None) => std::cmp::Ordering::Equal,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (Some(x), Some(y)) => x.cmp(&y),
                };
                if desc { ord.reverse() } else { ord }
            });
            let want: Vec<Value> = expect.iter().map(|r| r["id"].clone()).collect();
            for (limit, offset) in [
                (1000, 0),
                (1, 0),
                (10, 0),
                (10, 10),
                (7, 33),
                (100, 40),
                (5, 500),
            ] {
                let got = db
                    .ok(json!({"op": "read", "collection": "c", "fields": ["id"],
                               "sort": [{"field": attr, "desc": desc}], "limit": limit, "offset": offset}))
                    .await;
                let got: Vec<Value> = got.rows.iter().map(|r| r["id"].clone()).collect();
                let lo = offset.min(want.len());
                let hi = (offset + limit).min(want.len());
                assert_eq!(
                    got,
                    want[lo..hi],
                    "{attr} desc={desc} limit={limit} offset={offset}"
                );
            }
        }
    }
    db.cleanup().await;
}
