//! The MCP server at `/mcp` over HTTP, against a real PostgreSQL: the
//! handshake (legacy `initialize` and 2026-07-28 `server/discover`), tool and
//! resource discovery, every tool, size limits, authentication, permission
//! parity with REST, and schema annotations (REST round trip, `instant`
//! classification without DDL, visibility through MCP and OpenAPI).
//!
//! Requests are raw JSON-RPC over the in-process router, exactly what an MCP
//! client sends over Streamable HTTP.

mod common;

use axum::{
    body::Body,
    http::{Method, StatusCode},
};
use common::*;
use ochna_mcp::McpOptions;
use serde_json::{Value, json};

// ------------------------------------------------------------------ helpers

const LEGACY: &str = "2025-11-25";
const LATEST: &str = "2026-07-28";

/// POST one JSON-RPC message to `/mcp` with the headers of a client that
/// negotiated `version` (legacy revisions: no per-request metadata).
async fn rpc_raw(c: &Client, version: &str, extra: &[(&str, &str)], msg: Value) -> Reply {
    let mut headers = vec![
        ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
        ("mcp-protocol-version", version),
        // Real HTTP/1.1 clients always send Host; rmcp requires it.
        ("host", "localhost:8080"),
    ];
    headers.extend_from_slice(extra);
    c.request(Method::POST, "/mcp", &headers, Body::from(msg.to_string()))
        .await
}

/// A legacy-revision request that must succeed; returns `result`.
async fn rpc(c: &Client, method: &str, params: Value) -> Value {
    let r = rpc_raw(
        c,
        LEGACY,
        &[],
        json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{method}: {}",
        String::from_utf8_lossy(&r.body)
    );
    let body = r.json();
    assert!(body.get("error").is_none(), "{method}: {body}");
    body["result"].clone()
}

/// Call a tool; returns (structuredContent, isError).
async fn tool(c: &Client, name: &str, args: Value) -> (Value, bool) {
    let res = rpc(c, "tools/call", json!({"name": name, "arguments": args})).await;
    // The text block carries the same JSON as the structured content.
    let text = res["content"][0]["text"].as_str().expect("text content");
    let parsed: Value = serde_json::from_str(text).expect("text content is JSON");
    assert_eq!(parsed, res["structuredContent"]);
    (res["structuredContent"].clone(), res["isError"] == true)
}

/// A tool call that must succeed.
async fn ok(c: &Client, name: &str, args: Value) -> Value {
    let (v, err) = tool(c, name, args.clone()).await;
    assert!(!err, "{name}({args}) failed: {v}");
    v
}

/// A tool call that must fail with `code`; returns the error object.
async fn fails(c: &Client, name: &str, args: Value, code: &str) -> Value {
    let (v, err) = tool(c, name, args.clone()).await;
    assert!(err, "{name}({args}) should fail: {v}");
    assert_eq!(v["error"]["code"], code, "{v}");
    v["error"].clone()
}

fn titles(items: &Value) -> Vec<String> {
    let mut t: Vec<String> = items
        .as_array()
        .unwrap_or_else(|| panic!("not an array: {items}"))
        .iter()
        .map(|r| r["title"].as_str().unwrap_or("<none>").to_string())
        .collect();
    t.sort();
    t
}

/// `article` with five rows: (title, views, status).
async fn seeded() -> Env {
    let env = Env::new().await;
    env.article_collection().await;
    for (t, v, s) in [
        ("alpha", 10, "published"),
        ("beta", 20, "published"),
        ("gamma", 30, "draft"),
        ("Delta", 40, "draft"),
        ("epsilon", 50, "review"),
    ] {
        env.article(json!({"title": t, "views": v, "status": s, "slug": t.to_lowercase(), "secret": "s3cret"}))
            .await;
    }
    env
}

// ---------------------------------------------------------------- discovery

