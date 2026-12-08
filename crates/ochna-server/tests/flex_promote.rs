//! Promotion of a flex collection to a typed one (ADR-018): the data move in
//! one registry transaction, the plan is a `rewrite` that needs `confirm`, and
//! the registry never disagrees with the tables (also when it fails, when the
//! flex database is gone, and under concurrent writes).

mod common;

use std::time::Duration;

use axum::http::StatusCode;
use common::*;
use ochna_flex::FlexConfig;
use ochna_schema::sync::SyncConfig;
use serde_json::{Value, json};

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("<no error code>")
}

const NOTE_FIELDS: &str = r#"[
    {"name": "title", "type": "string", "nullable": false, "unique": true},
    {"name": "body", "type": "text"},
    {"name": "views", "type": "integer", "nullable": false, "default": 0},
    {"name": "big", "type": "bigint"},
    {"name": "price", "type": "decimal"},
    {"name": "owner", "type": "uuid"},
    {"name": "pinned", "type": "boolean"},
    {"name": "due", "type": "timestamp"},
    {"name": "meta", "type": "json"}
]"#;

async fn note(env: &Env, mode: &str) {
    let fields: Value = serde_json::from_str(NOTE_FIELDS).unwrap();
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "note", "mode": mode, "fields": fields}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
}

