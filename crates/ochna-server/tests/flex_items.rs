//! Flex collections over HTTP, against a real PostgreSQL with a second database
//! for the flex store: `/items` CRUD, filters, sorting and paging, the schema
//! API (mode, settings, mirrored attributes), inference and the attribute cap,
//! a schema change seen by a second node, and the refusal to create a flex
//! collection when no flex database is configured.
//!
//! Permission parity with typed collections is in `flex_parity.rs`; GraphQL and
//! SOAP smoke tests on a flex collection are in `flex_protocols.rs`.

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

fn titles(body: &Value) -> Vec<String> {
    body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("no data array in {body}"))
        .iter()
        .map(|r| r["title"].as_str().unwrap_or("<none>").to_string())
        .collect()
}

/// A flex collection `note` with typed, declared fields.
async fn note_collection(env: &Env) {
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "note", "mode": "flex", "fields": [
                {"name": "title", "type": "string", "nullable": false},
                {"name": "body", "type": "text"},
                {"name": "views", "type": "integer", "nullable": false, "default": 0},
                {"name": "price", "type": "decimal"},
                {"name": "owner", "type": "uuid"},
                {"name": "status", "type": "string"},
                {"name": "pinned", "type": "boolean"},
                {"name": "due", "type": "timestamp"},
                {"name": "meta", "type": "json"},
            ]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
}

