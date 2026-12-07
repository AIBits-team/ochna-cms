//! Shared helpers for integration tests: a throw-away database per test and a
//! tiny in-process HTTP client over the axum router.

#![allow(dead_code)]

use std::{str::FromStr, time::Duration};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use http_body_util::BodyExt;
use ochna_schema::sync::SyncConfig;
use ochna_server::Node;
use serde_json::Value;
use sqlx::{
    AssertSqlSafe, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use tower::ServiceExt;
use uuid::Uuid;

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
        Node::start_with_pool(self.pool(5).await, node_id.to_string(), sync)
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

/// Minimal HTTP client calling the router in-process.
pub struct Client {
    router: axum::Router,
}

impl Client {
    pub fn new(node: &Node) -> Self {
        Client {
            router: node.router.clone(),
        }
    }

    pub async fn send(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri);
        let body = match body {
            Some(v) => {
                req = req.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let resp = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    pub async fn get(&self, uri: &str) -> (StatusCode, Value) {
        self.send(Method::GET, uri, None).await
    }
    pub async fn post(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.send(Method::POST, uri, Some(body)).await
    }
    pub async fn patch(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.send(Method::PATCH, uri, Some(body)).await
    }
    pub async fn delete(&self, uri: &str) -> (StatusCode, Value) {
        self.send(Method::DELETE, uri, None).await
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
