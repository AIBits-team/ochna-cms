//! The Phase 2.5 exit gate, end to end over HTTP against a real PostgreSQL:
//! "Claude Code adds a collection via MCP, a person approves, and undo
//! restores the schema."
//!
//! An agent (ADR-010) connects to `/mcp` with its `ochna_agt_` token and calls
//! `propose_changes` (ADR-011); the change set (ADR-012) waits for a person;
//! an administrator approves it over REST; the collection is live for REST
//! and MCP; the activity log (ADR-009) shows the schema change under the
//! change set with the agent as actor, acting for its owner; undo drops the
//! collection again. Plus the autonomy rules around it: an `edit` agent's
//! instant schema step auto-applies, a destructive step never does, a
//! non-administrator agent's schema change needs a human administrator, and
//! a paused agent can neither propose nor have its pending sets applied.

mod common;

use axum::{
    body::Body,
    http::{Method, StatusCode},
};
use common::*;
use serde_json::{Value, json};

// ------------------------------------------------------------------ helpers

/// POST one JSON-RPC message to `/mcp` like an MCP client over Streamable HTTP.
async fn mcp_raw(c: &Client, msg: Value) -> Reply {
    let headers = [
        ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
        ("mcp-protocol-version", "2025-11-25"),
        ("host", "localhost:8080"),
    ];
    c.request(Method::POST, "/mcp", &headers, Body::from(msg.to_string()))
        .await
}

/// Call a tool; returns (structuredContent, isError).
async fn tool(c: &Client, name: &str, args: Value) -> (Value, bool) {
    let r = mcp_raw(
        c,
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
               "params": {"name": name, "arguments": args}}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{name}: {}",
        String::from_utf8_lossy(&r.body)
    );
    let body = r.json();
    assert!(body.get("error").is_none(), "{name}: {body}");
    let res = &body["result"];
    (res["structuredContent"].clone(), res["isError"] == true)
}

async fn ok(c: &Client, name: &str, args: Value) -> Value {
    let (v, err) = tool(c, name, args.clone()).await;
    assert!(!err, "{name}({args}) failed: {v}");
    v
}

fn code(b: &Value) -> &str {
    b["error"]["code"].as_str().unwrap_or("<no error code>")
}

