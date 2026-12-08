//! Unique attributes (ADR-018): a partial unique index on the value table,
//! created and dropped together with the registry flag.

mod common;

use common::*;
use ochna_flex::{AttributePatch, AttributeSpec, CollectionOptions};
use ochna_query::QueryError;
use ochna_schema::FieldType;
use serde_json::json;

async fn index_names(db: &TestDb) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE indexname LIKE 'flex\\_u\\_%' ORDER BY 1",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

async fn setup(db: &TestDb, ty: FieldType) {
    db.collection(
        "c",
        CollectionOptions {
            infer_attributes: false,
            projection: true,
        },
    )
    .await;
    db.store
        .define_attribute("c", AttributeSpec::new("k", ty).unique())
        .await
        .unwrap();
    db.store
        .define_attribute("c", AttributeSpec::new("other", FieldType::String))
        .await
        .unwrap();
}

/// Matches every entity (an empty filter target is refused).
fn all() -> serde_json::Value {
    json!({"id": {"_neq": "00000000-0000-0000-0000-000000000000"}})
}

fn create(items: serde_json::Value) -> serde_json::Value {
    json!({"op": "create", "collection": "c", "items": items})
}

#[tokio::test(flavor = "multi_thread")]
async fn duplicates_are_refused_on_every_write_path_and_for_every_type() {
    let cases = [
        (FieldType::String, json!("a"), json!("b")),
        (FieldType::Text, json!("long text"), json!("other text")),
        (FieldType::Integer, json!(1), json!(2)),
        (FieldType::Bigint, json!(10_000_000_000i64), json!(2)),
        (FieldType::Boolean, json!(true), json!(false)),
        (FieldType::Decimal, json!("1.50"), json!("2")),
        (
            FieldType::Timestamp,
            json!("2026-01-01T00:00:00Z"),
            json!("2026-01-02T00:00:00Z"),
        ),
        (
            FieldType::Uuid,
            json!("0b9ad1f5-6a8f-4e3b-9d0e-1f3c7a1b2c3d"),
            json!("1b9ad1f5-6a8f-4e3b-9d0e-1f3c7a1b2c3d"),
        ),
        (FieldType::Json, json!({"a": 1}), json!([1, 2])),
    ];
    for (ty, one, two) in cases {
        let db = TestDb::create().await;
        setup(&db, ty).await;
        db.ok(create(json!([{"k": one}]))).await;
        // create: against a stored value, and inside one batch
        let e = db.run(create(json!([{"k": one}]))).await.unwrap_err();
        assert!(matches!(e, QueryError::Conflict { .. }), "{ty}: {e}");
        let e = db
            .run(create(json!([{"k": two}, {"k": two}])))
            .await
            .unwrap_err();
        assert!(matches!(e, QueryError::Conflict { .. }), "{ty}: {e}");
        // the failed batch left nothing behind
        assert_eq!(db.count("flex_entities").await, 1, "{ty}");
        // equal numeric/jsonb values written differently are the same value
        if ty == FieldType::Decimal {
            let e = db.run(create(json!([{"k": "1.5"}]))).await.unwrap_err();
            assert!(matches!(e, QueryError::Conflict { .. }), "{e}");
        }
        // update to a taken value, by id and in bulk
        let b = db.ok(create(json!([{"k": two}, {"other": "x"}]))).await;
        let id = b.rows[0]["id"].as_str().unwrap().to_string();
        let e = db
            .run(json!({"op": "update", "collection": "c", "target": {"ids": [id]}, "patch": {"k": one}}))
            .await
            .unwrap_err();
        assert!(matches!(e, QueryError::Conflict { .. }), "{ty}: {e}");
        let e = db
            .run(json!({"op": "update", "collection": "c", "target": {"filter": all()}, "patch": {"k": one}}))
            .await
            .unwrap_err();
        assert!(matches!(e, QueryError::Conflict { .. }), "{ty}: {e}");
        // an entity may keep its own value, and any number of entities may have none
        db.ok(json!({"op": "update", "collection": "c", "target": {"ids": [id]}, "patch": {"k": two, "other": "y"}}))
            .await;
        db.ok(create(json!([{"other": "p"}, {"other": "q"}, {"k": null}])))
            .await;
        // deleting frees the value
        db.ok(
            json!({"op": "delete", "collection": "c", "target": {"filter": {"k": {"_eq": one}}}}),
        )
        .await;
        db.ok(create(json!([{"k": one}]))).await;
        db.cleanup().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_violated_constraint_is_named_like_a_typed_one() {
    let db = TestDb::create().await;
    setup(&db, FieldType::String).await;
    db.ok(create(json!([{"k": "x"}]))).await;
    let e = db.run(create(json!([{"k": "x"}]))).await.unwrap_err();
    match e {
        QueryError::Conflict { constraint, .. } => {
            assert_eq!(constraint.as_deref(), Some("c_c_k_key"));
        }
        other => panic!("{other}"),
    }
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_flag_and_the_index_change_together() {
    let db = TestDb::create().await;
    setup(&db, FieldType::String).await;
    let id = db
        .store
        .registry("c")
        .await
        .unwrap()
        .attribute("k")
        .unwrap()
        .id;
    assert_eq!(index_names(&db).await, vec![format!("flex_u_{id}")]);
    assert!(
        db.store
            .registry("c")
            .await
            .unwrap()
            .attribute("k")
            .unwrap()
            .unique
    );

    // turning it off drops the index and lets duplicates in
    db.store
        .alter_attribute(
            "c",
            "k",
            AttributePatch {
                unique: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(index_names(&db).await.is_empty());
    db.ok(create(json!([{"k": "d"}, {"k": "d"}]))).await;

    // turning it on with duplicates present is refused and changes nothing
    let e = db
        .store
        .alter_attribute(
            "c",
            "k",
            AttributePatch {
                unique: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(e, QueryError::Conflict { .. }), "{e}");
    assert!(index_names(&db).await.is_empty());
    assert!(
        !db.store
            .fresh_registry("c")
            .await
            .unwrap()
            .attribute("k")
            .unwrap()
            .unique
    );

    // after the duplicates are gone it works
    db.ok(json!({"op": "delete", "collection": "c", "target": {"filter": all()}}))
        .await;
    db.ok(create(json!([{"k": "d"}]))).await;
    db.store
        .alter_attribute(
            "c",
            "k",
            AttributePatch {
                unique: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(index_names(&db).await.len(), 1);
    let h = db.store.attribute_history("c", "k").await.unwrap();
    assert!(h.last().unwrap().change.contains("unique"));
    assert!(h.last().unwrap().unique);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_type_change_moves_the_index_and_rolls_back_on_duplicates() {
    let db = TestDb::create().await;
    setup(&db, FieldType::String).await;
    db.ok(create(json!([{"k": "1"}, {"k": "2"}]))).await;
    db.store
        .alter_attribute(
            "c",
            "k",
            AttributePatch {
                value_type: Some(FieldType::Integer),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // still unique, now on the integer table
    let e = db.run(create(json!([{"k": 2}]))).await.unwrap_err();
    assert!(matches!(e, QueryError::Conflict { .. }), "{e}");
    let on: String = sqlx::query_scalar(
        "SELECT tablename::text FROM pg_indexes WHERE indexname LIKE 'flex\\_u\\_%'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(on, "flex_v_integer");

    // strings that become equal numbers: the conversion is refused whole
    let db2 = TestDb::create().await;
    setup(&db2, FieldType::String).await;
    db2.ok(create(json!([{"k": "1"}, {"k": "01"}]))).await;
    let e = db2
        .store
        .alter_attribute(
            "c",
            "k",
            AttributePatch {
                value_type: Some(FieldType::Integer),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(e, QueryError::Conflict { .. }), "{e}");
    let a = db2.store.fresh_registry("c").await.unwrap();
    let k = a.attribute("k").unwrap();
    assert_eq!(k.value_type, FieldType::String);
    assert!(k.unique);
    assert_eq!(
        db2.count("flex_v_string").await,
        2,
        "values are where they were"
    );
    assert_eq!(index_names(&db2).await.len(), 1, "and so is the index");
    db.cleanup().await;
    db2.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retiring_and_dropping_remove_the_index() {
    let db = TestDb::create().await;
    setup(&db, FieldType::String).await;
    db.store
        .define_attribute("c", AttributeSpec::new("k2", FieldType::Integer).unique())
        .await
        .unwrap();
    assert_eq!(index_names(&db).await.len(), 2);
    db.store.retire_attribute("c", "k").await.unwrap();
    assert_eq!(index_names(&db).await.len(), 1);
    // a new attribute of the retired name has its own id and index
    db.store
        .define_attribute("c", AttributeSpec::new("k", FieldType::String).unique())
        .await
        .unwrap();
    assert_eq!(index_names(&db).await.len(), 2);
    db.store.drop_collection("c").await.unwrap();
    assert!(index_names(&db).await.is_empty());
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_unique_required_attribute_with_a_default_cannot_be_backfilled_over_many_entities() {
    let db = TestDb::create().await;
    db.collection("c", CollectionOptions::default()).await;
    db.attrs("c", &[("x", FieldType::String)]).await;
    db.ok(create(json!([{"x": "1"}, {"x": "2"}]))).await;
    let e = db
        .store
        .define_attribute(
            "c",
            AttributeSpec::new("code", FieldType::String)
                .required()
                .unique()
                .with_default(json!("dflt")),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, QueryError::Conflict { .. }), "{e}");
    assert!(
        db.store
            .fresh_registry("c")
            .await
            .unwrap()
            .attribute("code")
            .is_none()
    );
    assert!(index_names(&db).await.is_empty());
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_index_is_recreated_and_present_ones_are_left_alone() {
    let db = TestDb::create().await;
    setup(&db, FieldType::String).await;
    assert_eq!(db.store.ensure_unique_indexes("c").await.unwrap(), 0);
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP INDEX {}",
        index_names(&db).await[0]
    )))
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(db.store.ensure_unique_indexes("c").await.unwrap(), 1);
    assert_eq!(index_names(&db).await.len(), 1);
    db.cleanup().await;
}

/// The point of an index over a check: concurrent writers cannot both win.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writers_of_one_value_produce_exactly_one_winner() {
    let db = TestDb::create().await;
    setup(&db, FieldType::String).await;
    for round in 0..10 {
        let mut tasks = Vec::new();
        for _ in 0..12 {
            let store = db.store.clone();
            let v = format!("v{round}");
            tasks.push(tokio::spawn(async move {
                store
                    .execute(
                        serde_json::from_value(create(json!([{"k": v}]))).unwrap(),
                        Default::default(),
                        ochna_query::VarContext::anonymous(),
                    )
                    .await
            }));
        }
        let mut won = 0;
        for t in tasks {
            match t.await.unwrap() {
                Ok(_) => won += 1,
                Err(QueryError::Conflict { .. }) => {}
                Err(e) => panic!("{e}"),
            }
        }
        assert_eq!(won, 1, "round {round}");
    }
    assert_eq!(db.count("flex_v_string").await, 10);
    db.cleanup().await;
}

/// Concurrent updates racing for one value, and a registry change (turning the
/// flag on) racing with writers that insert duplicates.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turning_unique_on_while_writers_run_never_leaves_duplicates() {
    let db = TestDb::create().await;
    setup(&db, FieldType::String).await;
    db.store
        .alter_attribute(
            "c",
            "k",
            AttributePatch {
                unique: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut tasks = Vec::new();
    for _ in 0..6 {
        let store = db.store.clone();
        let stop = stop.clone();
        tasks.push(tokio::spawn(async move {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = store
                    .execute(
                        serde_json::from_value(create(json!([{"k": "same"}]))).unwrap(),
                        Default::default(),
                        ochna_query::VarContext::anonymous(),
                    )
                    .await;
                tokio::task::yield_now().await;
            }
        }));
    }
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let r = db
        .store
        .alter_attribute(
            "c",
            "k",
            AttributePatch {
                unique: Some(true),
                ..Default::default()
            },
        )
        .await;
    // Either the duplicates were there (refused) or the writers were fenced out
    // long enough to turn it on; what matters is the end state.
    let on = db
        .store
        .fresh_registry("c")
        .await
        .unwrap()
        .attribute("k")
        .unwrap()
        .unique;
    assert_eq!(r.is_ok(), on, "{r:?}");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for t in tasks {
        t.await.unwrap();
    }
    let dups: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM (SELECT value FROM flex_v_string GROUP BY value HAVING count(*) > 1) d",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    if on {
        assert_eq!(dups, 0, "unique was on and duplicates exist");
    }
    db.cleanup().await;
}