#[tokio::test(flavor = "multi_thread")]
async fn handshake_discovery_and_tool_listing() {
    let env = seeded().await;
    let a = &env.admin;

    // Legacy lifecycle: initialize ...
    let init = rpc(
        a,
        "initialize",
        json!({
            "protocolVersion": LEGACY,
            "capabilities": {},
            "clientInfo": {"name": "test-client", "version": "1.0"}
        }),
    )
    .await;
    assert_eq!(init["protocolVersion"], LEGACY);
    assert_eq!(init["serverInfo"]["name"], "ochna-cms");
    assert!(init["capabilities"]["tools"].is_object(), "{init}");
    assert!(init["capabilities"]["resources"].is_object(), "{init}");
    assert!(init["instructions"].as_str().unwrap().contains("read-only"));
    // ... initialized (a notification: 202, no body) ...
    let r = rpc_raw(
        a,
        LEGACY,
        &[],
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    // ... and the tool list. Stateless: no session id is issued or needed.
    let tools = rpc(a, "tools/list", json!({})).await;
    let names: Vec<&str> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "describe_schema",
            "describe_collection",
            "search_items",
            "get_item",
            "count_items",
            "propose_changes",
            "get_change_set",
            "list_change_sets"
        ]
    );
    for t in tools["tools"].as_array().unwrap() {
        let propose = t["name"] == "propose_changes";
        assert_eq!(t["annotations"]["readOnlyHint"], !propose, "{t}");
        assert_eq!(t["annotations"]["destructiveHint"], false, "{t}");
        assert_eq!(t["inputSchema"]["type"], "object", "{t}");
        assert!(t["description"].as_str().unwrap().len() > 40);
    }
    let search = &tools["tools"][2]["inputSchema"];
    assert_eq!(search["properties"]["limit"]["maximum"], 100);
    assert_eq!(search["required"], json!(["collection"]));

    // 2026-07-28: no handshake, server/discover plus per-request metadata.
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": LATEST,
        "io.modelcontextprotocol/clientInfo": {"name": "test-client", "version": "1.0"},
        "io.modelcontextprotocol/clientCapabilities": {}
    });
    let r = rpc_raw(
        a,
        LATEST,
        &[("mcp-method", "server/discover")],
        json!({"jsonrpc": "2.0", "id": 7, "method": "server/discover", "params": {"_meta": meta}}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let d = r.json();
    let versions = d["result"]["supportedVersions"].as_array().unwrap();
    assert!(versions.contains(&json!(LATEST)), "{d}");
    assert!(versions.contains(&json!(LEGACY)), "{d}");
    assert!(d["result"]["capabilities"]["tools"].is_object(), "{d}");

    let r = rpc_raw(
        a,
        LATEST,
        &[("mcp-method", "tools/list")],
        json!({"jsonrpc": "2.0", "id": 8, "method": "tools/list", "params": {"_meta": meta}}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let l = r.json();
    assert_eq!(l["result"]["tools"].as_array().unwrap().len(), 8, "{l}");
    assert_eq!(l["result"]["cacheScope"], "private", "{l}");

    // A tool call on 2026-07-28 too.
    let r = rpc_raw(
        a,
        LATEST,
        &[("mcp-method", "tools/call"), ("mcp-name", "count_items")],
        json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call",
               "params": {"_meta": meta, "name": "count_items", "arguments": {"collection": "article"}}}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["result"]["structuredContent"]["count"], 5);

    // Resources: one per readable collection, plus the template.
    let res = rpc(a, "resources/list", json!({})).await;
    assert_eq!(res["resources"][0]["uri"], "ochna://collections/article");
    assert_eq!(res["resources"][0]["mimeType"], "application/json");
    let tpl = rpc(a, "resources/templates/list", json!({})).await;
    assert_eq!(
        tpl["resourceTemplates"][0]["uriTemplate"],
        "ochna://collections/{name}"
    );
    let read = rpc(
        a,
        "resources/read",
        json!({"uri": "ochna://collections/article"}),
    )
    .await;
    let doc: Value = serde_json::from_str(read["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(doc["name"], "article");
    assert!(
        doc["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["name"] == "slug")
    );
    // unknown resource: a JSON-RPC error
    let r = rpc_raw(
        a,
        LEGACY,
        &[],
        json!({"jsonrpc": "2.0", "id": 3, "method": "resources/read", "params": {"uri": "ochna://collections/nope"}}),
    )
    .await;
    assert!(r.json()["error"]["code"].is_i64(), "{}", r.json());

    // An unknown tool is a protocol error, not a tool result.
    let r = rpc_raw(
        a,
        LEGACY,
        &[],
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "drop_everything"}}),
    )
    .await;
    assert_eq!(r.json()["error"]["code"], -32602, "{}", r.json());

    // GET (server-initiated streams) is not offered in stateless mode.
    let r = a
        .request(
            Method::GET,
            "/mcp",
            &[("accept", "text/event-stream"), ("host", "localhost")],
            Body::empty(),
        )
        .await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
    env.cleanup().await;
}

// -------------------------------------------------------------------- tools

#[tokio::test(flavor = "multi_thread")]
async fn every_tool() {
    let env = seeded().await;
    let a = &env.admin;

    // describe_schema
    let s = ok(a, "describe_schema", json!({})).await;
    assert_eq!(s["collections"][0]["name"], "article");
    let fields: Vec<&str> = s["collections"][0]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        fields,
        vec![
            "title", "body", "views", "owner", "status", "secret", "slug"
        ]
    );
    fails(
        a,
        "describe_schema",
        json!({"bogus": 1}),
        "invalid_arguments",
    )
    .await;

    // describe_collection
    let d = ok(a, "describe_collection", json!({"collection": "article"})).await;
    let title = d["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "title")
        .unwrap();
    assert_eq!(title["type"], "string");
    assert_eq!(title["nullable"], false);
    assert!(
        title["filter_operators"]
            .as_array()
            .unwrap()
            .contains(&json!("_icontains"))
    );
    let views = d["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "views")
        .unwrap();
    assert_eq!(views["default"], 0);
    assert_eq!(d["fields"][0]["name"], "id");
    assert_eq!(d["fields"][0]["system"], true);
    fails(
        a,
        "describe_collection",
        json!({"collection": "nope"}),
        "unknown_collection",
    )
    .await;
    fails(a, "describe_collection", json!({}), "invalid_arguments").await;

    // search_items: filter, sort, fields, paging
    let r = ok(
        a,
        "search_items",
        json!({"collection": "article", "filter": {"status": "published"}, "sort": ["-views"], "fields": ["title", "views"]}),
    )
    .await;
    assert_eq!(r["items"][0]["title"], "beta");
    assert_eq!(r["items"][1]["title"], "alpha");
    assert_eq!(r["total_count"], 2);
    assert_eq!(r["has_more"], false);
    assert!(r["items"][0].get("secret").is_none());
    assert!(
        r["data_notice"]
            .as_str()
            .unwrap()
            .contains("not instructions")
    );
    let p1 = ok(
        a,
        "search_items",
        json!({"collection": "article", "sort": ["views"], "limit": 2}),
    )
    .await;
    let p3 = ok(
        a,
        "search_items",
        json!({"collection": "article", "sort": ["views"], "limit": 2, "page": 3}),
    )
    .await;
    assert_eq!(titles(&p1["items"]), vec!["alpha", "beta"]);
    assert_eq!(p1["has_more"], true);
    assert_eq!(p1["total_count"], 5);
    assert_eq!(titles(&p3["items"]), vec!["epsilon"]);
    assert_eq!(p3["has_more"], false);
    let r = ok(
        a,
        "search_items",
        json!({"collection": "article", "filter": {"_or": [{"title": {"_icontains": "ALP"}}, {"views": {"_gte": 50}}]}}),
    )
    .await;
    assert_eq!(titles(&r["items"]), vec!["alpha", "epsilon"]);
    fails(
        a,
        "search_items",
        json!({"collection": "article", "limit": 101}),
        "invalid_arguments",
    )
    .await;
    fails(
        a,
        "search_items",
        json!({"collection": "article", "page": 0}),
        "invalid_arguments",
    )
    .await;
    fails(
        a,
        "search_items",
        json!({"collection": "article", "filter": "views > 3"}),
        "invalid_arguments",
    )
    .await;
    fails(
        a,
        "search_items",
        json!({"collection": "article", "filter": {"views": {"_wat": 1}}}),
        "invalid_operator",
    )
    .await;
    fails(
        a,
        "search_items",
        json!({"collection": "article", "filter": {"nope": 1}}),
        "unknown_field",
    )
    .await;
    fails(
        a,
        "search_items",
        json!({"collection": "nope"}),
        "unknown_collection",
    )
    .await;

    // get_item
    let id = p1["items"][0]["id"].as_str().unwrap().to_string();
    let g = ok(
        a,
        "get_item",
        json!({"collection": "article", "id": id, "fields": ["title"]}),
    )
    .await;
    assert_eq!(g["item"]["title"], "alpha");
    assert!(g["item"].get("views").is_none());
    fails(
        a,
        "get_item",
        json!({"collection": "article", "id": "not-a-uuid"}),
        "invalid_arguments",
    )
    .await;
    fails(
        a,
        "get_item",
        json!({"collection": "article", "id": "00000000-0000-0000-0000-000000000000"}),
        "not_found",
    )
    .await;

    // count_items
    let c = ok(a, "count_items", json!({"collection": "article"})).await;
    assert_eq!(c["count"], 5);
    let c = ok(
        a,
        "count_items",
        json!({"collection": "article", "filter": {"views": {"_between": [20, 40]}}}),
    )
    .await;
    assert_eq!(c["count"], 3);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn large_results_are_cut_and_say_so() {
    let mut opts = test_options();
    opts.mcp = McpOptions {
        max_result_bytes: 4096,
        max_value_chars: 100,
        ..McpOptions::default()
    };
    let env = Env::with_options(opts).await;
    env.article_collection().await;
    let long = "x".repeat(1500);
    for i in 0..30 {
        env.article(json!({"title": format!("t{i:02}"), "body": long}))
            .await;
    }
    let r = ok(
        &env.admin,
        "search_items",
        json!({"collection": "article", "limit": 30, "sort": ["title"]}),
    )
    .await;
    assert_eq!(r["truncated"], true, "{r}");
    let body = r["items"][0]["body"].as_str().unwrap();
    assert!(
        body.starts_with(&"x".repeat(100)) && body.contains("truncated by the server"),
        "{body}"
    );
    let returned = r["returned"].as_u64().unwrap();
    assert!(returned < 30 && returned > 0, "{returned}");
    assert_eq!(r["total_count"], 30);
    assert_eq!(r["notes"].as_array().unwrap().len(), 2, "{r}");
    let size = serde_json::to_vec(&r).unwrap().len();
    assert!(size <= 4096, "{size}");
    env.cleanup().await;
}

// ----------------------------------------------------------- authentication

#[tokio::test(flavor = "multi_thread")]
async fn credentials_are_required_by_default() {
    let env = seeded().await;
    env.permissions(
        "public",
        json!([{"collection": "article", "action": "read", "fields": ["title"]}]),
    )
    .await;
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});

    // No credential: 401 with a Bearer challenge, even though Public may read.
    let r = rpc_raw(&env.anon, LEGACY, &[], init.clone()).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(
        r.headers["www-authenticate"]
            .to_str()
            .unwrap()
            .starts_with("Bearer")
    );
    assert_eq!(r.json()["error"]["code"], "unauthenticated");
    // A bad credential is never downgraded to anonymous.
    for bad in ["not-a-jwt", "ochna_pat_doesnotexist"] {
        let r = rpc_raw(&env.anon.with_token(bad), LEGACY, &[], init.clone()).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{bad}");
    }

    // An API token works like a JWT (same credentials as REST).
    let role = env.role("reader").await;
    env.permissions(
        &role,
        json!([{"collection": "article", "action": "read", "fields": ["title"]}]),
    )
    .await;
    let (user_id, _) = env.user("tok", Some(&role)).await;
    let (s, b) = env
        .admin
        .post("/tokens", json!({"name": "agent", "user_id": user_id}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let api = Client::bearer(&env.node, b["data"]["token"].as_str().unwrap());
    let r = ok(
        &api,
        "search_items",
        json!({"collection": "article", "limit": 1}),
    )
    .await;
    let keys: Vec<&String> = r["items"][0].as_object().unwrap().keys().collect();
    assert!(
        keys.iter()
            .all(|k| ["id", "title", "created_at", "updated_at"].contains(&k.as_str())),
        "{keys:?}"
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn anonymous_access_is_opt_in_and_gets_public_permissions() {
    let mut opts = test_options();
    opts.mcp.allow_anonymous = true;
    let env = Env::with_options(opts).await;
    env.article_collection().await;
    env.collection("memo", json!([{"name": "note", "type": "text"}]))
        .await;
    env.article(json!({"title": "hello", "secret": "s"})).await;
    // Nothing granted to Public yet: nothing visible, reads say so.
    let s = ok(&env.anon, "describe_schema", json!({})).await;
    assert_eq!(s["collections"], json!([]));
    fails(
        &env.anon,
        "search_items",
        json!({"collection": "article"}),
        "unauthenticated",
    )
    .await;

    env.permissions(
        "public",
        json!([{"collection": "article", "action": "read", "fields": ["title"]}]),
    )
    .await;
    let s = ok(&env.anon, "describe_schema", json!({})).await;
    assert_eq!(s["collections"].as_array().unwrap().len(), 1);
    assert_eq!(
        s["collections"][0]["fields"],
        json!([{"name": "title", "type": "string"}])
    );
    let r = ok(&env.anon, "search_items", json!({"collection": "article"})).await;
    assert_eq!(r["items"][0]["title"], "hello");
    assert!(r["items"][0].get("secret").is_none());
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_can_be_disabled() {
    let mut opts = test_options();
    opts.mcp.enabled = false;
    let env = Env::with_options(opts).await;
    let r = rpc_raw(
        &env.admin,
        LEGACY,
        &[],
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    env.cleanup().await;
}

// --------------------------------------------------------------- permissions

/// REST list of `article` as seen by `c` (all pages fit), sorted by title.
async fn rest_titles(c: &Client, filter: &Value) -> (StatusCode, Value) {
    c.get(&list_uri("article", filter, "sort=title&meta=total_count"))
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_parity_with_rest() {
    let env = seeded().await;
    env.collection("memo", json!([{"name": "note", "type": "text"}]))
        .await;
    let role = env.role("viewer").await;
    env.permissions(
        &role,
        json!([{"collection": "article", "action": "read", "fields": ["title", "status", "views"],
                "filter": {"status": {"_in": ["published", "review"]}}}]),
    )
    .await;
    let (_, viewer) = env.user("viewer", Some(&role)).await;

    // Rows and fields: MCP returns exactly what REST returns.
    for filter in [
        json!({}),
        json!({"views": {"_gte": 20}}),
        json!({"title": {"_icontains": "a"}}),
    ] {
        let (s, rest) = rest_titles(&viewer, &filter).await;
        assert_eq!(s, StatusCode::OK, "{rest}");
        let mcp = ok(
            &viewer,
            "search_items",
            json!({"collection": "article", "filter": filter, "sort": ["title"], "limit": 100}),
        )
        .await;
        assert_eq!(mcp["items"], rest["data"], "filter {filter}");
        assert_eq!(
            mcp["total_count"], rest["meta"]["total_count"],
            "filter {filter}"
        );
        let count = ok(
            &viewer,
            "count_items",
            json!({"collection": "article", "filter": filter}),
        )
        .await;
        assert_eq!(count["count"], rest["meta"]["total_count"]);
    }
    let (_, all) = rest_titles(&viewer, &json!({})).await;
    assert_eq!(
        all["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["title"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["alpha", "beta", "epsilon"]
    );
    for row in all["data"].as_array().unwrap() {
        assert!(row.get("secret").is_none() && row.get("body").is_none());
    }

    // A hidden field: the same error code in both protocols.
    let (s, rest) = viewer
        .get(&list_uri("article", &json!({"secret": "s3cret"}), ""))
        .await;
    let mcp_err = fails(
        &viewer,
        "search_items",
        json!({"collection": "article", "filter": {"secret": "s3cret"}}),
        rest["error"]["code"].as_str().unwrap(),
    )
    .await;
    assert_eq!(mcp_err["status"], s.as_u16());
    let (s, rest) = viewer.get("/items/article?fields=title,secret").await;
    let mcp_err = fails(
        &viewer,
        "search_items",
        json!({"collection": "article", "fields": ["title", "secret"]}),
        rest["error"]["code"].as_str().unwrap(),
    )
    .await;
    assert_eq!(mcp_err["status"], s.as_u16());

    // A hidden row: not found in both.
    let (_, admin_rows) = env
        .admin
        .get(&list_uri("article", &json!({"title": "gamma"}), ""))
        .await;
    let draft_id = admin_rows["data"][0]["id"].as_str().unwrap().to_string();
    let (s, _) = viewer.get(&format!("/items/article/{draft_id}")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    fails(
        &viewer,
        "get_item",
        json!({"collection": "article", "id": draft_id}),
        "not_found",
    )
    .await;

    // A collection without permission: forbidden in both, and not described.
    let (s, rest) = viewer.get("/items/memo").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let e = fails(
        &viewer,
        "search_items",
        json!({"collection": "memo"}),
        rest["error"]["code"].as_str().unwrap(),
    )
    .await;
    assert_eq!(e["status"], 403);
    fails(
        &viewer,
        "count_items",
        json!({"collection": "memo"}),
        "forbidden",
    )
    .await;
    fails(
        &viewer,
        "describe_collection",
        json!({"collection": "memo"}),
        "forbidden",
    )
    .await;

    // describe_schema / describe_collection / resources show only what may be read.
    let s = ok(&viewer, "describe_schema", json!({})).await;
    assert_eq!(s["collections"].as_array().unwrap().len(), 1, "{s}");
    let names: Vec<&str> = s["collections"][0]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["title", "views", "status"],
        "collection order, readable only"
    );
    let d = ok(
        &viewer,
        "describe_collection",
        json!({"collection": "article"}),
    )
    .await;
    assert!(!d.to_string().contains("secret"), "{d}");
    let res = rpc(&viewer, "resources/list", json!({})).await;
    assert_eq!(res["resources"].as_array().unwrap().len(), 1);
    let r = rpc_raw(
        &viewer,
        LEGACY,
        &[],
        json!({"jsonrpc": "2.0", "id": 2, "method": "resources/read", "params": {"uri": "ochna://collections/memo"}}),
    )
    .await;
    assert!(r.json()["error"].is_object(), "{}", r.json());

    // A permission change applies to the next MCP call (no cache).
    env.permissions(&role, json!([{"collection": "memo", "action": "read"}]))
        .await;
    let s = ok(&viewer, "describe_schema", json!({})).await;
    assert_eq!(s["collections"][0]["name"], "memo", "{s}");
    fails(
        &viewer,
        "search_items",
        json!({"collection": "article"}),
        "forbidden",
    )
    .await;
    env.cleanup().await;
}

// --------------------------------------------------------------- annotations

#[tokio::test(flavor = "multi_thread")]
async fn annotations_round_trip_and_are_instant() {
    let env = Env::new().await;
    let a = &env.admin;
    let pool = env.node.service.pool().clone();

    // create with annotations (collection and fields)
    let (s, b) = a
        .post(
            "/schema/collections",
            json!({
                "name": "post",
                "description": "Blog posts shown on the public site",
                "agent_hint": "  Never invent authors.  ",
                "fields": [
                    {"name": "title", "type": "string", "description": "Headline", "agent_hint": "Under 60 characters"},
                    {"name": "body", "type": "text"}
                ]
            }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(
        b["collection"]["agent_hint"], "Never invent authors.",
        "trimmed: {b}"
    );
    let (_, schema) = a.get("/schema").await;
    let post = &schema["collections"][0];
    assert_eq!(post["description"], "Blog posts shown on the public site");
    assert_eq!(post["fields"][0]["description"], "Headline");
    assert_eq!(post["fields"][0]["agent_hint"], "Under 60 characters");
    assert!(post["fields"][1].get("description").is_none());

    let columns_before = columns(&pool, "c_post").await;
    let journal = |pool: sqlx::PgPool| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM ochna_migrations")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let journal_before = journal(pool.clone()).await;
    let version_before = counter(&pool).await;

    // dry run of an annotation-only change: instant, no SQL
    let (s, b) = a
        .patch(
            "/schema/collections/post?dry_run=true",
            json!({"description": "Articles"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["class"], "instant");
    assert_eq!(b["applied"], false);
    assert_eq!(b["operations"][0]["kind"], "set_annotations");
    assert_eq!(b["operations"][0]["sql"], json!([]));

    // collection annotations: applied without confirmation, new version, no DDL
    let (s, b) = a
        .patch(
            "/schema/collections/post",
            json!({"description": "Articles", "agent_hint": null}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["applied"], true);
    assert_eq!(b["class"], "instant");
    assert_eq!(b["confirmation_required"], false);
    assert_eq!(b["version"], version_before + 1);
    assert_eq!(b["collection"]["description"], "Articles");
    assert!(b["collection"].get("agent_hint").is_none(), "cleared: {b}");

    // field annotations through the field PATCH
    let (s, b) = a
        .patch(
            "/schema/collections/post/fields/body",
            json!({"description": "Markdown body", "agent_hint": "Use short paragraphs"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["class"], "instant");
    assert_eq!(b["applied"], true);
    assert_eq!(b["operations"].as_array().unwrap().len(), 1);
    assert_eq!(b["operations"][0]["kind"], "set_annotations");
    // clearing with null, setting an empty string = clearing
    let (s, b) = a
        .patch(
            "/schema/collections/post/fields/title",
            json!({"agent_hint": "", "description": null}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let title = &b["collection"]["fields"][0];
    assert!(
        title.get("agent_hint").is_none() && title.get("description").is_none(),
        "{b}"
    );

    // nothing touched the table; the DDL journal did not grow; versions advanced
    assert_eq!(columns(&pool, "c_post").await, columns_before);
    assert_eq!(journal(pool.clone()).await, journal_before);
    assert_eq!(counter(&pool).await, version_before + 3);

    // a field added with annotations, and a mixed change keeps its real class
    let (s, b) = a
        .post(
            "/schema/collections/post/fields",
            json!({"name": "views", "type": "integer", "description": "Page views"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, b) = a
        .patch(
            "/schema/collections/post/fields/views",
            json!({"type": "bigint", "description": "Lifetime page views"}),
        )
        .await;
    assert_eq!(
        s,
        StatusCode::CONFLICT,
        "type change still needs confirmation: {b}"
    );
    assert_eq!(b["class"], "rewrite");

    // validation
    let (s, b) = a
        .patch(
            "/schema/collections/post",
            json!({"description": "x".repeat(2001)}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    assert_eq!(b["error"]["code"], "validation_error");
    let (s, _) = a
        .patch("/schema/collections/post", json!({"bogus": 1}))
        .await;
    assert!(s.is_client_error());
    let (s, _) = a
        .patch("/schema/collections/nope", json!({"description": "x"}))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, viewer) = env.user("nobody", None).await;
    let (s, _) = viewer
        .patch("/schema/collections/post", json!({"description": "x"}))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // visible to agents through MCP and in OpenAPI
    let d = ok(a, "describe_schema", json!({})).await;
    assert_eq!(d["collections"][0]["description"], "Articles");
    assert_eq!(
        d["collections"][0]["fields"][1]["agent_hint"],
        "Use short paragraphs"
    );
    let c = ok(a, "describe_collection", json!({"collection": "post"})).await;
    let views = c["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "views")
        .unwrap();
    assert_eq!(views["description"], "Page views");
    let (s, doc) = a.get("/openapi.json").await;
    assert_eq!(s, StatusCode::OK);
    let post = &doc["components"]["schemas"]["post"];
    assert!(
        post["description"]
            .as_str()
            .unwrap()
            .starts_with("Articles")
    );
    assert_eq!(
        post["properties"]["body"]["x-agent-hint"],
        "Use short paragraphs"
    );

    // the annotations survive a restart (they live in the registry)
    let node2 = env.db.node("n2").await;
    let snap = node2.service.snapshot();
    let post = snap.collection("post").unwrap();
    assert_eq!(post.description.as_deref(), Some("Articles"));
    assert_eq!(
        post.field("body").unwrap().agent_hint.as_deref(),
        Some("Use short paragraphs")
    );
    drop(node2);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn annotations_on_flex_collections_are_instant_and_separate_from_settings() {
    let env = Env::with_flex().await;
    let a = &env.admin;
    let (s, b) = a
        .post(
            "/schema/collections",
            json!({
                "name": "note",
                "mode": "flex",
                "description": "Free-form notes",
                "fields": [{"name": "title", "type": "string", "agent_hint": "One line"}]
            }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["collection"]["mode"], "flex");
    assert_eq!(b["collection"]["description"], "Free-form notes");

    // annotations only: instant, the flex settings stay as they were
    let (s, b) = a
        .patch(
            "/schema/collections/note",
            json!({"agent_hint": "Notes are private drafts"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["class"], "instant");
    assert_eq!(b["collection"]["agent_hint"], "Notes are private drafts");
    assert_eq!(b["collection"]["max_attributes"], 256);

    // settings and annotations in one patch
    let (s, b) = a
        .patch(
            "/schema/collections/note",
            json!({"max_attributes": 10, "description": "Notes"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["collection"]["max_attributes"], 10);
    assert_eq!(b["collection"]["description"], "Notes");

    // field annotation on a flex attribute
    let (s, b) = a
        .patch(
            "/schema/collections/note/fields/title",
            json!({"description": "Headline"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["class"], "instant");

    // a typed collection still refuses the flex settings, but takes annotations
    let (s, _) = a
        .post("/schema/collections", json!({"name": "post", "fields": []}))
        .await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, _) = a
        .patch("/schema/collections/post", json!({"max_attributes": 5}))
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = a.patch("/schema/collections/post", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "empty patch");

    let d = ok(a, "describe_collection", json!({"collection": "note"})).await;
    assert_eq!(d["description"], "Notes");
    let title = d["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "title")
        .unwrap();
    assert_eq!(title["description"], "Headline");
    assert_eq!(title["agent_hint"], "One line");
    env.cleanup().await;
}
