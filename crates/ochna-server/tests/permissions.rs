//! The permission matrix as seen over HTTP: the Public role, per-role field
//! and row restrictions, presets, validation, the post-write scope check and
//! live propagation of permission changes.

mod common;

use std::time::Duration;

use axum::http::StatusCode;
use common::*;
use ochna_schema::sync::SyncConfig;
use serde_json::{Value, json};

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("<no error code>")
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

fn keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

/// Admin's view of one article.
async fn stored(env: &Env, id: &str) -> Value {
    let (s, b) = env.admin.get(&format!("/items/article/{id}")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    b["data"].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn public_role_applies_to_anonymous_and_to_users_without_role() {
    let env = Env::new().await;
    env.article_collection().await;
    let pub1 = env
        .article(json!({"title": "pub1", "status": "published", "secret": "s1"}))
        .await;
    let draft = env
        .article(json!({"title": "draft1", "status": "draft", "secret": "s2"}))
        .await;
    // The row filter refers to `status`, which the caller may not read: the
    // scope filter is trusted and does not need read access.
    env.permissions(
        "public",
        json!([{"collection": "article", "action": "read", "fields": ["title"],
                "filter": {"status": "published"}}]),
    )
    .await;
    let (_, roleless) = env.user("roleless", None).await;
    let empty_role = env.role("empty").await;
    let (_, with_role) = env.user("withrole", Some(&empty_role)).await;

    for (who, client) in [("anonymous", &env.anon), ("user without role", &roleless)] {
        let (s, b) = client.get("/items/article?meta=total_count").await;
        assert_eq!(s, StatusCode::OK, "{who}: {b}");
        assert_eq!(titles(&b), ["pub1"], "{who}");
        assert_eq!(
            b["meta"]["total_count"], 1,
            "{who}: the count follows the permission"
        );
        assert_eq!(
            keys(&b["data"][0]),
            ["created_at", "id", "title", "updated_at"],
            "{who}: only readable fields plus system columns"
        );
        assert_eq!(
            client.get(&format!("/items/article/{pub1}")).await.0,
            StatusCode::OK
        );
        let (s, b) = client.get(&format!("/items/article/{draft}")).await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::NOT_FOUND, "not_found"),
            "{who}: hidden row"
        );
        // Hidden fields cannot be requested, filtered on or sorted by.
        for q in [
            "/items/article?fields=secret".to_string(),
            list_uri("article", &json!({"secret": "s1"}), ""),
            "/items/article?sort=secret".to_string(),
            format!("/items/article/{pub1}?fields=title,status"),
        ] {
            let (s, b) = client.get(&q).await;
            assert_eq!(
                (s, code(&b)),
                (StatusCode::FORBIDDEN, "field_not_allowed"),
                "{who}: {q}"
            );
        }
        // Nothing else is allowed.
        let (s, b) = client.get("/items/nothing").await;
        assert_ne!(s, StatusCode::OK, "{who}: {b}");
    }

    // Anonymous callers are asked to log in; authenticated ones are told "no".
    let write_attempts = |client: Client| {
        let (pub1, draft) = (pub1.clone(), draft.clone());
        async move {
            vec![
                client.post("/items/article", json!({"title": "x"})).await,
                client
                    .patch(&format!("/items/article/{pub1}"), json!({"title": "x"}))
                    .await,
                client.delete(&format!("/items/article/{draft}")).await,
                client
                    .patch(
                        "/items/article",
                        json!({"keys": [], "data": {"title": "x"}}),
                    )
                    .await,
                client
                    .delete_with("/items/article", json!({"keys": []}))
                    .await,
            ]
        }
    };
    for (s, b) in write_attempts(env.anon.clone()).await {
        assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "unauthenticated"));
    }
    for (s, b) in write_attempts(roleless.clone()).await {
        assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    }
    assert_eq!(env.article_count().await, 2, "nothing was written");

    // A user WITH a role does not inherit Public.
    let (s, b) = with_role.get("/items/article").await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));

    // `$CURRENT_ROLE` cannot be resolved for a user without a role.
    env.permissions(
        "public",
        json!([{"collection": "article", "action": "read", "filter": {"owner": "$CURRENT_ROLE"}}]),
    )
    .await;
    let (s, b) = roleless.get("/items/article").await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::FORBIDDEN, "unresolved_variable")
    );
    let (s, b) = env.anon.get("/items/article").await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "unauthenticated"));
    env.cleanup().await;
}

