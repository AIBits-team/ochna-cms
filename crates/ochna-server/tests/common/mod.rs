//! Shared helpers for integration tests: a throw-away database per test and a
//! tiny in-process HTTP client over the axum router.

#![allow(dead_code)]

use std::{str::FromStr, time::Duration};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use http_body_util::BodyExt;
use ochna_auth::{AuthConfig, PasswordParams};
use ochna_schema::sync::SyncConfig;
use ochna_server::{CorsPolicy, Node, ServerOptions};
use serde_json::{Value, json};
use sqlx::{
    AssertSqlSafe, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use tower::ServiceExt;
use uuid::Uuid;

pub const JWT_SECRET: &str = "integration-test-secret-0123456789abcdef";
pub const ADMIN_EMAIL: &str = "admin@example.com";
pub const ADMIN_PASSWORD: &str = "correct horse battery staple";

/// Server options for tests: fast password hashing (never use outside tests)
/// and permissive CORS.
pub fn test_options() -> ServerOptions {
    let mut auth = AuthConfig::new(JWT_SECRET);
    auth.password = PasswordParams::insecure_fast_for_tests();
    let mut opts = ServerOptions::new(auth);
    opts.cors = CorsPolicy::Permissive;
    opts
}

/// Where tests find PostgreSQL. `crates/scripts/test-pg.sh start` sets up this default.
const DEFAULT_TEST_URL: &str = "postgres://postgres@127.0.0.1:5433/ochna_test";

pub fn test_url() -> String {
    std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| DEFAULT_TEST_URL.to_string())
}

/// A fresh, empty database created for one test and dropped by [`TestDb::cleanup`].
pub struct TestDb {
    admin: PgPool,
    options: PgConnectOptions,
    pub name: String,
}

impl TestDb {
    pub async fn create() -> TestDb {
        let url = test_url();
        let base = PgConnectOptions::from_str(&ochna_db::normalize_database_url(&url))
            .expect("TEST_DATABASE_URL must be a valid postgres URL");
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(base.clone())
            .await
            .unwrap_or_else(|e| {
                panic!(
                    "cannot connect to test PostgreSQL at {url}: {e}\n\
                     start it with crates/scripts/test-pg.sh start (or set TEST_DATABASE_URL)"
                )
            });
        // Name is generated here (hex only), so interpolating it is safe.
        let name = format!("ochna_t_{}", Uuid::new_v4().simple());
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
            .execute(&admin)
            .await
            .expect("create test database");
        TestDb {
            admin,
            options: base.database(&name),
            name,
        }
    }

    /// URL of this database (the test URL with the database name replaced).
    pub fn url(&self) -> String {
        let url = test_url();
        let (head, query) = match url.split_once('?') {
            Some((h, q)) => (h.to_string(), format!("?{q}")),
            None => (url, String::new()),
        };
        let (base, _) = head.rsplit_once('/').expect("TEST_DATABASE_URL has a path");
        format!("{base}/{}{query}", self.name)
    }

    /// A new pool on this database (each node gets its own, like separate processes).
    pub async fn pool(&self, max: u32) -> PgPool {
        PgPoolOptions::new()
            .max_connections(max)
            .connect_with(self.options.clone())
            .await
            .expect("connect to test database")
    }

    pub async fn node(&self, node_id: &str) -> Node {
        self.node_with(node_id, SyncConfig::default()).await
    }

    pub async fn node_with(&self, node_id: &str, sync: SyncConfig) -> Node {
        self.node_opts(node_id, sync, test_options()).await
    }

    pub async fn node_opts(&self, node_id: &str, sync: SyncConfig, opts: ServerOptions) -> Node {
        Node::start_with_pool(self.pool(5).await, node_id.to_string(), sync, opts)
            .await
            .expect("start node")
    }

    pub async fn cleanup(self) {
        let name = self.name.clone();
        let admin = self.admin.clone();
        drop(self);
        let _ = sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
        )))
        .execute(&admin)
        .await;
    }
}

/// Full response of [`Client::request`].
pub struct Reply {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

/// Minimal HTTP client calling the router in-process. Anonymous unless it
/// carries a bearer token.
#[derive(Clone)]
pub struct Client {
    router: axum::Router,
    token: Option<String>,
}

impl Client {
    /// An anonymous client.
    pub fn new(node: &Node) -> Self {
        Client {
            router: node.router.clone(),
            token: None,
        }
    }

    /// A client sending `Authorization: Bearer <token>`.
    pub fn bearer(node: &Node, token: impl Into<String>) -> Self {
        Client {
            router: node.router.clone(),
            token: Some(token.into()),
        }
    }

    /// The first administrator (created on first use), logged in.
    pub async fn admin(node: &Node) -> Self {
        node.auth
            .bootstrap_admin(ADMIN_EMAIL, ADMIN_PASSWORD)
            .await
            .expect("bootstrap admin");
        Client::login(node, ADMIN_EMAIL, ADMIN_PASSWORD).await
    }

