//! Shared helpers for integration tests: a throw-away database per test.

#![allow(dead_code)]

use std::str::FromStr;

use ochna_auth::{AuthConfig, AuthService, PasswordParams};
use sqlx::{
    AssertSqlSafe, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use uuid::Uuid;

/// `crates/scripts/test-pg.sh start` sets up this default; override with
/// `TEST_DATABASE_URL`.
const DEFAULT_TEST_URL: &str = "postgres://postgres@127.0.0.1:5433/ochna_test";

pub const JWT_SECRET: &str = "integration-test-secret-0123456789abcdef";
pub const PASSWORD: &str = "correct horse battery staple";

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
        let base = PgConnectOptions::from_str(&url)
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
        // Generated here (hex only), so interpolating it is safe.
        let name = format!("ochna_auth_t_{}", Uuid::new_v4().simple());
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

    /// A new pool on this database (each "node" gets its own).
    pub async fn pool(&self, max: u32) -> PgPool {
        PgPoolOptions::new()
            .max_connections(max)
            .connect_with(self.options.clone())
            .await
            .expect("connect to test database")
    }

    /// Migrated database + service with cheap hashing.
    pub async fn service(&self) -> AuthService {
        self.service_with(|_| {}).await
    }

    pub async fn service_with(&self, tweak: impl FnOnce(&mut AuthConfig)) -> AuthService {
        let mut cfg = test_config();
        tweak(&mut cfg);
        AuthService::init(self.pool(8).await, cfg)
            .await
            .expect("init auth service")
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

pub fn test_config() -> AuthConfig {
    let mut cfg = AuthConfig::new(JWT_SECRET);
    cfg.password = PasswordParams::insecure_fast_for_tests();
    cfg
}

pub async fn count(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}
