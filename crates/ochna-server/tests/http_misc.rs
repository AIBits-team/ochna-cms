//! Cross-cutting HTTP behaviour: OpenAPI generation, CORS, body limit.

mod common;

use axum::{
    body::Body,
    http::{Method, StatusCode},
};
use common::*;
use ochna_schema::sync::SyncConfig;
use ochna_server::CorsPolicy;
use serde_json::{Value, json};

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("<no error code>")
}

#[tokio::test(flavor = "multi_thread")]
async fn openapi_follows_the_live_schema() {
    let env = Env::new().await;
    let c = &env.admin;

    let r = c
        .request(Method::GET, "/openapi.json", &[], Body::empty())
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers["content-type"], "application/json");
    let doc = r.json();
    assert_eq!(doc["openapi"], "3.1.0");
    assert!(doc["paths"]["/auth/login"]["post"].is_object());
    assert!(doc["paths"]["/users/me"]["get"].is_object());
    assert!(doc["components"]["schemas"]["Error"].is_object());
    assert!(doc["components"]["securitySchemes"]["bearerAuth"].is_object());
    assert!(
        doc["paths"]["/items/article"].is_null(),
        "no collection yet"
    );
    let version0 = doc["x-ochna-schema-version"].as_i64().unwrap();

    // A new collection shows up immediately, with typed schemas.
    env.article_collection().await;
    let (s, doc) = c.get("/openapi.json").await;
    assert_eq!(s, StatusCode::OK);
    assert!(doc["x-ochna-schema-version"].as_i64().unwrap() > version0);
    for (path, ops) in [
        ("/items/article", vec!["get", "post", "patch", "delete"]),
        ("/items/article/{id}", vec!["get", "patch", "delete"]),
    ] {
        for op in ops {
            assert!(doc["paths"][path][op].is_object(), "{op} {path}");
        }
    }
    let schemas = &doc["components"]["schemas"];
    assert_eq!(schemas["article"]["properties"]["title"]["type"], "string");
    assert_eq!(schemas["article"]["properties"]["views"]["format"], "int32");
    assert_eq!(schemas["articleCreate"]["required"], json!(["title"]));
    assert!(schemas["articleUpdate"].is_object());
    // Nullable columns are `[T, "null"]`.
    assert_eq!(
        schemas["article"]["properties"]["body"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(schemas["article"]["properties"]["owner"]["format"], "uuid");

    // Adding a field changes the document, dropping the collection removes it.
    let (s, b) = c
        .post(
            "/schema/collections/article/fields",
            json!({"name": "rating", "type": "decimal"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (_, doc) = c.get("/openapi.json").await;
    assert_eq!(
        doc["components"]["schemas"]["articleCreate"]["properties"]["rating"]["format"],
        "decimal"
    );
    env.collection("page", json!([{"name": "slug", "type": "string"}]))
        .await;
    let (_, doc) = c.get("/openapi.json").await;
    assert!(doc["paths"]["/items/page"].is_object());
    let (s, b) = c.delete("/schema/collections/page?confirm=true").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (_, doc) = c.get("/openapi.json").await;
    assert!(doc["paths"]["/items/page"].is_null());
    assert!(doc["components"]["schemas"]["page"].is_null());
    assert!(doc["paths"]["/items/article"].is_object());

    // Every `$ref` points at a component that exists.
    fn refs(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, v) in m {
                    if k == "$ref" {
                        out.push(v.as_str().unwrap().to_string());
                    } else {
                        refs(v, out);
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|v| refs(v, out)),
            _ => {}
        }
    }
    let mut all = Vec::new();
    refs(&doc, &mut all);
    assert!(!all.is_empty());
    for r in all {
        let name = r.strip_prefix("#/components/schemas/").unwrap();
        assert!(
            doc["components"]["schemas"][name].is_object(),
            "dangling {r}"
        );
    }
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn openapi_reaches_other_nodes_with_the_schema() {
    let env = Env::new().await;
    let node_b = env.db.node_with("n2", SyncConfig::default()).await;
    let b = Client::admin(&node_b).await;
    env.article_collection().await;
    let seen = wait_until(std::time::Duration::from_secs(3), || async {
        b.get("/openapi.json").await.1["paths"]["/items/article"].is_object()
    })
    .await;
    assert!(seen.is_some(), "node B never described the new collection");
    drop(node_b);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn request_body_limit() {
    let mut opts = test_options();
    opts.body_limit = 1024;
    let env = Env::with_options(opts).await;
    env.article_collection().await;
    let c = &env.admin;
    let json_ct = [("content-type", "application/json")];

    // Under the limit.
    let (s, _) = c
        .post("/items/article", json!({"title": "x".repeat(200)}))
        .await;
    assert_eq!(s, StatusCode::CREATED);
    // Over the limit: 413 in the error envelope, nothing stored.
    let big = json!({"title": "x".repeat(2000)}).to_string();
    let r = c
        .request(Method::POST, "/items/article", &json_ct, big.clone().into())
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(code(&r.json()), "payload_too_large");
    assert_eq!(env.article_count().await, 1);
    // A lying content-length does not help either.
    let r = c
        .request(
            Method::POST,
            "/items/article",
            &[
                ("content-type", "application/json"),
                ("content-length", "10"),
            ],
            big.into(),
        )
        .await;
    assert_ne!(r.status, StatusCode::CREATED);
    // Applies to every JSON endpoint.
    let r = env
        .anon
        .request(
            Method::POST,
            "/auth/login",
            &json_ct,
            json!({"email": "a@b.co", "password": "p".repeat(5000)})
                .to_string()
                .into(),
        )
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(code(&r.json()), "payload_too_large");
    // Authentication is checked before the body is read.
    let r = env
        .anon
        .request(
            Method::POST,
            "/schema/collections",
            &json_ct,
            "x".repeat(5000).into(),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn default_body_limit_is_two_mebibytes() {
    assert_eq!(
        ochna_server::config::DEFAULT_BODY_LIMIT_BYTES,
        2 * 1024 * 1024
    );
    let env = Env::new().await;
    env.collection("blob", json!([{"name": "data", "type": "text"}]))
        .await;
    // 1 MiB passes, 3 MiB does not.
    let (s, b) = env
        .admin
        .post("/items/blob", json!({"data": "x".repeat(1024 * 1024)}))
        .await;
    assert_eq!(
        s,
        StatusCode::CREATED,
        "{}",
        &b.to_string()[..200.min(b.to_string().len())]
    );
    let r = env
        .admin
        .request(
            Method::POST,
            "/items/blob",
            &[("content-type", "application/json")],
            json!({"data": "x".repeat(3 * 1024 * 1024)})
                .to_string()
                .into(),
        )
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    env.cleanup().await;
}

async fn preflight(c: &Client, origin: &str) -> Reply {
    c.request(
        Method::OPTIONS,
        "/items/article",
        &[
            ("origin", origin),
            ("access-control-request-method", "POST"),
            (
                "access-control-request-headers",
                "authorization,content-type",
            ),
        ],
        Body::empty(),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn cors_policies() {
    // Configured origins: only they are echoed back.
    let mut opts = test_options();
    opts.cors = CorsPolicy::Origins(vec!["https://admin.example.com".into()]);
    let env = Env::with_options(opts).await;
    let r = preflight(&env.anon, "https://admin.example.com").await;
    assert!(r.status.is_success(), "{}", r.status);
    assert_eq!(
        r.headers["access-control-allow-origin"],
        "https://admin.example.com"
    );
    let methods = r.headers["access-control-allow-methods"]
        .to_str()
        .unwrap()
        .to_string();
    for m in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
        assert!(methods.contains(m), "{methods}");
    }
    let allowed = r.headers["access-control-allow-headers"]
        .to_str()
        .unwrap()
        .to_lowercase();
    assert!(
        allowed.contains("authorization") && allowed.contains("content-type"),
        "{allowed}"
    );
    let r = preflight(&env.anon, "https://evil.example.com").await;
    assert!(
        !r.headers.contains_key("access-control-allow-origin"),
        "foreign origin must not be allowed"
    );
    // Simple requests carry the header for the allowed origin only.
    let r = env
        .anon
        .request(
            Method::GET,
            "/health",
            &[("origin", "https://admin.example.com")],
            Body::empty(),
        )
        .await;
    assert_eq!(
        r.headers["access-control-allow-origin"],
        "https://admin.example.com"
    );
    let r = env
        .anon
        .request(
            Method::GET,
            "/health",
            &[("origin", "https://evil.example.com")],
            Body::empty(),
        )
        .await;
    assert!(!r.headers.contains_key("access-control-allow-origin"));
    // Errors carry CORS headers too, so the browser can read them.
    let r = env
        .anon
        .request(
            Method::GET,
            "/users/me",
            &[("origin", "https://admin.example.com")],
            Body::empty(),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        r.headers["access-control-allow-origin"],
        "https://admin.example.com"
    );
    env.cleanup().await;

    // No CORS configured (production default): no CORS headers at all.
    let mut opts = test_options();
    opts.cors = CorsPolicy::None;
    let env = Env::with_options(opts).await;
    let r = env
        .anon
        .request(
            Method::GET,
            "/health",
            &[("origin", "https://admin.example.com")],
            Body::empty(),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.headers.contains_key("access-control-allow-origin"));
    let r = preflight(&env.anon, "https://admin.example.com").await;
    assert!(!r.headers.contains_key("access-control-allow-origin"));
    env.cleanup().await;

    // Permissive (dev mode).
    let mut opts = test_options();
    opts.cors = CorsPolicy::Permissive;
    let env = Env::with_options(opts).await;
    let r = preflight(&env.anon, "http://localhost:5173").await;
    assert!(r.status.is_success());
    assert_eq!(r.headers["access-control-allow-origin"], "*");
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn internal_errors_do_not_leak_details() {
    let env = Env::new().await;
    env.article_collection().await;
    // Break the table behind the server's back: the next query fails in PostgreSQL.
    sqlx::query("ALTER TABLE c_article RENAME TO c_article_gone")
        .execute(&env.db.pool(1).await)
        .await
        .unwrap();
    let (s, b) = env.admin.get("/items/article").await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(code(&b), "internal_error");
    assert_eq!(b["error"]["message"], "internal error");
    assert!(!b.to_string().contains("c_article"), "{b}");
    env.cleanup().await;
}
