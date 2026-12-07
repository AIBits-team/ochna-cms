//! Agents over HTTP (ADR-010): admin routes, agent tokens on the item API,
//! permission intersection with real rows, pause, revocation, never-admin.

mod common;

use axum::http::StatusCode;
use common::{Client, Env};
use serde_json::{Value, json};

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("<no error code>")
}

async fn token(env: &Env, agent_id: &str) -> (String, String) {
    let (s, b) = env
        .admin
        .post(
            &format!("/agents/{agent_id}/tokens"),
            json!({"name": "run"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    (
        b["data"]["id"].as_str().unwrap().to_string(),
        b["data"]["token"].as_str().unwrap().to_string(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_admin_routes() {
    let env = Env::new().await;
    let role = env.role("editor").await;
    let (owner_id, editor) = env.user("ed", Some(&role)).await;

    // create (owner defaults to the caller; autonomy defaults to draft)
    let (s, b) = env.admin.post("/agents", json!({"name": "Mine"})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["autonomy_level"], "draft");
    assert_eq!(b["data"]["status"], "active");
    let (_, me) = env.admin.get("/users/me").await;
    assert_eq!(b["data"]["owner_user_id"], me["data"]["id"]);

    let (s, b) = env
        .admin
        .post(
            "/agents",
            json!({"name": "Writer", "description": "drafts posts", "owner_user_id": owner_id,
                   "autonomy_level": "edit", "cap_role_id": role, "max_runs_per_day": 5}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let id = b["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(b["data"]["autonomy_level"], "edit");
    assert_eq!(b["data"]["cap_role_id"], role);
    assert_eq!(b["data"]["max_runs_per_day"], 5);

    // bad input
    let (s, b) = env
        .admin
        .post("/agents", json!({"name": "x", "autonomy_level": "god"}))
        .await;
    assert!(s.is_client_error(), "{s} {b}");
    let (s, b) = env
        .admin
        .post(
            "/agents",
            json!({"name": "x", "owner_user_id": uuid::Uuid::new_v4()}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = env.admin.post("/agents", json!({"name": "  "})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "invalid_input")
    );

    // read, list, patch
    let (s, b) = env.admin.get(&format!("/agents/{id}")).await;
    assert_eq!(
        (s, b["data"]["name"].as_str()),
        (StatusCode::OK, Some("Writer"))
    );
    let (_, list) = env.admin.get("/agents").await;
    assert_eq!(list["data"].as_array().unwrap().len(), 2);
    let (s, b) = env
        .admin
        .patch(
            &format!("/agents/{id}"),
            json!({"autonomy_level": "suggest", "cap_role_id": null, "max_runs_per_day": null}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["autonomy_level"], "suggest");
    assert_eq!(b["data"]["cap_role_id"], Value::Null);
    assert_eq!(b["data"]["max_runs_per_day"], Value::Null);
    let (s, _) = env.admin.patch(&format!("/agents/{id}"), json!({})).await;
    assert!(s.is_client_error());

    // pause / resume
    let (s, b) = env
        .admin
        .post(&format!("/agents/{id}/pause"), json!({}))
        .await;
    assert_eq!(
        (s, b["data"]["status"].as_str()),
        (StatusCode::OK, Some("paused"))
    );
    let (s, b) = env
        .admin
        .post(&format!("/agents/{id}/resume"), json!({}))
        .await;
    assert_eq!(
        (s, b["data"]["status"].as_str()),
        (StatusCode::OK, Some("active"))
    );

    // tokens: secret once, short-lived, listed without the secret
    let (tid, secret) = token(&env, &id).await;
    assert!(secret.starts_with("ochna_agt_"));
    let (s, listed) = env.admin.get(&format!("/agents/{id}/tokens")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(listed["data"].as_array().unwrap().len(), 1);
    assert!(listed["data"][0]["expires_at"].is_string());
    assert!(!listed.to_string().contains(&secret));
    let (s, _) = env
        .admin
        .delete(&format!("/agents/{id}/tokens/{tid}"))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = env
        .admin
        .delete(&format!("/agents/{id}/tokens/{}", uuid::Uuid::new_v4()))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // admin only: a non-admin user and anonymous callers are refused
    for (method, path) in [
        ("GET", "/agents".to_string()),
        ("POST", "/agents".to_string()),
        ("GET", format!("/agents/{id}")),
        ("DELETE", format!("/agents/{id}")),
        ("POST", format!("/agents/{id}/pause")),
        ("POST", format!("/agents/{id}/tokens")),
    ] {
        let body = json!({"name": "x"});
        let (s, _) = match method {
            "GET" => editor.get(&path).await,
            "POST" => editor.post(&path, body.clone()).await,
            _ => editor.delete(&path).await,
        };
        assert_eq!(s, StatusCode::FORBIDDEN, "{method} {path}");
        let (s, _) = match method {
            "GET" => env.anon.get(&path).await,
            "POST" => env.anon.post(&path, body).await,
            _ => env.anon.delete(&path).await,
        };
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{method} {path}");
    }

    // in the OpenAPI document
    let (s, doc) = env.admin.get("/openapi.json").await;
    assert_eq!(s, StatusCode::OK);
    assert!(doc["paths"]["/agents/{id}/tokens"]["post"].is_object());

    // delete
    let (s, _) = env.admin.delete(&format!("/agents/{id}")).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = env.admin.get(&format!("/agents/{id}")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_token_gets_the_intersection_on_items() {
    let env = Env::new().await;
    env.article_collection().await;
    let owner_role = env.role("writer").await;
    let cap_role = env.role("agentcap").await;
    // Owner: own rows only, may also delete. Cap: drafts only, no delete,
    // fewer fields.
    env.permissions(
        &owner_role,
        json!([
            {"collection": "article", "action": "read", "filter": {"owner": {"_eq": "$CURRENT_USER"}}},
            {"collection": "article", "action": "create", "fields": ["title", "body", "status", "owner"]},
            {"collection": "article", "action": "delete", "filter": {"owner": {"_eq": "$CURRENT_USER"}}},
        ]),
    )
    .await;
    env.permissions(
        &cap_role,
        json!([
            {"collection": "article", "action": "read", "fields": ["title", "status", "owner"],
             "filter": {"status": {"_eq": "draft"}}},
            {"collection": "article", "action": "create", "fields": ["title", "status", "owner"],
             "presets": {"status": "draft"}},
        ]),
    )
    .await;
    let (owner_id, owner) = env.user("owner", Some(&owner_role)).await;
    let (other_id, _) = env.user("other", Some(&owner_role)).await;
    env.article(json!({"title": "mine draft", "owner": owner_id, "status": "draft", "body": "b"}))
        .await;
    let published = env
        .article(json!({"title": "mine pub", "owner": owner_id, "status": "published"}))
        .await;
    env.article(json!({"title": "theirs", "owner": other_id, "status": "draft"}))
        .await;

    let (s, b) = env
        .admin
        .post(
            "/agents",
            json!({"name": "bot", "owner_user_id": owner_id, "cap_role_id": cap_role}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let agent_id = b["data"]["id"].as_str().unwrap().to_string();
    let (tid, secret) = token(&env, &agent_id).await;
    let bot = Client::bearer(&env.node, &secret);

    // /users/me shows the owner plus the agent
    let (s, me) = bot.get("/users/me").await;
    assert_eq!(s, StatusCode::OK, "{me}");
    assert_eq!(me["data"]["id"], owner_id);
    assert_eq!(me["data"]["agent"]["id"], agent_id);
    assert_eq!(me["data"]["agent"]["autonomy_level"], "draft");

    // the owner sees both own rows with all fields
    let (_, b) = owner.get("/items/article").await;
    assert_eq!(b["data"].as_array().unwrap().len(), 2);
    // the agent: own rows AND drafts, and only the common fields
    let (s, b) = bot.get("/items/article").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let rows = b["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{b}");
    assert_eq!(rows[0]["title"], "mine draft");
    assert!(rows[0].get("body").is_none(), "cap hides body: {b}");

    // owner allows delete, cap does not
    let (s, b) = bot.delete(&format!("/items/article/{published}")).await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    // create: field outside the cap refused; the cap's preset applies
    let (s, b) = bot
        .post("/items/article", json!({"title": "t", "body": "no"}))
        .await;
    assert!(s.is_client_error(), "{s} {b}");
    let (s, b) = bot
        .post(
            "/items/article",
            json!({"title": "by bot", "owner": owner_id}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["status"], "draft");

    // the agent cannot reach admin routes, nor manage agents
    assert_eq!(bot.get("/roles").await.0, StatusCode::FORBIDDEN);
    assert_eq!(bot.get("/agents").await.0, StatusCode::FORBIDDEN);

    // Owner downgrade: role without read -> agent loses read on the next request
    let empty = env.role("empty").await;
    env.admin
        .patch(&format!("/users/{owner_id}"), json!({"role_id": empty}))
        .await;
    let (s, b) = bot.get("/items/article").await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    env.admin
        .patch(
            &format!("/users/{owner_id}"),
            json!({"role_id": owner_role}),
        )
        .await;
    assert_eq!(bot.get("/items/article").await.0, StatusCode::OK);

    // paused agent: 403 on the next request; resumed: works again
    env.admin
        .post(&format!("/agents/{agent_id}/pause"), json!({}))
        .await;
    let (s, b) = bot.get("/items/article").await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    env.admin
        .post(&format!("/agents/{agent_id}/resume"), json!({}))
        .await;
    assert_eq!(bot.get("/items/article").await.0, StatusCode::OK);

    // suspended owner: 401
    env.admin
        .patch(
            &format!("/users/{owner_id}"),
            json!({"status": "suspended"}),
        )
        .await;
    let (s, b) = bot.get("/items/article").await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_invalid"));
    env.admin
        .patch(&format!("/users/{owner_id}"), json!({"status": "active"}))
        .await;
    assert_eq!(bot.get("/items/article").await.0, StatusCode::OK);

    // revoked token: 401 on the next request
    env.admin
        .delete(&format!("/agents/{agent_id}/tokens/{tid}"))
        .await;
    let (s, b) = bot.get("/items/article").await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_invalid"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_owned_agents_are_not_admins() {
    let env = Env::new().await;
    env.article_collection().await;
    env.article(json!({"title": "A"})).await;
    let cap = env.role("cap").await;
    env.permissions(
        &cap,
        json!([{"collection": "article", "action": "read", "fields": ["title"]}]),
    )
    .await;

    // admin owner, no cap: not admin and no data
    let (_, b) = env.admin.post("/agents", json!({"name": "nocap"})).await;
    let (_, secret) = token(&env, b["data"]["id"].as_str().unwrap()).await;
    let bot = Client::bearer(&env.node, &secret);
    assert_eq!(bot.get("/roles").await.0, StatusCode::FORBIDDEN);
    assert_eq!(bot.get("/items/article").await.0, StatusCode::FORBIDDEN);
    let (_, me) = bot.get("/users/me").await;
    assert_eq!(me["data"]["admin"], false);

    // admin owner + cap: the cap's rights
    let (_, b) = env
        .admin
        .post("/agents", json!({"name": "capped", "cap_role_id": cap}))
        .await;
    let (_, secret) = token(&env, b["data"]["id"].as_str().unwrap()).await;
    let bot = Client::bearer(&env.node, &secret);
    let (s, b) = bot.get("/items/article").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b["data"][0].get("secret").is_none());
    assert_eq!(bot.get("/users").await.0, StatusCode::FORBIDDEN);

    // admin owner + admin cap: admin, but still cannot manage agents
    let (_, roles) = env.admin.get("/roles").await;
    let admin_role = roles["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["admin_access"] == true)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, b) = env
        .admin
        .post(
            "/agents",
            json!({"name": "root", "cap_role_id": admin_role}),
        )
        .await;
    let (_, secret) = token(&env, b["data"]["id"].as_str().unwrap()).await;
    let bot = Client::bearer(&env.node, &secret);
    let (s, b) = bot.get("/items/article").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b["data"][0].get("secret").is_some(), "unrestricted: {b}");
    let (_, me) = bot.get("/users/me").await;
    assert_eq!(me["data"]["admin"], true);
    // ... but it cannot manage agents, identities, permissions or tokens
    let (s, b) = bot.get("/agents").await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    assert_eq!(bot.get("/roles").await.0, StatusCode::FORBIDDEN);
    assert_eq!(bot.get("/users").await.0, StatusCode::FORBIDDEN);
    let (s, _) = bot.post("/tokens", json!({"name": "escape"})).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    env.cleanup().await;
}