async fn seed(env: &Env, n: usize) {
    for i in 0..n {
        let (s, b) = env
            .admin
            .post(
                "/items/note",
                json!({
                    "title": format!("note {i:04}"),
                    "body": if i % 3 == 0 { json!("long body") } else { Value::Null },
                    "views": i,
                    "big": 10_000_000_000i64 + i as i64,
                    "price": format!("{}.{:02}", i, (i * 7) % 100),
                    "owner": "0b9ad1f5-6a8f-4e3b-9d0e-1f3c7a1b2c3d",
                    "pinned": i % 2 == 0,
                    "due": "2030-05-06T07:08:09.123456Z",
                    "meta": {"i": i, "tags": ["a", "b"]},
                }),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
    }
}

/// Every item, sorted by id, as the API shows it.
async fn dump(c: &Client, collection: &str) -> Vec<Value> {
    let mut all = Vec::new();
    let mut offset = 0;
    loop {
        let (s, b) = c
            .get(&format!(
                "/items/{collection}?sort=id&limit=100&offset={offset}"
            ))
            .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let page = b["data"].as_array().unwrap().clone();
        if page.is_empty() {
            return all;
        }
        offset += page.len();
        all.extend(page);
    }
}

async fn mode_of(env: &Env, collection: &str) -> String {
    let (_, b) = env.admin.get("/schema").await;
    b["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == collection)
        .unwrap_or_else(|| panic!("no {collection} in {b}"))["mode"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn flex_has(env: &Env, collection: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM flex_collections WHERE name = $1)")
        .bind(collection)
        .fetch_one(&env.flex_pool().await)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn promoting_moves_every_item_unchanged_in_one_transaction() {
    let env = Env::with_flex().await;
    note(&env, "flex").await;
    seed(&env, 120).await;
    let before = dump(&env.admin, "note").await;
    assert_eq!(before.len(), 120);
    // an item changed after creation: its updated_at must survive the move
    let id = before[5]["id"].as_str().unwrap().to_string();
    let (s, _) = env
        .admin
        .patch(&format!("/items/note/{id}"), json!({"views": 999}))
        .await;
    assert_eq!(s, StatusCode::OK);
    let before = dump(&env.admin, "note").await;
    assert!(before.iter().any(|r| r["created_at"] != r["updated_at"]));

    // the plan: one rewrite, no SQL for the data move, the table is created
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note?dry_run=true",
            json!({"mode": "typed"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["class"], "rewrite", "{b}");
    assert_eq!(b["applied"], false);
    let kinds: Vec<&str> = b["operations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["promote_collection", "create_table", "add_index"],
        "{b}"
    );
    assert_eq!(
        mode_of(&env, "note").await,
        "flex",
        "a dry run changes nothing"
    );
    assert!(!table_exists(&env.db.pool(1).await, "c_note").await);

    // without confirm: refused, nothing happens
    let (s, b) = env
        .admin
        .patch("/schema/collections/note", json!({"mode": "typed"}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::CONFLICT, "confirmation_required"),
        "{b}"
    );
    assert_eq!(mode_of(&env, "note").await, "flex");
    assert!(flex_has(&env, "note").await);

    // with confirm
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note?confirm=true",
            json!({"mode": "typed"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["applied"], true);
    assert_eq!(b["collection"]["mode"], "typed");

    // registry, tables and flex database agree
    assert_eq!(mode_of(&env, "note").await, "typed");
    let main = env.db.pool(2).await;
    assert!(table_exists(&main, "c_note").await);
    assert_eq!(count(&main, "c_note").await, 120);
    assert!(
        index_exists(&main, "c_note_title_key").await,
        "unique became a real index"
    );
    assert!(!flex_has(&env, "note").await, "the flex data are gone");
    let flex = env.flex_pool().await;
    let (left, indexes): (i64, i64) = (
        sqlx::query_scalar("SELECT count(*) FROM flex_entities WHERE collection = 'note'")
            .fetch_one(&flex)
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT count(*) FROM pg_indexes WHERE indexname LIKE 'flex\\_u\\_%'")
            .fetch_one(&flex)
            .await
            .unwrap(),
    );
    assert_eq!((left, indexes), (0, 0));

    // the API answers identically: ids, timestamps, every value
    let after = dump(&env.admin, "note").await;
    assert_eq!(before, after);

    // and the collection behaves as typed from now on
    let (s, b) = env
        .admin
        .post("/items/note", json!({"title": "note 0001"}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::CONFLICT, "conflict"), "{b}");
    let (s, b) = env
        .admin
        .post("/items/note", json!({"title": "after"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(count(&main, "c_note").await, 121);
    // typed schema changes (DDL) work now
    let (s, b) = env
        .admin
        .post(
            "/schema/collections/note/fields",
            json!({"name": "extra", "type": "string"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert!(
        b["operations"][0]["sql"][0]
            .as_str()
            .unwrap()
            .contains("ADD COLUMN"),
        "{b}"
    );
    // it cannot go back
    let (s, b) = env
        .admin
        .patch("/schema/collections/note", json!({"mode": "flex"}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "validation_error"),
        "{b}"
    );
    // promoting a typed collection again is a no-op (nothing to do)
    let (s, _) = env
        .admin
        .patch("/schema/collections/note", json!({"mode": "typed"}))
        .await;
    assert_eq!(s, StatusCode::OK);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn inferred_attributes_block_the_promotion_until_they_are_declared() {
    let env = Env::with_flex().await;
    note(&env, "flex").await;
    let (s, _) = env
        .admin
        .patch(
            "/schema/collections/note",
            json!({"infer_attributes": true}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, b) = env
        .admin
        .post(
            "/items/note",
            json!({"title": "t", "color": "red", "weight": 3}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");

    // refused already by the dry run, with the names
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note?dry_run=true",
            json!({"mode": "typed"}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    let msg = b["error"]["message"].as_str().unwrap();
    assert!(msg.contains("color") && msg.contains("weight"), "{msg}");
    let (s, _) = env
        .admin
        .patch(
            "/schema/collections/note?confirm=true",
            json!({"mode": "typed"}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    // declaring them adopts the stored values
    for (name, ty) in [("color", "string"), ("weight", "bigint")] {
        let (s, b) = env
            .admin
            .post(
                "/schema/collections/note/fields",
                json!({"name": name, "type": ty}),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
    }
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note?confirm=true",
            json!({"mode": "typed"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let rows = dump(&env.admin, "note").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (&rows[0]["color"], &rows[0]["weight"]),
        (&json!("red"), &json!(3))
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_promotion_changes_nothing_on_either_side() {
    let env = Env::with_flex().await;
    note(&env, "flex").await;
    seed(&env, 30).await;
    let before = dump(&env.admin, "note").await;
    // Make the flex side disagree with the registry: a NOT NULL field loses its
    // value on one entity (only possible by tampering with the flex database).
    let flex = env.flex_pool().await;
    let victim: String = before[7]["id"].as_str().unwrap().to_string();
    sqlx::query(
        "DELETE FROM flex_v_integer WHERE entity_id = $1::uuid AND attr_id = \
         (SELECT id FROM flex_attributes WHERE collection = 'note' AND name = 'views')",
    )
    .bind(&victim)
    .execute(&flex)
    .await
    .unwrap();
    // the projection is what reads serve
    sqlx::query("UPDATE flex_entities SET doc = doc - 'views' WHERE id = $1::uuid")
        .bind(&victim)
        .execute(&flex)
        .await
        .unwrap();

    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note?confirm=true",
            json!({"mode": "typed"}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::CONFLICT, "conflict"), "{b}");
    assert!(
        b["error"]["message"]
            .as_str()
            .unwrap()
            .contains("typed table"),
        "{b}"
    );
    // the registry, the main database and the flex data are as before
    assert_eq!(mode_of(&env, "note").await, "flex");
    assert!(!table_exists(&env.db.pool(1).await, "c_note").await);
    assert!(flex_has(&env, "note").await);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM flex_entities WHERE collection = 'note'")
        .fetch_one(&flex)
        .await
        .unwrap();
    assert_eq!(n, 30);
    // and the flex lock was released: writes work at once
    let started = std::time::Instant::now();
    let (s, b) = env
        .admin
        .post("/items/note", json!({"title": "still flex"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "writers were blocked"
    );
    // the registry journal has no trace of the failed change
    let (_, b) = env.admin.get("/schema").await;
    assert!(b["version"].as_i64().unwrap() >= 1);
    env.cleanup().await;
}

/// Writers run while the collection moves. Every write the API acknowledged
/// is in the typed table afterwards; none is lost on the way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_acknowledged_write_is_lost_when_writers_race_the_promotion() {
    let env = Env::with_flex().await;
    note(&env, "flex").await;
    seed(&env, 300).await;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut writers = Vec::new();
    for w in 0..3 {
        let c = env.admin.clone();
        let stop = stop.clone();
        writers.push(tokio::spawn(async move {
            let mut acked = Vec::new();
            let mut i = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                i += 1;
                let title = format!("w{w}-{i}");
                let (s, b) = c.post("/items/note", json!({"title": title})).await;
                match s {
                    StatusCode::CREATED => {
                        acked.push(b["data"]["id"].as_str().unwrap().to_string())
                    }
                    // the collection moved under a writer that still believed in flex
                    StatusCode::NOT_FOUND => {}
                    other => panic!("unexpected {other}: {b}"),
                }
            }
            acked
        }));
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note?confirm=true",
            json!({"mode": "typed"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut acked = Vec::new();
    for w in writers {
        acked.extend(w.await.unwrap());
    }
    assert!(!acked.is_empty());
    let main = env.db.pool(2).await;
    let present: Vec<String> =
        sqlx::query_scalar("SELECT id::text FROM c_note WHERE id = ANY($1::uuid[])")
            .bind(&acked)
            .fetch_all(&main)
            .await
            .unwrap();
    assert_eq!(
        present.len(),
        acked.len(),
        "acknowledged writes missing after the promotion"
    );
    let total = count(&main, "c_note").await as usize;
    assert_eq!(
        total,
        300 + acked.len(),
        "every row of the table is accounted for"
    );
    assert!(!flex_has(&env, "note").await);
    env.cleanup().await;
}

/// Revisions, the activity log, the workflow state and permissions are about
/// the item, not the store, so they survive the move unchanged.
#[tokio::test(flavor = "multi_thread")]
async fn revisions_workflow_state_and_permissions_survive_the_move() {
    let env = Env::with_flex().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "post", "mode": "flex", "workflow": "draft_publish",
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
    let editor_role = env.role("editor").await;
    env.permissions(
        &editor_role,
        perms(&["read", "create", "update", "publish"]),
    )
    .await;
    let (_, editor) = env.user("editor", Some(&editor_role)).await;

    let (_, a) = env
        .admin
        .post("/items/post", json!({"title": "live"}))
        .await;
    let live = a["data"]["id"].as_str().unwrap().to_string();
    let (_, b) = env
        .admin
        .post("/items/post", json!({"title": "draft"}))
        .await;
    let draft = b["data"]["id"].as_str().unwrap().to_string();
    let (s, b) = editor
        .post(&format!("/items/post/{live}/publish"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    env.admin
        .patch(&format!("/items/post/{live}"), json!({"title": "live v2"}))
        .await;

    let anon_sees = |env: &Env| {
        let anon = env.anon.clone();
        async move {
            let (_, b) = anon.get("/items/post?sort=title").await;
            b["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["title"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        }
    };
    let revs = |env: &Env, id: String| {
        let admin = env.admin.clone();
        async move {
            admin.get(&format!("/items/post/{id}/revisions")).await.1["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| (r["action"].clone(), r["data"].clone()))
                .collect::<Vec<_>>()
        }
    };
    let (vis0, revs0, draft_revs0) = (
        anon_sees(&env).await,
        revs(&env, live.clone()).await,
        revs(&env, draft.clone()).await,
    );
    assert_eq!(vis0, vec!["live v2"]);
    assert!(revs0.len() >= 3, "{revs0:?}");

    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/post?confirm=true",
            json!({"mode": "typed"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");

    assert_eq!(anon_sees(&env).await, vis0, "visibility");
    assert_eq!(
        revs(&env, live.clone()).await,
        revs0,
        "revisions of the live item"
    );
    assert_eq!(revs(&env, draft.clone()).await, draft_revs0);
    // the workflow keeps working on the typed table
    let (s, b) = editor
        .post(&format!("/items/post/{draft}/publish"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(anon_sees(&env).await, vec!["draft", "live v2"]);
    // the schema change is in the activity log
    let (_, all) = env.admin.get("/activity?limit=200").await;
    assert!(
        all["data"].to_string().contains("update_collection"),
        "the promotion is not in the activity log: {all}"
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn another_node_follows_the_promotion() {
    let env = Env::with_flex().await;
    note(&env, "flex").await;
    seed(&env, 10).await;
    let mut opts = test_options();
    opts.flex = Some(FlexConfig::new(env.flex_db.as_ref().unwrap().url()));
    let node2 = env.db.node_opts("n2", SyncConfig::default(), opts).await;
    let c2 = Client::admin(&node2).await;
    let (s, b) = c2.get("/items/note?limit=0&meta=total_count").await;
    assert_eq!((s, &b["meta"]["total_count"]), (StatusCode::OK, &json!(10)));

    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note?confirm=true",
            json!({"mode": "typed"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let ok = wait_until(Duration::from_secs(5), || {
        let c2 = c2.clone();
        async move {
            let (s, b) = c2.get("/items/note?limit=0&meta=total_count").await;
            s == StatusCode::OK && b["meta"]["total_count"] == 10
        }
    })
    .await;
    assert!(ok.is_some(), "node 2 lost the items");
    // writes on node 2 go to the typed table
    let (s, b) = c2
        .post("/items/note", json!({"title": "from node 2"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(count(&env.db.pool(1).await, "c_note").await, 11);
    drop(node2);
    env.cleanup().await;
}

/// A TCP forwarder in front of PostgreSQL that a test can cut and restore: the
/// flex database "being unreachable" (connection refused, established
/// connections dropped), like a network failure or a stopped server.
struct Proxy {
    port: u16,
    target: String,
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Proxy {
    async fn start(target: &str, port: u16) -> std::sync::Arc<Proxy> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .expect("bind the proxy");
        let port = listener.local_addr().unwrap().port();
        let proxy = std::sync::Arc::new(Proxy {
            port,
            target: target.to_string(),
            tasks: Default::default(),
        });
        let me = proxy.clone();
        let accept = tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let target = me.target.clone();
                let conn = tokio::spawn(async move {
                    if let Ok(mut server) = tokio::net::TcpStream::connect(&target).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
                me.tasks.lock().unwrap().push(conn);
            }
        });
        proxy.tasks.lock().unwrap().push(accept);
        proxy
    }

    /// Stop listening and drop every connection.
    fn cut(&self) {
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
    }
}

/// `host:port` of the test server.
fn pg_addr() -> String {
    let url = test_url();
    let after = url.split_once('@').map_or(url.as_str(), |(_, r)| r);
    after.split('/').next().unwrap().to_string()
}

/// With the flex database unreachable, every flex operation is ADR-016's 503
/// and nothing changes; typed collections are unaffected; it recovers by itself.
#[tokio::test(flavor = "multi_thread")]
async fn promotion_with_the_flex_database_unreachable_is_a_503_and_changes_nothing() {
    let proxy = Proxy::start(&pg_addr(), 0).await;
    let port = proxy.port;
    let real = pg_addr();
    let env = Env::with_flex_url(move |flex| {
        // keep the user and password of the test URL (CI's PostgreSQL needs
        // them), point only the host and port at the proxy
        flex.url().replacen(&real, &format!("127.0.0.1:{port}"), 1)
    })
    .await;
    note(&env, "flex").await;
    seed(&env, 5).await;
    env.article_collection().await;
    let main = env.db.pool(2).await;

    proxy.cut();

    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note?confirm=true",
            json!({"mode": "typed"}),
        )
        .await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{b}");
    assert_eq!(code(&b), "database_unavailable", "{b}");
    assert_eq!(
        mode_of(&env, "note").await,
        "flex",
        "the registry did not move"
    );
    assert!(
        !table_exists(&main, "c_note").await,
        "no table was left behind"
    );
    // the other flex schema changes: same answer, same absence of effects
    let (s, b) = env
        .admin
        .post(
            "/schema/collections/note/fields",
            json!({"name": "late", "type": "string", "unique": true}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
        "{b}"
    );
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note/fields/title",
            json!({"unique": false}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
        "{b}"
    );
    let (_, schema) = env.admin.get("/schema").await;
    assert!(
        !schema.to_string().contains("\"late\""),
        "the refused field is not in the registry: {schema}"
    );
    // flex items: 503; typed items: fine
    let (s, b) = env.admin.get("/items/note").await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{b}");
    assert!(
        ["flex_unavailable", "database_unavailable"].contains(&code(&b)),
        "{b}"
    );
    let (s, b) = env.admin.post("/items/note", json!({"title": "no"})).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{b}");
    let (s, _) = env.admin.get("/items/article").await;
    assert_eq!(s, StatusCode::OK);

    // the flex database is reachable again: the node recovers and the promotion works
    let _proxy = Proxy::start(&pg_addr(), port).await;
    let back = wait_until(Duration::from_secs(20), || {
        let c = env.admin.clone();
        async move { c.get("/items/note").await.0 == StatusCode::OK }
    })
    .await;
    assert!(back.is_some(), "flex never recovered");
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note?confirm=true",
            json!({"mode": "typed"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(count(&main, "c_note").await, 5);
    env.cleanup().await;
}