    /// Log in through the API and return a client carrying the access token.
    pub async fn login(node: &Node, email: &str, password: &str) -> Self {
        let anon = Client::new(node);
        let (status, body) = anon
            .post("/auth/login", json!({"email": email, "password": password}))
            .await;
        assert_eq!(status, StatusCode::OK, "login of {email} failed: {body}");
        Client::bearer(node, body["data"]["access_token"].as_str().unwrap())
    }

    pub fn with_token(&self, token: impl Into<String>) -> Self {
        Client {
            router: self.router.clone(),
            token: Some(token.into()),
        }
    }

    /// Lowest level: raw body, extra headers, no JSON assumptions.
    pub async fn request(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: Body,
    ) -> Reply {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(t) = &self.token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        Reply {
            status,
            headers,
            body,
        }
    }

    pub async fn send(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let r = match body {
            Some(v) => {
                self.request(
                    method,
                    uri,
                    &[("content-type", "application/json")],
                    Body::from(v.to_string()),
                )
                .await
            }
            None => self.request(method, uri, &[], Body::empty()).await,
        };
        (r.status, r.json())
    }

    pub async fn get(&self, uri: &str) -> (StatusCode, Value) {
        self.send(Method::GET, uri, None).await
    }
    pub async fn post(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.send(Method::POST, uri, Some(body)).await
    }
    pub async fn put(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.send(Method::PUT, uri, Some(body)).await
    }
    pub async fn patch(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.send(Method::PATCH, uri, Some(body)).await
    }
    pub async fn delete(&self, uri: &str) -> (StatusCode, Value) {
        self.send(Method::DELETE, uri, None).await
    }
    /// DELETE with a JSON body (bulk delete).
    pub async fn delete_with(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.send(Method::DELETE, uri, Some(body)).await
    }
}

/// Poll until `f` returns true or `timeout` elapses; returns elapsed time on success.
pub async fn wait_until<F, Fut>(timeout: Duration, mut f: F) -> Option<Duration>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = std::time::Instant::now();
    loop {
        if f().await {
            return Some(start.elapsed());
        }
        if start.elapsed() > timeout {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

// ----- catalog inspection helpers -----

/// (data_type, is_nullable, column_default) per column of `table`, by name.
pub async fn columns(
    pool: &PgPool,
    table: &str,
) -> std::collections::BTreeMap<String, (String, bool, Option<String>)> {
    use sqlx::Row;
    sqlx::query(
        "SELECT column_name, data_type, is_nullable, column_default \
         FROM information_schema.columns WHERE table_schema = 'public' AND table_name = $1",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .unwrap()
    .iter()
    .map(|r| {
        (
            r.get::<String, _>("column_name"),
            (
                r.get::<String, _>("data_type"),
                r.get::<String, _>("is_nullable") == "YES",
                r.get::<Option<String>, _>("column_default"),
            ),
        )
    })
    .collect()
}

pub async fn table_exists(pool: &PgPool, table: &str) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT to_regclass($1) IS NOT NULL")
        .bind(format!("public.\"{table}\""))
        .fetch_one(pool)
        .await
        .unwrap()
}

pub async fn counter(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT version FROM ochna_schema_counter")
        .fetch_one(pool)
        .await
        .unwrap()
}

pub async fn count(pool: &PgPool, table: &'static str) -> i64 {
    sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(pool)
        .await
        .unwrap()
}

pub async fn index_exists(pool: &PgPool, name: &str) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM pg_indexes WHERE schemaname='public' AND indexname = $1)",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap()
}

// ----- higher level helpers shared by the API tests -----

/// Percent-encode a query string component.
pub fn enc(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `GET /items/{collection}?filter=<json>&<extra>` path.
pub fn list_uri(collection: &str, filter: &Value, extra: &str) -> String {
    format!(
        "/items/{collection}?filter={}{}{extra}",
        enc(&filter.to_string()),
        if extra.is_empty() { "" } else { "&" }
    )
}

/// One database, one node, an administrator client and helpers to set up
/// collections, roles and users through the public API.
pub struct Env {
    pub db: TestDb,
    /// The flex database (a second database in the same server), when the
    /// environment was created with [`Env::with_flex`].
    pub flex_db: Option<TestDb>,
    pub node: Node,
    pub admin: Client,
    pub anon: Client,
    counter: std::sync::atomic::AtomicUsize,
}

impl Env {
    pub async fn new() -> Env {
        let db = TestDb::create().await;
        let node = db.node("n1").await;
        Env::from_parts(db, None, node).await
    }

    pub async fn with_options(opts: ServerOptions) -> Env {
        let db = TestDb::create().await;
        let node = db.node_opts("n1", SyncConfig::default(), opts).await;
        Env::from_parts(db, None, node).await
    }

    /// Like [`Env::new`] with a flex database configured (flex collections work).
    pub async fn with_flex() -> Env {
        Env::with_flex_options(test_options()).await
    }

    pub async fn with_flex_options(mut opts: ServerOptions) -> Env {
        let db = TestDb::create().await;
        let flex_db = TestDb::create().await;
        opts.flex = Some(ochna_flex::FlexConfig::new(flex_db.url()));
        let node = db.node_opts("n1", SyncConfig::default(), opts).await;
        Env::from_parts(db, Some(flex_db), node).await
    }

    /// Like [`Env::with_flex`], but the node reaches the flex database through
    /// the URL `make_url` derives from it (a proxy that a test can cut, say).
    pub async fn with_flex_url(make_url: impl FnOnce(&TestDb) -> String) -> Env {
        let db = TestDb::create().await;
        let flex_db = TestDb::create().await;
        let mut opts = test_options();
        opts.flex = Some(ochna_flex::FlexConfig::new(make_url(&flex_db)));
        let node = db.node_opts("n1", SyncConfig::default(), opts).await;
        Env::from_parts(db, Some(flex_db), node).await
    }

    /// A pool on the flex database (panics when there is none).
    pub async fn flex_pool(&self) -> PgPool {
        self.flex_db
            .as_ref()
            .expect("environment without a flex database")
            .pool(2)
            .await
    }

    async fn from_parts(db: TestDb, flex_db: Option<TestDb>, node: Node) -> Env {
        let admin = Client::admin(&node).await;
        let anon = Client::new(&node);
        Env {
            db,
            flex_db,
            node,
            admin,
            anon,
            counter: Default::default(),
        }
    }

    pub async fn cleanup(self) {
        let Env {
            db, node, flex_db, ..
        } = self;
        drop(node);
        db.cleanup().await;
        if let Some(f) = flex_db {
            f.cleanup().await;
        }
    }

    fn next(&self) -> usize {
        self.counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// Create a collection through `/schema` (admin).
    pub async fn collection(&self, name: &str, fields: Value) {
        let (s, b) = self
            .admin
            .post(
                "/schema/collections",
                json!({"name": name, "fields": fields}),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "create collection {name}: {b}");
    }

    /// The `article` collection used by most tests.
    pub async fn article_collection(&self) {
        self.collection(
            "article",
            json!([
                {"name": "title", "type": "string", "nullable": false},
                {"name": "body", "type": "text"},
                {"name": "views", "type": "integer", "nullable": false, "default": 0},
                {"name": "owner", "type": "uuid"},
                {"name": "status", "type": "string"},
                {"name": "secret", "type": "string"},
                {"name": "slug", "type": "string", "unique": true},
            ]),
        )
        .await;
    }

    /// Create a role, return its id.
    pub async fn role(&self, name: &str) -> String {
        let (s, b) = self
            .admin
            .post("/roles", json!({"name": name, "app_access": false}))
            .await;
        assert_eq!(s, StatusCode::CREATED, "create role {name}: {b}");
        b["data"]["id"].as_str().unwrap().to_string()
    }

    /// Replace the permissions of a role (`"public"` allowed).
    pub async fn permissions(&self, role_id: &str, perms: Value) {
        let (s, b) = self
            .admin
            .put(&format!("/roles/{role_id}/permissions"), perms)
            .await;
        assert_eq!(s, StatusCode::OK, "set permissions: {b}");
    }

    /// Create a user with a role (or none) and return (id, logged-in client).
    pub async fn user(&self, label: &str, role_id: Option<&str>) -> (String, Client) {
        let email = format!("{label}{}@example.com", self.next());
        let mut body = json!({"email": email, "password": ADMIN_PASSWORD});
        if let Some(r) = role_id {
            body["role_id"] = json!(r);
        }
        let (s, b) = self.admin.post("/users", body).await;
        assert_eq!(s, StatusCode::CREATED, "create user: {b}");
        let id = b["data"]["id"].as_str().unwrap().to_string();
        let client = Client::login(&self.node, &email, ADMIN_PASSWORD).await;
        (id, client)
    }

    /// Insert an article as the administrator, return its id.
    pub async fn article(&self, data: Value) -> String {
        let (s, b) = self.admin.post("/items/article", data).await;
        assert_eq!(s, StatusCode::CREATED, "create article: {b}");
        b["data"]["id"].as_str().unwrap().to_string()
    }

    /// Number of rows in `article` (administrator's view).
    pub async fn article_count(&self) -> u64 {
        let (s, b) = self
            .admin
            .get("/items/article?limit=0&meta=total_count")
            .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        b["meta"]["total_count"].as_u64().unwrap()
    }
}
