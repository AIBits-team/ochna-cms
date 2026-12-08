//! ADR-015 against a real PostgreSQL: approval by people who are not
//! administrators (designated approvers, risk classes, separation of duties),
//! and enforced agent budgets (REST and MCP agree, atomic counters, reset,
//! activity log).

mod common;

use axum::{
    body::Body,
    http::{Method, StatusCode},
};
use common::*;
use serde_json::{Value, json};

// ------------------------------------------------------------------ helpers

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

/// A role with the given approval ability (no admin access, app access on).
async fn approver_role(env: &Env, name: &str, level: &str) -> String {
    let (s, b) = env
        .admin
        .post(
            "/roles",
            json!({"name": name, "app_access": true, "approve_change_sets": level}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["approve_change_sets"], level, "{b}");
    b["data"]["id"].as_str().unwrap().to_string()
}

/// An editor role: reads and creates articles, no ability to approve.
async fn editor_role(env: &Env) -> String {
    let role = env.role("editor").await;
    env.permissions(
        &role,
        json!([{"collection": "article", "action": "read"},
               {"collection": "article", "action": "create"}]),
    )
    .await;
    role
}

/// Create an agent as the administrator and mint a token: (agent id, client).
async fn agent(env: &Env, body: Value) -> (String, Client) {
    let (s, b) = env.admin.post("/agents", body).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let id = b["data"]["id"].as_str().unwrap().to_string();
    let (s, t) = env
        .admin
        .post(&format!("/agents/{id}/tokens"), json!({"name": "run"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{t}");
    let secret = t["data"]["token"].as_str().unwrap().to_string();
    (id, Client::bearer(&env.node, secret))
}

fn add_field(collection: &str, name: &str) -> Value {
    json!({"kind": "schema", "action": "add_field", "collection": collection,
           "field": {"name": name, "type": "string"}})
}

async fn propose_mcp(bot: &Client, title: &str, ops: Value) -> Value {
    ok(bot, "propose_changes", json!({"title": title, "ops": ops})).await
}

async fn field_names(c: &Client) -> Vec<String> {
    let (s, b) = c.get("/schema").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    b["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "article")
        .map(|c| {
            c["fields"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["name"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

// --------------------------------------------------------------- approvers

#[tokio::test(flavor = "multi_thread")]
async fn a_designated_approver_who_is_not_an_administrator_approves_and_undoes() {
    let env = Env::new().await;
    env.article_collection().await;
    let editor = editor_role(&env).await;
    let reviewer_role = approver_role(&env, "reviewer", "destructive").await;
    let (owner_id, owner) = env.user("ed", Some(&editor)).await;
    let (reviewer_id, reviewer) = env.user("rev", Some(&reviewer_role)).await;
    let (agent_id, bot) = agent(
        &env,
        json!({"name": "helper", "owner_user_id": owner_id, "autonomy_level": "publish"}),
    )
    .await;

    // /users/me shows who may approve what.
    let (_, me) = reviewer.get("/users/me").await;
    assert_eq!(me["data"]["admin"], false, "{me}");
    assert_eq!(me["data"]["approve_change_sets"], "destructive", "{me}");
    let (_, me) = owner.get("/users/me").await;
    assert_eq!(me["data"]["approve_change_sets"], "none", "{me}");
    let (_, me) = env.admin.get("/users/me").await;
    assert_eq!(me["data"]["approve_change_sets"], "destructive", "{me}");

    // The Editor's agent proposes a new field: instant, needs an approver.
    let p = propose_mcp(
        &bot,
        "Add subtitle",
        json!([add_field("article", "subtitle")]),
    )
    .await;
    assert_eq!(p["status"], "proposed", "{p}");
    assert_eq!(p["risk"], "instant", "{p}");
    let id = p["id"].as_str().unwrap().to_string();

    // The owner sees it but may not approve; abilities say so.
    let (s, b) = owner.get(&format!("/change-sets/{id}")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["abilities"]["approve"]["allowed"], false, "{b}");
    assert_eq!(
        b["data"]["abilities"]["approve"]["code"], "forbidden",
        "{b}"
    );
    let (s, b) = owner
        .post(&format!("/change-sets/{id}/approve"), json!({}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"), "{b}");

    // The agent itself never approves.
    let (s, _) = bot
        .post(&format!("/change-sets/{id}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // The reviewer sees the set (REST list, REST get, MCP get) without being
    // its author or an administrator.
    let (_, b) = reviewer.get("/change-sets?status=proposed").await;
    assert_eq!(b["data"][0]["id"], id.as_str(), "{b}");
    assert_eq!(b["data"][0]["abilities"]["approve"]["allowed"], true, "{b}");
    let got = ok(&reviewer, "get_change_set", json!({"id": id})).await;
    assert_eq!(got["change_set"]["id"], id.as_str(), "{got}");
    let listed = ok(&reviewer, "list_change_sets", json!({"status": "proposed"})).await;
    assert_eq!(listed["change_sets"][0]["id"], id.as_str(), "{listed}");
    // Another editor without the ability does not see it, on either protocol.
    let (_, other) = env.user("other", Some(&editor)).await;
    let (s, _) = other.get(&format!("/change-sets/{id}")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (v, err) = tool(&other, "get_change_set", json!({"id": id})).await;
    assert!(err && v["error"]["code"] == "not_found", "{v}");

    // The reviewer approves: the field is live and the author's scope
    // governed item writes (none here).
    let (s, b) = reviewer
        .post(&format!("/change-sets/{id}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "applied", "{b}");
    assert_eq!(b["data"]["decided_by"], reviewer_id.as_str(), "{b}");
    assert!(field_names(&env.admin).await.contains(&"subtitle".into()));
    assert!(field_names(&reviewer).await.contains(&"subtitle".into()));

    // The activity trail is readable by the reviewer (not an administrator).
    let (s, b) = reviewer.get(&format!("/change-sets/{id}/activity")).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let acts: Vec<&str> = b["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    for a in [
        "change_set.propose",
        "change_set.approve",
        "change_set.apply",
        "schema.apply",
    ] {
        assert!(acts.contains(&a), "{a} missing in {acts:?}");
    }
    let approve = b["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["action"] == "change_set.approve")
        .unwrap();
    assert_eq!(approve["actor"]["id"], reviewer_id.as_str(), "{approve}");
    // ... but /activity itself stays administrator-only.
    let (s, _) = reviewer.get("/activity").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = other.get(&format!("/change-sets/{id}/activity")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let _ = agent_id;

    // Undo from the same screen: dropping what the set added is destructive;
    // a `destructive` approver applies it at once.
    let (s, b) = reviewer
        .post(&format!("/change-sets/{id}/undo"), json!({}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["applied"], true, "{b}");
    assert!(!field_names(&env.admin).await.contains(&"subtitle".into()));
    let (_, b) = reviewer.get(&format!("/change-sets/{id}")).await;
    assert_eq!(b["data"]["status"], "undone", "{b}");
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_ability_is_scoped_by_risk_class() {
    let env = Env::new().await;
    env.article_collection().await;
    let editor = editor_role(&env).await;
    let (owner_id, _owner) = env.user("ed", Some(&editor)).await;
    let (_, bot) = agent(
        &env,
        json!({"name": "helper", "owner_user_id": owner_id, "autonomy_level": "publish"}),
    )
    .await;
    let r_instant = approver_role(&env, "r-instant", "instant").await;
    let r_rewrite = approver_role(&env, "r-rewrite", "rewrite").await;
    let (_, instant) = env.user("i", Some(&r_instant)).await;
    let (_, rewrite) = env.user("r", Some(&r_rewrite)).await;

    // instant: both may approve.
    let p = propose_mcp(&bot, "Add a", json!([add_field("article", "a")])).await;
    let a = p["id"].as_str().unwrap().to_string();
    // rewrite: changing a column's type.
    let p = propose_mcp(
        &bot,
        "Widen views",
        json!([{"kind": "schema", "action": "update_field", "collection": "article",
                "field": "views", "patch": {"type": "bigint"}}]),
    )
    .await;
    assert_eq!(p["risk"], "rewrite", "{p}");
    let b_id = p["id"].as_str().unwrap().to_string();
    // destructive: dropping a field.
    let p = propose_mcp(
        &bot,
        "Drop secret",
        json!([{"kind": "schema", "action": "drop_field", "collection": "article", "field": "secret"}]),
    )
    .await;
    assert_eq!(p["risk"], "destructive", "{p}");
    let c_id = p["id"].as_str().unwrap().to_string();

    // The `instant` approver: only the instant set.
    for id in [&b_id, &c_id] {
        let (_, v) = instant.get(&format!("/change-sets/{id}")).await;
        assert_eq!(v["data"]["abilities"]["approve"]["allowed"], false, "{v}");
        assert_eq!(
            v["data"]["abilities"]["approve"]["code"], "approval_level_too_low",
            "{v}"
        );
        let (s, b) = instant
            .post(&format!("/change-sets/{id}/approve"), json!({}))
            .await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::FORBIDDEN, "approval_level_too_low"),
            "{b}"
        );
    }
    // The `rewrite` approver: instant and rewrite, not destructive.
    let (s, b) = rewrite
        .post(&format!("/change-sets/{b_id}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = rewrite
        .post(&format!("/change-sets/{c_id}/approve"), json!({}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::FORBIDDEN, "approval_level_too_low"),
        "{b}"
    );
    let (s, b) = instant
        .post(&format!("/change-sets/{a}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    // The destructive one is still waiting; an administrator may approve it.
    let (_, v) = env.admin.get(&format!("/change-sets/{c_id}")).await;
    assert_eq!(v["data"]["status"], "proposed", "{v}");
    let (s, _) = env
        .admin
        .post(&format!("/change-sets/{c_id}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK);
    // An approver may reject what they cannot approve.
    let p = propose_mcp(
        &bot,
        "Drop body",
        json!([{"kind": "schema", "action": "drop_field", "collection": "article", "field": "body"}]),
    )
    .await;
    let d = p["id"].as_str().unwrap().to_string();
    let (s, b) = instant
        .post(
            &format!("/change-sets/{d}/reject"),
            json!({"note": "keep it"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "rejected", "{b}");

    // An `instant` approver's undo of an instant set is left proposed
    // (the undo drops a field: destructive), for someone with enough rights.
    let (s, b) = instant
        .post(&format!("/change-sets/{a}/undo"), json!({}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["applied"], false, "{b}");
    assert_eq!(b["data"]["change_set"]["status"], "proposed", "{b}");
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn separation_of_duties_and_the_fixed_rules_hold() {
    let env = Env::new().await;
    env.article_collection().await;
    // The same person owns an agent and is a designated approver.
    let role = approver_role(&env, "lead", "destructive").await;
    env.permissions(
        &role,
        json!([{"collection": "article", "action": "read"},
               {"collection": "article", "action": "create"}]),
    )
    .await;
    let (lead_id, lead) = env.user("lead", Some(&role)).await;
    let (_, second) = env.user("second", Some(&role)).await;
    let (_, bot) = agent(
        &env,
        json!({"name": "leads-agent", "owner_user_id": lead_id, "autonomy_level": "publish"}),
    )
    .await;

    // Their agent's proposal: they cannot approve it, another approver can.
    let p = propose_mcp(&bot, "Add x", json!([add_field("article", "x")])).await;
    let id = p["id"].as_str().unwrap().to_string();
    let (_, v) = lead.get(&format!("/change-sets/{id}")).await;
    assert_eq!(v["data"]["abilities"]["approve"]["allowed"], false, "{v}");
    assert_eq!(
        v["data"]["abilities"]["approve"]["code"], "separation_of_duties",
        "{v}"
    );
    let (s, b) = lead
        .post(&format!("/change-sets/{id}/approve"), json!({}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::FORBIDDEN, "separation_of_duties")
    );
    // They may still withdraw it.
    let (s, _) = lead
        .post(&format!("/change-sets/{id}/reject"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK);

    // Their own proposal as a person: same rule.
    let (s, b) = lead
        .post(
            "/change-sets",
            json!({"title": "Mine", "ops": [
                {"kind": "item_create", "collection": "article", "data": {"title": "t"}}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let mine = b["data"]["change_set"]["id"].as_str().unwrap().to_string();
    let (s, b) = lead
        .post(&format!("/change-sets/{mine}/approve"), json!({}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::FORBIDDEN, "separation_of_duties")
    );
    let (s, b) = second
        .post(&format!("/change-sets/{mine}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(env.article_count().await, 1);

    // The agent's set, approved by the other approver.
    let p = propose_mcp(&bot, "Add y", json!([add_field("article", "y")])).await;
    let id = p["id"].as_str().unwrap().to_string();
    let (s, _) = second
        .post(&format!("/change-sets/{id}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK);

    // Undoing is not self-approval: the author of an applied set may undo it
    // (an undo only reverses what was approved).
    let (s, b) = lead
        .post(&format!("/change-sets/{id}/undo"), json!({}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["applied"], true, "{b}");

    // Permission changes always need an administrator, whatever the ability.
    let (s, b) = env
        .admin
        .post(
            "/change-sets",
            json!({"title": "Open up", "ops": [
                {"kind": "permission", "role": null,
                 "permissions": [{"collection": "article", "action": "read"}]}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let perm = b["data"]["change_set"]["id"].as_str().unwrap().to_string();
    let (s, b) = second
        .post(&format!("/change-sets/{perm}/approve"), json!({}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::FORBIDDEN, "approval_level_too_low"),
        "{b}"
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn roles_api_validates_and_reports_the_ability() {
    let env = Env::new().await;
    let r = approver_role(&env, "rev", "instant").await;
    let (s, b) = env
        .admin
        .patch(
            &format!("/roles/{r}"),
            json!({"approve_change_sets": "rewrite"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["approve_change_sets"], "rewrite", "{b}");
    let (s, _) = env
        .admin
        .patch(
            &format!("/roles/{r}"),
            json!({"approve_change_sets": "everything"}),
        )
        .await;
    assert!(s.is_client_error(), "{s}");
    let (_, list) = env.admin.get("/roles").await;
    assert!(
        list["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["approve_change_sets"].is_string()),
        "{list}"
    );
    // The ability lives in the role: demoting it takes effect at once.
    let (_, u) = env.user("u", Some(&r)).await;
    assert_eq!(
        u.get("/users/me").await.1["data"]["approve_change_sets"],
        "rewrite"
    );
    env.admin
        .patch(
            &format!("/roles/{r}"),
            json!({"approve_change_sets": "none"}),
        )
        .await;
    assert_eq!(
        u.get("/users/me").await.1["data"]["approve_change_sets"],
        "none"
    );
    env.cleanup().await;
}

// ----------------------------------------------------------------- budgets

fn budget_details(e: &Value) -> Value {
    json!({"code": e["code"], "budget": e["details"]["budget"],
           "limit": e["details"]["limit"], "used": e["details"]["used"]})
}

fn item_op(title: &str) -> Value {
    json!({"kind": "item_create", "collection": "article", "data": {"title": title}})
}

async fn rest_propose(bot: &Client, title: &str) -> (StatusCode, Value) {
    bot.post(
        "/change-sets",
        json!({"title": title, "ops": [item_op(title)]}),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn proposals_are_budgeted_and_rest_and_mcp_share_the_counter() {
    let env = Env::new().await;
    env.article_collection().await;
    let editor = editor_role(&env).await;
    let (owner_id, owner) = env.user("ed", Some(&editor)).await;
    let (agent_id, bot) = agent(
        &env,
        json!({"name": "capped", "owner_user_id": owner_id, "max_runs_per_day": 3}),
    )
    .await;

    // Two over REST, one over MCP: the budget is one counter.
    assert_eq!(rest_propose(&bot, "one").await.0, StatusCode::CREATED);
    assert_eq!(rest_propose(&bot, "two").await.0, StatusCode::CREATED);
    let p = propose_mcp(&bot, "three", json!([item_op("three")])).await;
    assert_eq!(p["status"], "proposed", "{p}");

    // The fourth is refused on both protocols with the same error.
    let (s, rest) = rest_propose(&bot, "four").await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{rest}");
    assert_eq!(code(&rest), "agent_budget_exceeded", "{rest}");
    let (mcp, is_err) = tool(
        &bot,
        "propose_changes",
        json!({"title": "five", "ops": [item_op("five")]}),
    )
    .await;
    assert!(is_err, "{mcp}");
    assert_eq!(mcp["error"]["status"], 429, "{mcp}");
    assert_eq!(
        budget_details(&mcp["error"]),
        budget_details(&rest["error"])
    );
    assert_eq!(
        budget_details(&rest["error"]),
        json!({"code": "agent_budget_exceeded", "budget": "max_runs_per_day",
               "limit": 3, "used": 3})
    );
    assert!(rest["error"]["details"]["resets_at"].is_string(), "{rest}");
    assert!(rest["error"]["details"]["retry_after"].as_i64().unwrap() >= 1);
    // Undo requested by the agent is a proposal too.
    let (s, b) = bot
        .post(
            &format!("/change-sets/{}/undo", p["id"].as_str().unwrap()),
            json!({}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::TOO_MANY_REQUESTS, "agent_budget_exceeded")
    );
    // Reads are not proposals.
    ok(&bot, "describe_schema", json!({})).await;

    // Visible to administrators and to the owner, with the numbers.
    let (_, a) = env.admin.get(&format!("/agents/{agent_id}")).await;
    assert_eq!(a["data"]["max_runs_per_day"], 3, "{a}");
    assert_eq!(a["data"]["usage"]["proposals"], 3, "{a}");
    assert_eq!(a["data"]["usage"]["proposals_denied"], 3, "{a}");
    assert!(a["data"]["usage"]["resets_at"].is_string(), "{a}");
    let (s, mine) = owner.get("/agents/mine").await;
    assert_eq!(s, StatusCode::OK, "{mine}");
    assert_eq!(mine["data"][0]["id"], agent_id.as_str(), "{mine}");
    assert_eq!(mine["data"][0]["usage"]["proposals"], 3, "{mine}");
    // An agent token cannot list agents; other people see none of someone
    // else's.
    assert_eq!(bot.get("/agents/mine").await.0, StatusCode::FORBIDDEN);
    let (_, other) = env.user("other", Some(&editor)).await;
    assert_eq!(other.get("/agents/mine").await.1["data"], json!([]));

    // The refusals are in the activity log, once for the first of the day.
    let (_, log) = env
        .admin
        .get("/activity?action=agent.budget_exceeded")
        .await;
    let rows = log["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{log}");
    assert_eq!(rows[0]["actor"]["kind"], "agent", "{log}");
    assert_eq!(rows[0]["actor"]["id"], agent_id.as_str(), "{log}");
    assert_eq!(rows[0]["item"], agent_id.as_str(), "{log}");
    assert_eq!(rows[0]["summary"]["budget"], "max_runs_per_day", "{log}");
    assert_eq!(rows[0]["summary"]["limit"], 3, "{log}");

    // A new UTC day is a new counter: no job, no manual reset.
    let pool = env.db.pool(2).await;
    sqlx::query("UPDATE ochna_agent_usage SET day = day - 1")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(rest_propose(&bot, "tomorrow").await.0, StatusCode::CREATED);
    let (_, a) = env.admin.get(&format!("/agents/{agent_id}")).await;
    assert_eq!(a["data"]["usage"]["proposals"], 1, "{a}");

    // Raising the budget takes effect at once; clearing it removes the limit.
    let (s, _) = env
        .admin
        .patch(
            &format!("/agents/{agent_id}"),
            json!({"max_runs_per_day": 5}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    for i in 0..4 {
        assert_eq!(
            rest_propose(&bot, &format!("more{i}")).await.0,
            StatusCode::CREATED
        );
    }
    assert_eq!(
        rest_propose(&bot, "over").await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    env.admin
        .patch(
            &format!("/agents/{agent_id}"),
            json!({"max_runs_per_day": null}),
        )
        .await;
    assert_eq!(rest_propose(&bot, "free").await.0, StatusCode::CREATED);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_calls_are_budgeted_over_mcp() {
    let env = Env::new().await;
    env.article_collection().await;
    let editor = editor_role(&env).await;
    let (owner_id, _) = env.user("ed", Some(&editor)).await;
    let (agent_id, bot) = agent(
        &env,
        json!({"name": "chatty", "owner_user_id": owner_id, "max_tool_calls_per_day": 3}),
    )
    .await;
    for _ in 0..3 {
        ok(&bot, "describe_schema", json!({})).await;
    }
    let (v, is_err) = tool(&bot, "count_items", json!({"collection": "article"})).await;
    assert!(is_err, "{v}");
    assert_eq!(v["error"]["code"], "agent_budget_exceeded", "{v}");
    assert_eq!(v["error"]["status"], 429, "{v}");
    assert_eq!(
        v["error"]["details"]["budget"], "max_tool_calls_per_day",
        "{v}"
    );
    assert_eq!(v["error"]["details"]["limit"], 3, "{v}");
    // REST is not an MCP tool call: the same agent still reads over REST
    // (its permissions allow it) and may propose.
    assert_eq!(bot.get("/items/article").await.0, StatusCode::OK);
    assert_eq!(rest_propose(&bot, "rest").await.0, StatusCode::CREATED);
    let (_, a) = env.admin.get(&format!("/agents/{agent_id}")).await;
    assert_eq!(a["data"]["usage"]["tool_calls"], 3, "{a}");
    assert_eq!(a["data"]["usage"]["tool_calls_denied"], 1, "{a}");
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_budget_of_zero_refuses_everything_and_people_have_no_budget() {
    let env = Env::new().await;
    env.article_collection().await;
    let editor = editor_role(&env).await;
    let (owner_id, owner) = env.user("ed", Some(&editor)).await;
    let (_, bot) = agent(
        &env,
        json!({"name": "frozen", "owner_user_id": owner_id,
               "max_runs_per_day": 0, "max_tool_calls_per_day": 0}),
    )
    .await;
    assert_eq!(
        rest_propose(&bot, "x").await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    let (v, err) = tool(&bot, "describe_schema", json!({})).await;
    assert!(err && v["error"]["code"] == "agent_budget_exceeded", "{v}");
    // The owner, with the same rights, is not budgeted (nor is an
    // unlimited agent: it just counts).
    for i in 0..3 {
        assert_eq!(
            rest_propose(&owner, &format!("p{i}")).await.0,
            StatusCode::CREATED
        );
        ok(&owner, "describe_schema", json!({})).await;
    }
    let (_, free) = agent(&env, json!({"name": "free", "owner_user_id": owner_id})).await;
    for i in 0..3 {
        assert_eq!(
            rest_propose(&free, &format!("f{i}")).await.0,
            StatusCode::CREATED
        );
    }
    // Negative budgets are rejected.
    let (s, _) = env
        .admin
        .post(
            "/agents",
            json!({"name": "bad", "max_tool_calls_per_day": -1}),
        )
        .await;
    assert!(s.is_client_error(), "{s}");
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_proposals_never_overshoot_the_budget() {
    let env = Env::new().await;
    env.article_collection().await;
    let editor = editor_role(&env).await;
    let (owner_id, _) = env.user("ed", Some(&editor)).await;
    let (agent_id, bot) = agent(
        &env,
        json!({"name": "racer", "owner_user_id": owner_id, "max_runs_per_day": 5}),
    )
    .await;
    let mut tasks = Vec::new();
    for i in 0..24 {
        let bot = bot.clone();
        tasks.push(tokio::spawn(async move {
            rest_propose(&bot, &format!("race{i}")).await.0
        }));
    }
    let mut created = 0;
    let mut refused = 0;
    for t in tasks {
        match t.await.unwrap() {
            StatusCode::CREATED => created += 1,
            StatusCode::TOO_MANY_REQUESTS => refused += 1,
            other => panic!("unexpected {other}"),
        }
    }
    assert_eq!((created, refused), (5, 19));
    let (_, a) = env.admin.get(&format!("/agents/{agent_id}")).await;
    assert_eq!(a["data"]["usage"]["proposals"], 5, "{a}");
    assert_eq!(a["data"]["usage"]["proposals_denied"], 19, "{a}");
    // A runaway agent does not flood the log: first refusal only (19 < 100).
    let (_, log) = env
        .admin
        .get("/activity?action=agent.budget_exceeded")
        .await;
    assert_eq!(log["data"].as_array().unwrap().len(), 1, "{log}");
    env.cleanup().await;
}

// ------------------------------------------------------------ list filters

#[tokio::test(flavor = "multi_thread")]
async fn the_list_filters_by_risk_person_and_agent_and_names_the_author() {
    let env = Env::new().await;
    env.article_collection().await;
    let editor = editor_role(&env).await;
    let reviewer_role = approver_role(&env, "reviewer", "instant").await;
    let (a_id, _) = env.user("a", Some(&editor)).await;
    let (b_id, _) = env.user("b", Some(&editor)).await;
    let (_, reviewer) = env.user("rev", Some(&reviewer_role)).await;
    let (agent_a, bot_a) = agent(&env, json!({"name": "assistant-a", "owner_user_id": a_id})).await;
    let (_, bot_b) = agent(&env, json!({"name": "assistant-b", "owner_user_id": b_id})).await;
    propose_mcp(&bot_a, "Add one", json!([add_field("article", "one")])).await;
    propose_mcp(
        &bot_b,
        "Drop secret",
        json!([{"kind": "schema", "action": "drop_field", "collection": "article", "field": "secret"}]),
    )
    .await;

    let titles = |b: &Value| -> Vec<String> {
        b["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["title"].as_str().unwrap().to_string())
            .collect()
    };
    let (_, all) = reviewer.get("/change-sets").await;
    assert_eq!(titles(&all).len(), 2, "{all}");
    let (_, r) = reviewer.get("/change-sets?risk=destructive").await;
    assert_eq!(titles(&r), ["Drop secret"], "{r}");
    let (_, r) = reviewer.get("/change-sets?risk=instant").await;
    assert_eq!(titles(&r), ["Add one"], "{r}");
    let (_, r) = reviewer.get(&format!("/change-sets?agent={agent_a}")).await;
    assert_eq!(titles(&r), ["Add one"], "{r}");
    let (_, r) = reviewer.get(&format!("/change-sets?author={b_id}")).await;
    assert_eq!(titles(&r), ["Drop secret"], "{r}");
    let (s, _) = reviewer.get("/change-sets?risk=wild").await;
    assert!(s.is_client_error(), "{s}");
    // Who asked, in words, without listing users.
    let one = all["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["title"] == "Add one")
        .unwrap();
    assert_eq!(one["author_name"], "assistant-a", "{one}");
    assert!(
        one["on_behalf_of_name"].as_str().unwrap().starts_with("a"),
        "{one}"
    );
    env.cleanup().await;
}
