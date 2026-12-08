//! The content workflow (ADR-013) over HTTP against a real PostgreSQL:
//! opting in, default visibility, the `publish` permission, publish /
//! unpublish / schedule, revisions and the activity log, the scheduler (also
//! two nodes racing for the same items), agents and change sets.

mod common;

use axum::http::StatusCode;
use chrono::{Duration, SecondsFormat, Utc};
use common::*;
use serde_json::{Value, json};

fn code(b: &Value) -> &str {
    b["error"]["code"].as_str().unwrap_or("<no error code>")
}

fn titles(body: &Value) -> Vec<String> {
    let mut t: Vec<String> = body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("no data array in {body}"))
        .iter()
        .map(|r| r["title"].as_str().unwrap_or("<hidden>").to_string())
        .collect();
    t.sort();
    t
}

fn in_future(secs: i64) -> String {
    (Utc::now() + Duration::seconds(secs)).to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// A collection `post` with a workflow, plus roles: `viewer` (read),
/// `writer` (read, create, update), `editor` (writer + publish).
struct Wf {
    env: Env,
    viewer: Client,
    writer: Client,
    editor: Client,
}

impl Wf {
    async fn new() -> Wf {
        let env = Env::new().await;
        let (s, b) = env
            .admin
            .post(
                "/schema/collections",
                json!({"name": "post", "workflow": "draft_publish",
                       "fields": [{"name": "title", "type": "string", "nullable": false}]}),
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
        let (_, viewer) = env.user("viewer", Some(&viewer_role)).await;
        let (_, writer) = env.user("writer", Some(&writer_role)).await;
        let (_, editor) = env.user("editor", Some(&editor_role)).await;
        Wf {
            env,
            viewer,
            writer,
            editor,
        }
    }

    async fn create(&self, title: &str) -> String {
        let (s, b) = self
            .env
            .admin
            .post("/items/post", json!({"title": title}))
            .await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        b["data"]["id"].as_str().unwrap().to_string()
    }

    async fn status(&self, id: &str) -> String {
        let (s, b) = self.env.admin.get(&format!("/items/post/{id}")).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        b["data"]["status"].as_str().unwrap().to_string()
    }

    async fn revisions(&self, id: &str) -> Vec<Value> {
        let (s, b) = self
            .env
            .admin
            .get(&format!("/items/post/{id}/revisions"))
            .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        b["data"].as_array().unwrap().clone()
    }
}

// ------------------------------------------------------------------ opt in

#[tokio::test(flavor = "multi_thread")]
async fn a_collection_opts_in_and_gets_managed_fields() {
    let env = Env::new().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "post", "workflow": "draft_publish",
                   "fields": [{"name": "title", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["collection"]["workflow"], "draft_publish");
    let names: Vec<&str> = b["collection"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "title",
            "status",
            "published_at",
            "publish_at",
            "unpublish_at"
        ]
    );
    // a collection without workflow stays as it was
    env.collection("plain", json!([{"name": "title", "type": "string"}]))
        .await;
    let (_, schema) = env.admin.get("/schema").await;
    let plain = schema["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "plain")
        .unwrap();
    assert!(plain.get("workflow").is_none(), "{plain}");
    let pool = env.db.pool(2).await;
    let cols = columns(&pool, "c_post").await;
    assert_eq!(cols["status"].0, "character varying");
    assert!(!cols["status"].1, "status is NOT NULL");
    assert!(
        cols["status"].2.as_deref().unwrap().contains("draft"),
        "{:?}",
        cols["status"]
    );
    assert!(index_exists(&pool, "c_post_status_key").await);

    // new items are drafts; the managed fields cannot be written
    let (s, b) = env.admin.post("/items/post", json!({"title": "a"})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["status"], "draft");
    let id = b["data"]["id"].as_str().unwrap();
    for (field, value) in [
        ("status", json!("published")),
        ("published_at", json!("2020-01-01T00:00:00Z")),
        ("publish_at", json!(null)),
        ("unpublish_at", json!(null)),
    ] {
        let (s, b) = env
            .admin
            .post("/items/post", json!({"title": "x", field: value.clone()}))
            .await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::BAD_REQUEST, "invalid_value"),
            "{field}"
        );
        assert_eq!(b["error"]["details"]["field"], field);
        let (s, b) = env
            .admin
            .patch(&format!("/items/post/{id}"), json!({ field: value }))
            .await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::BAD_REQUEST, "invalid_value"),
            "{field}"
        );
    }
    // ... and cannot be altered or dropped one by one
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/post/fields/status",
            json!({"nullable": true}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    let (s, _) = env
        .admin
        .delete("/schema/collections/post/fields/status")
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn enabling_on_an_existing_collection_keeps_its_items_published() {
    let env = Env::new().await;
    env.collection("page", json!([{"name": "title", "type": "string"}]))
        .await;
    env.permissions("public", json!([{"collection": "page", "action": "read"}]))
        .await;
    for t in ["a", "b"] {
        let (s, _) = env.admin.post("/items/page", json!({"title": t})).await;
        assert_eq!(s, StatusCode::CREATED);
    }
    // building the index on an existing table is a `rewrite` step: confirm
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/page",
            json!({"workflow": "draft_publish"}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_eq!(b["error"]["code"], "confirmation_required");
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/page?confirm=true",
            json!({"workflow": "draft_publish"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    // existing items are published (and visible to the public) ...
    let (_, pubb) = env.anon.get("/items/page").await;
    assert_eq!(titles(&pubb), ["a", "b"]);
    let (_, all) = env.admin.get("/items/page").await;
    assert!(
        all["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "published" && r["published_at"].is_null())
    );
    // ... new ones are drafts
    let (_, c) = env.admin.post("/items/page", json!({"title": "c"})).await;
    assert_eq!(c["data"]["status"], "draft");
    let (_, pubb) = env.anon.get("/items/page").await;
    assert_eq!(titles(&pubb), ["a", "b"]);

    // a field with a managed name blocks enabling
    env.collection("order", json!([{"name": "status", "type": "string"}]))
        .await;
    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/order?confirm=true",
            json!({"workflow": "draft_publish"}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");

    // turning it off drops the fields: destructive, needs confirm
    let (s, b) = env
        .admin
        .patch("/schema/collections/page", json!({"workflow": "none"}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::CONFLICT, "confirmation_required")
    );
    let (s, _) = env
        .admin
        .patch(
            "/schema/collections/page?confirm=true",
            json!({"workflow": "none"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let (_, all) = env.anon.get("/items/page").await;
    assert_eq!(titles(&all), ["a", "b", "c"], "no workflow: all visible");
    assert!(all["data"][0].get("status").is_none());
    env.cleanup().await;
}

// ------------------------------------------------------------- visibility

#[tokio::test(flavor = "multi_thread")]
async fn drafts_are_visible_to_editors_only() {
    let w = Wf::new().await;
    let draft = w.create("draft").await;
    let live = w.create("live").await;
    let (s, _) = w
        .editor
        .post(&format!("/items/post/{live}/publish"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK);

    // anonymous (Public role) and a read-only role see published items only
    for (who, c) in [("anonymous", &w.env.anon), ("viewer", &w.viewer)] {
        let (s, b) = c.get("/items/post?meta=total_count").await;
        assert_eq!(s, StatusCode::OK, "{who}: {b}");
        assert_eq!(titles(&b), ["live"], "{who}");
        assert_eq!(
            b["meta"]["total_count"], 1,
            "{who}: the count follows visibility"
        );
        let (s, b) = c.get(&format!("/items/post/{draft}")).await;
        assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"), "{who}");
        // asking for drafts explicitly does not reveal them
        let (_, b) = c
            .get(&list_uri(
                "post",
                &json!({"status": "draft"}),
                "meta=total_count",
            ))
            .await;
        assert_eq!(titles(&b), Vec::<String>::new(), "{who}");
        assert_eq!(b["meta"]["total_count"], 0);
        let (_, b) = c
            .get(&list_uri(
                "post",
                &json!({"status": {"_in": ["draft", "published"]}}),
                "",
            ))
            .await;
        assert_eq!(titles(&b), ["live"], "{who}");
    }
    // those who may create or update (and the administrator) see everything
    for (who, c) in [
        ("writer", &w.writer),
        ("editor", &w.editor),
        ("admin", &w.env.admin),
    ] {
        let (_, b) = c.get("/items/post?meta=total_count").await;
        assert_eq!(titles(&b), ["draft", "live"], "{who}");
        assert_eq!(b["meta"]["total_count"], 2, "{who}");
        let (s, _) = c.get(&format!("/items/post/{draft}")).await;
        assert_eq!(s, StatusCode::OK, "{who}");
    }
    // an explicit status filter narrows what the caller may see; sorting by it works
    let (_, b) = w
        .writer
        .get(&list_uri(
            "post",
            &json!({"status": "draft"}),
            "sort=-title",
        ))
        .await;
    assert_eq!(titles(&b), ["draft"]);
    let (_, b) = w.writer.get("/items/post?sort=status,title").await;
    let order: Vec<&str> = b["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["status"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["draft", "published"]);
    w.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_limited_editor_sees_only_their_own_drafts() {
    let env = Env::new().await;
    env.collection(
        "note",
        json!([{"name": "title", "type": "string"}, {"name": "owner", "type": "uuid"}]),
    )
    .await;
    let (s, _) = env
        .admin
        .patch(
            "/schema/collections/note?confirm=true",
            json!({"workflow": "draft_publish"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let role = env.role("author").await;
    env.permissions(
        &role,
        json!([
            {"collection": "note", "action": "read"},
            {"collection": "note", "action": "create", "presets": {"owner": "$CURRENT_USER"}},
            {"collection": "note", "action": "update", "filter": {"owner": "$CURRENT_USER"}},
        ]),
    )
    .await;
    let (_, ann) = env.user("ann", Some(&role)).await;
    let (_, bob) = env.user("bob", Some(&role)).await;
    for (c, t) in [(&ann, "ann's"), (&bob, "bob's")] {
        let (s, b) = c.post("/items/note", json!({"title": t})).await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
    }
    // `create` has no row filter in this role, so it grants no draft view of
    // others' items only through update's filter... create is unrestricted
    // here, so both authors see every draft.
    let (_, b) = ann.get("/items/note").await;
    assert_eq!(titles(&b), ["ann's", "bob's"]);
    // dropping the create permission leaves only the own-rows update filter
    env.permissions(
        &role,
        json!([
            {"collection": "note", "action": "read"},
            {"collection": "note", "action": "update", "filter": {"owner": "$CURRENT_USER"}},
        ]),
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let (_, b) = ann.get("/items/note").await;
    assert_eq!(titles(&b), ["ann's"]);
    let (_, b) = bob.get("/items/note").await;
    assert_eq!(titles(&b), ["bob's"]);
    env.cleanup().await;
}

// ------------------------------------------------- publish and permission

#[tokio::test(flavor = "multi_thread")]
async fn publishing_needs_the_publish_permission() {
    let w = Wf::new().await;
    let id = w.create("hello").await;
    let uri = format!("/items/post/{id}");

    // update permission is not enough; neither is anonymous or read-only
    let (s, b) = w.writer.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    let (s, b) = w.viewer.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    let (s, b) = w.env.anon.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "unauthenticated"));
    for c in [&w.writer, &w.viewer] {
        let (s, _) = c
            .put(
                &format!("{uri}/schedule"),
                json!({"publish_at": in_future(3600)}),
            )
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = c.post("/items/post/publish", json!({"keys": [id]})).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }
    assert_eq!(w.status(&id).await, "draft");

    // the editor publishes
    let (s, b) = w.editor.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "published");
    assert!(b["data"]["published_at"].is_string());
    assert_eq!(w.status(&id).await, "published");
    let (_, b) = w.env.anon.get("/items/post").await;
    assert_eq!(titles(&b), ["hello"]);
    // publishing again is a no-op that returns the item
    let (s, b) = w.editor.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "published");
    // a writer may still edit the live item (update is its own right)
    let (s, _) = w.writer.patch(&uri, json!({"title": "hello world"})).await;
    assert_eq!(s, StatusCode::OK);

    // unpublish needs the same permission and goes back to draft
    let (s, _) = w.writer.post(&format!("{uri}/unpublish"), json!({})).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, b) = w.editor.post(&format!("{uri}/unpublish"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "draft");
    let (_, b) = w.env.anon.get("/items/post").await;
    assert_eq!(titles(&b), Vec::<String>::new());
    // ... or to archived
    w.editor.post(&format!("{uri}/publish"), json!({})).await;
    let (s, b) = w
        .editor
        .post(&format!("{uri}/unpublish?to=archived"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "archived");
    let (s, b) = w
        .editor
        .post(&format!("{uri}/unpublish?to=nope"), json!({}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "invalid_value"));
    // unknown item
    let (s, b) = w
        .editor
        .post(
            "/items/post/00000000-0000-4000-8000-000000000000/publish",
            json!({}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    // a collection without workflow
    w.env
        .collection("plain", json!([{"name": "t", "type": "string"}]))
        .await;
    let (s, b) = w
        .env
        .admin
        .post(
            "/items/plain/00000000-0000-4000-8000-000000000000/publish",
            json!({}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "workflow_not_enabled")
    );
    w.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_publish_permission_filter_limits_what_can_be_published() {
    let w = Wf::new().await;
    let a = w.create("a").await;
    let b = w.create("b").await;
    let role = w.env.role("limited").await;
    w.env
        .permissions(
            &role,
            json!([
                {"collection": "post", "action": "read"},
                {"collection": "post", "action": "publish", "filter": {"title": "a"}},
            ]),
        )
        .await;
    let (_, c) = w.env.user("limited", Some(&role)).await;
    // sees (publish filter) only item a among the drafts
    let (_, l) = c.get("/items/post").await;
    assert_eq!(titles(&l), ["a"]);
    let (s, _) = c.post(&format!("/items/post/{b}/publish"), json!({})).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "outside the permission's rows");
    let (s, _) = c.post(&format!("/items/post/{a}/publish"), json!({})).await;
    assert_eq!(s, StatusCode::OK);
    // bulk: only matching rows change
    let (s, r) = c
        .post(
            "/items/post/unpublish",
            json!({"filter": {"title": {"_neq": "zzz"}}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["data"].as_array().unwrap().len(), 1);
    assert_eq!(w.status(&b).await, "draft");
    w.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bulk_publish_by_keys_and_filter() {
    let w = Wf::new().await;
    let ids = [
        w.create("a").await,
        w.create("b").await,
        w.create("c").await,
    ];
    let (s, r) = w
        .editor
        .post("/items/post/publish", json!({"keys": [ids[0], ids[1]]}))
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["data"].as_array().unwrap().len(), 2);
    // repeating changes nothing and returns nothing
    let (_, r) = w
        .editor
        .post("/items/post/publish", json!({"keys": [ids[0], ids[1]]}))
        .await;
    assert_eq!(r["data"].as_array().unwrap().len(), 0);
    let (_, r) = w
        .editor
        .post(
            "/items/post/publish",
            json!({"filter": {"status": "draft"}}),
        )
        .await;
    assert_eq!(r["data"].as_array().unwrap().len(), 1);
    let (_, r) = w
        .editor
        .post("/items/post/publish", json!({"keys": []}))
        .await;
    assert_eq!(r["data"], json!([]));
    let (s, _) = w
        .writer
        .post("/items/post/publish", json!({"keys": []}))
        .await;
    assert_eq!(
        s,
        StatusCode::FORBIDDEN,
        "an empty list still needs the permission"
    );
    let (s, _) = w.editor.post("/items/post/publish", json!({})).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (_, l) = w.env.anon.get("/items/post").await;
    assert_eq!(titles(&l), ["a", "b", "c"]);
    w.env.cleanup().await;
}

// --------------------------------------------- revisions and activity log

#[tokio::test(flavor = "multi_thread")]
async fn publishing_is_in_the_revisions_and_the_activity_log() {
    let w = Wf::new().await;
    let id = w.create("hello").await;
    w.editor
        .post(&format!("/items/post/{id}/publish"), json!({}))
        .await;
    w.editor
        .post(&format!("/items/post/{id}/unpublish"), json!({}))
        .await;

    let revs = w.revisions(&id).await;
    assert_eq!(revs.len(), 3, "create, publish, unpublish: {revs:?}");
    // newest first or oldest first: compare by version
    let mut by_version: Vec<&Value> = revs.iter().collect();
    by_version.sort_by_key(|r| r["version"].as_i64().unwrap());
    assert_eq!(by_version[0]["data"]["status"], "draft");
    assert_eq!(by_version[1]["data"]["status"], "published");
    assert_eq!(by_version[1]["delta"]["status"], "published");
    assert!(by_version[1]["delta"]["published_at"].is_string());
    assert_eq!(by_version[2]["data"]["status"], "draft");

    let (_, b) = w
        .env
        .admin
        .get(&format!("/activity?collection=post&item={id}"))
        .await;
    let entries = b["data"].as_array().unwrap();
    let mut actions: Vec<(&str, &str)> = entries
        .iter()
        .map(|e| {
            (
                e["action"].as_str().unwrap(),
                e["actor"]["kind"].as_str().unwrap(),
            )
        })
        .collect();
    actions.sort();
    assert_eq!(
        actions,
        [
            ("item.create", "user"),
            ("item.publish", "user"),
            ("item.unpublish", "user")
        ]
    );
    let publish = entries
        .iter()
        .find(|e| e["action"] == "item.publish")
        .unwrap();
    assert_eq!(publish["summary"]["status"], "published");
    // who published: the editor, not the admin who created it
    let create = entries
        .iter()
        .find(|e| e["action"] == "item.create")
        .unwrap();
    assert_ne!(publish["actor"]["id"], create["actor"]["id"]);
    // the filter `item.*` finds the workflow steps too
    let (_, b) = w.env.admin.get("/activity?action=item.publish").await;
    assert_eq!(b["data"].as_array().unwrap().len(), 1);
    w.env.cleanup().await;
}

// -------------------------------------------------------------- schedule

#[tokio::test(flavor = "multi_thread")]
async fn scheduled_publish_and_unpublish_run_on_the_clock() {
    let w = Wf::new().await;
    let id = w.create("later").await;
    let uri = format!("/items/post/{id}/schedule");
    let t_pub = Utc::now() + Duration::hours(1);
    let t_unpub = Utc::now() + Duration::hours(3);
    let (s, b) = w
        .editor
        .put(
            &uri,
            json!({"publish_at": t_pub.to_rfc3339_opts(SecondsFormat::Secs, true),
                   "unpublish_at": t_unpub.to_rfc3339_opts(SecondsFormat::Secs, true)}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "draft");
    assert!(b["data"]["publish_at"].is_string() && b["data"]["unpublish_at"].is_string());

    // nothing is due yet
    let enf = &w.env.node.enforcer;
    let run = enf.run_scheduled(Utc::now(), 100).await.unwrap();
    assert_eq!(run.total(), 0);
    assert_eq!(w.status(&id).await, "draft");

    // two hours later it is published, the schedule is consumed
    let run = enf
        .run_scheduled(Utc::now() + Duration::hours(2), 100)
        .await
        .unwrap();
    assert_eq!((run.published, run.unpublished), (1, 0));
    assert_eq!(w.status(&id).await, "published");
    let (_, b) = w.env.admin.get(&format!("/items/post/{id}")).await;
    assert!(b["data"]["publish_at"].is_null());
    assert!(b["data"]["unpublish_at"].is_string());
    let (_, l) = w.env.anon.get("/items/post").await;
    assert_eq!(titles(&l), ["later"]);
    // running again does nothing
    let run = enf
        .run_scheduled(Utc::now() + Duration::hours(2), 100)
        .await
        .unwrap();
    assert_eq!(run.total(), 0);

    // four hours later it is unpublished again
    let run = enf
        .run_scheduled(Utc::now() + Duration::hours(4), 100)
        .await
        .unwrap();
    assert_eq!((run.published, run.unpublished), (0, 1));
    assert_eq!(w.status(&id).await, "draft");
    let (_, b) = w.env.admin.get(&format!("/items/post/{id}")).await;
    assert!(b["data"]["unpublish_at"].is_null());

    // the log: the system acted, the schedule was set by the editor
    let (_, b) = w
        .env
        .admin
        .get(&format!("/activity?collection=post&item={id}"))
        .await;
    let entries = b["data"].as_array().unwrap();
    let kinds: Vec<(&str, &str)> = {
        let mut k: Vec<_> = entries
            .iter()
            .map(|e| {
                (
                    e["action"].as_str().unwrap(),
                    e["actor"]["kind"].as_str().unwrap(),
                )
            })
            .collect();
        k.sort();
        k
    };
    assert_eq!(
        kinds,
        [
            ("item.create", "user"),
            ("item.publish", "system"),
            ("item.schedule", "user"),
            ("item.unpublish", "system"),
        ]
    );
    // the revision of the scheduled publication shows the status change
    let revs = w.revisions(&id).await;
    assert!(revs.iter().any(|r| r["data"]["status"] == "published"));
    w.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_schedules_are_refused() {
    let w = Wf::new().await;
    let id = w.create("x").await;
    let uri = format!("/items/post/{id}/schedule");
    let (s, b) = w
        .editor
        .put(&uri, json!({"publish_at": "2001-01-01T00:00:00Z"}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_value"),
        "{b}"
    );
    assert_eq!(b["error"]["details"]["field"], "publish_at");
    let (s, b) = w.editor.put(&uri, json!({"publish_at": "tomorrow"})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_value"),
        "{b}"
    );
    let (s, b) = w.editor.put(&uri, json!({})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_operation"),
        "{b}"
    );
    let (s, b) = w
        .editor
        .put(
            &uri,
            json!({"publish_at": in_future(7200), "unpublish_at": in_future(3600)}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_value"),
        "{b}"
    );
    assert_eq!(b["error"]["details"]["field"], "unpublish_at");
    // publish_at on a published item
    w.editor
        .post(&format!("/items/post/{id}/publish"), json!({}))
        .await;
    let (s, b) = w
        .editor
        .put(&uri, json!({"publish_at": in_future(3600)}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::CONFLICT, "invalid_state"),
        "{b}"
    );
    // unpublish_at is fine, and a schedule can be cleared
    let (s, _) = w
        .editor
        .put(&uri, json!({"unpublish_at": in_future(3600)}))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, b) = w.editor.delete(&uri).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b["data"]["unpublish_at"].is_null());
    // nothing of the refused requests was kept (they ran in rolled-back transactions)
    // create, publish, set unpublish_at, clear it
    assert_eq!(w.revisions(&id).await.len(), 4);
    w.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_nodes_race_for_the_same_due_items_and_each_is_published_once() {
    let db = TestDb::create().await;
    let n1 = db.node("n1").await;
    let n2 = db.node("n2").await;
    let admin = Client::admin(&n1).await;
    let (s, b) = admin
        .post(
            "/schema/collections",
            json!({"name": "post", "workflow": "draft_publish",
                   "fields": [{"name": "title", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    // node 2 learns of the collection through the sync loop
    assert!(
        wait_until(std::time::Duration::from_secs(10), || async {
            n2.service.snapshot().collection("post").is_some()
        })
        .await
        .is_some()
    );
    const N: usize = 60;
    let items: Vec<Value> = (0..N).map(|i| json!({"title": format!("t{i}")})).collect();
    let (s, b) = admin.post("/items/post", Value::Array(items)).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let soon = in_future(3600);
    for row in b["data"].as_array().unwrap() {
        let (s, r) = admin
            .put(
                &format!("/items/post/{}/schedule", row["id"].as_str().unwrap()),
                json!({"publish_at": soon}),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{r}");
    }
    // both nodes run the scheduler at the same time, in small batches so
    // that they interleave
    let as_of = Utc::now() + Duration::hours(2);
    let (e1, e2) = (n1.enforcer.clone(), n2.enforcer.clone());
    let (e3, e4) = (n1.enforcer.clone(), n2.enforcer.clone());
    let runs = tokio::join!(
        tokio::spawn(async move { e1.run_scheduled(as_of, 7).await.unwrap() }),
        tokio::spawn(async move { e2.run_scheduled(as_of, 7).await.unwrap() }),
        tokio::spawn(async move { e3.run_scheduled(as_of, 5).await.unwrap() }),
        tokio::spawn(async move { e4.run_scheduled(as_of, 5).await.unwrap() }),
    );
    let published: u64 = [runs.0, runs.1, runs.2, runs.3]
        .into_iter()
        .map(|r| r.unwrap().published)
        .sum();
    assert_eq!(
        published, N as u64,
        "every item is published by exactly one run"
    );

    let pool = db.pool(2).await;
    let n_published: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM c_post WHERE status = 'published' AND publish_at IS NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(n_published, N as i64);
    // one publish activity and one publish revision per item, no duplicates
    let publishes: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ochna_activity WHERE action = 'item.publish'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(publishes, N as i64);
    let max_version: i64 = sqlx::query_scalar(
        "SELECT max(version)::bigint FROM ochna_revisions WHERE collection = 'post'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    // create, schedule, publish
    assert_eq!(max_version, 3);
    let versions: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT (item_key, version)) FROM ochna_revisions WHERE collection = 'post'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(versions, 3 * N as i64);
    drop((n1, n2));
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_background_task_publishes_by_itself() {
    let mut opts = test_options();
    opts.scheduler.interval = Some(std::time::Duration::from_millis(100));
    let env = Env::with_options(opts).await;
    env.admin
        .post(
            "/schema/collections",
            json!({"name": "post", "workflow": "draft_publish",
                   "fields": [{"name": "title", "type": "string"}]}),
        )
        .await;
    let (_, b) = env
        .admin
        .post("/items/post", json!({"title": "soon"}))
        .await;
    let id = b["data"]["id"].as_str().unwrap().to_string();
    let (s, b) = env
        .admin
        .put(
            &format!("/items/post/{id}/schedule"),
            json!({"publish_at": in_future(1)}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let ok = wait_until(std::time::Duration::from_secs(10), || async {
        let (_, b) = env.admin.get(&format!("/items/post/{id}")).await;
        b["data"]["status"] == "published"
    })
    .await;
    assert!(ok.is_some(), "the scheduler task did not publish the item");
    env.cleanup().await;
}

// -------------------------------------------------------------------- flex

#[tokio::test(flavor = "multi_thread")]
async fn flex_collections_publish_and_hide_drafts_but_do_not_schedule() {
    let env = Env::with_flex().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "page", "mode": "flex", "workflow": "draft_publish",
                   "fields": [{"name": "title", "type": "string", "nullable": false}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let role = env.role("editor").await;
    env.permissions(
        &role,
        json!([
            {"collection": "page", "action": "read"},
            {"collection": "page", "action": "create"},
            {"collection": "page", "action": "update"},
            {"collection": "page", "action": "publish"},
        ]),
    )
    .await;
    env.permissions("public", json!([{"collection": "page", "action": "read"}]))
        .await;
    let (_, editor) = env.user("editor", Some(&role)).await;

    let (s, b) = editor.post("/items/page", json!({"title": "one"})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["status"], "draft");
    let id = b["data"]["id"].as_str().unwrap().to_string();
    let (_, b) = env.anon.get("/items/page").await;
    assert_eq!(titles(&b), Vec::<String>::new());
    let (_, b) = editor.get("/items/page").await;
    assert_eq!(titles(&b), ["one"]);

    let (s, b) = editor
        .post(&format!("/items/page/{id}/publish"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "published");
    let (_, b) = env.anon.get("/items/page").await;
    assert_eq!(titles(&b), ["one"]);
    // the status cannot be written directly
    let (s, b) = editor
        .patch(&format!("/items/page/{id}"), json!({"status": "draft"}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "invalid_value"));
    let (s, _) = editor
        .post(&format!("/items/page/{id}/unpublish"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (_, b) = env.anon.get("/items/page").await;
    assert_eq!(titles(&b), Vec::<String>::new());

    // scheduling needs the typed store's row locks
    let (s, b) = editor
        .put(
            &format!("/items/page/{id}/schedule"),
            json!({"publish_at": in_future(3600)}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::NOT_IMPLEMENTED, "not_supported")
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn enabling_the_workflow_on_a_flex_collection_keeps_its_items_visible() {
    let env = Env::with_flex().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "page", "mode": "flex",
                   "fields": [{"name": "title", "type": "string", "nullable": false}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    env.permissions("public", json!([{"collection": "page", "action": "read"}]))
        .await;
    let (s, _) = env.admin.post("/items/page", json!({"title": "old"})).await;
    assert_eq!(s, StatusCode::CREATED);

    let (s, b) = env
        .admin
        .patch(
            "/schema/collections/page",
            json!({"workflow": "draft_publish", "confirm": true}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    // the existing item has no status yet and stays visible
    let (_, b) = env.admin.get("/items/page?fields=title,status").await;
    assert_eq!(b["data"][0]["status"], "published", "{b}");
    let (_, b) = env.anon.get("/items/page").await;
    assert_eq!(titles(&b), ["old"]);
    // a new one is a draft
    let (s, b) = env.admin.post("/items/page", json!({"title": "new"})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["status"], "draft");
    let (_, b) = env.anon.get("/items/page").await;
    assert_eq!(titles(&b), ["old"]);
    env.cleanup().await;
}

// ---------------------------------------------------- agents, change sets

/// An agent owned by the workflow editor, capped by a role that may do what
/// the editor does, at `level`. Returns its client.
async fn agent(w: &Wf, name: &str, level: &str) -> Client {
    let cap = w.env.role(&format!("cap-{name}")).await;
    w.env
        .permissions(
            &cap,
            json!([
                {"collection": "post", "action": "read"},
                {"collection": "post", "action": "create"},
                {"collection": "post", "action": "update"},
                {"collection": "post", "action": "publish"},
            ]),
        )
        .await;
    let (owner_id, _) = {
        let role = w.env.role(&format!("owner-{name}")).await;
        w.env
            .permissions(
                &role,
                json!([
                    {"collection": "post", "action": "read"},
                    {"collection": "post", "action": "create"},
                    {"collection": "post", "action": "update"},
                    {"collection": "post", "action": "publish"},
                ]),
            )
            .await;
        w.env.user(&format!("owner-{name}"), Some(&role)).await
    };
    let (s, b) = w
        .env
        .admin
        .post(
            "/agents",
            json!({"name": name, "owner_user_id": owner_id, "cap_role_id": cap, "autonomy_level": level}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let id = b["data"]["id"].as_str().unwrap().to_string();
    let (s, b) = w
        .env
        .admin
        .post(&format!("/agents/{id}/tokens"), json!({"name": "run"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    Client::bearer(&w.env.node, b["data"]["token"].as_str().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_below_the_publish_level_cannot_publish_directly() {
    let w = Wf::new().await;
    let id = w.create("hello").await;
    let edit = agent(&w, "editbot", "edit").await;
    let publisher = agent(&w, "pubbot", "publish").await;
    let uri = format!("/items/post/{id}");

    // an agent may write drafts at level edit ...
    let (s, b) = edit.post("/items/post", json!({"title": "by bot"})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["status"], "draft");
    // ... but publishing, unpublishing and scheduling need level publish
    let (s, b) = edit.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "autonomy_too_low"));
    let (s, b) = edit.post(&format!("{uri}/unpublish"), json!({})).await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "autonomy_too_low"));
    let (s, b) = edit
        .put(
            &format!("{uri}/schedule"),
            json!({"publish_at": in_future(3600)}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "autonomy_too_low"));
    let (s, b) = edit
        .post("/items/post/publish", json!({"keys": [id]}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "autonomy_too_low"));
    assert_eq!(w.status(&id).await, "draft");

    let (s, b) = publisher.post(&format!("{uri}/publish"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(w.status(&id).await, "published");
    // the log says who: the agent, on behalf of its owner
    let revs = w.revisions(&id).await;
    assert_eq!(revs[0]["actor"]["kind"], "agent", "{revs:?}");
    w.env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_publish_operation_in_a_change_set_applies_and_undoes() {
    let w = Wf::new().await;
    let id = w.create("hello").await;
    let edit = agent(&w, "editbot", "edit").await;
    let publisher = agent(&w, "pubbot", "publish").await;
    let propose = |c: Client, op: Value| async move {
        let (s, b) = c
            .post(
                "/change-sets",
                json!({"title": "t", "reason": "r", "ops": [op]}),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        b["data"].clone()
    };

    // level edit: a publish operation waits for a person
    let d = propose(
        edit,
        json!({"kind": "publish", "collection": "post", "key": id}),
    )
    .await;
    assert_eq!(d["decision"]["outcome"], "needs_approval", "{d}");
    assert_eq!(d["applied"], false);
    assert_eq!(w.status(&id).await, "draft");
    let set = d["change_set"]["id"].as_str().unwrap().to_string();
    let (s, b) = w
        .env
        .admin
        .post(&format!("/change-sets/{set}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(w.status(&id).await, "published");

    // undo: the opposite step
    let (s, b) = w
        .env
        .admin
        .post(&format!("/change-sets/{set}/undo"), json!({}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["change_set"]["status"], "applied");
    assert_eq!(w.status(&id).await, "draft");

    // level publish: applies at once
    let d = propose(
        publisher.clone(),
        json!({"kind": "publish", "collection": "post", "key": id}),
    )
    .await;
    assert_eq!(d["decision"]["outcome"], "auto_apply", "{d}");
    assert_eq!(d["applied"], true);
    assert_eq!(w.status(&id).await, "published");
    // and unpublish, also at once
    let d = propose(
        publisher,
        json!({"kind": "publish", "collection": "post", "key": id, "unpublish": true}),
    )
    .await;
    assert_eq!(d["applied"], true, "{d}");
    assert_eq!(w.status(&id).await, "draft");

    // an item created by a change set is a draft, and a schema operation can
    // turn the workflow on in a change set
    let d = propose(
        w.env.admin.clone(),
        json!({"kind": "schema", "action": "create_collection",
               "name": "faq", "workflow": "draft_publish",
               "fields": [{"name": "q", "type": "string"}]}),
    )
    .await;
    let set = d["change_set"]["id"].as_str().unwrap().to_string();
    let (s, b) = w
        .env
        .admin
        .post(&format!("/change-sets/{set}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = w.env.admin.post("/items/faq", json!({"q": "why"})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["status"], "draft");
    w.env.cleanup().await;
}