/// The "author" role: sees and changes only their own rows, can only produce
/// draft/review items, may delete only their own drafts.
async fn author_env() -> (Env, (String, Client), (String, Client)) {
    let env = Env::new().await;
    env.article_collection().await;
    let role = env.role("author").await;
    env.permissions(
        &role,
        json!([
            {"collection": "article", "action": "read", "filter": {"owner": "$CURRENT_USER"}},
            {"collection": "article", "action": "create", "fields": ["title", "body", "status"],
             "presets": {"owner": "$CURRENT_USER"}, "filter": {"owner": "$CURRENT_USER"},
             "validation": {"status": {"_in": ["draft", "review"]}}},
            {"collection": "article", "action": "update", "fields": ["title", "body", "status"],
             "filter": {"owner": "$CURRENT_USER"},
             "validation": {"status": {"_in": ["draft", "review"]}}},
            {"collection": "article", "action": "delete",
             "filter": {"owner": "$CURRENT_USER", "status": "draft"}},
        ]),
    )
    .await;
    let alice = env.user("alice", Some(&role)).await;
    let bob = env.user("bob", Some(&role)).await;
    (env, alice, bob)
}

#[tokio::test(flavor = "multi_thread")]
async fn author_create_presets_validation_and_row_scope() {
    let (env, (alice_id, alice), (bob_id, bob)) = author_env().await;

    // Create: the preset sets the owner, the response follows the read permission.
    let (s, b) = alice
        .post(
            "/items/article",
            json!({"title": "mine", "status": "draft"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["owner"], alice_id);
    let mine = b["data"]["id"].as_str().unwrap().to_string();

    // owner is not writable by this role, even to the caller's own id.
    let (s, b) = alice
        .post(
            "/items/article",
            json!({"title": "forged", "status": "draft", "owner": bob_id}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "field_not_allowed"));
    assert_eq!(b["error"]["details"]["field"], "owner");
    let (s, b) = alice
        .post("/items/article", json!({"title": "t", "views": 9}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "field_not_allowed"));
    assert_eq!(env.article_count().await, 1);

    // Validation: only draft/review may be produced (a missing status fails too).
    for body in [
        json!({"title": "x", "status": "published"}),
        json!({"title": "x"}),
    ] {
        let (s, b) = alice.post("/items/article", body).await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::BAD_REQUEST, "validation_failed"),
            "{b}"
        );
        assert_eq!(b["error"]["details"]["rows"], 1);
    }
    // ... also in a batch: one bad row means nothing is stored.
    let (s, b) = alice
        .post(
            "/items/article",
            json!([
                {"title": "ok1", "status": "draft"},
                {"title": "ok2", "status": "review"},
                {"title": "bad", "status": "published"},
            ]),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "validation_failed")
    );
    assert_eq!(b["error"]["details"]["rows"], 1);
    assert_eq!(env.article_count().await, 1, "batch rolled back");
    let (s, b) = alice
        .post(
            "/items/article",
            json!([{"title": "ok1", "status": "draft"}, {"title": "ok2", "status": "review"}]),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert!(
        b["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["owner"] == alice_id)
    );

    // Rows of other people do not exist for Alice.
    let bobs = env
        .article(json!({"title": "bobs", "status": "draft", "owner": bob_id}))
        .await;
    let bobs_review = env
        .article(json!({"title": "bobs review", "status": "review", "owner": bob_id}))
        .await;
    let (s, b) = alice.get("/items/article?meta=total_count").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(titles(&b), ["mine", "ok1", "ok2"]);
    assert_eq!(b["meta"]["total_count"], 3);
    let (s, b) = alice.get(&format!("/items/article/{bobs}")).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    // A client filter cannot widen the scope.
    let (_, b) = alice
        .get(&list_uri(
            "article",
            &json!({"owner": bob_id}),
            "meta=total_count",
        ))
        .await;
    assert_eq!(b["data"], json!([]));
    assert_eq!(b["meta"]["total_count"], 0);
    let (_, b) = alice
        .get(&list_uri(
            "article",
            &json!({"_or": [{"owner": bob_id}, {"title": "mine"}]}),
            "",
        ))
        .await;
    assert_eq!(titles(&b), ["mine"]);

    // Update: own rows only, writable fields only, validation applies to the result.
    let (s, b) = alice
        .patch(
            &format!("/items/article/{mine}"),
            json!({"title": "mine v2"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["title"], "mine v2");
    let (s, b) = alice
        .patch(
            &format!("/items/article/{bobs}"),
            json!({"title": "stolen"}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    assert_eq!(stored(&env, &bobs).await["title"], "bobs");
    for (label, patch, want) in [
        (
            "owner is not writable",
            json!({"owner": alice_id}),
            "field_not_allowed",
        ),
        (
            "views is not writable",
            json!({"views": 1}),
            "field_not_allowed",
        ),
    ] {
        let (s, b) = alice.patch(&format!("/items/article/{mine}"), patch).await;
        assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, want), "{label}: {b}");
    }
    let (s, b) = alice
        .patch(
            &format!("/items/article/{mine}"),
            json!({"status": "published"}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "validation_failed")
    );
    let row = stored(&env, &mine).await;
    assert_eq!(
        (row["status"].as_str(), row["title"].as_str()),
        (Some("draft"), Some("mine v2"))
    );

    // Bulk update by keys: foreign rows are skipped silently.
    let (s, b) = alice
        .patch(
            "/items/article",
            json!({"keys": [mine, bobs], "data": {"body": "edited"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"].as_array().unwrap().len(), 1);
    assert_eq!(stored(&env, &bobs).await["body"], Value::Null);
    // ... by filter: scoped to her rows; an empty filter is refused.
    let (s, b) = alice
        .patch(
            "/items/article",
            json!({"filter": {}, "data": {"body": "all"}}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_operation")
    );
    let (s, b) = alice
        .patch(
            "/items/article",
            json!({"filter": {"status": "draft"}, "data": {"body": "drafts"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        b["data"].as_array().unwrap().len(),
        2,
        "mine + ok1 are drafts of hers"
    );
    assert_eq!(
        stored(&env, &bobs).await["body"],
        Value::Null,
        "Bob's draft is untouched"
    );
    // Bulk validation is all or nothing.
    let (s, b) = alice
        .patch(
            "/items/article",
            json!({"filter": {"status": "draft"}, "data": {"status": "published"}}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "validation_failed")
    );
    assert_eq!(b["error"]["details"]["rows"], 2);
    let (_, b) = alice
        .get(&list_uri("article", &json!({"status": "published"}), ""))
        .await;
    assert_eq!(b["data"], json!([]), "nothing was published");

    // Delete: only own drafts.
    let (s, b) = alice.delete(&format!("/items/article/{bobs}")).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = alice
        .delete_with("/items/article", json!({"filter": {}}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_operation")
    );
    // ok2 is in review: outside the delete scope.
    let (_, b) = alice
        .get(&list_uri("article", &json!({"title": "ok2"}), ""))
        .await;
    let ok2 = b["data"][0]["id"].as_str().unwrap().to_string();
    let (s, b) = alice.delete(&format!("/items/article/{ok2}")).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, _) = alice
        .delete_with("/items/article", json!({"keys": [mine, ok2, bobs]}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    // Only `mine` (her draft) is gone; ok1 (draft) survives because it was not named.
    assert_eq!(titles(&alice.get("/items/article").await.1), ["ok1", "ok2"]);
    let (s, _) = alice
        .delete_with("/items/article", json!({"filter": {"views": {"_gte": 0}}}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(
        titles(&alice.get("/items/article").await.1),
        ["ok2"],
        "only drafts were deletable"
    );
    // Bob's rows survived everything Alice did.
    assert_eq!(
        titles(&bob.get("/items/article").await.1),
        ["bobs", "bobs review"]
    );
    stored(&env, &bobs_review).await;
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn post_write_scope_check_rolls_back() {
    let env = Env::new().await;
    env.article_collection().await;
    let role = env.role("scoped").await;
    // No preset: the client chooses the owner, the scope check keeps it honest.
    env.permissions(
        &role,
        json!([
            {"collection": "article", "action": "read"},
            {"collection": "article", "action": "create", "filter": {"owner": "$CURRENT_USER"}},
            {"collection": "article", "action": "update", "filter": {"owner": "$CURRENT_USER"}},
        ]),
    )
    .await;
    let (me, c) = env.user("scoped", Some(&role)).await;
    let (other, _) = env.user("other", Some(&role)).await;

    let (s, b) = c
        .post("/items/article", json!({"title": "own", "owner": me}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let own1 = b["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(env.article_count().await, 1);

    // Creating a row outside the scope is refused and leaves nothing behind.
    for (label, body) in [
        ("foreign owner", json!({"title": "x", "owner": other})),
        ("no owner", json!({"title": "x"})),
        (
            "batch with one foreign row",
            json!([{"title": "a", "owner": me}, {"title": "b", "owner": other}]),
        ),
    ] {
        let (s, b) = c.post("/items/article", body).await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::FORBIDDEN, "forbidden"),
            "{label}: {b}"
        );
        assert_eq!(env.article_count().await, 1, "{label}: rolled back");
    }

    // Moving one's own row out of one's scope is refused; the row is unchanged.
    let (s, b) = c
        .patch(
            &format!("/items/article/{own1}"),
            json!({"owner": other, "title": "moved"}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"), "{b}");
    let row = stored(&env, &own1).await;
    assert_eq!(
        (row["owner"].as_str(), row["title"].as_str()),
        (Some(me.as_str()), Some("own"))
    );
    let (s, b) = c
        .patch(&format!("/items/article/{own1}"), json!({"owner": null}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"), "{b}");

    // Bulk: if any row would leave the scope nothing is changed.
    let (s, b) = c
        .post("/items/article", json!({"title": "own2", "owner": me}))
        .await;
    assert_eq!(s, StatusCode::CREATED);
    let own2 = b["data"]["id"].as_str().unwrap().to_string();
    let (s, b) = c
        .patch(
            "/items/article",
            json!({"keys": [own1, own2], "data": {"owner": other}}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"), "{b}");
    for id in [&own1, &own2] {
        assert_eq!(stored(&env, id).await["owner"], me.as_str());
    }
    // A change that stays in scope is fine.
    let (s, b) = c
        .patch(
            "/items/article",
            json!({"keys": [own1, own2], "data": {"status": "x"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    // Somebody else's row cannot be taken over either (it is invisible).
    let foreign = env
        .article(json!({"title": "foreign", "owner": other}))
        .await;
    let (s, b) = c
        .patch(&format!("/items/article/{foreign}"), json!({"owner": me}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    assert_eq!(stored(&env, &foreign).await["owner"], other.as_str());
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn presets_override_client_values() {
    let env = Env::new().await;
    env.article_collection().await;
    let role = env.role("preset").await;
    env.permissions(
        &role,
        json!([
            {"collection": "article", "action": "read"},
            {"collection": "article", "action": "create",
             "presets": {"owner": "$CURRENT_USER", "status": "draft"}},
            {"collection": "article", "action": "update", "presets": {"status": "review"}},
        ]),
    )
    .await;
    let (me, c) = env.user("preset", Some(&role)).await;
    let (other, _) = env.user("other", Some(&role)).await;

    let (s, b) = c
        .post(
            "/items/article",
            json!({"title": "t", "owner": other, "status": "published"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(
        b["data"]["owner"], me,
        "the preset wins over the client's owner"
    );
    assert_eq!(
        b["data"]["status"], "draft",
        "the preset wins over the client's status"
    );
    let id = b["data"]["id"].as_str().unwrap().to_string();

    let (s, b) = c
        .patch(
            &format!("/items/article/{id}"),
            json!({"title": "t2", "status": "published"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "review");
    assert_eq!(b["data"]["title"], "t2");
    assert_eq!(
        b["data"]["owner"], me,
        "update presets leave other fields alone"
    );

    // A preset alone makes an otherwise empty patch valid, and bulk updates apply it too.
    let (s, b) = c.patch(&format!("/items/article/{id}"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = c
        .patch(
            "/items/article",
            json!({"keys": [id], "data": {"status": "x"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"][0]["status"], "review");

    // Presets satisfy required fields and apply to fields the role cannot write.
    let role2 = env.role("preset2").await;
    env.permissions(
        &role2,
        json!([
            {"collection": "article", "action": "read"},
            {"collection": "article", "action": "create", "fields": ["body"],
             "presets": {"title": "fixed title", "owner": "$CURRENT_USER"}},
        ]),
    )
    .await;
    let (me2, c2) = env.user("preset2", Some(&role2)).await;
    let (s, b) = c2.post("/items/article", json!({"body": "hello"})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["title"], "fixed title");
    assert_eq!(b["data"]["owner"], me2);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn write_responses_follow_read_permissions() {
    let env = Env::new().await;
    env.article_collection().await;

    // No read permission at all: only the system columns come back.
    let writer_role = env.role("writer").await;
    env.permissions(
        &writer_role,
        json!([
            {"collection": "article", "action": "create"},
            {"collection": "article", "action": "update"},
            {"collection": "article", "action": "delete"},
        ]),
    )
    .await;
    let (_, writer) = env.user("writer", Some(&writer_role)).await;
    let (s, b) = writer
        .post("/items/article", json!({"title": "w", "secret": "s"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(keys(&b["data"]), ["created_at", "id", "updated_at"]);
    let id = b["data"]["id"].as_str().unwrap().to_string();
    let (s, b) = writer
        .post("/items/article", json!([{"title": "a"}, {"title": "b"}]))
        .await;
    assert_eq!(s, StatusCode::CREATED);
    assert!(
        b["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| keys(r) == ["created_at", "id", "updated_at"])
    );
    let (s, b) = writer
        .patch(&format!("/items/article/{id}"), json!({"title": "w2"}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(keys(&b["data"]), ["created_at", "id", "updated_at"]);
    assert_eq!(stored(&env, &id).await["title"], "w2");
    let (s, b) = writer.get(&format!("/items/article/{id}")).await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    // Without read access the row filter of a bulk update cannot name data fields.
    let (s, b) = writer
        .patch(
            "/items/article",
            json!({"filter": {"title": "w2"}, "data": {"body": "b"}}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::FORBIDDEN, "field_not_allowed"),
        "{b}"
    );
    // ... but ids and system columns are fine.
    let (s, b) = writer
        .patch(
            "/items/article",
            json!({"keys": [id], "data": {"body": "b"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, _) = writer.delete(&format!("/items/article/{id}")).await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // Partial read access: responses of writes carry only the readable fields.
    let editor_role = env.role("editor").await;
    env.permissions(
        &editor_role,
        json!([
            {"collection": "article", "action": "read", "fields": ["title", "status"]},
            {"collection": "article", "action": "create", "fields": ["title", "status", "secret"]},
            {"collection": "article", "action": "update", "fields": ["title", "status", "secret"]},
        ]),
    )
    .await;
    let (_, editor) = env.user("editor", Some(&editor_role)).await;
    let (s, b) = editor
        .post(
            "/items/article",
            json!({"title": "e", "status": "draft", "secret": "hush"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(
        keys(&b["data"]),
        ["created_at", "id", "status", "title", "updated_at"]
    );
    let id = b["data"]["id"].as_str().unwrap().to_string();
    let (s, b) = editor
        .patch(
            &format!("/items/article/{id}"),
            json!({"secret": "still hush"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        keys(&b["data"]),
        ["created_at", "id", "status", "title", "updated_at"]
    );
    assert_eq!(
        stored(&env, &id).await["secret"],
        "still hush",
        "written even though unreadable"
    );
    // Reading the secret back, or probing it through filters, is refused.
    let (s, b) = editor
        .get(&format!("/items/article/{id}?fields=secret"))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "field_not_allowed"));
    let (s, b) = editor
        .patch(
            "/items/article",
            json!({"filter": {"secret": "still hush"}, "data": {"title": "probe"}}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "field_not_allowed"));
    // `body` is outside the write allow-list.
    let (s, b) = editor
        .post("/items/article", json!({"title": "e", "body": "x"}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "field_not_allowed"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn actions_without_permission_are_forbidden() {
    let env = Env::new().await;
    env.article_collection().await;
    let id = env.article(json!({"title": "x"})).await;
    let role = env.role("readonly").await;
    env.permissions(&role, json!([{"collection": "article", "action": "read"}]))
        .await;
    let (_, c) = env.user("ro", Some(&role)).await;

    assert_eq!(c.get("/items/article").await.0, StatusCode::OK);
    assert_eq!(
        c.get(&format!("/items/article/{id}")).await.0,
        StatusCode::OK
    );
    for (label, (s, b)) in [
        (
            "create",
            c.post("/items/article", json!({"title": "y"})).await,
        ),
        (
            "update",
            c.patch(&format!("/items/article/{id}"), json!({"title": "y"}))
                .await,
        ),
        ("delete", c.delete(&format!("/items/article/{id}")).await),
        (
            "bulk update",
            c.patch(
                "/items/article",
                json!({"keys": [id], "data": {"title": "y"}}),
            )
            .await,
        ),
        (
            "bulk delete",
            c.delete_with("/items/article", json!({"keys": [id]})).await,
        ),
        ("other collection", c.get("/items/other").await),
    ] {
        assert_eq!(
            (s, code(&b)),
            (StatusCode::FORBIDDEN, "forbidden"),
            "{label}: {b}"
        );
    }
    assert_eq!(stored(&env, &id).await["title"], "x");
    assert_eq!(env.article_count().await, 1);
    // Anonymous without any public permission.
    let (s, b) = env.anon.get("/items/article").await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "unauthenticated"));
    // Permissions are per collection: a permission for another one does not leak.
    env.permissions(&role, json!([{"collection": "other", "action": "read"}]))
        .await;
    let (s, b) = c.get("/items/article").await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    // A permission for a collection that does not exist: 404, not 403.
    let (s, b) = c.get("/items/other").await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "unknown_collection"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn administrators_are_unrestricted() {
    let env = Env::new().await;
    env.article_collection().await;
    // A second admin role created through the API: no permission rows needed.
    let (s, b) = env
        .admin
        .post(
            "/roles",
            json!({"name": "superuser", "admin_access": true, "app_access": true}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let role = b["data"]["id"].as_str().unwrap().to_string();
    let (_, su) = env.user("su", Some(&role)).await;
    let (s, b) = su
        .post(
            "/items/article",
            json!({"title": "t", "secret": "all fields", "owner": uuid::Uuid::new_v4()}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["secret"], "all fields");
    assert_eq!(su.get("/schema").await.0, StatusCode::OK);
    assert_eq!(su.get("/roles").await.0, StatusCode::OK);
    // Unknown collections are 404 for an administrator.
    let (s, b) = su.get("/items/ghost").await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "unknown_collection"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_changes_apply_immediately_and_on_other_nodes() {
    let env = Env::new().await;
    env.article_collection().await;
    env.article(json!({"title": "x"})).await;
    let node_b = env.db.node_with("n2", SyncConfig::default()).await;
    let role = env.role("flip").await;
    let (_, on_a) = env.user("flip", Some(&role)).await;
    let on_b = {
        let (_, b) = env
            .anon
            .post(
                "/auth/login",
                json!({"email": "flip0@example.com", "password": ADMIN_PASSWORD}),
            )
            .await;
        Client::bearer(&node_b, b["data"]["access_token"].as_str().unwrap())
    };
    assert_eq!(on_a.get("/items/article").await.0, StatusCode::FORBIDDEN);
    assert_eq!(on_b.get("/items/article").await.0, StatusCode::FORBIDDEN);

    env.permissions(&role, json!([{"collection": "article", "action": "read"}]))
        .await;
    // The node that applied the change sees it at once.
    assert_eq!(on_a.get("/items/article").await.0, StatusCode::OK);
    // The other node learns about it through NOTIFY.
    let took = wait_until(Duration::from_secs(3), || async {
        on_b.get("/items/article").await.0 == StatusCode::OK
    })
    .await
    .expect("node B never saw the new permission");
    println!("permission change reached node B after {took:?}");

    env.permissions(&role, json!([])).await;
    assert_eq!(on_a.get("/items/article").await.0, StatusCode::FORBIDDEN);
    wait_until(Duration::from_secs(3), || async {
        on_b.get("/items/article").await.0 == StatusCode::FORBIDDEN
    })
    .await
    .expect("node B never saw the revocation");

    // Changing the Public role works the same way.
    env.permissions(
        "public",
        json!([{"collection": "article", "action": "read"}]),
    )
    .await;
    assert_eq!(env.anon.get("/items/article").await.0, StatusCode::OK);
    let anon_b = Client::new(&node_b);
    wait_until(Duration::from_secs(3), || async {
        anon_b.get("/items/article").await.0 == StatusCode::OK
    })
    .await
    .expect("node B never saw the public permission");
    drop(node_b);
    env.cleanup().await;
}
