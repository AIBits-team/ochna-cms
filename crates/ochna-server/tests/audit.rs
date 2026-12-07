//! Revisions and the activity log through the server (ADR-009), against a
//! real PostgreSQL: every protocol's writes are recorded in the write's own
//! transaction, failed writes leave no log, versions and deltas, schema
//! revisions, the REST routes and their permission checks, the append-only
//! trigger.

mod common;

use axum::{body::Body, http::Method, http::StatusCode};
use common::*;
use serde_json::{Value, json};

/// `GET /activity?<query>` as the administrator; returns `data`.
async fn activity(env: &Env, query: &str) -> Vec<Value> {
    let (s, b) = env.admin.get(&format!("/activity?{query}")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    b["data"].as_array().unwrap().clone()
}

async fn revisions(c: &Client, collection: &str, id: &str) -> (StatusCode, Value) {
    c.get(&format!("/items/{collection}/{id}/revisions")).await
}

fn code(b: &Value) -> &str {
    b["error"]["code"].as_str().unwrap_or("<none>")
}

#[tokio::test]
async fn rest_writes_are_recorded_with_revisions() {
    let env = Env::new().await;
    env.article_collection().await;
    let admin_id = {
        let (_, me) = env.admin.get("/users/me").await;
        me["data"]["id"].as_str().unwrap().to_string()
    };

    let id = env
        .article(json!({"title": "one", "slug": "s1", "secret": "x"}))
        .await;
    let (s, b) = env
        .admin
        .patch(&format!("/items/article/{id}"), json!({"title": "two"}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = env
        .admin
        .patch(
            &format!("/items/article/{id}"),
            json!({"views": 3, "title": "two"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, _) = env.admin.delete(&format!("/items/article/{id}")).await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    let log = activity(&env, &format!("collection=article&item={id}")).await;
    let actions: Vec<&str> = log.iter().map(|a| a["action"].as_str().unwrap()).collect();
    assert_eq!(
        actions,
        ["item.delete", "item.update", "item.update", "item.create"]
    );
    for a in &log {
        assert_eq!(a["actor"]["kind"], "user");
        assert_eq!(a["actor"]["id"], admin_id.as_str());
        assert!(a["revision_id"].is_i64(), "{a}");
    }
    assert_eq!(log[1]["summary"]["fields"], json!(["views"]));

    // the item's history, newest first, admin sees it after the delete
    let (s, b) = revisions(&env.admin, "article", &id).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let revs = b["data"].as_array().unwrap();
    assert_eq!(
        revs.iter()
            .map(|r| r["version"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [4, 3, 2, 1]
    );
    assert_eq!(revs[0]["data"], Value::Null, "a delete keeps no data");
    assert_eq!(revs[0]["action"], "item.delete");
    // the update only changed views: title was already "two"
    assert_eq!(revs[1]["delta"], json!({"views": 3}));
    assert_eq!(revs[1]["data"]["views"], 3);
    assert_eq!(revs[2]["delta"], json!({"title": "two"}));
    assert_eq!(revs[2]["data"]["title"], "two");
    // the create's snapshot is the full row, system columns included
    let first = &revs[3]["data"];
    assert_eq!(first["id"], id.as_str());
    assert_eq!(first["secret"], "x");
    assert_eq!(first["views"], 0, "defaults are in the snapshot");
    assert!(first["created_at"].is_string());
    assert!(revs[3]["delta"].get("id").is_none());

    // one revision by id
    let rid = revs[2]["id"].as_i64().unwrap();
    let (s, b) = env.admin.get(&format!("/revisions/{rid}")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["version"], 2);
    assert_eq!(b["data"]["item"], id.as_str());
    let (s, _) = env.admin.get("/revisions/999999").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, b) = env.admin.get("/revisions/abc").await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "invalid_value"));

    // paging and totals
    let (s, b) = env
        .admin
        .get(&format!(
            "/items/article/{id}/revisions?limit=1&offset=1&meta=total_count"
        ))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["meta"]["total_count"], 4);
    assert_eq!(b["data"][0]["version"], 3);
    env.cleanup().await;
}

#[tokio::test]
async fn graphql_and_soap_writes_share_the_recording() {
    let env = Env::new().await;
    env.article_collection().await;
    let gql = |q: &str, vars: Value| {
        let c = env.admin.clone();
        let body = json!({"query": q, "variables": vars});
        async move {
            let (s, b) = c.post("/graphql", body).await;
            assert_eq!(s, StatusCode::OK, "{b}");
            assert!(b.get("errors").is_none(), "{b}");
            b["data"].clone()
        }
    };
    let d = gql(
        r#"mutation { create_article(data: {title: "g", slug: "g1"}) { id } }"#,
        json!({}),
    )
    .await;
    let id = d["create_article"]["id"].as_str().unwrap().to_string();
    gql(
        r#"mutation($id: UUID!) { update_article(id: $id, data: {status: "draft"}) { id } }"#,
        json!({"id": id}),
    )
    .await;
    gql(
        "mutation($id: UUID!) { delete_article(id: $id) { id } }",
        json!({"id": id}),
    )
    .await;
    let log = activity(&env, &format!("item={id}")).await;
    let actions: Vec<&str> = log.iter().map(|a| a["action"].as_str().unwrap()).collect();
    assert_eq!(actions, ["item.delete", "item.update", "item.create"]);
    let (_, b) = revisions(&env.admin, "article", &id).await;
    assert_eq!(b["data"][1]["delta"], json!({"status": "draft"}));

    // SOAP create goes through the same enforcement point
    let envelope = format!(
        r#"<?xml version="1.0"?><soap:Envelope xmlns:soap="{}"><soap:Body><create_article xmlns="{}"><item><title>via soap</title><slug>soap1</slug></item></create_article></soap:Body></soap:Envelope>"#,
        ochna_soap::names::NS_ENV11,
        ochna_soap::names::TNS,
    );
    let r = env
        .admin
        .request(
            Method::POST,
            "/soap",
            &[("content-type", "text/xml; charset=utf-8")],
            Body::from(envelope),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let creates = activity(&env, "action=item.create").await;
    assert_eq!(creates.len(), 2);
    let (_, b) = revisions(&env.admin, "article", creates[0]["item"].as_str().unwrap()).await;
    assert_eq!(b["data"][0]["data"]["title"], "via soap");
    env.cleanup().await;
}

#[tokio::test]
async fn failed_writes_leave_no_log() {
    let env = Env::new().await;
    env.article_collection().await;
    env.article(json!({"title": "a", "slug": "dup"})).await;
    let baseline = activity(&env, "collection=article").await.len();

    // unique violation inside the statement
    let (s, _) = env
        .admin
        .post("/items/article", json!({"title": "b", "slug": "dup"}))
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    // a batch whose second item fails: nothing of the batch is logged
    let (s, _) = env
        .admin
        .post(
            "/items/article",
            json!([{"title": "c", "slug": "fresh"}, {"title": "d", "slug": "dup"}]),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // the post-write validation check rolls the write (and its log) back
    let role = env.role("writer").await;
    env.permissions(
        &role,
        json!([
            {"collection": "article", "action": "read"},
            {"collection": "article", "action": "create",
             "validation": {"views": {"_lt": 10}}},
        ]),
    )
    .await;
    let (_, writer) = env.user("writer", Some(&role)).await;
    let (s, b) = writer
        .post("/items/article", json!({"title": "e", "views": 50}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "validation_failed")
    );
    assert_eq!(
        activity(&env, "collection=article").await.len(),
        baseline,
        "no activity for failed writes"
    );
    assert_eq!(env.article_count().await, 1);

    // and a valid write by the same user is logged as that user
    let (s, b) = writer.post("/items/article", json!({"title": "f"})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let log = activity(&env, "collection=article&action=item.create").await;
    assert_eq!(log.len(), 2);
    assert_ne!(log[0]["actor"]["id"], log[1]["actor"]["id"]);
    env.cleanup().await;
}

#[tokio::test]
async fn bulk_writes_record_one_activity_per_item() {
    let env = Env::new().await;
    env.article_collection().await;
    let (s, b) = env
        .admin
        .post(
            "/items/article",
            json!([{"title": "a"}, {"title": "b"}, {"title": "c"}]),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let creates = activity(&env, "action=item.create").await;
    assert_eq!(creates.len(), 3);
    assert!(creates.iter().all(|a| a["summary"]["bulk"] == 3));

    let (s, b) = env
        .admin
        .patch(
            "/items/article",
            json!({"filter": {"title": {"_in": ["a", "b"]}}, "data": {"status": "x"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let updates = activity(&env, "action=item.update").await;
    assert_eq!(updates.len(), 2);
    assert!(updates.iter().all(|a| a["summary"]["bulk"] == 2));
    assert!(
        updates
            .iter()
            .all(|a| a["summary"]["fields"] == json!(["status"]))
    );

    let (s, _) = env
        .admin
        .delete_with("/items/article", json!({"filter": {"status": "x"}}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, b) = env
        .admin
        .get("/activity?action=item.*&meta=total_count&limit=1")
        .await;
    assert_eq!(b["meta"]["total_count"], 7);
    assert_eq!(b["data"].as_array().unwrap().len(), 1);
    env.cleanup().await;
}

#[tokio::test]
async fn schema_changes_are_revisions_of_the_schema() {
    let env = Env::new().await;
    env.collection("note", json!([{"name": "title", "type": "string"}]))
        .await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections/note/fields",
            json!({"name": "body", "type": "text"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    // a dry run and an unconfirmed destructive change are not applied: no log
    let (s, _) = env
        .admin
        .delete("/schema/collections/note/fields/body?dry_run=true")
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = env
        .admin
        .delete("/schema/collections/note/fields/body")
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = env
        .admin
        .delete("/schema/collections/note?confirm=true")
        .await;
    assert_eq!(s, StatusCode::OK);

    let log = activity(&env, "collection=$schema&item=note").await;
    assert_eq!(log.len(), 3, "{log:?}");
    assert!(log.iter().all(|a| a["action"] == "schema.apply"));
    assert_eq!(log[0]["summary"]["change"], "drop_collection");
    assert_eq!(log[1]["summary"]["change"], "add_field");
    assert_eq!(log[2]["summary"]["change"], "create_collection");

    // revisions of a dropped collection remain readable by the administrator
    let rid = log[1]["revision_id"].as_i64().unwrap();
    let (s, b) = env.admin.get(&format!("/revisions/{rid}")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["collection"], "$schema");
    assert_eq!(b["data"]["version"], 2);
    let fields: Vec<&str> = b["data"]["data"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(fields, ["title", "body"]);
    assert_eq!(b["data"]["delta"]["change"], "add_field");
    let rid = log[0]["revision_id"].as_i64().unwrap();
    let (_, b) = env.admin.get(&format!("/revisions/{rid}")).await;
    assert_eq!(b["data"]["version"], 3);
    assert_eq!(b["data"]["data"], Value::Null);

    // a failing schema change leaves no log either
    let (s, _) = env
        .admin
        .post(
            "/schema/collections/missing/fields",
            json!({"name": "x", "type": "text"}),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(activity(&env, "action=schema.apply").await.len(), 3);
    env.cleanup().await;
}

#[tokio::test]
async fn revision_routes_check_permissions() {
    let env = Env::new().await;
    env.article_collection().await;
    let published = env
        .article(json!({"title": "pub", "status": "published", "secret": "s1"}))
        .await;
    let draft = env
        .article(json!({"title": "draft", "status": "draft", "secret": "s2"}))
        .await;

    // anonymous: 401 everywhere
    let (s, _) = revisions(&env.anon, "article", &published).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = env.anon.get("/activity").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = env.anon.get("/revisions/1").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // a role that can read only published titles
    let role = env.role("reader").await;
    env.permissions(
        &role,
        json!([{"collection": "article", "action": "read", "fields": ["title", "status"],
                "filter": {"status": "published"}}]),
    )
    .await;
    let (_, reader) = env.user("reader", Some(&role)).await;
    let (s, b) = revisions(&reader, "article", &published).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let data = &b["data"][0]["data"];
    assert_eq!(data["title"], "pub");
    assert!(data.get("secret").is_none(), "unreadable field leaked: {b}");
    assert!(b["data"][0]["delta"].get("secret").is_none());
    // a row hidden by the row filter is not found
    let (s, _) = revisions(&reader, "article", &draft).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // admin-only routes
    let (s, b) = reader.get("/activity").await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    let (s, _) = reader.get("/revisions/1").await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // no read permission at all: 403
    let other = env.role("nothing").await;
    let (_, nobody) = env.user("nobody", Some(&other)).await;
    let (s, _) = revisions(&nobody, "article", &published).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // deleted items: gone for non-admins, kept for the administrator
    let (s, _) = env
        .admin
        .delete(&format!("/items/article/{published}"))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = revisions(&reader, "article", &published).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, b) = revisions(&env.admin, "article", &published).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"].as_array().unwrap().len(), 2);
    // bad input
    let (s, _) = revisions(&env.admin, "article", "not-a-uuid").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = revisions(&env.admin, "nosuch", &published).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = env.admin.get("/activity?since=yesterday").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = env.admin.get("/activity?actor_kind=robot").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = env.admin.get("/activity?limit=5000").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = env.admin.get("/activity?bogus=1").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    env.cleanup().await;
}

#[tokio::test]
async fn anonymous_writes_and_filters() {
    let env = Env::new().await;
    env.article_collection().await;
    env.permissions(
        "public",
        json!([{"collection": "article", "action": "create"}]),
    )
    .await;
    let (s, b) = env
        .anon
        .post("/items/article", json!({"title": "anon"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let log = activity(&env, "actor_kind=anonymous").await;
    assert_eq!(log.len(), 1);
    assert_eq!(
        log[0]["actor"]["id"],
        "00000000-0000-0000-0000-000000000000"
    );
    let (_, me) = env.admin.get("/users/me").await;
    let admin_id = me["data"]["id"].as_str().unwrap();
    let mine = activity(&env, &format!("actor={admin_id}")).await;
    assert!(mine.iter().all(|a| a["actor"]["kind"] == "user"));
    assert!(mine.iter().any(|a| a["action"] == "schema.apply"));
    let soon = enc("2999-01-01T00:00:00Z");
    assert!(activity(&env, &format!("since={soon}")).await.is_empty());
    assert_eq!(
        activity(&env, &format!("until={soon}")).await.len(),
        mine.len() + 1
    );
    env.cleanup().await;
}

#[tokio::test]
async fn the_activity_table_is_append_only_for_the_app() {
    let env = Env::new().await;
    env.article_collection().await;
    let pool = env.db.pool(1).await;
    for sql in [
        "UPDATE ochna_activity SET actor_kind = 'system'",
        "DELETE FROM ochna_activity",
        "DELETE FROM ochna_revisions",
    ] {
        let err = sqlx::query(sql).execute(&pool).await.unwrap_err();
        assert!(err.to_string().contains("append-only"), "{sql}: {err}");
    }
    pool.close().await;
    env.cleanup().await;
}

#[tokio::test]
async fn openapi_lists_the_audit_routes() {
    let env = Env::new().await;
    env.article_collection().await;
    let (s, doc) = env.admin.get("/openapi.json").await;
    assert_eq!(s, StatusCode::OK);
    for p in [
        "/activity",
        "/revisions/{id}",
        "/items/article/{id}/revisions",
    ] {
        assert!(doc["paths"][p]["get"].is_object(), "{p}");
    }
    env.cleanup().await;
}

#[tokio::test]
async fn flex_writes_are_recorded_in_the_main_database() {
    let env = Env::with_flex().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "notes", "mode": "flex", "infer_attributes": true, "fields": [
                {"name": "title", "type": "string", "nullable": false}
            ]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");

    let (s, b) = env
        .admin
        .post("/items/notes", json!({"title": "a", "colour": "red"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let id = b["data"]["id"].as_str().unwrap().to_string();
    let (s, b) = env
        .admin
        .patch(&format!("/items/notes/{id}"), json!({"colour": "blue"}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    // a refused write (required field missing) leaves no log
    let (s, _) = env.admin.post("/items/notes", json!({"colour": "x"})).await;
    assert!(s.is_client_error());
    let (s, _) = env.admin.delete(&format!("/items/notes/{id}")).await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    let log = activity(&env, "collection=notes").await;
    let actions: Vec<&str> = log.iter().map(|a| a["action"].as_str().unwrap()).collect();
    assert_eq!(actions, ["item.delete", "item.update", "item.create"]);
    assert_eq!(log[1]["summary"]["fields"], json!(["colour"]));

    let (s, b) = revisions(&env.admin, "notes", &id).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let revs = b["data"].as_array().unwrap();
    assert_eq!(revs.len(), 3);
    assert_eq!(revs[1]["data"]["colour"], "blue");
    assert_eq!(revs[1]["delta"], json!({"colour": "blue"}));

    // the flex database holds no audit tables
    let flex = env.flex_pool().await;
    let n: Option<String> = sqlx::query_scalar("SELECT to_regclass('ochna_activity')::text")
        .fetch_one(&flex)
        .await
        .unwrap();
    assert_eq!(n, None);
}
