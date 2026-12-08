//! Two in-process nodes on one database: schema propagation latency, DDL
//! serialisation and the polling fallback.

mod common;

use std::time::Duration;

use axum::http::StatusCode;
use common::*;
use ochna_schema::sync::SyncConfig;
use serde_json::json;

/// (5) Create through node A; node B's snapshot must reflect it in < 1 s.
#[tokio::test(flavor = "multi_thread")]
async fn schema_change_on_node_a_is_live_on_node_b_within_one_second() {
    let db = TestDb::create().await;
    let node_a = db.node("node-a").await;
    let node_b = db.node("node-b").await;
    let (a, b) = (Client::admin(&node_a).await, Client::admin(&node_b).await);
    // let both listeners attach before the first change
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(node_b.service.handle().version(), 0);

    let mut samples = Vec::new();
    for i in 1..=10 {
        let start = std::time::Instant::now();
        let (status, body) = a
            .post(
                "/schema/collections",
                json!({"name": format!("model_{i}"), "fields": [{"name": "title", "type": "string"}]}),
            )
            .await;
        let api_time = start.elapsed();
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let version = body["version"].as_i64().unwrap();
        assert_eq!(version, i);

        // Node A is live as soon as the API call returns.
        assert_eq!(node_a.service.handle().version(), version);

        // Node B converges through NOTIFY (+100 ms debounce).
        let elapsed_on_b = wait_until(Duration::from_secs(3), || async {
            node_b.service.handle().version() >= version
        })
        .await
        .expect("node B never converged");
        let total = start.elapsed();
        println!(
            "schema change #{i}: API call {:>6.1} ms, node B live after {:>6.1} ms total (waited {:.1} ms)",
            api_time.as_secs_f64() * 1e3,
            total.as_secs_f64() * 1e3,
            elapsed_on_b.as_secs_f64() * 1e3,
        );
        assert!(
            total < Duration::from_secs(1),
            "schema took {total:?} to reach node B (limit 1s)"
        );
        samples.push(total);

        // And B actually serves it.
        let (_, schema) = b.get("/schema").await;
        assert_eq!(schema["node_id"], "node-b");
        assert_eq!(schema["version"], version);
        assert!(
            schema["collections"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["name"] == format!("model_{i}")),
            "{schema}"
        );
    }
    let max = samples.iter().max().unwrap();
    let min = samples.iter().min().unwrap();
    let avg = samples.iter().sum::<Duration>() / samples.len() as u32;
    println!(
        "SCHEMA-TO-LIVE (create via A -> visible on B): min {:.1} ms, avg {:.1} ms, max {:.1} ms over {} changes",
        min.as_secs_f64() * 1e3,
        avg.as_secs_f64() * 1e3,
        max.as_secs_f64() * 1e3,
        samples.len()
    );

    drop((node_a, node_b));
    db.cleanup().await;
}

/// Concurrent DDL from different nodes is serialised by the advisory lock:
/// both succeed, versions are distinct and consecutive.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_changes_from_two_nodes_are_serialised() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;
    let node_a = db.node("node-a").await;
    let node_b = db.node("node-b").await;
    let (a, b) = (Client::admin(&node_a).await, Client::admin(&node_b).await);

    let mut versions = Vec::new();
    for round in 0..3 {
        let (ra, rb) = tokio::join!(
            a.post(
                "/schema/collections",
                json!({"name": format!("a_{round}"), "fields": [{"name": "x", "type": "text"}]})
            ),
            b.post(
                "/schema/collections",
                json!({"name": format!("b_{round}"), "fields": [{"name": "x", "type": "text"}]})
            ),
        );
        assert_eq!(ra.0, StatusCode::CREATED, "{}", ra.1);
        assert_eq!(rb.0, StatusCode::CREATED, "{}", rb.1);
        versions.push(ra.1["version"].as_i64().unwrap());
        versions.push(rb.1["version"].as_i64().unwrap());
    }
    versions.sort();
    assert_eq!(
        versions,
        [1, 2, 3, 4, 5, 6],
        "strictly monotonic, no gaps, no duplicates"
    );
    assert_eq!(counter(&pool).await, 6);
    assert_eq!(count(&pool, "ochna_schema_versions").await, 6);

    // Both nodes converge to all six collections.
    for n in [&node_a, &node_b] {
        wait_until(Duration::from_secs(3), || async {
            n.service.handle().version() == 6
        })
        .await
        .expect("converged");
        assert_eq!(n.service.snapshot().collections.len(), 6);
    }
    drop((node_a, node_b));
    db.cleanup().await;
}

/// If NOTIFY is never delivered (here: registry changed behind the server's
/// back with no pg_notify), the poll fallback still converges.
#[tokio::test(flavor = "multi_thread")]
async fn poll_fallback_converges_without_notification() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;
    let node = db
        .node_with(
            "node-poll",
            SyncConfig {
                debounce: Duration::from_millis(100),
                poll_interval: Duration::from_millis(300),
                ..SyncConfig::default()
            },
        )
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE ochna_schema_counter SET version = 7")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO ochna_collections (id, name, table_name, created_version, updated_version) \
         VALUES (gen_random_uuid(), 'sneaky', 'c_sneaky', 7, 7)",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let took = wait_until(Duration::from_secs(3), || async {
        node.service.handle().version() == 7
    })
    .await
    .expect("poll fallback must converge");
    println!(
        "poll fallback converged after {:.0} ms (poll interval 300 ms)",
        took.as_secs_f64() * 1e3
    );
    assert!(node.service.snapshot().collection("sneaky").is_some());
    drop(node);
    db.cleanup().await;
}

/// A node that starts later loads the full current schema immediately.
#[tokio::test(flavor = "multi_thread")]
async fn late_joining_node_loads_current_schema() {
    let db = TestDb::create().await;
    let node_a = db.node("node-a").await;
    let a = Client::admin(&node_a).await;
    a.post(
        "/schema/collections",
        json!({"name": "early", "fields": [{"name": "t", "type": "text"}]}),
    )
    .await;

    let node_b = db.node("node-b").await;
    assert_eq!(node_b.service.handle().version(), 1);
    assert!(node_b.service.snapshot().collection("early").is_some());
    drop((node_a, node_b));
    db.cleanup().await;
}
