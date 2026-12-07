//! Integration tests against a real PostgreSQL (see crates/scripts/test-pg.sh;
//! `TEST_DATABASE_URL` selects the server). Collections are created through
//! `ochna_schema`, so the tables are exactly what the schema service builds.

mod common;

use common::*;
use ochna_core::Value as CoreValue;
use ochna_query::{Scope, VarContext};
use ochna_schema::{FieldDef, FieldType};
use serde_json::{Value, json};
use uuid::Uuid;

fn all_types() -> Vec<FieldDef> {
    vec![
        FieldDef::new("s", FieldType::String),
        FieldDef::new("t", FieldType::Text),
        FieldDef::new("i", FieldType::Integer),
        FieldDef::new("b", FieldType::Bigint),
        FieldDef::new("flag", FieldType::Boolean),
        FieldDef::new("d", FieldType::Decimal),
        FieldDef::new("ts", FieldType::Timestamp),
        FieldDef::new("u", FieldType::Uuid),
        FieldDef::new("j", FieldType::Json),
    ]
}

#[tokio::test]
async fn crud_round_trip_for_every_field_type() {
    let db = TestDb::create().await;
    db.collection("thing", all_types()).await;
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
    // system columns
    let created_at = row["created_at"].as_str().unwrap().to_string();
    assert!(
        created_at.ends_with('Z') && created_at.contains('T'),
        "{created_at}"
    );
    chrono_like_rfc3339(&created_at);
    assert_eq!(row["created_at"], row["updated_at"]);

    // read it back, identical
    let read = db
        .ok(json!({"op": "read", "collection": "thing", "filter": {"id": id}}))
        .await;
    assert_eq!(read.rows, created.rows);
    assert!(read.total_count.is_none());

    // update every type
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
    assert_eq!(updated.rows.len(), 1);
    let r = &updated.rows[0];
    assert_eq!(r["id"], id.as_str());
    assert_eq!(r["s"], "new");
    assert_eq!(r["t"], Value::Null);
    assert_eq!(r["i"], -5);
    assert_eq!(r["b"], -1);
    assert_eq!(r["flag"], false);
    assert_eq!(r["d"], "0.5");
    assert_eq!(r["ts"], "2030-01-01T00:00:00.000000Z");
    assert_eq!(r["u"], u2.to_string());
    assert_eq!(r["j"], json!([1, "two", false]));
    assert_eq!(
        r["created_at"], created.rows[0]["created_at"],
        "created_at is stable"
    );
    assert!(
        r["updated_at"].as_str().unwrap() > created.rows[0]["updated_at"].as_str().unwrap(),
        "updated_at moves forward"
    );

    // delete returns the row and removes it
    let deleted = db
        .ok(json!({"op": "delete", "collection": "thing", "target": {"id": id}}))
        .await;
    assert_eq!(deleted.rows, updated.rows);
    assert_eq!(db.count_rows("thing").await, 0);
    let deleted_again = db
        .ok(json!({"op": "delete", "collection": "thing", "target": {"id": id}}))
        .await;
    assert!(deleted_again.rows.is_empty());
    db.cleanup().await;
}

fn chrono_like_rfc3339(s: &str) {
    // YYYY-MM-DDTHH:MM:SS.ffffffZ
    assert_eq!(s.len(), 27, "{s}");
    assert_eq!(&s[10..11], "T");
    assert_eq!(&s[19..20], ".");
}

#[tokio::test]
async fn nulls_defaults_and_empty_create() {
    let db = TestDb::create().await;
    db.collection(
        "d",
        vec![
            FieldDef::new("n", FieldType::Integer).with_default(CoreValue::Int(7)),
            FieldDef::new("opt", FieldType::Text),
            FieldDef::new("price", FieldType::Decimal)
                .with_default(CoreValue::String("9.90".into())),
        ],
    )
    .await;
    // empty items take every default from the database
    let out = db
        .ok(json!({"op": "create", "collection": "d", "items": [{}, {"n": 1}, {"opt": null}]}))
        .await;
    assert_eq!(out.rows.len(), 3);
    assert_eq!(out.rows[0]["n"], 7);
    assert_eq!(out.rows[0]["opt"], Value::Null);
    assert_eq!(out.rows[0]["price"], "9.90");
    assert_eq!(out.rows[1]["n"], 1);
    assert_eq!(out.rows[2]["n"], 7);
    let ids: std::collections::HashSet<_> = out.rows.iter().map(|r| r["id"].to_string()).collect();
    assert_eq!(ids.len(), 3);
    db.cleanup().await;
}

