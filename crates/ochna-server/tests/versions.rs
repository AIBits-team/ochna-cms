//! Content versions (ADR-017) over HTTP against a real PostgreSQL: editing a
//! published item saves a pending draft version that readers never see,
//! publishing / discarding / unpublishing it, optimistic version checks,
//! permissions (update vs publish), scheduled publication of the pending
//! version, two nodes racing for one draft, schema changes while a draft
//! exists, change sets and the other protocols.

mod common;

use axum::http::StatusCode;
use chrono::{Duration, SecondsFormat, Utc};
use common::*;
use serde_json::{Value, json};

fn code(b: &Value) -> &str {
    b["error"]["code"].as_str().unwrap_or("<no error code>")
}

fn in_future(secs: i64) -> String {
    (Utc::now() + Duration::seconds(secs)).to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// A collection `post` (title, body) with a workflow and these principals:
/// `viewer` (read), `writer` (read, create, update), `editor` (read, create,
/// update, publish), `publisher` (read, publish: may publish but not edit).
struct V {
    env: Env,
    viewer: Client,
    writer: Client,
    editor: Client,
    publisher: Client,
}

impl V {
    async fn new() -> V {
        let env = Env::new().await;
        let (s, b) = env
            .admin
            .post(
                "/schema/collections",
                json!({"name": "post", "workflow": "draft_publish",
                       "fields": [{"name": "title", "type": "string", "nullable": false},
                                  {"name": "body", "type": "text"}]}),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        let all = |actions: &[&str]| {
            Value::Array(
                actions
                    .iter()
                    .map(|a| json!({"collection": "post", "action": a}))
                    .collect(),
            )
        };
        env.permissions("public", all(&["read"])).await;
        let viewer_role = env.role("viewer").await;
        env.permissions(&viewer_role, all(&["read"])).await;
        let writer_role = env.role("writer").await;
        env.permissions(&writer_role, all(&["read", "create", "update"]))
            .await;
        let editor_role = env.role("editor").await;
        env.permissions(&editor_role, all(&["read", "create", "update", "publish"]))
            .await;
        let publisher_role = env.role("publisher").await;
        env.permissions(&publisher_role, all(&["read", "publish"]))
            .await;
        let (_, viewer) = env.user("viewer", Some(&viewer_role)).await;
        let (_, writer) = env.user("writer", Some(&writer_role)).await;
        let (_, editor) = env.user("editor", Some(&editor_role)).await;
        let (_, publisher) = env.user("publisher", Some(&publisher_role)).await;
        V {
            env,
            viewer,
            writer,
            editor,
            publisher,
        }
    }

    /// A published post.
    async fn published(&self, title: &str) -> String {
        let (s, b) = self
            .env
            .admin
            .post("/items/post", json!({"title": title, "body": "b1"}))
            .await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        let id = b["data"]["id"].as_str().unwrap().to_string();
        let (s, b) = self
            .env
            .admin
            .post(&format!("/items/post/{id}/publish"), json!({}))
            .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        id
    }

    async fn title(&self, c: &Client, id: &str, version: &str) -> Value {
        let q = if version.is_empty() {
            String::new()
        } else {
            format!("?version={version}")
        };
        let (s, b) = c.get(&format!("/items/post/{id}{q}")).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        b["data"]["title"].clone()
    }

    async fn draft_rows(&self) -> i64 {
        let pool = self.env.db.pool(2).await;
        sqlx::query_scalar("SELECT count(*) FROM ochna_item_drafts")
            .fetch_one(&pool)
            .await
            .unwrap()
    }

    async fn activity(&self, id: &str) -> Vec<String> {
        let (s, b) = self
            .env
            .admin
            .get(&format!("/activity?item={id}&limit=100"))
            .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let mut a: Vec<(i64, String)> = b["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_i64().unwrap(),
                    r["action"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        a.sort();
        a.into_iter().map(|(_, a)| a).collect()
    }
}

// ------------------------------------------------- the core behaviour

#[tokio::test(flavor = "multi_thread")]
async fn editing_a_published_item_saves_a_draft_that_readers_never_see() {
    let v = V::new().await;
    let id = v.published("v1").await;
    let uri = format!("/items/post/{id}");

    let (s, b) = v.writer.patch(&uri, json!({"title": "v2"})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    // the answer is the draft, and says so
    assert_eq!(b["data"]["title"], "v2");
    assert!(b["meta"]["draft"]["version"].as_i64().unwrap() > 0, "{b}");
    assert_eq!(v.draft_rows().await, 1);

    // nobody who reads the published item sees it: the public, a viewer, the
    // writer himself, the editor and the administrator, by get and by list
    for c in [&v.env.anon, &v.viewer, &v.writer, &v.editor, &v.env.admin] {
        assert_eq!(v.title(c, &id, "").await, "v1");
        assert_eq!(v.title(c, &id, "published").await, "v1");
        let (s, b) = c.get("/items/post?fields=title").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["data"][0]["title"], "v1", "{b}");
        // filtering sees the published value, too
        let (_, b) = c.get(&list_uri("post", &json!({"title": "v2"}), "")).await;
        assert!(b["data"].as_array().unwrap().is_empty(), "{b}");
    }

    // those who may update or publish can ask for the draft
    for c in [&v.writer, &v.editor, &v.publisher, &v.env.admin] {
        assert_eq!(v.title(c, &id, "draft").await, "v2");
        let (_, b) = c.get("/items/post?version=draft&fields=title").await;
        assert_eq!(b["data"][0]["title"], "v2", "{b}");
        // an unselected field is not shown
        assert!(b["data"][0].get("body").is_none());
    }
    // a viewer and the public cannot, whatever they read
    let (s, b) = v.viewer.get(&format!("{uri}?version=draft")).await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"), "{b}");
    let (s, b) = v.env.anon.get(&format!("{uri}?version=draft")).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNAUTHORIZED, "unauthenticated"),
        "{b}"
    );
    let (s, b) = v.env.anon.get("/items/post?version=draft").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "{b}");
    let (s, b) = v.viewer.get(&format!("{uri}/draft")).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{b}");
    let (s, b) = v.writer.get(&format!("{uri}?version=oops")).await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "invalid_value"));

    // what is pending
    let (s, b) = v.editor.get(&format!("{uri}/draft")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["changed_fields"], json!(["title"]));
    assert_eq!(b["data"]["id"], id);
    assert!(b["data"]["version"].as_i64().unwrap() > 0);
    // the item as saved by a second edit: fields merge
    let (s, b) = v.writer.patch(&uri, json!({"body": "b2"})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        b["data"]["title"], "v2",
        "an earlier draft edit is kept: {b}"
    );
    assert_eq!(b["data"]["body"], "b2");
    let (_, b) = v.editor.get(&format!("{uri}/draft")).await;
    assert_eq!(b["data"]["changed_fields"], json!(["body", "title"]));
    assert_eq!(v.draft_rows().await, 1, "one pending version per item");

    // still nothing for readers, and the stored published row is untouched
    assert_eq!(v.title(&v.env.anon, &id, "").await, "v1");
    let pool = v.env.db.pool(2).await;
    let (title, body): (String, String) = sqlx::query_as("SELECT title, body FROM c_post")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!((title.as_str(), body.as_str()), ("v1", "b1"));

    // publishing needs the publish permission: the writer cannot
    let (s, b) = v.writer.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"), "{b}");
    assert_eq!(v.title(&v.env.anon, &id, "").await, "v1");

    // the editor publishes the draft: it becomes the published item
    let (s, b) = v.editor.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["title"], "v2");
    assert_eq!(b["data"]["status"], "published");
    assert_eq!(v.title(&v.env.anon, &id, "").await, "v2");
    assert_eq!(v.draft_rows().await, 0);
    let (s, _) = v.editor.get(&format!("{uri}/draft")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // publishing again changes nothing and logs nothing
    let before = v.activity(&id).await;
    let (s, b) = v.editor.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["title"], "v2");
    assert_eq!(v.activity(&id).await, before);
    // the log: create, publish, two draft saves, publish of the draft
    assert_eq!(
        before,
        [
            "item.create",
            "item.publish",
            "item.draft",
            "item.draft",
            "item.publish"
        ]
    );
    // and the revisions: draft saves show what they changed, the publish of
    // the draft shows what went live
    let (_, b) = v.env.admin.get(&format!("{uri}/revisions")).await;
    let revs = b["data"].as_array().unwrap();
    assert_eq!(revs.len(), 5, "{b}");
    let by =
        |action: &str| -> Vec<&Value> { revs.iter().filter(|r| r["action"] == action).collect() };
    let drafts = by("item.draft");
    assert_eq!(drafts.len(), 2);
    // newest first: the second save changed body only, the first title only
    assert_eq!(drafts[0]["delta"]["body"], "b2");
    assert!(drafts[0]["delta"].get("title").is_none(), "{drafts:?}");
    assert_eq!(drafts[1]["delta"]["title"], "v2");
    // a draft revision's snapshot is the item with the draft applied
    assert_eq!(drafts[0]["data"]["title"], "v2");
    let went_live = by("item.publish")[0];
    assert_eq!(went_live["data"]["title"], "v2");
    assert_eq!(went_live["delta"]["title"], "v2");
    assert_eq!(went_live["delta"]["body"], "b2");
    v.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn items_that_are_not_published_are_edited_in_place() {
    let v = V::new().await;
    let (_, b) = v
        .env
        .admin
        .post("/items/post", json!({"title": "d1"}))
        .await;
    let id = b["data"]["id"].as_str().unwrap().to_string();
    let (s, b) = v
        .writer
        .patch(&format!("/items/post/{id}"), json!({"title": "d2"}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(
        b.get("meta").is_none(),
        "no draft version for a draft item: {b}"
    );
    assert_eq!(v.draft_rows().await, 0);
    assert_eq!(v.title(&v.env.admin, &id, "").await, "d2");
    // ?version=draft of an item without a pending version is the item
    assert_eq!(v.title(&v.writer, &id, "draft").await, "d2");
    let (s, b) = v.writer.get(&format!("/items/post/{id}/draft")).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"), "{b}");
    // a managed field is still refused
    let (s, b) = v
        .env
        .admin
        .patch(&format!("/items/post/{id}"), json!({"status": "published"}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "invalid_value"));
    // an unknown field and a wrong type are refused as for any update, also
    // when the item is published (nothing is stored)
    let pid = v.published("p").await;
    let (s, b) = v
        .writer
        .patch(&format!("/items/post/{pid}"), json!({"nope": 1}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "unknown_field"),
        "{b}"
    );
    let (s, b) = v
        .writer
        .patch(&format!("/items/post/{pid}"), json!({"title": 5}))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    assert_eq!(v.draft_rows().await, 0);
    // ?version=draft on a collection without a workflow
    v.env.article_collection().await;
    let (s, b) = v.env.admin.get("/items/article?version=draft").await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "workflow_not_enabled"),
        "{b}"
    );
    v.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_draft_is_checked_like_an_update() {
    // the update permission's field list, row filter and validation apply to
    // saving a draft version
    let v = V::new().await;
    let id = v.published("mine").await;
    let other = v.published("not mine").await;
    let role = v.env.role("limited").await;
    v.env
        .permissions(
            &role,
            json!([
                {"collection": "post", "action": "read"},
                {"collection": "post", "action": "update", "fields": ["title"],
                 "filter": {"title": {"_in": ["mine", "ok"]}},
                 "validation": {"title": {"_neq": "forbidden"}}},
            ]),
        )
        .await;
    let (_, limited) = v.env.user("limited", Some(&role)).await;
    let uri = |i: &str| format!("/items/post/{i}");
    let (s, b) = limited.patch(&uri(&id), json!({"body": "x"})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::FORBIDDEN, "field_not_allowed"),
        "{b}"
    );
    let (s, b) = limited
        .patch(&uri(&id), json!({"title": "forbidden"}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::FORBIDDEN, "forbidden").clone(),
        "{b}"
    );
    let (s, b) = limited.patch(&uri(&other), json!({"title": "x"})).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "outside the row filter: {b}");
    assert_eq!(v.draft_rows().await, 0);
    let (s, b) = limited.patch(&uri(&id), json!({"title": "ok"})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(v.draft_rows().await, 1);
    // the editing filter also limits who sees the draft
    let (s, _) = limited.get(&format!("{}?version=draft", uri(&other))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(v.title(&limited, &id, "draft").await, "ok");
    v.env.cleanup().await;
}

// ------------------------------------------------- update vs publish

#[tokio::test(flavor = "multi_thread")]
async fn publishing_and_editing_are_separate_permissions() {
    let v = V::new().await;
    let id = v.published("v1").await;
    let uri = format!("/items/post/{id}");
    let (s, _) = v.writer.patch(&uri, json!({"title": "v2"})).await;
    assert_eq!(s, StatusCode::OK);

    // the publisher may look at the draft, but not edit
    assert_eq!(v.title(&v.publisher, &id, "draft").await, "v2");
    let (s, b) = v.publisher.patch(&uri, json!({"title": "mine"})).await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"), "{b}");
    // the writer may discard (it is his edit) ...
    let other = v.published("other").await;
    let ouri = format!("/items/post/{other}");
    v.writer.patch(&ouri, json!({"title": "o2"})).await;
    let (s, b) = v.writer.delete(&format!("{ouri}/draft")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["title"], "other");
    assert_eq!(v.title(&v.writer, &other, "draft").await, "other");
    // ... and a viewer cannot
    let (s, b) = v.viewer.delete(&format!("{uri}/draft")).await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"), "{b}");
    assert_eq!(v.draft_rows().await, 1);
    // the publisher publishes what the writer wrote, without update rights
    let (s, b) = v.publisher.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["title"], "v2");
    assert_eq!(v.title(&v.env.anon, &id, "").await, "v2");
    v.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_publish_permission_filter_limits_which_drafts_can_be_published() {
    let v = V::new().await;
    let a = v.published("a1").await;
    let b = v.published("b1").await;
    let role = v.env.role("a-only").await;
    v.env
        .permissions(
            &role,
            json!([
                {"collection": "post", "action": "read"},
                {"collection": "post", "action": "publish", "filter": {"title": {"_in": ["a1", "a2"]}}},
            ]),
        )
        .await;
    let (_, only_a) = v.env.user("aonly", Some(&role)).await;
    v.writer
        .patch(&format!("/items/post/{a}"), json!({"title": "a2"}))
        .await;
    v.writer
        .patch(&format!("/items/post/{b}"), json!({"title": "b2"}))
        .await;
    // it sees and publishes the drafts inside its filter only
    assert_eq!(v.title(&only_a, &a, "draft").await, "a2");
    let (s, _) = only_a.get(&format!("/items/post/{b}?version=draft")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, r) = only_a
        .post(&format!("/items/post/{b}/publish"), json!({}))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{r}");
    let (s, r) = only_a.delete(&format!("/items/post/{b}/draft")).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{r}");
    let (s, r) = only_a
        .post(&format!("/items/post/{a}/publish"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(v.title(&v.env.anon, &a, "").await, "a2");
    assert_eq!(v.title(&v.env.anon, &b, "").await, "b1");
    v.env.cleanup().await;
}

// ------------------------------------------------- concurrency checks

#[tokio::test(flavor = "multi_thread")]
async fn two_people_editing_one_draft_get_a_conflict_not_a_lost_update() {
    let v = V::new().await;
    let id = v.published("v1").await;
    let uri = format!("/items/post/{id}");
    // the first save expects no draft yet
    let (s, b) = v
        .writer
        .patch(
            &format!("{uri}?expected_draft_version=0"),
            json!({"title": "alice"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let alice = b["meta"]["draft"]["version"].as_i64().unwrap();
    // Bob also thought there was no draft: conflict, nothing saved
    let (s, b) = v
        .editor
        .patch(
            &format!("{uri}?expected_draft_version=0"),
            json!({"title": "bob"}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::CONFLICT, "version_conflict"),
        "{b}"
    );
    assert_eq!(b["error"]["details"]["expected"], 0);
    assert_eq!(b["error"]["details"]["current"], alice);
    assert_eq!(v.title(&v.writer, &id, "draft").await, "alice");
    // Bob reloads, saves on top of Alice's version; Alice's token is now stale
    let (s, b) = v
        .editor
        .patch(
            &format!("{uri}?expected_draft_version={alice}"),
            json!({"body": "bob"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let bob = b["meta"]["draft"]["version"].as_i64().unwrap();
    assert!(bob > alice, "the version token only grows");
    let (s, b) = v
        .writer
        .patch(
            &format!("{uri}?expected_draft_version={alice}"),
            json!({"title": "alice 2"}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::CONFLICT, "version_conflict"),
        "{b}"
    );
    // the same check on publish and on discard
    let (s, b) = v
        .editor
        .post(
            &format!("{uri}/publish?expected_draft_version={alice}"),
            json!({}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::CONFLICT, "version_conflict"),
        "{b}"
    );
    let (s, b) = v
        .editor
        .delete(&format!("{uri}/draft?expected_draft_version={alice}"))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::CONFLICT, "version_conflict"),
        "{b}"
    );
    assert_eq!(v.title(&v.env.anon, &id, "").await, "v1");
    // publishing exactly the version that was reviewed works
    let (s, b) = v
        .editor
        .post(
            &format!("{uri}/publish?expected_draft_version={bob}"),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        (b["data"]["title"].as_str(), b["data"]["body"].as_str()),
        (Some("alice"), Some("bob"))
    );
    // a token from before the publish never matches a later draft (they are
    // never reused), even with the same content
    v.writer.patch(&uri, json!({"title": "carol"})).await;
    let (s, b) = v
        .editor
        .post(
            &format!("{uri}/publish?expected_draft_version={bob}"),
            json!({}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::CONFLICT, "version_conflict"),
        "{b}"
    );
    // expected on a bulk call is refused
    let (s, b) = v
        .env
        .admin
        .patch(
            &format!("/items/post/{id}?expected_draft_version=zero"),
            json!({"title": "x"}),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    v.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_nodes_publishing_the_same_draft_publish_it_once() {
    let db = TestDb::create().await;
    let n1 = db.node("n1").await;
    let n2 = db.node("n2").await;
    let a1 = Client::admin(&n1).await;
    let a2 = Client::admin(&n2).await;
    let (s, b) = a1
        .post(
            "/schema/collections",
            json!({"name": "post", "workflow": "draft_publish",
                   "fields": [{"name": "title", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert!(
        wait_until(std::time::Duration::from_secs(10), || async {
            n2.service.snapshot().collection("post").is_some()
        })
        .await
        .is_some()
    );
    let pool = db.pool(2).await;
    for round in 0..8 {
        let (_, b) = a1.post("/items/post", json!({"title": "v1"})).await;
        let id = b["data"]["id"].as_str().unwrap().to_string();
        a1.post(&format!("/items/post/{id}/publish"), json!({}))
            .await;
        let (s, b) = a1
            .patch(&format!("/items/post/{id}"), json!({"title": "v2"}))
            .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let token = b["meta"]["draft"]["version"].as_i64().unwrap();
        let expected = round % 2 == 1;
        let q = if expected {
            format!("?expected_draft_version={token}")
        } else {
            String::new()
        };
        let (u1, u2) = (
            format!("/items/post/{id}/publish{q}"),
            format!("/items/post/{id}/publish{q}"),
        );
        let (r1, r2) = tokio::join!(a1.post(&u1, json!({})), a2.post(&u2, json!({})));
        let mut statuses = [r1.0, r2.0];
        statuses.sort();
        if expected {
            // exactly one of them published the version it was shown; the
            // other expected a draft that is gone
            assert_eq!(
                statuses,
                [StatusCode::OK, StatusCode::CONFLICT],
                "{r1:?} {r2:?}"
            );
        } else {
            // idempotent: both answer the published item
            assert_eq!(statuses, [StatusCode::OK, StatusCode::OK], "{r1:?} {r2:?}");
            assert_eq!(r1.1["data"]["title"], "v2");
            assert_eq!(r2.1["data"]["title"], "v2");
        }
        // the draft went live exactly once
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM ochna_activity WHERE item_key = $1 AND action = 'item.publish'",
        )
        .bind(&id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            n, 2,
            "the first publish and the publish of the draft, round {round}"
        );
        let (_, b) = a1.get(&format!("/items/post/{id}")).await;
        assert_eq!(b["data"]["title"], "v2");
    }
    let drafts: i64 = sqlx::query_scalar("SELECT count(*) FROM ochna_item_drafts")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(drafts, 0);
    drop((n1, n2));
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_saves_of_one_draft_merge_without_losing_either() {
    let db = TestDb::create().await;
    let n1 = db.node("n1").await;
    let n2 = db.node("n2").await;
    let a1 = Client::admin(&n1).await;
    let a2 = Client::admin(&n2).await;
    a1.post(
        "/schema/collections",
        json!({"name": "post", "workflow": "draft_publish",
               "fields": [{"name": "title", "type": "string"}, {"name": "body", "type": "text"}]}),
    )
    .await;
    assert!(
        wait_until(std::time::Duration::from_secs(10), || async {
            n2.service.snapshot().collection("post").is_some()
        })
        .await
        .is_some()
    );
    let (_, b) = a1
        .post("/items/post", json!({"title": "t", "body": "b"}))
        .await;
    let id = b["data"]["id"].as_str().unwrap().to_string();
    a1.post(&format!("/items/post/{id}/publish"), json!({}))
        .await;
    let uri = format!("/items/post/{id}");
    let (r1, r2) = tokio::join!(
        a1.patch(&uri, json!({"title": "from 1"})),
        a2.patch(&uri, json!({"body": "from 2"}))
    );
    assert_eq!(
        (r1.0, r2.0),
        (StatusCode::OK, StatusCode::OK),
        "{r1:?} {r2:?}"
    );
    let (_, b) = a1.get(&format!("{uri}?version=draft")).await;
    assert_eq!(
        (b["data"]["title"].as_str(), b["data"]["body"].as_str()),
        (Some("from 1"), Some("from 2")),
        "{b}"
    );
    drop((n1, n2));
    db.cleanup().await;
}

// ------------------------------------------------- discard, unpublish, delete

#[tokio::test(flavor = "multi_thread")]
async fn discarding_drops_the_draft_and_leaves_the_published_item() {
    let v = V::new().await;
    let id = v.published("v1").await;
    let uri = format!("/items/post/{id}");
    v.writer.patch(&uri, json!({"title": "v2"})).await;
    let (s, b) = v.writer.delete(&format!("{uri}/draft")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["title"], "v1");
    assert_eq!(v.draft_rows().await, 0);
    assert_eq!(v.title(&v.writer, &id, "draft").await, "v1");
    // idempotent, but a version check still fails when it is gone
    let (s, b) = v.writer.delete(&format!("{uri}/draft")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = v
        .writer
        .delete(&format!("{uri}/draft?expected_draft_version=7"))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::CONFLICT, "version_conflict"),
        "{b}"
    );
    assert_eq!(
        v.activity(&id).await,
        [
            "item.create",
            "item.publish",
            "item.draft",
            "item.draft_discard"
        ]
    );
    // the log keeps what was dropped: the discard's delta is the way back
    let (_, b) = v.env.admin.get(&format!("{uri}/revisions")).await;
    assert_eq!(b["data"][0]["action"], "item.draft_discard");
    assert_eq!(b["data"][0]["delta"]["title"], "v1");
    assert_eq!(b["data"][0]["data"]["title"], "v1");
    // a missing item
    let (s, _) = v
        .writer
        .delete(&format!("/items/post/{}/draft", uuid::Uuid::new_v4()))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    v.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unpublishing_keeps_the_latest_edits_and_deleting_removes_the_draft() {
    let v = V::new().await;
    let id = v.published("v1").await;
    let uri = format!("/items/post/{id}");
    v.writer.patch(&uri, json!({"title": "v2"})).await;
    let (s, b) = v.editor.post(&format!("{uri}/unpublish"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "draft");
    assert_eq!(
        b["data"]["title"], "v2",
        "the pending edits are folded into the draft item"
    );
    assert_eq!(v.draft_rows().await, 0);
    assert_eq!(v.title(&v.writer, &id, "").await, "v2");
    let (s, _) = v.env.anon.get(&uri).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // archive works the same way
    let id2 = v.published("w1").await;
    v.writer
        .patch(&format!("/items/post/{id2}"), json!({"title": "w2"}))
        .await;
    let (s, b) = v
        .editor
        .post(
            &format!("/items/post/{id2}/unpublish?to=archived"),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        (b["data"]["status"].as_str(), b["data"]["title"].as_str()),
        (Some("archived"), Some("w2"))
    );
    // deleting a published item deletes its draft
    let id3 = v.published("x1").await;
    v.writer
        .patch(&format!("/items/post/{id3}"), json!({"title": "x2"}))
        .await;
    assert_eq!(v.draft_rows().await, 1);
    let (s, b) = v.env.admin.delete(&format!("/items/post/{id3}")).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{b:?}");
    assert_eq!(v.draft_rows().await, 0);
    // bulk delete too
    let id4 = v.published("y1").await;
    v.writer
        .patch(&format!("/items/post/{id4}"), json!({"title": "y2"}))
        .await;
    let (s, b) = v
        .env
        .admin
        .delete_with("/items/post", json!({"keys": [id4]}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{b:?}");
    assert_eq!(v.draft_rows().await, 0);
    v.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bulk_update_drafts_the_published_items_and_writes_the_others() {
    let v = V::new().await;
    let p1 = v.published("p1").await;
    let p2 = v.published("p2").await;
    let (_, b) = v
        .env
        .admin
        .post("/items/post", json!({"title": "d1"}))
        .await;
    let d1 = b["data"]["id"].as_str().unwrap().to_string();
    let (s, b) = v
        .writer
        .patch(
            "/items/post",
            json!({"keys": [p1, p2, d1], "data": {"body": "bulk"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"].as_array().unwrap().len(), 3);
    assert_eq!(v.draft_rows().await, 2);
    let body = |c: &Client, id: &str, ver: &str| {
        let c = c.clone();
        let (id, ver) = (id.to_string(), ver.to_string());
        async move {
            let (_, b) = c.get(&format!("/items/post/{id}?version={ver}")).await;
            b["data"]["body"].clone()
        }
    };
    assert_eq!(body(&v.env.anon, &p1, "published").await, "b1");
    assert_eq!(body(&v.writer, &p1, "draft").await, "bulk");
    assert_eq!(body(&v.writer, &d1, "published").await, "bulk");
    // by filter, too
    let (s, b) = v
        .writer
        .patch(
            "/items/post",
            json!({"filter": {"title": {"_eq": "p2"}}, "data": {"title": "p2b"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(v.title(&v.env.anon, &p2, "").await, "p2");
    assert_eq!(v.title(&v.writer, &p2, "draft").await, "p2b");
    // publishing both: one request
    let (s, b) = v
        .editor
        .post("/items/post/publish", json!({"keys": [p1, p2]}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"].as_array().unwrap().len(), 2);
    assert_eq!(v.title(&v.env.anon, &p2, "").await, "p2b");
    assert_eq!(v.draft_rows().await, 0);
    v.env.cleanup().await;
}

// ------------------------------------------------- scheduling

#[tokio::test(flavor = "multi_thread")]
async fn schedule_publishes_the_pending_version_exactly_once() {
    let v = V::new().await;
    let id = v.published("v1").await;
    let uri = format!("/items/post/{id}");
    // nothing pending: there is nothing to schedule
    let (s, b) = v
        .editor
        .put(
            &format!("{uri}/schedule"),
            json!({"publish_at": in_future(3600)}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::CONFLICT, "invalid_state"),
        "{b}"
    );
    v.writer.patch(&uri, json!({"title": "v2"})).await;
    let at = in_future(3600);
    let (s, b) = v
        .editor
        .put(&format!("{uri}/schedule"), json!({"publish_at": at}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(!b["data"]["publish_at"].is_null());
    // the writer cannot schedule
    let (s, _) = v
        .writer
        .put(&format!("{uri}/schedule"), json!({"publish_at": at}))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    let enf = &v.env.node.enforcer;
    // not due yet
    let run = enf.run_scheduled(Utc::now(), 100).await.unwrap();
    assert_eq!(run.total(), 0);
    assert_eq!(v.title(&v.env.anon, &id, "").await, "v1");
    // due
    let due = Utc::now() + Duration::hours(2);
    let run = enf.run_scheduled(due, 100).await.unwrap();
    assert_eq!((run.published, run.unpublished), (1, 0));
    assert_eq!(v.title(&v.env.anon, &id, "").await, "v2");
    let (_, b) = v.env.admin.get(&uri).await;
    assert!(b["data"]["publish_at"].is_null());
    assert!(!b["data"]["published_at"].is_null());
    assert_eq!(v.draft_rows().await, 0);
    // never again
    let run = enf
        .run_scheduled(due + Duration::hours(1), 100)
        .await
        .unwrap();
    assert_eq!(run.total(), 0);
    // two item.publish entries (first publish, scheduled publish), the second by `system`
    let (_, b) = v
        .env
        .admin
        .get(&format!("/activity?item={id}&action=item.publish"))
        .await;
    let rows = b["data"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{b}");
    assert!(rows.iter().any(|r| r["actor"]["kind"] == "system"), "{b}");

    // discarding a draft clears its schedule
    let id2 = v.published("w1").await;
    let uri2 = format!("/items/post/{id2}");
    v.writer.patch(&uri2, json!({"title": "w2"})).await;
    v.editor
        .put(
            &format!("{uri2}/schedule"),
            json!({"publish_at": in_future(3600)}),
        )
        .await;
    let (s, b) = v.editor.delete(&format!("{uri2}/draft")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b["data"]["publish_at"].is_null(), "{b}");
    let run = enf
        .run_scheduled(Utc::now() + Duration::hours(3), 100)
        .await
        .unwrap();
    assert_eq!(run.total(), 0);
    assert_eq!(v.title(&v.env.anon, &id2, "").await, "w1");

    // a scheduled unpublish folds a pending version in
    let id3 = v.published("x1").await;
    let uri3 = format!("/items/post/{id3}");
    v.writer.patch(&uri3, json!({"title": "x2"})).await;
    v.editor
        .put(
            &format!("{uri3}/schedule"),
            json!({"unpublish_at": in_future(3600)}),
        )
        .await;
    let run = enf
        .run_scheduled(Utc::now() + Duration::hours(3), 100)
        .await
        .unwrap();
    assert_eq!((run.published, run.unpublished), (0, 1));
    let (_, b) = v.env.admin.get(&uri3).await;
    assert_eq!(
        (b["data"]["status"].as_str(), b["data"]["title"].as_str()),
        (Some("draft"), Some("x2"))
    );
    assert_eq!(v.draft_rows().await, 0);
    v.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_nodes_and_a_manual_publish_race_for_a_scheduled_draft() {
    let db = TestDb::create().await;
    let n1 = db.node("n1").await;
    let n2 = db.node("n2").await;
    let a1 = Client::admin(&n1).await;
    let (s, b) = a1
        .post(
            "/schema/collections",
            json!({"name": "post", "workflow": "draft_publish",
                   "fields": [{"name": "title", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert!(
        wait_until(std::time::Duration::from_secs(10), || async {
            n2.service.snapshot().collection("post").is_some()
        })
        .await
        .is_some()
    );
    const N: usize = 40;
    let mut ids = Vec::new();
    for i in 0..N {
        let (_, b) = a1
            .post("/items/post", json!({"title": format!("v1-{i}")}))
            .await;
        let id = b["data"]["id"].as_str().unwrap().to_string();
        a1.post(&format!("/items/post/{id}/publish"), json!({}))
            .await;
        a1.patch(
            &format!("/items/post/{id}"),
            json!({"title": format!("v2-{i}")}),
        )
        .await;
        let (s, b) = a1
            .put(
                &format!("/items/post/{id}/schedule"),
                json!({"publish_at": in_future(3600)}),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        ids.push(id);
    }
    let as_of = Utc::now() + Duration::hours(2);
    let (e1, e2, e3, e4) = (
        n1.enforcer.clone(),
        n2.enforcer.clone(),
        n1.enforcer.clone(),
        n2.enforcer.clone(),
    );
    // meanwhile somebody publishes the first ten by hand
    let manual = {
        let a1 = a1.clone();
        let ids = ids[..10].to_vec();
        tokio::spawn(async move {
            for id in ids {
                a1.post(&format!("/items/post/{id}/publish"), json!({}))
                    .await;
            }
        })
    };
    let runs = tokio::join!(
        tokio::spawn(async move { e1.run_scheduled(as_of, 7).await.unwrap() }),
        tokio::spawn(async move { e2.run_scheduled(as_of, 7).await.unwrap() }),
        tokio::spawn(async move { e3.run_scheduled(as_of, 5).await.unwrap() }),
        tokio::spawn(async move { e4.run_scheduled(as_of, 5).await.unwrap() }),
    );
    manual.await.unwrap();
    let by_scheduler: u64 = [runs.0, runs.1, runs.2, runs.3]
        .into_iter()
        .map(|r| r.unwrap().published)
        .sum();
    let pool = db.pool(2).await;
    // every pending version went live exactly once: by hand or by a node
    let publishes: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ochna_activity WHERE action = 'item.publish'")
            .fetch_one(&pool)
            .await
            .unwrap();
    // N first publishes + N publishes of the pending versions
    assert_eq!(publishes, 2 * N as i64);
    let by_hand: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ochna_activity WHERE action = 'item.publish' AND actor_kind = 'user' AND (summary ->> 'from_draft') = 'true'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(by_scheduler as i64 + by_hand, N as i64);
    let stale: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM c_post WHERE title LIKE 'v1-%' OR publish_at IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stale, 0);
    let drafts: i64 = sqlx::query_scalar("SELECT count(*) FROM ochna_item_drafts")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(drafts, 0);
    // revisions are consistent: 4 per item (create, publish, draft, schedule) + 1 publish of the draft
    let max_version: i64 = sqlx::query_scalar(
        "SELECT max(version)::bigint FROM ochna_revisions WHERE collection = 'post'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(max_version, 5);
    drop((n1, n2));
    db.cleanup().await;
}

// ------------------------------------------------- schema changes

#[tokio::test(flavor = "multi_thread")]
async fn schema_changes_keep_pending_versions_consistent() {
    let v = V::new().await;
    let id = v.published("v1").await;
    let uri = format!("/items/post/{id}");
    v.writer
        .patch(&uri, json!({"title": "v2", "body": "long draft"}))
        .await;

    // dropping a field drops it from the draft
    let (s, b) = v
        .env
        .admin
        .delete("/schema/collections/post/fields/body?confirm=true")
        .await;
    assert!(s.is_success(), "{s} {b}");
    let (_, b) = v.editor.get(&format!("{uri}/draft")).await;
    assert_eq!(b["data"]["changed_fields"], json!(["title"]));
    assert_eq!(v.title(&v.writer, &id, "draft").await, "v2");

    // renaming a field renames it in the draft
    let (s, b) = v
        .env
        .admin
        .patch(
            "/schema/collections/post/fields/title",
            json!({"name": "headline", "confirm": true}),
        )
        .await;
    assert!(s.is_success(), "{s} {b}");
    let (_, b) = v.editor.get(&format!("{uri}?version=draft")).await;
    assert_eq!(b["data"]["headline"], "v2", "{b}");
    let (_, b) = v.env.anon.get(&uri).await;
    assert_eq!(b["data"]["headline"], "v1");
    let (s, b) = v.editor.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["headline"], "v2");

    // a field added later is simply not in an older draft
    v.writer.patch(&uri, json!({"headline": "v3"})).await;
    let (s, b) = v
        .env
        .admin
        .post(
            "/schema/collections/post/fields",
            json!({"name": "views", "type": "integer", "default": 0}),
        )
        .await;
    assert!(s.is_success(), "{s} {b}");
    let (s, b) = v.editor.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        (b["data"]["headline"].as_str(), b["data"]["views"].as_i64()),
        (Some("v3"), Some(0))
    );
    v.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_draft_that_no_longer_fits_the_schema_is_refused_at_publish_and_can_be_fixed() {
    let v = V::new().await;
    let id = v.published("v1").await;
    let uri = format!("/items/post/{id}");
    let long = "x".repeat(400);
    v.writer.patch(&uri, json!({"body": long})).await;
    // body: text -> string (at most 255 characters); the published row fits
    let (s, b) = v
        .env
        .admin
        .patch(
            "/schema/collections/post/fields/body",
            json!({"type": "string", "confirm": true}),
        )
        .await;
    assert!(s.is_success(), "{s} {b}");
    let (s, b) = v.editor.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "draft_invalid"),
        "{b}"
    );
    // nothing changed: the draft is still there and the item is unpublished-safe
    assert_eq!(v.title(&v.env.anon, &id, "").await, "v1");
    assert_eq!(v.draft_rows().await, 1);
    // saving a corrected value fixes it
    let (s, b) = v.writer.patch(&uri, json!({"body": "short"})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = v.editor.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["body"], "short");
    v.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_the_workflow_off_or_dropping_the_collection_removes_the_drafts() {
    let v = V::new().await;
    let id = v.published("v1").await;
    v.writer
        .patch(&format!("/items/post/{id}"), json!({"title": "v2"}))
        .await;
    assert_eq!(v.draft_rows().await, 1);
    let (s, b) = v
        .env
        .admin
        .patch(
            "/schema/collections/post",
            json!({"workflow": "none", "confirm": true}),
        )
        .await;
    assert!(s.is_success(), "{s} {b}");
    assert_eq!(v.draft_rows().await, 0);
    // without a workflow an update changes the item at once again
    let (s, b) = v
        .writer
        .patch(&format!("/items/post/{id}"), json!({"title": "v3"}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(v.title(&v.env.anon, &id, "").await, "v3");

    let v2 = V::new().await;
    let id = v2.published("v1").await;
    v2.writer
        .patch(&format!("/items/post/{id}"), json!({"title": "v2"}))
        .await;
    assert_eq!(v2.draft_rows().await, 1);
    let (s, b) = v2
        .env
        .admin
        .send(
            axum::http::Method::DELETE,
            "/schema/collections/post?confirm=true",
            None,
        )
        .await;
    assert!(s.is_success(), "{s} {b:?}");
    assert_eq!(v2.draft_rows().await, 0);
    v.env.cleanup().await;
    v2.env.cleanup().await;
}

// ------------------------------------------------- change sets

#[tokio::test(flavor = "multi_thread")]
async fn change_sets_save_and_publish_draft_versions() {
    let v = V::new().await;
    let id = v.published("v1").await;
    // propose (a person's set waits for approval), approve, return the set
    let run = |ops: Value| {
        let admin = v.env.admin.clone();
        async move {
            let (s, b) = admin
                .post(
                    "/change-sets",
                    json!({"title": "t", "reason": "r", "ops": ops}),
                )
                .await;
            assert_eq!(s, StatusCode::CREATED, "{b}");
            let plan = b["data"]["plan"].clone();
            let set = b["data"]["change_set"]["id"].as_str().unwrap().to_string();
            let (s, b) = admin
                .post(&format!("/change-sets/{set}/approve"), json!({}))
                .await;
            assert_eq!(s, StatusCode::OK, "{b}");
            assert_eq!(b["data"]["status"], "applied", "{b}");
            (set, plan)
        }
    };
    // an update operation on a published item is a draft version, too
    let (set, _) = run(
        json!([{"kind": "item_update", "collection": "post", "key": id, "data": {"title": "v2"}}]),
    )
    .await;
    assert_eq!(v.title(&v.env.anon, &id, "").await, "v1");
    assert_eq!(v.title(&v.writer, &id, "draft").await, "v2");
    // the draft save is logged with the change set
    let (_, b) = v
        .env
        .admin
        .get(&format!("/activity?change_set={set}"))
        .await;
    assert!(
        b["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["action"] == "item.draft"),
        "{b}"
    );
    // a publish operation applies it; the plan warns that it is irreversible
    let (_, plan) = run(json!([{"kind": "publish", "collection": "post", "key": id}])).await;
    assert_eq!(v.title(&v.env.anon, &id, "").await, "v2");
    assert!(
        plan["ops"][0]["warnings"][0]
            .as_str()
            .unwrap()
            .contains("pending draft version"),
        "{plan}"
    );
    v.env.cleanup().await;
}

// ------------------------------------------------- GraphQL

async fn gql(c: &Client, query: &str, vars: Value) -> Value {
    let (s, b) = c
        .post("/graphql", json!({"query": query, "variables": vars}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    b
}

#[tokio::test(flavor = "multi_thread")]
async fn graphql_reads_saves_publishes_and_discards_drafts() {
    let v = V::new().await;
    let id = v.published("v1").await;
    // save
    let b = gql(
        &v.writer,
        "mutation($id: UUID!) { update_post(id: $id, data: {title: \"v2\"}, expected_draft_version: 0) { title } }",
        json!({"id": id}),
    )
    .await;
    assert_eq!(b["data"]["update_post"]["title"], "v2", "{b}");
    let b = gql(
        &v.writer,
        "mutation($id: UUID!) { update_post(id: $id, data: {title: \"v3\"}, expected_draft_version: 0) { title } }",
        json!({"id": id}),
    )
    .await;
    assert_eq!(
        b["errors"][0]["extensions"]["code"], "version_conflict",
        "{b}"
    );
    // read
    let q =
        "query($id: UUID!) { post(id: $id) { title } d: post(id: $id, version: DRAFT) { title } }";
    let b = gql(&v.writer, q, json!({"id": id})).await;
    assert_eq!(
        (
            b["data"]["post"]["title"].as_str(),
            b["data"]["d"]["title"].as_str()
        ),
        (Some("v1"), Some("v2")),
        "{b}"
    );
    let b = gql(&v.viewer, q, json!({"id": id})).await;
    assert_eq!(b["errors"][0]["extensions"]["code"], "forbidden", "{b}");
    let b = gql(
        &v.writer,
        "{ post_list(version: DRAFT) { items { title } } }",
        json!({}),
    )
    .await;
    assert_eq!(b["data"]["post_list"]["items"][0]["title"], "v2");
    // describe
    let b = gql(
        &v.editor,
        "query($id: UUID!) { post_draft(id: $id) { version changed_fields updated_by } }",
        json!({"id": id}),
    )
    .await;
    let token = b["data"]["post_draft"]["version"].as_i64().unwrap();
    assert_eq!(
        b["data"]["post_draft"]["changed_fields"],
        json!(["title"]),
        "{b}"
    );
    // publish with the reviewed version
    let b = gql(
        &v.editor,
        "mutation($id: UUID!, $v: BigInt) { publish_post(id: $id, expected_draft_version: $v) { title status } }",
        json!({"id": id, "v": token + 1}),
    )
    .await;
    assert_eq!(
        b["errors"][0]["extensions"]["code"], "version_conflict",
        "{b}"
    );
    let b = gql(
        &v.editor,
        "mutation($id: UUID!, $v: BigInt) { publish_post(id: $id, expected_draft_version: $v) { title status } }",
        json!({"id": id, "v": token}),
    )
    .await;
    assert_eq!(b["data"]["publish_post"]["title"], "v2", "{b}");
    // discard
    v.writer
        .patch(&format!("/items/post/{id}"), json!({"title": "v4"}))
        .await;
    let b = gql(
        &v.writer,
        "mutation($id: UUID!) { discard_draft_post(id: $id) { title } }",
        json!({"id": id}),
    )
    .await;
    assert_eq!(b["data"]["discard_draft_post"]["title"], "v2", "{b}");
    v.env.cleanup().await;
}

// ------------------------------------------------- SOAP

#[tokio::test(flavor = "multi_thread")]
async fn soap_reads_saves_publishes_and_discards_drafts() {
    use ochna_query::{ItemVersion, WorkflowOp};
    use ochna_soap::{
        Call, ListArgs, Reply, SoapVersion,
        parity::{self, HttpReply, HttpRequest, Transport},
    };
    struct Wire(Client);
    impl Transport for Wire {
        async fn send(&self, req: HttpRequest) -> HttpReply {
            let headers: Vec<(&str, &str)> = req
                .headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let r = self
                .0
                .request(
                    axum::http::Method::from_bytes(req.method.as_bytes()).unwrap(),
                    &req.path,
                    &headers,
                    axum::body::Body::from(req.body),
                )
                .await;
            HttpReply {
                status: r.status.as_u16(),
                body: r.body,
            }
        }
    }
    let v = V::new().await;
    let id = v.published("v1").await;
    let uuid = id.parse::<uuid::Uuid>().unwrap();
    let snap = v.env.node.service.snapshot();
    let send = |c: &Client, call: Call| {
        let c = c.clone();
        let snap = snap.clone();
        async move {
            let req = parity::soap_request(&snap, &call, SoapVersion::V12);
            let r = Wire(c).send(req).await;
            ochna_soap::client::parse_response(&snap, call.collection(), &r.body)
        }
    };
    let update = |title: &str, expected: Option<i64>| Call::Update {
        collection: "post".into(),
        id: uuid,
        patch: json!({"title": title}).as_object().cloned().unwrap(),
        expected_draft_version: expected,
    };
    let Ok(Reply::Rows { rows, .. }) = send(&v.writer, update("v2", Some(0))).await else {
        panic!("save failed")
    };
    assert_eq!(rows[0]["title"], "v2");
    let err = send(&v.writer, update("v3", Some(0))).await.unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (409, "version_conflict"));
    let get = |version| Call::Get {
        collection: "post".into(),
        id: uuid,
        fields: Some(vec!["title".into()]),
        version,
    };
    let Ok(Reply::Rows { rows, .. }) = send(&v.writer, get(ItemVersion::Draft)).await else {
        panic!()
    };
    assert_eq!(rows[0]["title"], "v2");
    let Ok(Reply::Rows { rows, .. }) = send(&v.env.anon, get(ItemVersion::Published)).await else {
        panic!()
    };
    assert_eq!(rows[0]["title"], "v1");
    let err = send(&v.viewer, get(ItemVersion::Draft)).await.unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (403, "forbidden"));
    let Ok(Reply::Rows { rows, .. }) = send(
        &v.editor,
        Call::List {
            collection: "post".into(),
            args: ListArgs {
                version: ItemVersion::Draft,
                ..Default::default()
            },
        },
    )
    .await
    else {
        panic!()
    };
    assert_eq!(rows[0]["title"], "v2");
    let Ok(Reply::Draft(info)) = send(
        &v.publisher,
        Call::Draft {
            collection: "post".into(),
            id: uuid,
        },
    )
    .await
    else {
        panic!()
    };
    let token = info["version"].as_i64().unwrap();
    assert_eq!(info["changed_fields"], json!(["title"]));
    let publish = |expected| Call::Workflow {
        collection: "post".into(),
        id: uuid,
        op: WorkflowOp::Publish {
            expected_draft_version: expected,
        },
    };
    let err = send(&v.publisher, publish(Some(token + 1)))
        .await
        .unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (409, "version_conflict"));
    let Ok(Reply::Rows { rows, .. }) = send(&v.publisher, publish(Some(token))).await else {
        panic!()
    };
    assert_eq!(rows[0]["title"], "v2");
    assert_eq!(v.title(&v.env.anon, &id, "").await, "v2");
    // discard
    v.writer
        .patch(&format!("/items/post/{id}"), json!({"title": "v4"}))
        .await;
    let Ok(Reply::Rows { rows, .. }) = send(
        &v.writer,
        Call::Discard {
            collection: "post".into(),
            id: uuid,
            expected_draft_version: None,
        },
    )
    .await
    else {
        panic!()
    };
    assert_eq!(rows[0]["title"], "v2");
    // the WSDL names the new operations
    let (_, wsdl) = {
        let r = v
            .env
            .admin
            .request(
                axum::http::Method::GET,
                "/soap?wsdl",
                &[("host", "cms.test:8080")],
                axum::body::Body::empty(),
            )
            .await;
        (r.status, String::from_utf8(r.body).unwrap())
    };
    for op in [
        "draft_post",
        "discard_post",
        "expectedDraftVersion",
        "ItemVersion",
    ] {
        assert!(wsdl.contains(op), "WSDL lacks {op}");
    }
    v.env.cleanup().await;
}

// ------------------------------------------------- flex collections

#[tokio::test(flavor = "multi_thread")]
async fn flex_collections_keep_the_single_version_behaviour() {
    let env = Env::with_flex().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "fpost", "mode": "flex", "workflow": "draft_publish",
                   "fields": [{"name": "title", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    env.permissions("public", json!([{"collection": "fpost", "action": "read"}]))
        .await;
    let (_, b) = env.admin.post("/items/fpost", json!({"title": "v1"})).await;
    let id = b["data"]["id"].as_str().unwrap().to_string();
    let (s, b) = env
        .admin
        .post(&format!("/items/fpost/{id}/publish"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    // an edit of a published flex item still changes it at once (documented)
    let (s, b) = env
        .admin
        .patch(&format!("/items/fpost/{id}"), json!({"title": "v2"}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b.get("meta").is_none());
    let (_, b) = env.anon.get(&format!("/items/fpost/{id}")).await;
    assert_eq!(b["data"]["title"], "v2");
    // and asking for a draft is refused clearly
    let (s, b) = env
        .admin
        .get(&format!("/items/fpost/{id}?version=draft"))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::NOT_IMPLEMENTED, "not_supported"),
        "{b}"
    );
    let (s, b) = env
        .admin
        .patch(
            &format!("/items/fpost/{id}?expected_draft_version=0"),
            json!({"title": "v3"}),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    env.cleanup().await;
}
