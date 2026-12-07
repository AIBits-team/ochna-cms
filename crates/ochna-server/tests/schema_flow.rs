//! Single-node integration tests against a real PostgreSQL.
//! Requires `crates/scripts/test-pg.sh start` (or TEST_DATABASE_URL).

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

fn op_kinds(body: &Value) -> Vec<String> {
    body["operations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["kind"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn health_ready_schema_and_cors() {
    let db = TestDb::create().await;
    let node = db.node("n1").await;
    let c = Client::admin(&node).await;

    assert_eq!(
        c.get("/health").await,
        (StatusCode::OK, json!({"status": "ok"}))
    );
    let (s, ready) = c.get("/ready").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(ready["status"], "ready");

    let (s, schema) = c.get("/schema").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(schema["version"], 0);
    assert_eq!(schema["node_id"], "n1");
    assert_eq!(schema["collections"], json!([]));

    // CORS: permissive for the dev admin UI, including preflight.
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let resp = node
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/schema/collections")
                .header("origin", "http://localhost:5173")
                .header("access-control-request-method", "POST")
                .header("access-control-request-headers", "content-type")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(resp.status().is_success());
    assert!(resp.headers().contains_key("access-control-allow-origin"));
    drop(node);
    db.cleanup().await;
}

/// (1) Saving a model creates a real table with the right columns and types.
#[tokio::test(flavor = "multi_thread")]
async fn create_collection_creates_real_table() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;
    let node = db.node("n1").await;
    let c = Client::admin(&node).await;

    let (status, body) = c
        .post(
            "/schema/collections",
            json!({
                "name": "article",
                "fields": [
                    {"name": "title", "type": "string", "nullable": false},
                    {"name": "slug", "type": "string", "unique": true},
                    {"name": "body", "type": "text"},
                    {"name": "views", "type": "integer", "nullable": false, "default": 0},
                    {"name": "words", "type": "bigint"},
                    {"name": "price", "type": "decimal", "default": "9.90"},
                    {"name": "published", "type": "boolean", "nullable": false, "default": false},
                    {"name": "published_at", "type": "timestamp"},
                    {"name": "external_id", "type": "uuid"},
                    {"name": "meta", "type": "json", "default": {"a": 1}}
                ]
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["version"], 1);
    assert_eq!(body["applied"], true);
    assert_eq!(body["class"], "instant");
    assert_eq!(op_kinds(&body), ["create_table", "add_index"]);
    assert!(
        body["operations"][0]["sql"][0]
            .as_str()
            .unwrap()
            .starts_with("CREATE TABLE \"c_article\"")
    );
    assert_eq!(body["collection"]["name"], "article");

    // The physical table exists with the expected column types.
    assert!(table_exists(&pool, "c_article").await);
    let cols = columns(&pool, "c_article").await;
    let ty = |n: &str| cols[n].0.as_str();
    assert_eq!(ty("id"), "uuid");
    assert_eq!(ty("created_at"), "timestamp with time zone");
    assert_eq!(ty("updated_at"), "timestamp with time zone");
    assert_eq!(ty("title"), "character varying");
    assert_eq!(ty("slug"), "character varying");
    assert_eq!(ty("body"), "text");
    assert_eq!(ty("views"), "integer");
    assert_eq!(ty("words"), "bigint");
    assert_eq!(ty("price"), "numeric");
    assert_eq!(ty("published"), "boolean");
    assert_eq!(ty("published_at"), "timestamp with time zone");
    assert_eq!(ty("external_id"), "uuid");
    assert_eq!(ty("meta"), "jsonb");
    // nullability
    assert!(!cols["title"].1 && cols["body"].1 && !cols["views"].1 && !cols["id"].1);
    assert!(cols["views"].2.as_deref().unwrap().starts_with('0'));
    assert!(index_exists(&pool, "c_article_slug_key").await);

    // Defaults really work: insert a row relying on them.
    sqlx::query("INSERT INTO c_article (title) VALUES ('hello')")
        .execute(&pool)
        .await
        .unwrap();
    let (views, published, price, meta): (i32, bool, String, String) = sqlx::query_as(
        "SELECT views, published, price::text, meta::text FROM c_article WHERE title = 'hello'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (views, published, price.as_str(), meta.as_str()),
        (0, false, "9.90", "{\"a\": 1}")
    );

    // Unique index enforces uniqueness.
    sqlx::query("INSERT INTO c_article (title, slug) VALUES ('a', 's')")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        sqlx::query("INSERT INTO c_article (title, slug) VALUES ('b', 's')")
            .execute(&pool)
            .await
            .is_err()
    );

    // Registry + journal.
    assert_eq!(count(&pool, "ochna_collections").await, 1);
    assert_eq!(count(&pool, "ochna_fields").await, 10);
    assert_eq!(count(&pool, "ochna_schema_versions").await, 1);
    assert_eq!(count(&pool, "ochna_migrations").await, 2);
    let (class, sql): (String, String) =
        sqlx::query_as("SELECT class, sql_text FROM ochna_migrations WHERE seq = 0")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(class, "instant");
    assert!(sql.starts_with("CREATE TABLE"));

    // Live in the snapshot, and served by GET /schema.
    let (_, schema) = c.get("/schema").await;
    assert_eq!(schema["version"], 1);
    let fields = schema["collections"][0]["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 10);
    assert_eq!(fields[0]["name"], "title");
    assert_eq!(fields[0]["type"], "string");
    assert_eq!(fields[0]["nullable"], false);
    assert_eq!(fields[1]["unique"], true);
    assert_eq!(fields[3]["default"], 0);
    assert_eq!(fields[9]["default"], json!({"a": 1}));
    assert!(fields[2]["default"].is_null());

    // Duplicates and bad input.
    let (s, b) = c
        .post(
            "/schema/collections",
            json!({"name": "article", "fields": []}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(b["error"]["code"], "conflict");
    for bad in [
        "Article",
        "a b",
        "x\"; drop table c_article; --",
        "1abc",
        "ochna_x",
    ] {
        let (s, b) = c
            .post("/schema/collections", json!({"name": bad, "fields": []}))
            .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {b}");
    }
    let (s, _) = c
        .post(
            "/schema/collections",
            json!({"name": "ok", "fields": [{"name": "select", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = c
        .post(
            "/schema/collections",
            json!({"name": "ok", "fields": [{"name": "a", "type": "varchar"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = c
        .post(
            "/schema/collections",
            json!({"name": "ok", "fields": [{"name": "a", "type": "integer", "default": "x"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(table_exists(&pool, "c_article").await);
    assert_eq!(
        counter(&pool).await,
        1,
        "rejected requests must not bump the version"
    );

    drop(node);
    db.cleanup().await;
}

/// (2) Add and rename columns; data survives a rename.
#[tokio::test(flavor = "multi_thread")]
async fn add_and_rename_column() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;
    let node = db.node("n1").await;
    let c = Client::admin(&node).await;

    c.post(
        "/schema/collections",
        json!({"name": "note", "fields": [{"name": "title", "type": "string", "unique": true}]}),
    )
    .await;
    sqlx::query("INSERT INTO c_note (title) VALUES ('first'), ('second')")
        .execute(&pool)
        .await
        .unwrap();

    // add nullable column: instant, no confirmation
    let (s, b) = c
        .post(
            "/schema/collections/note/fields",
            json!({"name": "body", "type": "text"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["version"], 2);
    assert_eq!(b["class"], "instant");
    assert_eq!(op_kinds(&b), ["add_column"]);
    assert_eq!(columns(&pool, "c_note").await["body"].0, "text");

    // add NOT NULL column with constant default on populated table: instant
    let (s, b) = c
        .post(
            "/schema/collections/note/fields",
            json!({"name": "stars", "type": "integer", "nullable": false, "default": 3}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["class"], "instant");
    let stars: i32 = sqlx::query_scalar("SELECT stars FROM c_note WHERE title = 'first'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stars, 3, "existing rows read the constant default");

    // duplicate field name
    let (s, _) = c
        .post(
            "/schema/collections/note/fields",
            json!({"name": "body", "type": "text"}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    // unknown collection
    let (s, _) = c
        .post(
            "/schema/collections/nope/fields",
            json!({"name": "x", "type": "text"}),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // rename (title has a unique index which must follow the column name)
    let (s, b) = c
        .patch(
            "/schema/collections/note/fields/title",
            json!({"name": "headline"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["class"], "instant");
    assert_eq!(b["version"], 4);
    assert_eq!(op_kinds(&b), ["rename_column"]);
    let cols = columns(&pool, "c_note").await;
    assert!(cols.contains_key("headline") && !cols.contains_key("title"));
    let v: String = sqlx::query_scalar("SELECT headline FROM c_note ORDER BY headline LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(v, "first", "data preserved across rename");
    assert!(index_exists(&pool, "c_note_headline_key").await);
    assert!(!index_exists(&pool, "c_note_title_key").await);

    // registry keeps the field identity and order
    let (_, schema) = c.get("/schema").await;
    let names: Vec<_> = schema["collections"][0]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["headline", "body", "stars"]);

    // changing a default / nullability back is instant too
    let (s, b) = c
        .patch(
            "/schema/collections/note/fields/stars",
            json!({"default": 5, "nullable": true}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["class"], "instant");
    assert_eq!(op_kinds(&b), ["drop_not_null", "set_default"]);

    // empty patch: no-op, version unchanged
    let (s, b) = c
        .patch("/schema/collections/note/fields/stars", json!({}))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["applied"], false);
    assert_eq!(b["version"], 5);

    // rename onto an existing name conflicts
    let (s, _) = c
        .patch(
            "/schema/collections/note/fields/body",
            json!({"name": "headline"}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    drop(node);
    db.cleanup().await;
}

/// Type change and NOT NULL are Rewrite: refused without confirm, applied with it.
#[tokio::test(flavor = "multi_thread")]
async fn rewrite_operations_need_confirmation() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;
    let node = db.node("n1").await;
    let c = Client::admin(&node).await;
    c.post(
        "/schema/collections",
        json!({"name": "m", "fields": [{"name": "n", "type": "integer"}]}),
    )
    .await;
    sqlx::query("INSERT INTO c_m (n) VALUES (1), (2)")
        .execute(&pool)
        .await
        .unwrap();

    let (s, b) = c
        .patch("/schema/collections/m/fields/n", json!({"type": "bigint"}))
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(b["error"]["code"], "confirmation_required");
    assert_eq!(b["class"], "rewrite");
    assert_eq!(b["applied"], false);
    assert!(
        b["operations"][0]["sql"]
            .as_array()
            .unwrap()
            .iter()
            .any(|q| q.as_str().unwrap().contains("TYPE bigint"))
    );
    assert_eq!(columns(&pool, "c_m").await["n"].0, "integer");
    assert_eq!(counter(&pool).await, 1);

    // dry run reports the same plan with 200 and changes nothing
    let (s, b) = c
        .patch(
            "/schema/collections/m/fields/n?dry_run=true",
            json!({"type": "bigint", "confirm": true}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        (b["dry_run"].clone(), b["applied"].clone()),
        (json!(true), json!(false))
    );
    assert_eq!(columns(&pool, "c_m").await["n"].0, "integer");

    let (s, b) = c
        .patch(
            "/schema/collections/m/fields/n",
            json!({"type": "bigint", "confirm": true}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["version"], 2);
    assert_eq!(columns(&pool, "c_m").await["n"].0, "bigint");
    let sum: i64 = sqlx::query_scalar("SELECT sum(n)::bigint FROM c_m")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sum, 3);

    // SET NOT NULL via query-string confirm
    let (s, _) = c
        .patch("/schema/collections/m/fields/n", json!({"nullable": false}))
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, b) = c
        .patch(
            "/schema/collections/m/fields/n?confirm=true",
            json!({"nullable": false}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(!columns(&pool, "c_m").await["n"].1);

    // text -> integer conversions work on valid data
    c.post(
        "/schema/collections/m/fields",
        json!({"name": "t", "type": "string"}),
    )
    .await;
    sqlx::query("UPDATE c_m SET t = '42'")
        .execute(&pool)
        .await
        .unwrap();
    let (s, b) = c
        .patch(
            "/schema/collections/m/fields/t",
            json!({"type": "integer", "confirm": true}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let t: i32 = sqlx::query_scalar("SELECT t FROM c_m LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(t, 42);

    drop(node);
    db.cleanup().await;
}

/// (3) Destructive ops without confirm are refused and nothing changes.
#[tokio::test(flavor = "multi_thread")]
async fn destructive_without_confirm_is_refused() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;
    let node = db.node("n1").await;
    let c = Client::admin(&node).await;
    c.post(
        "/schema/collections",
        json!({"name": "doc", "fields": [{"name": "a", "type": "string"}, {"name": "b", "type": "string"}]}),
    )
    .await;
    sqlx::query("INSERT INTO c_doc (a, b) VALUES ('x', 'y')")
        .execute(&pool)
        .await
        .unwrap();
    let before = (
        counter(&pool).await,
        count(&pool, "ochna_fields").await,
        count(&pool, "ochna_migrations").await,
    );

    // drop field
    let (s, b) = c.delete("/schema/collections/doc/fields/b").await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(b["error"]["code"], "confirmation_required");
    assert_eq!(b["class"], "destructive");
    assert_eq!(
        b["operations"][0]["sql"][0],
        "ALTER TABLE \"c_doc\" DROP COLUMN \"b\""
    );
    assert!(columns(&pool, "c_doc").await.contains_key("b"));

    // drop collection
    let (s, b) = c.delete("/schema/collections/doc").await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(b["operations"][0]["sql"][0], "DROP TABLE \"c_doc\"");
    assert!(table_exists(&pool, "c_doc").await);

    // `confirm:false` is the same as absent
    let (s, _) = c
        .delete("/schema/collections/doc/fields/b?confirm=false")
        .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // nothing changed anywhere: DB, registry, version, live snapshot
    let after = (
        counter(&pool).await,
        count(&pool, "ochna_fields").await,
        count(&pool, "ochna_migrations").await,
    );
    assert_eq!(before, after);
    assert_eq!(node.service.handle().version(), before.0);
    assert_eq!(
        node.service
            .snapshot()
            .collection("doc")
            .unwrap()
            .fields
            .len(),
        2
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM c_doc")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);

    // dry run with confirm still executes nothing
    let (s, b) = c
        .delete("/schema/collections/doc/fields/b?dry_run=true&confirm=true")
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["applied"], false);
    assert!(columns(&pool, "c_doc").await.contains_key("b"));

    // with confirm it goes through, journaled as destructive
    let (s, b) = c
        .delete("/schema/collections/doc/fields/b?confirm=true")
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["version"], before.0 + 1);
    assert!(!columns(&pool, "c_doc").await.contains_key("b"));
    let class: String =
        sqlx::query_scalar("SELECT class FROM ochna_migrations ORDER BY id DESC LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(class, "destructive");

    let (s, b) = c.delete("/schema/collections/doc?confirm=true").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(!table_exists(&pool, "c_doc").await);
    assert_eq!(count(&pool, "ochna_collections").await, 0);
    assert_eq!(count(&pool, "ochna_fields").await, 0);
    assert!(node.service.snapshot().collection("doc").is_none());
    assert_eq!(
        c.delete("/schema/collections/doc?confirm=true").await.0,
        StatusCode::NOT_FOUND
    );

    drop(node);
    db.cleanup().await;
}

/// (4) A failing migration rolls back registry rows and DDL together.
#[tokio::test(flavor = "multi_thread")]
async fn failed_migration_rolls_back_registry_and_ddl() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;
    let node = db.node("n1").await;
    let c = Client::admin(&node).await;

    // Case A: the table already exists outside the registry, so CREATE TABLE
    // fails *after* the registry rows were written inside the transaction.
    sqlx::query("CREATE TABLE c_ghost (keep_me int)")
        .execute(&pool)
        .await
        .unwrap();
    let (s, b) = c
        .post(
            "/schema/collections",
            json!({"name": "ghost", "fields": [{"name": "a", "type": "string", "unique": true}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_eq!(b["error"]["code"], "migration_failed");
    assert!(
        b["error"]["sql"]
            .as_str()
            .unwrap()
            .starts_with("CREATE TABLE \"c_ghost\"")
    );
    assert_eq!(
        count(&pool, "ochna_collections").await,
        0,
        "registry row rolled back"
    );
    assert_eq!(count(&pool, "ochna_fields").await, 0);
    assert_eq!(count(&pool, "ochna_schema_versions").await, 0);
    assert_eq!(count(&pool, "ochna_migrations").await, 0);
    assert_eq!(counter(&pool).await, 0, "version counter rolled back");
    assert!(
        columns(&pool, "c_ghost").await.contains_key("keep_me"),
        "pre-existing table untouched"
    );
    assert!(node.service.snapshot().collection("ghost").is_none());

    // Case B: data-dependent failure of a confirmed Rewrite (cast error).
    c.post(
        "/schema/collections",
        json!({"name": "item", "fields": [{"name": "code", "type": "string"}]}),
    )
    .await;
    sqlx::query("INSERT INTO c_item (code) VALUES ('12'), ('not a number')")
        .execute(&pool)
        .await
        .unwrap();
    let before = (
        counter(&pool).await,
        count(&pool, "ochna_migrations").await,
        count(&pool, "ochna_schema_versions").await,
    );
    let (s, b) = c
        .patch(
            "/schema/collections/item/fields/code",
            json!({"type": "integer", "confirm": true}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_eq!(b["error"]["code"], "migration_failed");
    assert!(
        b["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not a number")
            || b["error"]["message"]
                .as_str()
                .unwrap()
                .contains("invalid input")
    );
    assert_eq!(
        columns(&pool, "c_item").await["code"].0,
        "character varying",
        "DDL rolled back"
    );
    let reg_type: String =
        sqlx::query_scalar("SELECT field_type FROM ochna_fields WHERE name = 'code'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reg_type, "string", "registry rolled back");
    assert_eq!(
        before,
        (
            counter(&pool).await,
            count(&pool, "ochna_migrations").await,
            count(&pool, "ochna_schema_versions").await
        )
    );
    assert_eq!(
        node.service.snapshot().collection("item").unwrap().fields[0]
            .field_type
            .as_str(),
        "string"
    );

    // Case C: multi-statement migration where an *earlier* statement succeeds and a
    // later one fails: SET NOT NULL fails on NULLs after a rename succeeded.
    sqlx::query("INSERT INTO c_item (code) VALUES (NULL)")
        .execute(&pool)
        .await
        .unwrap();
    let (s, b) = c
        .patch(
            "/schema/collections/item/fields/code",
            json!({"name": "sku", "nullable": false, "confirm": true}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_eq!(b["error"]["code"], "migration_failed");
    let cols = columns(&pool, "c_item").await;
    assert!(
        cols.contains_key("code") && !cols.contains_key("sku"),
        "rename rolled back with the failed step"
    );
    assert!(cols["code"].1, "still nullable");

    // The system keeps working afterwards.
    let (s, b) = c
        .post(
            "/schema/collections/item/fields",
            json!({"name": "ok", "type": "text"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["version"], before.0 + 1);

    drop(node);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn adding_not_null_column_without_default_to_populated_table_rolls_back() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;
    let node = db.node("n1").await;
    let c = Client::admin(&node).await;
    c.post(
        "/schema/collections",
        json!({"name": "p", "fields": [{"name": "a", "type": "text"}]}),
    )
    .await;
    sqlx::query("INSERT INTO c_p (a) VALUES ('x')")
        .execute(&pool)
        .await
        .unwrap();

    let field = json!({"name": "req", "type": "string", "nullable": false});
    let (s, b) = c.post("/schema/collections/p/fields", field.clone()).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(b["class"], "rewrite", "classified conservatively");
    assert_eq!(b["error"]["code"], "confirmation_required");

    let mut confirmed = field.clone();
    confirmed["confirm"] = json!(true);
    let (s, b) = c.post("/schema/collections/p/fields", confirmed).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_eq!(b["error"]["code"], "migration_failed");
    assert!(!columns(&pool, "c_p").await.contains_key("req"));
    assert_eq!(count(&pool, "ochna_fields").await, 1);
    assert_eq!(counter(&pool).await, 1);

    // ...but it is fine on an empty table.
    c.post("/schema/collections", json!({"name": "q", "fields": []}))
        .await;
    let (s, _) = c
        .post(
            "/schema/collections/q/fields",
            json!({"name": "req", "type": "string", "nullable": false, "confirm": true}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED);

    drop(node);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dry_run_create_returns_plan_without_executing() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;
    let node = db.node("n1").await;
    let c = Client::admin(&node).await;

    let (s, b) = c
        .post(
            "/schema/collections?dry_run=true",
            json!({"name": "ghostly", "fields": [{"name": "a", "type": "string", "unique": true}]}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["dry_run"], true);
    assert_eq!(b["applied"], false);
    assert_eq!(b["version"], 0);
    assert_eq!(op_kinds(&b), ["create_table", "add_index"]);
    assert!(!table_exists(&pool, "c_ghostly").await);
    assert_eq!(count(&pool, "ochna_collections").await, 0);
    assert_eq!(c.get("/schema").await.1["collections"], json!([]));

    // malformed bodies
    let (s, b) = c
        .send(axum::http::Method::POST, "/schema/collections", None)
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    assert_eq!(b["error"]["code"], "invalid_request");
    let (s, _) = c
        .post("/schema/collections", json!({"name": "x", "bogus": 1}))
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    drop(node);
    db.cleanup().await;
}
