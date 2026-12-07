//! Concurrent writers, registry changes under load, and caller-owned
//! transactions.

mod common;

use std::time::Duration;

use common::*;
use ochna_flex::{AttributePatch, CollectionOptions};
use ochna_query::{Operation, Scope, VarContext};
use ochna_schema::FieldType;
use serde_json::{Value, json};

fn op(v: Value) -> Operation {
    serde_json::from_value(v).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writers_inferring_the_same_attribute_agree_on_one_type() {
    let db = TestDb::create().await;
    db.collection("c", CollectionOptions::default()).await;
    let mut tasks = Vec::new();
    for t in 0..12 {
        let store = db.store.clone();
        tasks.push(tokio::spawn(async move {
            let mut ok = 0;
            let mut errors = Vec::new();
            for n in 0..15 {
                // even tasks write numbers, odd tasks strings, into the same new attribute
                let x = if t % 2 == 0 {
                    json!(n)
                } else {
                    json!(format!("s{n}"))
                };
                let items = vec![json!({"x": x, "task": t, "n": n}); 3];
                match store
                    .execute(
                        op(json!({"op": "create", "collection": "c", "items": items})),
                        Scope::default(),
                        VarContext::anonymous(),
                    )
                    .await
                {
                    Ok(out) => ok += out.rows.len(),
                    Err(e) => errors.push(e.code().to_string()),
                }
            }
            (ok, errors)
        }));
    }
    let mut total = 0;
    for t in tasks {
        let (ok, errors) = t.await.unwrap();
        total += ok;
        assert!(errors.iter().all(|c| c == "invalid_value"), "{errors:?}");
    }
    assert!(total > 0);
    let meta = db.store.registry("c").await.unwrap();
    let x = meta.attribute("x").unwrap();
    // exactly one definition won, and every stored value lives in its table
    let attrs: i64 = db.count("flex_attributes WHERE name = 'x'").await;
    assert_eq!(attrs, 1);
    let stored = match x.value_type {
        FieldType::Bigint => {
            db.count(
                "flex_v_bigint WHERE attr_id = (SELECT id FROM flex_attributes WHERE name = 'x')",
            )
            .await
        }
        FieldType::String => {
            db.count(
                "flex_v_string WHERE attr_id = (SELECT id FROM flex_attributes WHERE name = 'x')",
            )
            .await
        }
        other => panic!("unexpected inferred type {other}"),
    };
    assert_eq!(stored as usize, total);
    assert_eq!(db.count("flex_entities").await as usize, total);
    // task/n are inferred identically by everyone and fully present
    assert_eq!(db.count("flex_v_bigint WHERE attr_id IN (SELECT id FROM flex_attributes WHERE name IN ('task','n'))").await as usize, total * 2);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_updates_of_one_entity_lose_nothing() {
    let db = TestDb::create().await;
    db.collection("c", CollectionOptions::default()).await;
    let mut seed = serde_json::Map::new();
    for k in 0..8 {
        seed.insert(format!("own{k}"), json!(0));
    }
    seed.insert("shared".into(), json!(0));
    let created = db
        .ok(json!({"op": "create", "collection": "c", "items": [Value::Object(seed)]}))
        .await;
    let id = created.rows[0]["id"].as_str().unwrap().to_string();

    let mut tasks = Vec::new();
    for t in 0..12 {
        let store = db.store.clone();
        let id = id.clone();
        tasks.push(tokio::spawn(async move {
            for n in 1..=25 {
                // 8 tasks own one attribute each, 4 tasks fight over "shared"
                let patch = if t < 8 {
                    json!({format!("own{t}"): n})
                } else {
                    json!({"shared": t * 1000 + n})
                };
                store
                    .execute(
                        op(json!({"op": "update", "collection": "c", "target": {"id": id}, "patch": patch})),
                        Scope::default(),
                        VarContext::anonymous(),
                    )
                    .await
                    .unwrap();
            }
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let now = db
        .ok(json!({"op": "read", "collection": "c", "filter": {"id": id}}))
        .await;
    let row = &now.rows[0];
    for k in 0..8 {
        assert_eq!(row[&format!("own{k}")], 25, "own{k}");
    }
    let shared = row["shared"].as_i64().unwrap();
    assert!(
        (8000..=11025).contains(&shared) && shared % 1000 == 25,
        "{shared}"
    );
    let version: i64 = sqlx::query_scalar("SELECT version FROM flex_entities")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        version,
        1 + 12 * 25,
        "every update was applied exactly once"
    );
    // the projection and the value tables agree
    db.store.set_projection("c", false).await.unwrap();
    let from_tables = db
        .ok(json!({"op": "read", "collection": "c", "filter": {"id": id}}))
        .await;
    assert_eq!(from_tables.rows[0]["shared"], row["shared"]);
    let mut a = now.rows[0].clone();
    let mut b = from_tables.rows[0].clone();
    a.remove("updated_at");
    b.remove("updated_at");
    assert_eq!(a, b);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changing_a_type_while_writers_run_never_misplaces_a_value() {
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
    let attr_id = db
        .store
        .registry("c")
        .await
        .unwrap()
        .attribute("v")
        .unwrap()
        .id;

    let mut tasks = Vec::new();
    for t in 0..6 {
        let store = db.store.clone();
        tasks.push(tokio::spawn(async move {
            let (mut ok_str, mut ok_int) = (0, 0);
            for n in 0..40 {
                // alternate the JSON type: only the one matching the current
                // definition can succeed
                let v = if n % 2 == 0 {
                    json!(format!("{}", t * 100 + n))
                } else {
                    json!(n)
                };
                let is_str = v.is_string();
                let r = store
                    .execute(
                        op(json!({"op": "create", "collection": "c", "items": [{"v": v}]})),
                        Scope::default(),
                        VarContext::anonymous(),
                    )
                    .await;
                match r {
                    Ok(_) if is_str => ok_str += 1,
                    Ok(_) => ok_int += 1,
                    Err(e) => assert_eq!(e.code(), "invalid_value", "{e}"),
                }
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
            (ok_str, ok_int)
        }));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    db.store
        .alter_attribute(
            "c",
            "v",
            AttributePatch {
                value_type: Some(FieldType::Integer),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (mut s, mut i) = (0, 0);
    for t in tasks {
        let (a, b) = t.await.unwrap();
        s += a;
        i += b;
    }
    assert!(
        s > 0 && i > 0,
        "writes happened on both sides of the change: {s} {i}"
    );
    // nothing is left under the old type; every entity with a value has it in the integer table
    let old: i64 = sqlx::query_scalar("SELECT count(*) FROM flex_v_string WHERE attr_id = $1")
        .bind(attr_id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(old, 0);
    let entities = db.count("flex_entities").await;
    let ints: i64 = sqlx::query_scalar("SELECT count(*) FROM flex_v_integer WHERE attr_id = $1")
        .bind(attr_id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(entities, ints);
    assert_eq!(entities as usize, s + i);
    // and the projection says the same: every doc value is a number
    let non_numeric: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM flex_entities WHERE jsonb_typeof(doc -> 'v') <> 'number'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(non_numeric, 0);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_filter_updates_and_deletes_do_not_deadlock() {
    let db = TestDb::create().await;
    db.collection("c", CollectionOptions::default()).await;
    let items: Vec<Value> = (0..200).map(|n| json!({"n": n, "g": n % 4})).collect();
    db.ok(json!({"op": "create", "collection": "c", "items": items}))
        .await;
    let mut tasks = Vec::new();
    for t in 0..8 {
        let store = db.store.clone();
        tasks.push(tokio::spawn(async move {
            for round in 0..10 {
                let o = if t % 3 == 0 {
                    json!({"op": "delete", "collection": "c", "target": {"filter": {"n": {"_between": [round * 5, round * 5 + 4]}}}})
                } else {
                    json!({"op": "update", "collection": "c", "target": {"filter": {"g": {"_in": [t % 4, (t + 1) % 4]}}}, "patch": {"touched": t}})
                };
                store
                    .execute(op(o), Scope::default(), VarContext::anonymous())
                    .await
                    .unwrap();
            }
        }));
    }
    let all = futures_like_join(tasks).await;
    assert!(all, "tasks finished");
    // the entity set and the value tables agree afterwards
    let entities = db.count("flex_entities").await;
    let ns = db
        .count("flex_v_bigint WHERE attr_id = (SELECT id FROM flex_attributes WHERE name = 'n')")
        .await;
    assert_eq!(entities, ns);
    let orphans = db.count("flex_v_bigint v WHERE NOT EXISTS (SELECT 1 FROM flex_entities e WHERE e.id = v.entity_id)").await;
    assert_eq!(orphans, 0);
    db.cleanup().await;
}

async fn futures_like_join(tasks: Vec<tokio::task::JoinHandle<()>>) -> bool {
    let run = async {
        for t in tasks {
            t.await.unwrap();
        }
    };
    tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .is_ok()
}

#[tokio::test]
async fn caller_owned_transactions_commit_and_roll_back_as_a_unit() {
    let db = TestDb::create().await;
    db.collection("c", CollectionOptions::default()).await;
    db.attrs("c", &[("n", FieldType::Integer)]).await;

    // rollback: nothing remains
    let mut tx = db.pool.begin().await.unwrap();
    let out = db
        .store
        .execute_in(
            &mut tx,
            op(json!({"op": "create", "collection": "c", "items": [{"n": 1}, {"n": 2}]})),
            Scope::default(),
            VarContext::anonymous(),
        )
        .await
        .unwrap();
    assert_eq!(out.rows.len(), 2);
    // visible inside the transaction
    let inside = db
        .store
        .execute_in(
            &mut tx,
            op(json!({"op": "read", "collection": "c", "total_count": true})),
            Scope::default(),
            VarContext::anonymous(),
        )
        .await
        .unwrap();
    assert_eq!(inside.total_count, Some(2));
    drop(tx);
    assert_eq!(db.count("flex_entities").await, 0);
    assert_eq!(db.count("flex_v_integer").await, 0);

    // commit: update + delete in one transaction
    let mut tx = db.pool.begin().await.unwrap();
    for o in [
        json!({"op": "create", "collection": "c", "items": [{"n": 1}, {"n": 2}, {"n": 3}]}),
        json!({"op": "update", "collection": "c", "target": {"filter": {"n": {"_gte": 2}}}, "patch": {"n": 20}}),
        json!({"op": "delete", "collection": "c", "target": {"filter": {"n": 1}}}),
    ] {
        db.store
            .execute_in(&mut tx, op(o), Scope::default(), VarContext::anonymous())
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(db.count("flex_entities").await, 2);
    assert_eq!(db.count("flex_v_integer WHERE value = 20").await, 2);
    db.cleanup().await;
}

#[tokio::test]
async fn inference_inside_a_caller_transaction_fails_fast_instead_of_hanging() {
    let db = TestDb::create().await;
    db.collection("c", CollectionOptions::default()).await;
    db.attrs("c", &[("n", FieldType::Integer)]).await;
    db.store
        .set_inference_lock_timeout(Duration::from_millis(300));
    let mut tx = db.pool.begin().await.unwrap();
    // the first write takes the collection lock for the rest of the transaction
    db.store
        .execute_in(
            &mut tx,
            op(json!({"op": "create", "collection": "c", "items": [{"n": 1}]})),
            Scope::default(),
            VarContext::anonymous(),
        )
        .await
        .unwrap();
    // the second one needs a new attribute, which needs the same lock exclusively
    let started = std::time::Instant::now();
    let e = db
        .store
        .execute_in(
            &mut tx,
            op(json!({"op": "create", "collection": "c", "items": [{"n": 2, "fresh": "x"}]})),
            Scope::default(),
            VarContext::anonymous(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "conflict", "{e}");
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(tx);
    // defining the attribute up front is the way out
    db.store
        .define_attribute(
            "c",
            ochna_flex::AttributeSpec::new("fresh", FieldType::String),
        )
        .await
        .unwrap();
    let mut tx = db.pool.begin().await.unwrap();
    for n in 0..2 {
        db.store
            .execute_in(
                &mut tx,
                op(json!({"op": "create", "collection": "c", "items": [{"n": n, "fresh": "x"}]})),
                Scope::default(),
                VarContext::anonymous(),
            )
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(db.count("flex_entities").await, 2);
    db.cleanup().await;
}
