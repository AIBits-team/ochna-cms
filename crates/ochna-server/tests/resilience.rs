//! Resilience regressions found by the chaos harness (`crates/ochna-chaos`,
//! `docs/resilience.md`): what a node does when it missed a notification, when
//! its database is gone, and when the flex database is not there.

mod common;

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::*;
use ochna_flex::FlexConfig;
use ochna_schema::sync::SyncConfig;
use serde_json::json;
use sqlx::AssertSqlSafe;
use uuid::Uuid;

fn collection(name: &str) -> serde_json::Value {
    json!({"name": name, "fields": [{"name": "title", "type": "string"}]})
}

/// A node that was frozen (or lost a notification) must not serve an old schema
/// once its lease has run out, and `/ready` is never green for a stale node.
/// Found by fault (c): after SIGCONT a node answered 200 on `/ready` and 422
/// `unknown_field` for a field added while it was frozen.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_missed_the_notification_catches_up_before_it_serves() {
    let db = TestDb::create().await;
    let node_a = db.node("a").await;
    // B never reloads on notifications (debounce and poll of an hour), so it
    // can only learn through the lease or `/ready`.
    let lease = Duration::from_millis(300);
    let node_b = db
        .node_with(
            "b",
            SyncConfig {
                debounce: Duration::from_secs(3600),
                poll_interval: Duration::from_secs(3600),
                lease,
            },
        )
        .await;
    let (a, b) = (Client::admin(&node_a).await, Client::admin(&node_b).await);

    let (s, body) = a.post("/schema/collections", collection("fresh_one")).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(
        node_b.service.handle().version(),
        0,
        "setup: node B must be behind"
    );

    // within the lease B may still be behind; after it, the next request catches up first
    tokio::time::sleep(lease + Duration::from_millis(100)).await;
    let (s, schema) = b.get("/schema").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(schema["version"], 1, "B served an old schema: {schema}");
    let (s, _) = b.post("/items/fresh_one", json!({"title": "x"})).await;
    assert_eq!(s, StatusCode::CREATED);

    // `/ready` compares at once, whatever the lease says
    let (s, body) = a.post("/schema/collections", collection("fresh_two")).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let (s, ready) = Client::new(&node_b).get("/ready").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(ready["version"], 2, "a ready node is never behind: {ready}");

    drop((node_a, node_b));
    db.cleanup().await;
}

/// `PgListener` reconnects under the caller after a lost connection and tells it
/// only through `try_recv` returning `None`; a notification sent meanwhile is gone.
/// The schema listener must catch up from the table when that happens.
#[tokio::test(flavor = "multi_thread")]
async fn a_reconnected_schema_listener_catches_up_from_the_table() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;
    let node = db
        .node_with(
            "n",
            SyncConfig {
                debounce: Duration::from_millis(10),
                poll_interval: Duration::from_secs(3600),
                lease: Duration::ZERO,
            },
        )
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(node.service.handle().version(), 0);

    // a change whose notification never arrives
    sqlx::query("UPDATE ochna_schema_counter SET version = 5")
        .execute(&pool)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        node.service.handle().version(),
        0,
        "nothing tells the node yet"
    );

    // drop the listening connections: the listener reconnects by itself
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE datname = current_database() AND query ILIKE 'listen%'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let caught_up = wait_until(Duration::from_secs(10), || async {
        node.service.handle().version() == 5
    })
    .await;
    assert!(
        caught_up.is_some(),
        "the node never caught up after its listener reconnected (at v{})",
        node.service.handle().version()
    );
    drop(node);
    db.cleanup().await;
}