async fn admin_role(env: &Env) -> String {
    let (_, roles) = env.admin.get("/roles").await;
    roles["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["admin_access"] == true)
        .expect("an administrator role")["id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Create an agent as the administrator (`body` = the `POST /agents` body)
/// and mint a token: (agent id, owner id, client with the agent token).
async fn agent(env: &Env, body: Value) -> (String, String, Client) {
    let (s, b) = env.admin.post("/agents", body).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let id = b["data"]["id"].as_str().unwrap().to_string();
    let owner = b["data"]["owner_user_id"].as_str().unwrap().to_string();
    let (s, t) = env
        .admin
        .post(&format!("/agents/{id}/tokens"), json!({"name": "run"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{t}");
    let secret = t["data"]["token"].as_str().unwrap().to_string();
    assert!(secret.starts_with("ochna_agt_"), "{secret}");
    (id, owner, Client::bearer(&env.node, secret))
}

async fn activity(env: &Env, query: &str) -> Vec<Value> {
    let (s, b) = env.admin.get(&format!("/activity?{query}")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    b["data"].as_array().unwrap().clone()
}

fn actions(entries: &[Value]) -> Vec<String> {
    let mut a: Vec<String> = entries
        .iter()
        .map(|e| e["action"].as_str().unwrap().to_string())
        .collect();
    a.sort();
    a
}

fn collection_names(schema: &Value) -> Vec<String> {
    schema["collections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_string())
        .collect()
}

// ---------------------------------------------------------------- exit gate

#[tokio::test(flavor = "multi_thread")]
async fn exit_gate_agent_adds_a_collection_via_mcp_a_person_approves_and_undo_restores_the_schema()
{
    // The administrator bootstraps the instance (Env::new) and creates an
    // agent for Claude Code: owned by the administrator, capped by the
    // administrator role, autonomy level `draft` (the default).
    let env = Env::new().await;
    let cap = admin_role(&env).await;
    let (agent_id, owner_id, claude) =
        agent(&env, json!({"name": "Claude Code", "cap_role_id": cap})).await;

    // 1. Claude Code proposes the collection through MCP.
    let p = ok(
        &claude,
        "propose_changes",
        json!({
            "title": "Add a products collection",
            "reason": "The shop needs a product catalogue",
            "ops": [{
                "kind": "schema", "action": "create_collection", "name": "products",
                "description": "Things we sell",
                "fields": [
                    {"name": "name", "type": "string", "nullable": false},
                    {"name": "price", "type": "decimal"}
                ]
            }]
        }),
    )
    .await;
    assert_eq!(p["status"], "proposed", "{p}");
    assert_eq!(p["applied"], false, "{p}");
    assert_eq!(p["decision"]["outcome"], "needs_approval", "{p}");
    assert_eq!(p["risk"], "instant", "{p}");
    let op = &p["plan"]["ops"][0];
    assert_eq!(op["kind"], "schema", "{p}");
    assert_eq!(op["class"], "instant", "{p}");
    assert_eq!(op["affected_rows"], 0, "{p}");
    assert_eq!(op["permission"]["allowed"], true, "{p}");
    assert!(
        op["steps"][0].get("sql").is_none(),
        "no SQL for the agent: {p}"
    );
    assert!(
        p["next_step"].as_str().unwrap().contains("must approve"),
        "{p}"
    );
    let author = &p["change_set"]["author"];
    assert_eq!(author["kind"], "agent", "{p}");
    assert_eq!(author["id"], agent_id.as_str(), "{p}");
    assert_eq!(author["on_behalf_of"], owner_id.as_str(), "{p}");
    assert_eq!(author["autonomy"], "draft", "{p}");
    let id = p["id"].as_str().unwrap().to_string();

    // Nothing changed yet.
    let (s, _) = env.admin.get("/items/products").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let g = ok(&claude, "get_change_set", json!({"id": id})).await;
    assert_eq!(g["change_set"]["status"], "proposed", "{g}");
    let l = ok(&claude, "list_change_sets", json!({"status": "proposed"})).await;
    assert_eq!(l["change_sets"][0]["id"], id.as_str(), "{l}");
    assert_eq!(l["change_sets"][0]["decision"], "needs_approval", "{l}");

    // An agent never approves, not even one with administrator rights.
    let (s, b) = claude
        .post(&format!("/change-sets/{id}/approve"), json!({}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"), "{b}");

    // 2. A person approves.
    let (s, b) = env
        .admin
        .post(&format!("/change-sets/{id}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "applied", "{b}");

    // The collection is live for REST and MCP.
    let (s, b) = env
        .admin
        .post("/items/products", json!({"name": "Mug", "price": "9.50"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, b) = env.admin.get("/items/products").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"][0]["name"], "Mug", "{b}");
    let schema = ok(&claude, "describe_schema", json!({})).await;
    assert!(
        collection_names(&schema).contains(&"products".to_string()),
        "{schema}"
    );
    let g = ok(&claude, "get_change_set", json!({"id": id})).await;
    assert_eq!(g["change_set"]["status"], "applied", "{g}");

    // 3. The activity log ties the schema change to the change set, with the
    // agent as actor acting for its owner.
    let log = activity(&env, &format!("change_set={id}")).await;
    let apply = log
        .iter()
        .find(|e| e["action"] == "schema.apply")
        .unwrap_or_else(|| panic!("no schema.apply in {log:?}"));
    assert_eq!(apply["actor"]["kind"], "agent", "{apply}");
    assert_eq!(apply["actor"]["id"], agent_id.as_str(), "{apply}");
    assert_eq!(apply["actor"]["on_behalf_of"], owner_id.as_str(), "{apply}");
    assert_eq!(apply["collection"], "$schema", "{apply}");
    assert_eq!(apply["item"], "products", "{apply}");
    assert_eq!(
        actions(&log),
        vec![
            "change_set.apply",
            "change_set.approve",
            "change_set.propose",
            "schema.apply"
        ]
    );
    let approve = log
        .iter()
        .find(|e| e["action"] == "change_set.approve")
        .unwrap();
    assert_eq!(approve["actor"]["kind"], "user", "{approve}");
    assert_eq!(approve["actor"]["id"], owner_id.as_str(), "{approve}");

    // 4. Undo restores the schema: the collection is gone.
    let (s, b) = env
        .admin
        .post(&format!("/change-sets/{id}/undo"), json!({}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["applied"], true, "{b}");
    let undo_id = b["data"]["change_set"]["id"].as_str().unwrap().to_string();
    let (s, b) = env.admin.get("/items/products").await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    let schema = ok(&claude, "describe_schema", json!({})).await;
    assert!(
        !collection_names(&schema).contains(&"products".to_string()),
        "{schema}"
    );
    let g = ok(&claude, "get_change_set", json!({"id": id})).await;
    assert_eq!(g["change_set"]["status"], "undone", "{g}");
    let log = activity(&env, &format!("change_set={id}")).await;
    assert!(
        actions(&log).contains(&"change_set.undo".to_string()),
        "{log:?}"
    );
    let log = activity(&env, &format!("change_set={undo_id}&action=schema.apply")).await;
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0]["actor"]["kind"], "user", "{log:?}");
    env.cleanup().await;
}

// ------------------------------------------------------------ autonomy rules

#[tokio::test(flavor = "multi_thread")]
async fn edit_agent_auto_applies_instant_schema_steps_but_never_destructive_ones() {
    let env = Env::new().await;
    env.article_collection().await;
    let id = env.article(json!({"title": "Hello"})).await;
    let cap = admin_role(&env).await;
    let (agent_id, _, bot) = agent(
        &env,
        json!({"name": "editor bot", "cap_role_id": cap, "autonomy_level": "edit"}),
    )
    .await;

    // A nullable field: instant, within `edit`: applied right away.
    let p = ok(
        &bot,
        "propose_changes",
        json!({"title": "Subtitles", "ops": [
            {"kind": "schema", "action": "add_field", "collection": "article",
             "field": {"name": "subtitle", "type": "string"}},
            {"kind": "item_update", "collection": "article", "key": id,
             "data": {"subtitle": "World"}}
        ]}),
    )
    .await;
    assert_eq!(p["decision"]["outcome"], "auto_apply", "{p}");
    assert_eq!(
        (p["status"].clone(), p["applied"].clone()),
        (json!("applied"), json!(true)),
        "{p}"
    );
    let (s, b) = env.admin.get(&format!("/items/article/{id}")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["subtitle"], "World", "{b}");
    let cs = p["id"].as_str().unwrap();
    let log = activity(&env, &format!("change_set={cs}")).await;
    assert_eq!(
        actions(&log),
        vec![
            "change_set.apply",
            "change_set.propose",
            "item.update",
            "schema.apply"
        ],
        "{log:?}"
    );
    for e in &log {
        assert_eq!(e["actor"]["kind"], "agent", "{e}");
        assert_eq!(e["actor"]["id"], agent_id.as_str(), "{e}");
    }
    let apply = log
        .iter()
        .find(|e| e["action"] == "change_set.apply")
        .unwrap();
    assert_eq!(apply["summary"]["auto"], true, "{apply}");

    // Annotations go through change sets too (metadata only: instant).
    let p = ok(
        &bot,
        "propose_changes",
        json!({"title": "Document subtitle", "ops": [
            {"kind": "schema", "action": "update_field", "collection": "article", "field": "subtitle",
             "patch": {"description": "Shown under the title", "agent_hint": "One short line"}},
            {"kind": "schema", "action": "update_collection", "collection": "article",
             "patch": {"description": "News articles"}}
        ]}),
    )
    .await;
    assert_eq!(p["status"], "applied", "{p}");
    let d = ok(
        &bot,
        "describe_collection",
        json!({"collection": "article"}),
    )
    .await;
    assert_eq!(d["description"], "News articles", "{d}");
    let sub = d["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "subtitle")
        .unwrap_or_else(|| panic!("{d}"));
    assert_eq!(sub["description"], "Shown under the title", "{d}");
    assert_eq!(sub["agent_hint"], "One short line", "{d}");

    // Dropping the field is destructive: a person approves, at every level.
    let p = ok(
        &bot,
        "propose_changes",
        json!({"title": "Drop subtitle", "ops": [
            {"kind": "schema", "action": "drop_field", "collection": "article", "field": "subtitle"}
        ]}),
    )
    .await;
    assert_eq!(p["status"], "proposed", "{p}");
    assert_eq!(p["applied"], false, "{p}");
    assert_eq!(p["decision"]["outcome"], "needs_approval", "{p}");
    assert_eq!(p["risk"], "destructive", "{p}");
    let reasons = p["decision"]["reasons"].to_string();
    assert!(reasons.contains("destructive"), "{reasons}");
    let (_, b) = env.admin.get(&format!("/items/article/{id}")).await;
    assert_eq!(b["data"]["subtitle"], "World", "still there: {b}");
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_non_admin_agents_schema_change_needs_a_human_administrator() {
    let env = Env::new().await;
    env.article_collection().await;
    let role = env.role("editor").await;
    env.permissions(
        &role,
        json!([{"collection": "article", "action": "read"},
               {"collection": "article", "action": "create"}]),
    )
    .await;
    let (owner_id, owner) = env.user("ed", Some(&role)).await;
    // Highest level, but neither the owner nor the agent is an administrator.
    let (agent_id, _, bot) = agent(
        &env,
        json!({"name": "helper", "owner_user_id": owner_id, "autonomy_level": "publish"}),
    )
    .await;

    let p = ok(
        &bot,
        "propose_changes",
        json!({"title": "Notes", "ops": [
            {"kind": "schema", "action": "create_collection", "name": "notes",
             "fields": [{"name": "text", "type": "text"}]}
        ]}),
    )
    .await;
    assert_eq!(p["status"], "proposed", "{p}");
    assert_eq!(p["decision"]["outcome"], "needs_approval", "{p}");
    assert_eq!(p["plan"]["permitted"], true, "{p}");
    assert_eq!(
        p["plan"]["ops"][0]["permission"]["needs_approver"], true,
        "{p}"
    );
    let id = p["id"].as_str().unwrap().to_string();

    // The owner sees the set their agent proposed but cannot approve it.
    let (s, b) = owner.get(&format!("/change-sets/{id}")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["author"]["id"], agent_id.as_str(), "{b}");
    let (s, _) = owner
        .post(&format!("/change-sets/{id}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (_, b) = owner.get("/change-sets").await;
    assert_eq!(b["data"][0]["id"], id.as_str(), "{b}");

    // A human administrator approves: the schema change runs with the
    // administrator's rights.
    let (s, b) = env
        .admin
        .post(&format!("/change-sets/{id}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "applied", "{b}");
    let (s, b) = env.admin.get("/items/notes").await;
    assert_eq!(s, StatusCode::OK, "{b}");

    // Item writes still use the agent's own scope: it may create articles
    // but not delete them, so a delete is refused at plan time.
    let art = env.article(json!({"title": "Keep"})).await;
    let p = ok(
        &bot,
        "propose_changes",
        json!({"title": "Delete", "ops": [
            {"kind": "item_delete", "collection": "article", "key": art}
        ]}),
    )
    .await;
    assert_eq!(p["decision"]["outcome"], "refused", "{p}");
    assert_eq!(p["status"], "rejected", "{p}");
    // ... and creating within its rights and level applies right away.
    let p = ok(
        &bot,
        "propose_changes",
        json!({"title": "New", "ops": [
            {"kind": "item_create", "collection": "article", "data": {"title": "From the agent"}}
        ]}),
    )
    .await;
    assert_eq!(p["status"], "applied", "{p}");
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_agent_cannot_propose_and_its_pending_sets_do_not_apply() {
    let env = Env::new().await;
    let cap = admin_role(&env).await;
    let (agent_id, _, bot) = agent(&env, json!({"name": "pausable", "cap_role_id": cap})).await;

    // REST works the same way as MCP: the author is the agent.
    let (s, b) = bot
        .post(
            "/change-sets",
            json!({"title": "Tags", "on_behalf_of": uuid::Uuid::new_v4(), "ops": [
                {"kind": "schema", "action": "create_collection", "name": "tags",
                 "fields": [{"name": "label", "type": "string"}]}
            ]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let author = &b["data"]["change_set"]["author"];
    assert_eq!(author["kind"], "agent", "{b}");
    assert_eq!(author["id"], agent_id.as_str(), "{b}");
    let (_, me) = env.admin.get("/users/me").await;
    assert_eq!(
        author["on_behalf_of"], me["data"]["id"],
        "the owner, not the body: {b}"
    );
    let id = b["data"]["change_set"]["id"].as_str().unwrap().to_string();

    let (s, b) = env
        .admin
        .post(&format!("/agents/{agent_id}/pause"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");

    // The paused agent cannot reach MCP (or REST) at all ...
    let r = mcp_raw(
        &bot,
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
               "params": {"name": "propose_changes", "arguments": {"title": "x", "ops": [
                   {"kind": "schema", "action": "drop_collection", "collection": "tags"}]}}}),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let (s, _) = bot.get("/change-sets").await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // ... and what it proposed before is not applied with its owner's rights:
    // approving re-checks the agent and refuses.
    let (s, b) = env
        .admin
        .post(&format!("/change-sets/{id}/approve"), json!({}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"), "{b}");
    let (_, b) = env.admin.get(&format!("/change-sets/{id}")).await;
    assert_eq!(b["data"]["status"], "failed", "{b}");
    let (s, _) = env.admin.get("/items/tags").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    env.cleanup().await;
}