#[tokio::test]
async fn required_field_missing_is_reported_before_the_database() {
    let db = TestDb::create().await;
    db.collection(
        "r",
        vec![FieldDef::new("title", FieldType::String).not_null()],
    )
    .await;
    let e = db
        .run(json!({"op": "create", "collection": "r", "items": [{}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "missing_field");
    db.cleanup().await;
}

// ---------------------------------------------------------------------------
// operators
// ---------------------------------------------------------------------------

async fn seeded() -> TestDb {
    let db = TestDb::create().await;
    db.collection(
        "item",
        vec![
            FieldDef::new("name", FieldType::String).not_null(),
            FieldDef::new("qty", FieldType::Integer),
            FieldDef::new("price", FieldType::Decimal),
            FieldDef::new("active", FieldType::Boolean),
            FieldDef::new("note", FieldType::Text),
            FieldDef::new("meta", FieldType::Json),
            FieldDef::new("at", FieldType::Timestamp),
            FieldDef::new("ref", FieldType::Uuid),
        ],
    )
    .await;
    db.ok(json!({"op": "create", "collection": "item", "items": [
        {"name": "apple",  "qty": 1,    "price": "1.50",  "active": true,  "note": "Fresh fruit",
         "meta": {"color": "red", "tags": ["a", "b"]}, "at": "2026-01-01T00:00:00Z",
         "ref": "00000000-0000-0000-0000-000000000001"},
        {"name": "banana", "qty": 2,    "price": "0.25",  "active": false, "note": "",
         "meta": {"color": "yellow"}, "at": "2026-02-01T00:00:00Z",
         "ref": "00000000-0000-0000-0000-000000000002"},
        {"name": "cherry", "qty": 3,    "price": "10.00", "active": true,  "note": null,
         "meta": [1, 2, 3], "at": "2026-03-01T00:00:00Z", "ref": null},
        {"name": "Date",   "qty": null, "price": "2.75",  "active": null,  "note": "50% off_sale!",
         "meta": null, "at": null, "ref": null},
        {"name": "elder",  "qty": 5,    "price": null,    "active": true,  "note": "ends with fruit",
         "meta": {"color": "red"}, "at": "2026-05-01T00:00:00Z", "ref": null}
    ]}))
    .await;
    db
}

async fn names_for(db: &TestDb, filter: Value) -> Vec<String> {
    let out = db
        .run(json!({"op": "read", "collection": "item", "filter": filter}))
        .await
        .unwrap_or_else(|e| panic!("{filter}: {e}"));
    names(&out)
}

#[tokio::test]
async fn every_operator() {
    let db = seeded().await;
    let n = |f: Value| names_for(&db, f);

    // equality
    assert_eq!(n(json!({"name": "apple"})).await, strs(&["apple"]));
    assert_eq!(
        n(json!({"name": {"_eq": "banana"}})).await,
        strs(&["banana"])
    );
    assert_eq!(n(json!({"qty": 3})).await, strs(&["cherry"]));
    assert_eq!(
        n(json!({"active": true})).await,
        strs(&["apple", "cherry", "elder"])
    );
    assert_eq!(
        n(json!({"price": "1.5"})).await,
        strs(&["apple"]),
        "numeric equality ignores scale"
    );
    assert_eq!(n(json!({"price": 10})).await, strs(&["cherry"]));
    assert_eq!(
        n(json!({"ref": "00000000-0000-0000-0000-000000000002"})).await,
        strs(&["banana"])
    );
    assert_eq!(
        n(json!({"at": "2026-02-01T01:00:00+01:00"})).await,
        strs(&["banana"])
    );
    assert_eq!(
        n(json!({"meta": {"_eq": {"color": "yellow"}}})).await,
        strs(&["banana"])
    );
    assert_eq!(
        n(json!({"meta": {"_eq": [1, 2, 3]}})).await,
        strs(&["cherry"])
    );

    // _neq includes NULLs (exact complement of _eq)
    assert_eq!(
        n(json!({"qty": {"_neq": 1}})).await,
        strs(&["Date", "banana", "cherry", "elder"])
    );
    assert_eq!(
        n(json!({"active": {"_neq": true}})).await,
        strs(&["Date", "banana"])
    );

    // comparison
    assert_eq!(
        n(json!({"qty": {"_lt": 3}})).await,
        strs(&["apple", "banana"])
    );
    assert_eq!(
        n(json!({"qty": {"_lte": 3}})).await,
        strs(&["apple", "banana", "cherry"])
    );
    assert_eq!(n(json!({"qty": {"_gt": 3}})).await, strs(&["elder"]));
    assert_eq!(
        n(json!({"qty": {"_gte": 3}})).await,
        strs(&["cherry", "elder"])
    );
    assert_eq!(
        n(json!({"price": {"_gt": "2.00"}})).await,
        strs(&["Date", "cherry"])
    );
    assert_eq!(
        n(json!({"at": {"_gte": "2026-02-01T00:00:00Z"}})).await,
        strs(&["banana", "cherry", "elder"])
    );
    // string ordering depends on the database collation: keep the data collation-proof
    assert_eq!(
        n(json!({"name": {"_lt": "b"}, "qty": {"_lt": 4}})).await,
        strs(&["apple"])
    );

    // in / nin
    assert_eq!(
        n(json!({"name": {"_in": ["apple", "cherry", "nope"]}})).await,
        strs(&["apple", "cherry"])
    );
    assert_eq!(
        n(json!({"qty": {"_in": [1, 5]}})).await,
        strs(&["apple", "elder"])
    );
    assert_eq!(
        n(json!({"qty": {"_nin": [1, 5]}})).await,
        strs(&["Date", "banana", "cherry"]),
        "_nin includes NULL rows"
    );
    assert_eq!(n(json!({"qty": {"_in": []}})).await, Vec::<String>::new());
    assert_eq!(n(json!({"qty": {"_nin": []}})).await.len(), 5);

    // null
    assert_eq!(n(json!({"qty": {"_null": true}})).await, strs(&["Date"]));
    assert_eq!(n(json!({"qty": {"_null": false}})).await.len(), 4);
    assert_eq!(n(json!({"qty": {"_nnull": true}})).await.len(), 4);
    assert_eq!(n(json!({"qty": null})).await, strs(&["Date"]));
    assert_eq!(
        n(json!({"ref": {"_nnull": true}})).await,
        strs(&["apple", "banana"])
    );

    // string matching
    assert_eq!(
        n(json!({"name": {"_contains": "an"}})).await,
        strs(&["banana"])
    );
    assert_eq!(
        n(json!({"name": {"_contains": "AN"}})).await,
        Vec::<String>::new()
    );
    assert_eq!(
        n(json!({"name": {"_icontains": "AN"}})).await,
        strs(&["banana"])
    );
    assert_eq!(
        n(json!({"name": {"_starts_with": "ch"}})).await,
        strs(&["cherry"])
    );
    assert_eq!(
        n(json!({"name": {"_starts_with": "d"}})).await,
        Vec::<String>::new()
    );
    assert_eq!(
        n(json!({"name": {"_istarts_with": "d"}})).await,
        strs(&["Date"])
    );
    assert_eq!(
        n(json!({"name": {"_ends_with": "ana"}})).await,
        strs(&["banana"])
    );
    assert_eq!(
        n(json!({"note": {"_icontains": "FRUIT"}})).await,
        strs(&["apple", "elder"])
    );

    // wildcards in the value are literals
    assert_eq!(
        n(json!({"note": {"_contains": "%"}})).await,
        strs(&["Date"])
    );
    assert_eq!(
        n(json!({"note": {"_contains": "0% off_"}})).await,
        strs(&["Date"])
    );
    assert_eq!(
        n(json!({"note": {"_contains": "_"}})).await,
        strs(&["Date"])
    );
    assert_eq!(
        n(json!({"note": {"_contains": "5_ off"}})).await,
        Vec::<String>::new()
    );
    assert_eq!(
        n(json!({"note": {"_ends_with": "!"}})).await,
        strs(&["Date"])
    );
    assert_eq!(
        n(json!({"note": {"_contains": "!"}})).await,
        strs(&["Date"])
    );

    // between (inclusive)
    assert_eq!(
        n(json!({"qty": {"_between": [2, 3]}})).await,
        strs(&["banana", "cherry"])
    );
    assert_eq!(
        n(json!({"price": {"_between": ["1.50", "2.75"]}})).await,
        strs(&["Date", "apple"])
    );
    assert_eq!(
        n(json!({"at": {"_between": ["2026-01-15T00:00:00Z", "2026-03-01T00:00:00Z"]}})).await,
        strs(&["banana", "cherry"])
    );

    // empty: NULL or ''
    assert_eq!(
        n(json!({"note": {"_empty": true}})).await,
        strs(&["banana", "cherry"])
    );
    assert_eq!(
        n(json!({"note": {"_empty": false}})).await,
        strs(&["Date", "apple", "elder"])
    );

    // json containment
    assert_eq!(
        n(json!({"meta": {"_contains": {"color": "red"}}})).await,
        strs(&["apple", "elder"])
    );
    assert_eq!(
        n(json!({"meta": {"_contains": {"tags": ["a"]}}})).await,
        strs(&["apple"])
    );
    db.cleanup().await;
}

#[tokio::test]
async fn logical_nesting() {
    let db = seeded().await;
    let n = |f: Value| names_for(&db, f);

    assert_eq!(
        n(json!({"_and": [{"active": true}, {"qty": {"_gt": 1}}]})).await,
        strs(&["cherry", "elder"])
    );
    assert_eq!(
        n(json!({"_or": [{"name": "apple"}, {"qty": {"_gte": 5}}]})).await,
        strs(&["apple", "elder"])
    );
    // implicit AND of several keys
    assert_eq!(
        n(json!({"active": true, "qty": {"_gt": 1, "_lt": 5}})).await,
        strs(&["cherry"])
    );
    // _not: complement in two-valued logic, so NULL rows come back
    assert_eq!(
        n(json!({"_not": {"active": true}})).await,
        strs(&["Date", "banana"])
    );
    assert_eq!(
        n(json!({"_not": {"qty": {"_gt": 2}}})).await,
        strs(&["Date", "apple", "banana"])
    );
    // _not(_and) is NOT(a AND b) with NULLs treated as no-match
    assert_eq!(
        n(json!({"_not": {"_and": [{"active": true}, {"qty": {"_gt": 1}}]}})).await,
        strs(&["Date", "apple", "banana"])
    );
    // deeper nesting
    assert_eq!(
        n(json!({"_or": [
            {"_and": [{"name": {"_starts_with": "a"}}, {"_not": {"qty": 2}}]},
            {"_and": [{"_or": [{"qty": 5}, {"qty": 3}]}, {"_not": {"_or": [{"name": "cherry"}]}}]}
        ]}))
        .await,
        strs(&["apple", "elder"])
    );
    // empty groups
    assert_eq!(n(json!({"_and": []})).await.len(), 5);
    assert_eq!(n(json!({"_or": []})).await.len(), 0);
    assert_eq!(n(json!({})).await.len(), 5);
    // de Morgan consistency: NOT(a OR b) == NOT a AND NOT b
    assert_eq!(
        n(json!({"_not": {"_or": [{"qty": 1}, {"active": false}]}})).await,
        n(json!({"_and": [{"_not": {"qty": 1}}, {"_not": {"active": false}}]})).await
    );
    db.cleanup().await;
}

#[tokio::test]
async fn filter_errors_are_typed() {
    let db = seeded().await;
    let code = |f: Value| {
        let db = &db;
        async move {
            db.run(json!({"op": "read", "collection": "item", "filter": f}))
                .await
                .unwrap_err()
                .code()
        }
    };
    assert_eq!(code(json!({"nope": 1})).await, "unknown_field");
    assert_eq!(
        code(json!({"qty": {"_contains": "1"}})).await,
        "invalid_operator"
    );
    assert_eq!(code(json!({"qty": "abc"})).await, "invalid_value");
    let e = db
        .run(json!({"op": "read", "collection": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "unknown_collection");
    db.cleanup().await;
}

// ---------------------------------------------------------------------------
// sorting, pagination, total_count
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sorting_pagination_and_total_count() {
    let db = TestDb::create().await;
    db.collection(
        "n",
        vec![
            FieldDef::new("name", FieldType::String),
            FieldDef::new("grp", FieldType::Integer),
            FieldDef::new("val", FieldType::Decimal),
        ],
    )
    .await;
    let items: Vec<Value> = (0..25)
        .map(|i| json!({"name": format!("n{i:02}"), "grp": i % 3, "val": format!("{}.5", 24 - i)}))
        .collect();
    db.ok(json!({"op": "create", "collection": "n", "items": items}))
        .await;

    // sort asc / desc
    let out = db
        .ok(json!({"op": "read", "collection": "n", "sort": [{"field": "name", "desc": true}], "limit": 3}))
        .await;
    assert_eq!(col(&out, "name"), strs(&["n24", "n23", "n22"]));
    assert!(out.total_count.is_none());

    // numeric sort is numeric, not lexicographic
    let out = db
        .ok(json!({"op": "read", "collection": "n", "sort": [{"field": "val"}], "limit": 3, "fields": ["val"]}))
        .await;
    assert_eq!(col(&out, "val"), strs(&["0.5", "1.5", "2.5"]));
    assert_eq!(out.rows[0].len(), 1, "only the requested field");

    // multi-key sort
    let out = db
        .ok(json!({"op": "read", "collection": "n",
                   "sort": [{"field": "grp"}, {"field": "name", "desc": true}], "limit": 4}))
        .await;
    assert_eq!(col(&out, "name"), strs(&["n24", "n21", "n18", "n15"]));

    // total_count ignores limit/offset but honours the filter
    let out = db
        .ok(json!({"op": "read", "collection": "n", "filter": {"grp": 0}, "sort": [{"field": "name"}],
                   "limit": 3, "offset": 2, "total_count": true}))
        .await;
    assert_eq!(out.total_count, Some(9));
    assert_eq!(col(&out, "name"), strs(&["n06", "n09", "n12"]));

    // paging through everything yields every row exactly once, even with ties
    let mut seen = Vec::new();
    for page in 0..5 {
        let out = db
            .ok(
                json!({"op": "read", "collection": "n", "sort": [{"field": "grp"}],
                       "limit": 7, "offset": page * 7, "total_count": true, "fields": ["id"]}),
            )
            .await;
        assert_eq!(out.total_count, Some(25));
        seen.extend(col(&out, "id"));
    }
    assert_eq!(seen.len(), 25);
    let uniq: std::collections::HashSet<_> = seen.iter().collect();
    assert_eq!(uniq.len(), 25, "tie-break by id makes pagination stable");

    // offset past the end: no rows, count still right
    let out = db
        .ok(json!({"op": "read", "collection": "n", "offset": 100, "total_count": true}))
        .await;
    assert!(out.rows.is_empty());
    assert_eq!(out.total_count, Some(25));

    // limit 0 + total_count is a pure count
    let out = db
        .ok(json!({"op": "read", "collection": "n", "limit": 0, "total_count": true, "filter": {"grp": {"_gte": 1}}}))
        .await;
    assert!(out.rows.is_empty());
    assert_eq!(out.total_count, Some(16));

    // default limit is 100, max 1000
    let out = db.ok(json!({"op": "read", "collection": "n"})).await;
    assert_eq!(out.rows.len(), 25);
    let e = db
        .run(json!({"op": "read", "collection": "n", "limit": 1001}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "limit_exceeded");

    // sort by system columns; nulls order like PostgreSQL (asc: last)
    let out = db
        .ok(json!({"op": "read", "collection": "n", "sort": [{"field": "created_at", "desc": true}, {"field": "id"}], "limit": 2}))
        .await;
    assert_eq!(out.rows.len(), 2);
    db.cleanup().await;
}

// ---------------------------------------------------------------------------
// scope
// ---------------------------------------------------------------------------

async fn posts() -> (TestDb, Uuid, Uuid) {
    let db = TestDb::create().await;
    db.collection(
        "post",
        vec![
            FieldDef::new("title", FieldType::String).not_null(),
            FieldDef::new("body", FieldType::Text),
            FieldDef::new("author", FieldType::Uuid),
            FieldDef::new("published", FieldType::Boolean),
        ],
    )
    .await;
    let (alice, bob) = (Uuid::new_v4(), Uuid::new_v4());
    db.ok(json!({"op": "create", "collection": "post", "items": [
        {"title": "a1", "body": "secret-a1", "author": alice, "published": true},
        {"title": "a2", "body": "secret-a2", "author": alice, "published": false},
        {"title": "b1", "body": "secret-b1", "author": bob,   "published": true},
        {"title": "b2", "body": "secret-b2", "author": bob,   "published": false}
    ]}))
    .await;
    (db, alice, bob)
}

fn titles(out: &ochna_query::Output) -> Vec<String> {
    sorted(col(out, "title"))
}

#[tokio::test]
async fn scope_filter_hides_rows_on_read() {
    let (db, alice, _bob) = posts().await;
    let s = scope(json!({"filter": {"_or": [{"author": "$CURRENT_USER"}, {"published": true}]}}));
    let vars = VarContext::for_user(alice, None);

    let out = db
        .run_as(
            json!({"op": "read", "collection": "post", "total_count": true}),
            s.clone(),
            vars.clone(),
        )
        .await
        .unwrap();
    assert_eq!(titles(&out), strs(&["a1", "a2", "b1"]), "b2 is hidden");
    assert_eq!(out.total_count, Some(3), "total_count respects the scope");

    // user filters narrow further, they cannot widen
    let out = db
        .run_as(
            json!({"op": "read", "collection": "post",
                   "filter": {"_or": [{"title": "b2"}, {"title": "a1"}]}}),
            s.clone(),
            vars.clone(),
        )
        .await
        .unwrap();
    assert_eq!(titles(&out), strs(&["a1"]));
    let out = db
        .run_as(
            json!({"op": "read", "collection": "post", "filter": {"title": "b2"}}),
            s,
            vars,
        )
        .await
        .unwrap();
    assert!(out.rows.is_empty());
    db.cleanup().await;
}

#[tokio::test]
async fn scope_readable_fields() {
    let (db, alice, _) = posts().await;
    let s = scope(json!({"readable_fields": ["title", "published"]}));
    let out = db
        .run_as(
            json!({"op": "read", "collection": "post", "filter": {"title": "a1"}}),
            s.clone(),
            VarContext::anonymous(),
        )
        .await
        .unwrap();
    let keys: Vec<_> = out.rows[0].keys().cloned().collect();
    assert_eq!(
        sorted(keys),
        strs(&["created_at", "id", "published", "title", "updated_at"])
    );

    for bad in [
        json!({"op": "read", "collection": "post", "fields": ["body"]}),
        json!({"op": "read", "collection": "post", "filter": {"body": {"_contains": "secret-a1"}}}),
        json!({"op": "read", "collection": "post", "sort": [{"field": "author"}]}),
    ] {
        let e = db
            .run_as(bad.clone(), s.clone(), VarContext::anonymous())
            .await
            .unwrap_err();
        assert_eq!(e.code(), "field_not_allowed", "{bad}");
    }

    // writes only return readable fields too
    let s2 = scope(json!({"readable_fields": ["title"]}));
    let out = db
        .run_as(
            json!({"op": "update", "collection": "post", "target": {"filter": {"title": "a1"}}, "patch": {"body": "x"}}),
            s2,
            VarContext::for_user(alice, None),
        )
        .await
        .unwrap();
    assert!(!out.rows[0].contains_key("body") && out.rows[0]["title"] == "a1");
    db.cleanup().await;
}

#[tokio::test]
async fn out_of_scope_update_and_delete_affect_nothing() {
    let (db, alice, bob) = posts().await;
    let s = scope(json!({"filter": {"author": "$CURRENT_USER"}}));
    let alice_vars = VarContext::for_user(alice, None);

    // find bob's post id
    let b1 = db
        .ok(json!({"op": "read", "collection": "post", "filter": {"title": "b1"}}))
        .await
        .rows[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let a1 = db
        .ok(json!({"op": "read", "collection": "post", "filter": {"title": "a1"}}))
        .await
        .rows[0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // update someone else's row by id: 0 rows, data untouched
    let out = db
        .run_as(
            json!({"op": "update", "collection": "post", "target": {"id": b1}, "patch": {"title": "hacked"}}),
            s.clone(),
            alice_vars.clone(),
        )
        .await
        .unwrap();
    assert!(out.rows.is_empty());
    // by ids: only the in-scope row is touched
    let out = db
        .run_as(
            json!({"op": "update", "collection": "post", "target": {"ids": [a1, b1]}, "patch": {"body": "edited"}}),
            s.clone(),
            alice_vars.clone(),
        )
        .await
        .unwrap();
    assert_eq!(titles(&out), strs(&["a1"]));
    // by filter matching everything: only alice's two rows
    let out = db
        .run_as(
            json!({"op": "update", "collection": "post", "target": {"filter": {"published": {"_nnull": true}}}, "patch": {"published": true}}),
            s.clone(),
            alice_vars.clone(),
        )
        .await
        .unwrap();
    assert_eq!(titles(&out), strs(&["a1", "a2"]));

    // delete
    let out = db
        .run_as(
            json!({"op": "delete", "collection": "post", "target": {"id": b1}}),
            s.clone(),
            alice_vars.clone(),
        )
        .await
        .unwrap();
    assert!(out.rows.is_empty());
    let out = db
        .run_as(
            json!({"op": "delete", "collection": "post", "target": {"filter": {"title": {"_starts_with": "b"}}}}),
            s.clone(),
            alice_vars.clone(),
        )
        .await
        .unwrap();
    assert!(out.rows.is_empty());
    assert_eq!(db.count_rows("post").await, 4);

    // bob's data is intact
    let all = db.ok(json!({"op": "read", "collection": "post"})).await;
    for r in &all.rows {
        if r["author"] == bob.to_string() {
            assert!(r["title"].as_str().unwrap().starts_with('b'));
            assert!(r["body"].as_str().unwrap().starts_with("secret-"));
        }
    }

    // alice may delete her own
    let out = db
        .run_as(
            json!({"op": "delete", "collection": "post", "target": {"id": a1}}),
            s,
            alice_vars,
        )
        .await
        .unwrap();
    assert_eq!(titles(&out), strs(&["a1"]));
    assert_eq!(db.count_rows("post").await, 3);
    db.cleanup().await;
}

#[tokio::test]
async fn non_writable_fields_are_rejected_and_nothing_is_written() {
    let (db, alice, _) = posts().await;
    let s = scope(json!({"writable_fields": ["title", "body"]}));
    let vars = VarContext::for_user(alice, None);

    let e = db
        .run_as(
            json!({"op": "create", "collection": "post", "items": [
                {"title": "ok"}, {"title": "sneaky", "published": true}]}),
            s.clone(),
            vars.clone(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "field_not_allowed");
    assert_eq!(db.count_rows("post").await, 4, "nothing created");

    let id = db
        .ok(json!({"op": "read", "collection": "post", "filter": {"title": "a1"}}))
        .await
        .rows[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let e = db
        .run_as(
            json!({"op": "update", "collection": "post", "target": {"id": id}, "patch": {"author": Uuid::new_v4()}}),
            s.clone(),
            vars.clone(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "field_not_allowed");
    // system columns can never be written
    for sys in ["id", "created_at", "updated_at"] {
        let e = db
            .run(json!({"op": "update", "collection": "post", "target": {"id": id}, "patch": {sys: null}}))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "field_not_allowed", "{sys}");
    }
    let out = db
        .run_as(
            json!({"op": "update", "collection": "post", "target": {"id": id}, "patch": {"body": "fine"}}),
            s,
            vars,
        )
        .await
        .unwrap();
    assert_eq!(out.rows[0]["body"], "fine");
    db.cleanup().await;
}

#[tokio::test]
async fn presets_are_applied_and_override_client_values() {
    let (db, alice, bob) = posts().await;
    let s = scope(json!({"presets": {"author": "$CURRENT_USER", "published": false}}));
    let vars = VarContext::for_user(alice, None);

    let out = db
        .run_as(
            json!({"op": "create", "collection": "post", "items": [
                {"title": "mine"},
                {"title": "forged", "author": bob, "published": true}]}),
            s.clone(),
            vars.clone(),
        )
        .await
        .unwrap();
    for r in &out.rows {
        assert_eq!(r["author"], alice.to_string(), "{r:?}");
        assert_eq!(r["published"], false);
    }
    // presets also apply to updates
    let out = db
        .run_as(
            json!({"op": "update", "collection": "post", "target": {"filter": {"title": "forged"}},
                   "patch": {"title": "renamed", "published": true, "author": bob}}),
            s.clone(),
            vars.clone(),
        )
        .await
        .unwrap();
    assert_eq!(out.rows.len(), 1);
    assert_eq!(out.rows[0]["author"], alice.to_string());
    assert_eq!(out.rows[0]["published"], false);
    assert_eq!(out.rows[0]["title"], "renamed");

    // without a user the $CURRENT_USER preset cannot resolve: nothing written
    let before = db.count_rows("post").await;
    let e = db
        .run_as(
            json!({"op": "create", "collection": "post", "items": [{"title": "x"}]}),
            s,
            VarContext::anonymous(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "unresolved_variable");
    assert_eq!(db.count_rows("post").await, before);
    db.cleanup().await;
}

#[tokio::test]
async fn now_variable_in_filters_and_presets() {
    let db = TestDb::create().await;
    db.collection(
        "ev",
        vec![
            FieldDef::new("name", FieldType::String),
            FieldDef::new("at", FieldType::Timestamp),
        ],
    )
    .await;
    db.ok(json!({"op": "create", "collection": "ev", "items": [
        {"name": "past", "at": "2000-01-01T00:00:00Z"},
        {"name": "future", "at": "2999-01-01T00:00:00Z"}]}))
        .await;
    let out = db
        .ok(json!({"op": "read", "collection": "ev", "filter": {"at": {"_lt": "$NOW"}}}))
        .await;
    assert_eq!(col(&out, "name"), strs(&["past"]));
    let s = scope(json!({"presets": {"at": "$NOW"}}));
    let out = db
        .run_as(
            json!({"op": "create", "collection": "ev", "items": [{"name": "now"}]}),
            s,
            VarContext::anonymous(),
        )
        .await
        .unwrap();
    assert!(out.rows[0]["at"].as_str().unwrap().starts_with("20"));
    db.cleanup().await;
}

// ---------------------------------------------------------------------------
// constraints
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unique_violation_maps_to_conflict() {
    let db = TestDb::create().await;
    db.collection(
        "u",
        vec![
            FieldDef::new("slug", FieldType::String).unique(),
            FieldDef::new("n", FieldType::Integer),
        ],
    )
    .await;
    db.ok(json!({"op": "create", "collection": "u", "items": [{"slug": "a"}, {"slug": "b"}]}))
        .await;

    let e = db
        .run(json!({"op": "create", "collection": "u", "items": [{"slug": "a"}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "conflict");
    match e {
        ochna_query::QueryError::Conflict { constraint, .. } => {
            assert_eq!(constraint.as_deref(), Some("c_u_slug_key"));
        }
        other => panic!("{other:?}"),
    }

    let id_b = db
        .ok(json!({"op": "read", "collection": "u", "filter": {"slug": "b"}}))
        .await
        .rows[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let e = db
        .run(json!({"op": "update", "collection": "u", "target": {"id": id_b}, "patch": {"slug": "a"}}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "conflict");
    // NULLs do not collide in unique columns
    db.ok(json!({"op": "create", "collection": "u", "items": [{"n": 1}, {"n": 2}]}))
        .await;
    // the error converts into the workspace error type
    let core: ochna_core::Error = e.into();
    assert_eq!(core.code(), "conflict");
    db.cleanup().await;
}

#[tokio::test]
async fn bulk_create_is_atomic() {
    let db = TestDb::create().await;
    db.collection(
        "u",
        vec![
            FieldDef::new("slug", FieldType::String).unique(),
            FieldDef::new("n", FieldType::Integer),
        ],
    )
    .await;
    db.ok(json!({"op": "create", "collection": "u", "items": [{"slug": "taken"}]}))
        .await;
    assert_eq!(db.count_rows("u").await, 1);

    // the last of 50 rows collides: none of the 50 may remain
    let mut items: Vec<Value> = (0..49).map(|i| json!({"slug": format!("s{i}")})).collect();
    items.push(json!({"slug": "taken"}));
    let e = db
        .run(json!({"op": "create", "collection": "u", "items": items}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "conflict");
    assert_eq!(db.count_rows("u").await, 1, "all or nothing");

    // duplicates inside the batch
    let e = db
        .run(json!({"op": "create", "collection": "u", "items": [{"slug": "x"}, {"slug": "x"}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "conflict");
    assert_eq!(db.count_rows("u").await, 1);

    // a bad value in the middle: rejected before anything runs
    let e = db
        .run(json!({"op": "create", "collection": "u", "items": [{"slug": "p"}, {"n": "x"}, {"slug": "q"}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_value");
    assert_eq!(db.count_rows("u").await, 1);

    // success path inserts all, in order
    let items: Vec<Value> = (0..30)
        .map(|i| json!({"slug": format!("ok{i:02}"), "n": i}))
        .collect();
    let out = db
        .ok(json!({"op": "create", "collection": "u", "items": items}))
        .await;
    assert_eq!(out.rows.len(), 30);
    assert_eq!(col(&out, "n")[0], "0");
    assert_eq!(col(&out, "n")[29], "29");
    assert_eq!(db.count_rows("u").await, 31);
    db.cleanup().await;
}

#[tokio::test]
async fn database_constraints_that_slip_past_validation_are_typed() {
    let db = TestDb::create().await;
    db.collection("c", vec![FieldDef::new("n", FieldType::Integer).not_null()])
        .await;
    // update a NOT NULL column to NULL through the IR: caught before SQL
    let id = db
        .ok(json!({"op": "create", "collection": "c", "items": [{"n": 1}]}))
        .await
        .rows[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let e = db
        .run(json!({"op": "update", "collection": "c", "target": {"id": id}, "patch": {"n": null}}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_value");
    // a stale snapshot (column dropped meanwhile) surfaces as a database error, not a panic
    let snapshot = db.snapshot();
    sqlx::query("ALTER TABLE c_c DROP COLUMN n")
        .execute(&db.pool)
        .await
        .unwrap();
    let op: ochna_query::Operation =
        serde_json::from_value(json!({"op": "read", "collection": "c"})).unwrap();
    let e = ochna_query::execute(
        &db.pool,
        &snapshot,
        op,
        Scope::default(),
        VarContext::anonymous(),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), "database_error");
    db.cleanup().await;
}

// ---------------------------------------------------------------------------
// hostile data
// ---------------------------------------------------------------------------

#[tokio::test]
async fn injection_strings_are_just_data() {
    let db = TestDb::create().await;
    db.collection(
        "inj",
        vec![
            FieldDef::new("a", FieldType::Text),
            FieldDef::new("b", FieldType::String),
            FieldDef::new("j", FieldType::Json),
        ],
    )
    .await;
    let evils = [
        "'; DROP TABLE c_inj; --",
        "\" OR \"1\"=\"1",
        "$1; SELECT pg_sleep(10)",
        "\\'; DELETE FROM c_inj; --",
        "Robert'); DROP TABLE students;--",
        "%' OR '1'='1",
        "$CURRENT_USERS",
        "ünïcödé 日本語 🚀",
    ];
    let items: Vec<Value> = evils
        .iter()
        .map(|e| json!({"a": e, "b": e, "j": {"k": e}}))
        .collect();
    db.ok(json!({"op": "create", "collection": "inj", "items": items}))
        .await;
    assert_eq!(db.count_rows("inj").await, evils.len() as i64);
    for e in evils {
        let out = db
            .ok(json!({"op": "read", "collection": "inj", "filter": {"_and": [
                {"a": e}, {"b": {"_in": [e]}}, {"a": {"_contains": e}}, {"j": {"_contains": {"k": e}}}]}}))
            .await;
        assert_eq!(out.rows.len(), 1, "{e}");
        assert_eq!(out.rows[0]["a"], e);
        assert_eq!(out.rows[0]["j"]["k"], e);
    }
    // update + delete with hostile values
    let out = db
        .ok(json!({"op": "update", "collection": "inj", "target": {"filter": {"a": evils[0]}}, "patch": {"b": evils[1]}}))
        .await;
    assert_eq!(out.rows[0]["b"], evils[1]);
    // field names and collection names never reach SQL
    for name in ["a\" = 1 --", "a; DROP TABLE c_inj", "c_inj.a"] {
        let e = db
            .run(json!({"op": "read", "collection": "inj", "filter": {name: 1}}))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "unknown_field");
        let e = db
            .run(json!({"op": "create", "collection": "inj", "items": [{name: 1}]}))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "unknown_field");
    }
    let e = db
        .run(json!({"op": "read", "collection": "inj\"; DROP TABLE c_inj; --"}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "unknown_collection");
    assert_eq!(
        db.count_rows("inj").await,
        evils.len() as i64,
        "table intact"
    );
    db.cleanup().await;
}

#[tokio::test]
async fn id_ranges_and_many_ids() {
    let db = TestDb::create().await;
    db.collection("m", vec![FieldDef::new("n", FieldType::Integer)])
        .await;
    let items: Vec<Value> = (0..200).map(|i| json!({"n": i})).collect();
    let created = db
        .ok(json!({"op": "create", "collection": "m", "items": items}))
        .await;
    let ids: Vec<String> = col(&created, "id");
    // read with a long _in list
    let out = db
        .ok(json!({"op": "read", "collection": "m", "filter": {"id": {"_in": &ids[..150]}}, "total_count": true}))
        .await;
    assert_eq!(out.total_count, Some(150));
    // update many by ids
    let out = db
        .ok(json!({"op": "update", "collection": "m", "target": {"ids": &ids[..100]}, "patch": {"n": -1}}))
        .await;
    assert_eq!(out.rows.len(), 100);
    assert_eq!(db.ok(json!({"op": "read", "collection": "m", "filter": {"n": -1}, "total_count": true, "limit": 0})).await.total_count, Some(100));
    // delete by filter
    let out = db
        .ok(json!({"op": "delete", "collection": "m", "target": {"filter": {"n": -1}}}))
        .await;
    assert_eq!(out.rows.len(), 100);
    assert_eq!(db.count_rows("m").await, 100);
    // an empty ids list affects nothing
    let out = db
        .ok(json!({"op": "delete", "collection": "m", "target": {"ids": []}}))
        .await;
    assert!(out.rows.is_empty());
    db.cleanup().await;
}

#[tokio::test]
async fn output_serialises_as_documented() {
    let db = TestDb::create().await;
    db.collection("o", vec![FieldDef::new("price", FieldType::Decimal)])
        .await;
    let out = db
        .ok(json!({"op": "create", "collection": "o", "items": [{"price": "1.10"}]}))
        .await;
    let v = serde_json::to_value(&out).unwrap();
    assert_eq!(v["rows"][0]["price"], "1.10");
    assert!(v.get("total_count").is_none());
    let out = db
        .ok(json!({"op": "read", "collection": "o", "total_count": true}))
        .await;
    assert_eq!(serde_json::to_value(&out).unwrap()["total_count"], 1);
    db.cleanup().await;
}