/// A database that cannot be reached is `503 database_unavailable` with
/// `Retry-After`, not a 500, and `/ready` says so at once (a load balancer
/// must not wait for the pool's acquire timeout).
#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_database_is_503_and_ready_goes_red_quickly() {
    let db = TestDb::create().await;
    let node = db.node("n").await;
    let admin = Client::admin(&node).await;
    let (s, _) = admin.post("/schema/collections", collection("thing")).await;
    assert_eq!(s, StatusCode::CREATED);

    // `close` marks the pool closed at once (new acquires fail with `PoolClosed`)
    // and then waits for every connection to come back; the node's own
    // background tasks keep some, so do not wait for it.
    let pool = node.service.pool().clone();
    tokio::spawn(async move { pool.close().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = Instant::now();
    let r = admin
        .request(
            axum::http::Method::GET,
            "/items/thing",
            &[],
            axum::body::Body::empty(),
        )
        .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.json());
    assert_eq!(r.json()["error"]["code"], "database_unavailable");
    assert_eq!(r.headers["retry-after"], "1");
    // GraphQL shares the mapper: a resolver error is HTTP 200 as usual in GraphQL,
    // carrying the same code and status in its extensions
    let (s, body) = admin
        .post(
            "/graphql",
            json!({"query": "{ thing_list { items { id } } }"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        body["errors"][0]["extensions"]["code"],
        "database_unavailable"
    );
    assert_eq!(body["errors"][0]["extensions"]["status"], 503);
    let (s, ready) = Client::new(&node).get("/ready").await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{ready}");
    assert!(started.elapsed() < Duration::from_secs(4));
    drop(node);
    db.cleanup().await;
}

/// The flex database being down (or not there yet) must not stop a node from
/// starting or touch typed collections; flex requests answer 503 and recover
/// by themselves when the database appears. Found by fault (e) combined with a
/// node restart: the node used to exit at startup.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_starts_without_the_flex_database_and_flex_recovers_when_it_appears() {
    let env = Env::with_flex().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "note", "mode": "flex", "fields": [{"name": "title", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, b) = env
        .admin
        .post("/schema/collections", collection("plain"))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");

    // a second node whose flex database does not exist (yet)
    let later = format!("ochna_t_{}", Uuid::new_v4().simple());
    let base = env.flex_db.as_ref().unwrap().url();
    let url = format!("{}/{later}", base.rsplit_once('/').unwrap().0);
    let mut opts = test_options();
    opts.flex = Some(FlexConfig::new(url));
    let started = Instant::now();
    let node2 = env.db.node_opts("n2", SyncConfig::default(), opts).await;
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "starting without the flex database took {:?}",
        started.elapsed()
    );
    let c2 = Client::admin(&node2).await;

    // typed collections work, flex answers 503, /ready stays green and says why
    assert!(
        wait_until(Duration::from_secs(5), || {
            let c2 = c2.clone();
            async move { c2.get("/items/plain").await.0 == StatusCode::OK }
        })
        .await
        .is_some()
    );
    let (s, b) = c2
        .post("/items/plain", json!({"title": "typed is fine"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, b) = c2.get("/items/note").await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{b}");
    assert_eq!(b["error"]["code"], "flex_unavailable");
    let (s, ready) = Client::new(&node2).get("/ready").await;
    assert_eq!(s, StatusCode::OK, "{ready}");
    assert_eq!(ready["flex"], "unavailable");

    // the database appears: the node brings flex up by itself
    let pool = env.db.pool(1).await;
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{later}\"")))
        .execute(&pool)
        .await
        .unwrap();
    let recovered = wait_until(Duration::from_secs(20), || {
        let c2 = c2.clone();
        async move { c2.get("/items/note").await.0 == StatusCode::OK }
    })
    .await;
    assert!(recovered.is_some(), "flex never came back on node 2");
    let (s, b) = c2
        .post("/items/note", json!({"title": "after recovery"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (_, ready) = Client::new(&node2).get("/ready").await;
    assert_eq!(ready["flex"], "available");

    drop(node2);
    let _ = sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS \"{later}\" WITH (FORCE)"
    )))
    .execute(&pool)
    .await;
    env.cleanup().await;
}