async fn seed(env: &Env) -> Vec<String> {
    let mut ids = Vec::new();
    for (title, views, status, price) in [
        ("alpha", 10, "published", "9.50"),
        ("bravo", 20, "draft", "100"),
        ("charlie", 30, "published", "0.25"),
        ("delta", 40, "review", "7"),
        ("echo", 50, "draft", "12.125"),
    ] {
        let (s, b) = env
            .admin
            .post(
                "/items/note",
                json!({"title": title, "views": views, "status": status, "price": price}),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        ids.push(b["data"]["id"].as_str().unwrap().to_string());
    }
    ids
}

// ------------------------------------------------------------------ schema API

#[tokio::test(flavor = "multi_thread")]
async fn the_schema_api_reports_the_mode_and_settings() {
    let env = Env::with_flex().await;
    note_collection(&env).await;
    env.article_collection().await;

    let (s, b) = env.admin.get("/schema").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let cols = b["collections"].as_array().unwrap();
    let find = |name: &str| {
        cols.iter()
            .find(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("no {name} in {b}"))
    };
    let note = find("note");
    assert_eq!(note["mode"], "flex");
    assert_eq!(note["infer_attributes"], false, "off over HTTP by default");
    assert_eq!(note["max_attributes"], 256);
    let article = find("article");
    assert_eq!(article["mode"], "typed");
    assert!(
        article.get("infer_attributes").is_none(),
        "typed collections carry no flex settings: {article}"
    );

    // A flex collection has no table in the main database; a typed one does.
    assert!(!table_exists(&env.db.pool(1).await, "c_note").await);
    assert!(table_exists(&env.db.pool(1).await, "c_article").await);

    // The plan of a flex change says so and has no SQL.
    let (s, b) = env
        .admin
        .post(
            "/schema/collections?dry_run=true",
            json!({"name": "other", "mode": "flex", "fields": [{"name": "a", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let ops = b["operations"].as_array().unwrap();
    assert!(!ops.is_empty(), "{b}");
    for op in ops {
        assert_eq!(op["sql"], json!([]), "no DDL for a flex collection: {op}");
        assert!(
            op["description"].as_str().unwrap().starts_with("flex"),
            "{op}"
        );
    }
    assert!(
        !table_exists(&env.db.pool(1).await, "c_other").await,
        "dry run"
    );
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM flex_collections WHERE name = 'other'")
        .fetch_one(&env.flex_pool().await)
        .await
        .unwrap();
    assert_eq!(n, 0, "a dry run touches neither database");
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn flex_collections_are_validated_like_typed_ones_and_a_bit_more() {
    let env = Env::with_flex().await;
    let post = |body: Value| {
        let admin = env.admin.clone();
        async move { admin.post("/schema/collections", body).await }
    };
    // unique fields need an index: not available
    let (s, b) = post(json!({"name": "u", "mode": "flex",
        "fields": [{"name": "slug", "type": "string", "unique": true}]}))
    .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "validation_error")
    );
    // settings only exist on flex collections
    let (s, b) = post(json!({"name": "t1", "infer_attributes": true, "fields": []})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    // bad names and bad caps are refused
    for body in [
        json!({"name": "Bad Name", "mode": "flex"}),
        json!({"name": "c1", "mode": "flex", "max_attributes": 0}),
        json!({"name": "c2", "mode": "flex", "max_attributes": 1001}),
        json!({"name": "c3", "mode": "flex", "max_attributes": 1,
               "fields": [{"name": "a", "type": "string"}, {"name": "b", "type": "string"}]}),
        json!({"name": "c4", "mode": "weird"}),
    ] {
        let (s, b) = post(body.clone()).await;
        assert!(s.is_client_error(), "{body}: {s} {b}");
    }
    // the same name cannot be used twice, in either mode
    let (s, _) = post(json!({"name": "dup", "mode": "flex"})).await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, _) = post(json!({"name": "dup"})).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = post(json!({"name": "dup", "mode": "flex"})).await;
    assert_eq!(s, StatusCode::CONFLICT);
    // the mode of an existing collection cannot be changed through the API
    // (collections are only created with a mode); the settings can be patched
    let (s, b) = env
        .admin
        .patch("/schema/collections/dup", json!({"max_attributes": 5}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = env.admin.get("/schema").await;
    assert_eq!(s, StatusCode::OK);
    let dup = b["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "dup")
        .unwrap()
        .clone();
    assert_eq!(dup["max_attributes"], 5);
    let (s, b) = env.admin.patch("/schema/collections/dup", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    // a typed collection has no such settings
    env.article_collection().await;
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/article",
            json!({"infer_attributes": true}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn field_changes_are_mirrored_and_keep_data() {
    let env = Env::with_flex().await;
    note_collection(&env).await;
    let ids = seed(&env).await;

    // add a field (existing items read it as null), rename another (data kept)
    let (s, b) = env
        .admin
        .post(
            "/schema/collections/note/fields",
            json!({"name": "tag", "type": "string"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, b) = env.admin.get(&format!("/items/note/{}", ids[0])).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"]["tag"], Value::Null);
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note/fields/status",
            json!({"name": "state"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = env
        .admin
        .get(&list_uri("note", &json!({"state": "draft"}), "&sort=title"))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(titles(&b), ["bravo", "echo"]);
    // the new field is usable, the old name is not
    let (s, b) = env
        .admin
        .patch(&format!("/items/note/{}", ids[0]), json!({"tag": "x"}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = env
        .admin
        .patch(&format!("/items/note/{}", ids[0]), json!({"status": "x"}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "unknown_field")
    );

    // a type change converts the stored values; an impossible one is refused
    // and rolls the registry change back
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note/fields/views",
            json!({"type": "bigint", "confirm": true}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = env.admin.get(&format!("/items/note/{}", ids[1])).await;
    assert_eq!((s, &b["data"]["views"]), (StatusCode::OK, &json!(20)));
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note/fields/title",
            json!({"type": "integer", "confirm": true}),
        )
        .await;
    assert!(s.is_client_error(), "{s} {b}");
    let (s, b) = env.admin.get("/schema").await;
    assert_eq!(s, StatusCode::OK);
    let note = b["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "note")
        .unwrap()
        .clone();
    let title = note["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "title")
        .unwrap();
    assert_eq!(
        title["type"], "string",
        "refused change left the registry: {title}"
    );
    let (s, b) = env.admin.get(&format!("/items/note/{}", ids[0])).await;
    assert_eq!((s, &b["data"]["title"]), (StatusCode::OK, &json!("alpha")));

    // dropping a field removes its values
    let (s, b) = env
        .admin
        .delete("/schema/collections/note/fields/price?confirm=true")
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = env.admin.get(&format!("/items/note/{}", ids[0])).await;
    assert_eq!(s, StatusCode::OK);
    assert!(b["data"].get("price").is_none(), "{b}");

    // dropping the collection removes the items from the flex database
    let flex = env.flex_pool().await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM flex_entities WHERE collection = 'note'")
        .fetch_one(&flex)
        .await
        .unwrap();
    assert_eq!(n, 5);
    let (s, b) = env
        .admin
        .delete("/schema/collections/note?confirm=true")
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM flex_entities WHERE collection = 'note'")
        .fetch_one(&flex)
        .await
        .unwrap();
    assert_eq!(n, 0);
    let (s, b) = env.admin.get("/items/note").await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "unknown_collection"));
    // the name can be used again, for a typed collection too
    env.collection("note", json!([{"name": "title", "type": "string"}]))
        .await;
    assert!(table_exists(&env.db.pool(1).await, "c_note").await);
    env.cleanup().await;
}

// ------------------------------------------------------------------ items

#[tokio::test(flavor = "multi_thread")]
async fn crud_filter_sort_and_pagination() {
    let env = Env::with_flex().await;
    note_collection(&env).await;
    let ids = seed(&env).await;

    // create: defaults apply, the response has the system columns
    let (s, b) = env
        .admin
        .post("/items/note", json!({"title": "foxtrot"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["views"], 0, "default");
    assert!(b["data"]["id"].is_string() && b["data"]["created_at"].is_string());
    assert_eq!(b["data"]["body"], Value::Null);
    let foxtrot = b["data"]["id"].as_str().unwrap().to_string();

    // get / update / delete
    let (s, b) = env.admin.get(&format!("/items/note/{}", ids[0])).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        b["data"]["price"], "9.50",
        "decimals are exact strings: {b}"
    );
    let (s, b) = env
        .admin
        .patch(
            &format!("/items/note/{}", ids[0]),
            json!({"views": 11, "meta": {"a": [1, 2]}, "pinned": true,
                   "due": "2026-01-02T03:04:05Z", "owner": "0191a1b2-0000-7000-8000-000000000001"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["views"], 11);
    assert_eq!(b["data"]["meta"], json!({"a": [1, 2]}));
    assert_eq!(b["data"]["pinned"], true);
    assert_eq!(b["data"]["due"], "2026-01-02T03:04:05.000000Z");
    // null clears an optional value, but not a required one
    let (s, b) = env
        .admin
        .patch(&format!("/items/note/{}", ids[0]), json!({"pinned": null}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["pinned"], Value::Null);
    let (s, b) = env
        .admin
        .patch(&format!("/items/note/{}", ids[0]), json!({"title": null}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_value"),
        "{b}"
    );
    let (s, b) = env
        .admin
        .patch(&format!("/items/note/{}", ids[0]), json!({"views": "many"}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "invalid_value"));
    let (s, b) = env.admin.delete(&format!("/items/note/{foxtrot}")).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{b}");
    let (s, b) = env.admin.get(&format!("/items/note/{foxtrot}")).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = env.admin.delete(&format!("/items/note/{foxtrot}")).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));

    // batch create is all-or-nothing
    let (s, b) = env
        .admin
        .post(
            "/items/note",
            json!([{"title": "ok"}, {"title": "bad", "views": "x"}]),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    let (s, b) = env.admin.get("/items/note?limit=0&meta=total_count").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["meta"]["total_count"], 5);

    // filters
    let q = |filter: Value| {
        let admin = env.admin.clone();
        async move {
            let (s, b) = admin.get(&list_uri("note", &filter, "&sort=title")).await;
            assert_eq!(s, StatusCode::OK, "{filter}: {b}");
            titles(&b)
        }
    };
    assert_eq!(
        q(json!({"status": "published"})).await,
        ["alpha", "charlie"]
    );
    assert_eq!(
        q(json!({"views": {"_gt": 20}})).await,
        ["charlie", "delta", "echo"]
    );
    assert_eq!(
        q(json!({"views": {"_between": [20, 30]}})).await,
        ["bravo", "charlie"]
    );
    assert_eq!(
        q(json!({"_or": [{"status": "review"}, {"title": {"_starts_with": "a"}}]})).await,
        ["alpha", "delta"]
    );
    assert_eq!(
        q(json!({"_not": {"status": "draft"}})).await,
        ["alpha", "charlie", "delta"]
    );
    assert_eq!(q(json!({"title": {"_icontains": "LPH"}})).await, ["alpha"]);
    assert_eq!(
        q(json!({"price": {"_lt": "8"}})).await,
        ["charlie", "delta"]
    );
    assert_eq!(q(json!({"owner": {"_null": true}})).await.len(), 4);
    assert_eq!(
        q(json!({"status": {"_in": ["draft", "review"]}})).await,
        ["bravo", "delta", "echo"]
    );
    assert_eq!(
        q(json!({"status": {"_neq": "draft"}})).await,
        ["alpha", "charlie", "delta"]
    );
    let (s, b) = env
        .admin
        .get(&list_uri(
            "note",
            &json!({"title": {"_gt": 5, "_contains": 1}}),
            "",
        ))
        .await;
    assert!(s.is_client_error(), "{b}");
    let (s, b) = env
        .admin
        .get(&list_uri("note", &json!({"nope": 1}), ""))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "unknown_field")
    );
    let (s, b) = env
        .admin
        .get(&list_uri(
            "note",
            &json!({"views": {"_starts_with": "1"}}),
            "",
        ))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "invalid_operator"));

    // sort and pagination, with the total
    let (s, b) = env
        .admin
        .get("/items/note?sort=-views&limit=2&offset=1&meta=total_count&fields=title,views")
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(titles(&b), ["delta", "charlie"]);
    assert_eq!(b["meta"]["total_count"], 5);
    assert_eq!(
        b["data"][0].as_object().unwrap().len(),
        2,
        "only the requested fields: {b}"
    );
    let (s, b) = env.admin.get("/items/note?sort=status,-title").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(titles(&b), ["echo", "bravo", "charlie", "alpha", "delta"]);
    let (s, b) = env.admin.get("/items/note?sort=nope").await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "unknown_field")
    );

    // bulk update and delete by keys and by filter
    let (s, b) = env
        .admin
        .patch(
            "/items/note",
            json!({"keys": [ids[1], ids[2]], "data": {"status": "archived"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"].as_array().unwrap().len(), 2);
    let (s, b) = env
        .admin
        .patch(
            "/items/note",
            json!({"filter": {"status": "archived"}, "data": {"views": 0}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(q(json!({"views": 0})).await, ["bravo", "charlie"]);
    let (s, b) = env
        .admin
        .delete_with("/items/note", json!({"keys": [ids[3], ids[4]]}))
        .await;
    assert!(
        s == StatusCode::NO_CONTENT || s == StatusCode::OK,
        "{s} {b}"
    );
    assert_eq!(q(json!({})).await, ["alpha", "bravo", "charlie"]);
    env.cleanup().await;
}

// ------------------------------------------------------------------ inference and cap

#[tokio::test(flavor = "multi_thread")]
async fn unknown_fields_are_rejected_unless_inference_is_on() {
    let env = Env::with_flex().await;
    note_collection(&env).await;

    // default (off): like a typed collection
    let (s, b) = env
        .admin
        .post("/items/note", json!({"title": "a", "colour": "red"}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "unknown_field")
    );

    // switch it on: the field is defined from the value, later writers are coerced
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/note",
            json!({"infer_attributes": true}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = env
        .admin
        .post(
            "/items/note",
            json!({"title": "a", "colour": "red", "count": 3, "ratio": 1.5, "tags": ["x"], "ok": true}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["colour"], "red");
    assert_eq!(b["data"]["count"], 3);
    assert_eq!(b["data"]["ok"], true);
    assert_eq!(b["data"]["tags"], json!(["x"]));
    let (s, b) = env
        .admin
        .post("/items/note", json!({"title": "b", "count": "many"}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "invalid_value"));
    // inferred attributes can be filtered on
    let (s, b) = env
        .admin
        .get(&list_uri("note", &json!({"colour": "red"}), ""))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(titles(&b), ["a"]);
    // the registry in the main database does not list them (only declared fields do)
    let (_, b) = env.admin.get("/schema").await;
    let fields = b["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "note")
        .unwrap()["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert!(!fields.contains(&"colour".to_string()), "{fields:?}");

    // and off again
    let (s, _) = env
        .admin
        .patch(
            "/schema/collections/note",
            json!({"infer_attributes": false}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, b) = env
        .admin
        .post("/items/note", json!({"title": "c", "brand_new": 1}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "unknown_field")
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_attribute_cap_limits_declared_and_inferred_attributes() {
    let env = Env::with_flex().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "capped", "mode": "flex", "infer_attributes": true, "max_attributes": 4,
                   "fields": [{"name": "a", "type": "string"}, {"name": "b", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");

    // two more attributes can be inferred, the fifth is refused and nothing is stored
    let (s, b) = env
        .admin
        .post("/items/capped", json!({"c": 1, "d": 2}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, b) = env.admin.post("/items/capped", json!({"e": 3})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "limit_exceeded"),
        "{b}"
    );
    assert!(
        b["error"]["message"]
            .as_str()
            .unwrap()
            .contains("max_attributes"),
        "{b}"
    );
    let (s, b) = env
        .admin
        .get("/items/capped?limit=0&meta=total_count")
        .await;
    assert_eq!((s, &b["meta"]["total_count"]), (StatusCode::OK, &json!(1)));
    // declaring one over the cap is refused too, and leaves the registry alone
    let (s, b) = env
        .admin
        .post(
            "/schema/collections/capped/fields",
            json!({"name": "f", "type": "string"}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "validation_error"),
        "{b}"
    );
    let (_, b) = env.admin.get("/schema").await;
    let n = b["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "capped")
        .unwrap()["fields"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(n, 2);
    // the cap cannot be lowered below what exists, but can be raised
    let (s, b) = env
        .admin
        .patch("/schema/collections/capped", json!({"max_attributes": 3}))
        .await;
    assert!(s.is_client_error(), "{s} {b}");
    let (s, b) = env
        .admin
        .patch("/schema/collections/capped", json!({"max_attributes": 10}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = env.admin.post("/items/capped", json!({"e": 3})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    env.cleanup().await;
}

// ------------------------------------------------------------------ no flex database

#[tokio::test(flavor = "multi_thread")]
async fn without_a_flex_database_flex_collections_are_refused_clearly() {
    let env = Env::new().await;
    env.article_collection().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "note", "mode": "flex", "fields": []}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    assert_eq!(code(&b), "flex_not_configured");
    assert!(
        b["error"]["message"]
            .as_str()
            .unwrap()
            .contains("OCHNA_FLEX_DATABASE_URL"),
        "{b}"
    );
    // nothing was created; typed collections keep working
    let (_, b) = env.admin.get("/schema").await;
    assert!(
        b["collections"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["name"] != "note")
    );
    env.article(json!({"title": "still fine"})).await;
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_without_flex_refuses_the_items_of_an_existing_flex_collection() {
    // One node has the flex database, another one (same registry) does not.
    let env = Env::with_flex().await;
    note_collection(&env).await;
    seed(&env).await;
    let bare = env.db.node("bare").await;
    let c = Client::admin(&bare).await;
    wait_until(Duration::from_secs(5), || {
        let c = c.clone();
        async move {
            c.get("/schema").await.1["collections"]
                .to_string()
                .contains("note")
        }
    })
    .await
    .expect("the bare node sees the collection");
    let (s, b) = c.get("/items/note").await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::SERVICE_UNAVAILABLE, "flex_unavailable")
    );
    let (s, b) = c.post("/items/note", json!({"title": "x"})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::SERVICE_UNAVAILABLE, "flex_unavailable")
    );
    // schema changes of a flex collection are refused there, nothing is half applied
    let (s, b) = c
        .post(
            "/schema/collections/note/fields",
            json!({"name": "late", "type": "string"}),
        )
        .await;
    assert!(s.is_client_error(), "{s} {b}");
    // other collections are not affected
    env.article_collection().await;
    wait_until(Duration::from_secs(5), || {
        let c = c.clone();
        async move { c.get("/items/article").await.0 == StatusCode::OK }
    })
    .await
    .expect("typed collections work on a node without flex");
    drop(bare);
    env.cleanup().await;
}

// ------------------------------------------------------------------ two nodes

#[tokio::test(flavor = "multi_thread")]
async fn a_flex_schema_change_reaches_the_other_node() {
    let env = Env::with_flex().await;
    let flex_url = env.flex_db.as_ref().unwrap().url();
    let mut opts = test_options();
    opts.flex = Some(FlexConfig::new(flex_url));
    let node2 = env.db.node_opts("n2", SyncConfig::default(), opts).await;
    let c2 = Client::admin(&node2).await;

    // created on node 1 -> usable on node 2
    note_collection(&env).await;
    let seen = wait_until(Duration::from_secs(5), || {
        let c2 = c2.clone();
        async move { c2.get("/items/note").await.0 == StatusCode::OK }
    })
    .await;
    assert!(seen.is_some(), "node 2 never saw the new flex collection");
    let (s, b) = c2
        .post("/items/note", json!({"title": "from node 2"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let id = b["data"]["id"].as_str().unwrap().to_string();

    // a field added on node 1 is writable on node 2, an item written on node 2 is read on node 1
    let (s, b) = env
        .admin
        .post(
            "/schema/collections/note/fields",
            json!({"name": "tag", "type": "string"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let ok = wait_until(Duration::from_secs(5), || {
        let c2 = c2.clone();
        let id = id.clone();
        async move {
            c2.patch(&format!("/items/note/{id}"), json!({"tag": "t"}))
                .await
                .0
                == StatusCode::OK
        }
    })
    .await;
    assert!(ok.is_some(), "node 2 never accepted the new field");
    let (s, b) = env.admin.get(&format!("/items/note/{id}")).await;
    assert_eq!((s, &b["data"]["tag"]), (StatusCode::OK, &json!("t")));

    // a setting changed on node 2 applies on node 1
    let (s, b) = c2
        .patch(
            "/schema/collections/note",
            json!({"infer_attributes": true}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let ok = wait_until(Duration::from_secs(5), || {
        let admin = env.admin.clone();
        async move {
            admin
                .post("/items/note", json!({"title": "x", "inferred_here": 1}))
                .await
                .0
                == StatusCode::CREATED
        }
    })
    .await;
    assert!(ok.is_some(), "node 1 never saw the setting change");

    // a collection dropped on node 1 is gone on node 2
    let (s, _) = env
        .admin
        .delete("/schema/collections/note?confirm=true")
        .await;
    assert_eq!(s, StatusCode::OK);
    let gone = wait_until(Duration::from_secs(5), || {
        let c2 = c2.clone();
        async move { c2.get("/items/note").await.0 == StatusCode::NOT_FOUND }
    })
    .await;
    assert!(gone.is_some(), "node 2 still serves the dropped collection");
    drop(node2);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_creates_what_an_interrupted_mirror_left_out() {
    let env = Env::with_flex().await;
    note_collection(&env).await;
    let ids = seed(&env).await;
    // Lose the flex side (as if restored from an older backup) ...
    let flex = env.flex_pool().await;
    sqlx::query("DELETE FROM flex_collections WHERE name = 'note'")
        .execute(&flex)
        .await
        .unwrap();
    // ... and start a node: the collection and its declared attributes are back.
    let mut opts = test_options();
    opts.flex = Some(FlexConfig::new(env.flex_db.as_ref().unwrap().url()));
    let node = env.db.node_opts("n2", SyncConfig::default(), opts).await;
    let c = Client::admin(&node).await;
    let (s, b) = c
        .post("/items/note", json!({"title": "after repair", "views": 3}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, b) = c.get("/items/note?limit=0&meta=total_count").await;
    assert_eq!((s, &b["meta"]["total_count"]), (StatusCode::OK, &json!(1)));
    let _ = ids;
    drop(node);
    env.cleanup().await;
}

// ------------------------------------------------------------------ migration

#[tokio::test(flavor = "multi_thread")]
async fn collections_of_a_registry_from_before_modes_are_typed() {
    // A registry as the previous release left it: no mode columns, migration 2 not applied.
    let db = TestDb::create().await;
    let node = db.node("n1").await;
    let admin = Client::admin(&node).await;
    let (s, b) = admin
        .post(
            "/schema/collections",
            json!({"name": "old", "fields": [{"name": "title", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, _) = admin.post("/items/old", json!({"title": "kept"})).await;
    assert_eq!(s, StatusCode::CREATED);
    drop(node);
    let pool = db.pool(2).await;
    for sql in [
        "ALTER TABLE ochna_collections DROP COLUMN mode, DROP COLUMN infer_attributes, DROP COLUMN max_attributes",
        "DELETE FROM _sqlx_migrations WHERE version = 2",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    // starting a node applies the migration; existing collections are typed and keep working
    let node = db.node("n1").await;
    let admin = Client::admin(&node).await;
    let (_, b) = admin.get("/schema").await;
    assert_eq!(b["collections"][0]["name"], "old");
    assert_eq!(b["collections"][0]["mode"], "typed");
    let (s, b) = admin.get("/items/old").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"][0]["title"], "kept");
    drop(node);
    pool.close().await;
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn permissions_apply_to_inferred_attributes_too() {
    let env = Env::with_flex().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "doc", "mode": "flex", "infer_attributes": true,
                   "fields": [{"name": "title", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let role = env.role("editor").await;
    env.permissions(
        &role,
        json!([
            {"collection": "doc", "action": "create", "fields": ["title", "colour"]},
            {"collection": "doc", "action": "read", "fields": ["title", "colour"]},
        ]),
    )
    .await;
    let (_, editor) = env.user("editor", Some(&role)).await;

    // an attribute the role may write is inferred; one it may not write is refused, not inferred
    let (s, b) = editor
        .post("/items/doc", json!({"title": "t", "colour": "red"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["colour"], "red");
    let (s, b) = editor
        .post("/items/doc", json!({"title": "t", "shape": "round"}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "field_not_allowed"));
    // the administrator sees everything, and `shape` was never defined
    let (s, b) = env.admin.get("/items/doc?sort=title").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"].as_array().unwrap().len(), 1);
    assert_eq!(b["data"][0]["colour"], "red");
    let (s, b) = env
        .admin
        .post("/items/doc", json!({"title": "u", "shape": "round"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "admin may write any name: {b}");
    // the editor cannot read `shape` even though it now exists
    let (s, b) = editor.get("/items/doc?fields=shape").await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "field_not_allowed"));
    let (s, b) = editor.get("/items/doc?sort=title").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b["data"][0].get("shape").is_none(), "{b}");
    env.cleanup().await;
}
