//! Shared helpers: a throw-away flex database per test, plus (for parity tests)
//! a typed-table database built through `ochna_schema`.

#![allow(dead_code)]

use std::{str::FromStr, time::Duration};

use ochna_flex::{AttributeSpec, CollectionOptions, FlexStore};
use ochna_query::{Operation, Output, QueryError, Scope, VarContext};
use ochna_schema::FieldType;
use serde_json::Value;
use sqlx::{
    AssertSqlSafe, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use uuid::Uuid;

const DEFAULT_TEST_URL: &str = "postgres://postgres@127.0.0.1:5433/ochna_test";

pub fn test_url() -> String {
    std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| DEFAULT_TEST_URL.to_string())
}

pub fn base_options() -> PgConnectOptions {
    PgConnectOptions::from_str(&ochna_db::normalize_database_url(&test_url()))
        .expect("TEST_DATABASE_URL must be a valid postgres URL")
}

/// A fresh database; dropped by [`TestDb::cleanup`].
pub struct TestDb {
    admin: PgPool,
    pub pool: PgPool,
    pub store: FlexStore,
    pub name: String,
}

impl TestDb {
    pub async fn create() -> TestDb {
        Self::create_with_ttl(Duration::from_millis(50)).await
    }

    pub async fn create_with_ttl(ttl: Duration) -> TestDb {
        let base = base_options();
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(base.clone())
            .await
            .unwrap_or_else(|e| panic!("cannot connect to test PostgreSQL at {}: {e}", test_url()));
        let name = format!("ochna_f_{}", Uuid::new_v4().simple());
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
            .execute(&admin)
            .await
            .expect("create test database");
        let pool = PgPoolOptions::new()
            .max_connections(12)
            .connect_with(base.database(&name))
            .await
            .expect("connect to test database");
        ochna_flex::migrate(&pool).await.expect("flex migrations");
        let store = FlexStore::new(pool.clone(), ttl);
        TestDb {
            admin,
            pool,
            store,
            name,
        }
    }

    /// A second store over the same database (another "node").
    pub fn second_store(&self, ttl: Duration) -> FlexStore {
        FlexStore::new(self.pool.clone(), ttl)
    }

    pub async fn collection(&self, name: &str, opts: CollectionOptions) {
        self.store
            .create_collection(name, opts)
            .await
            .expect("create collection");
    }

    pub async fn attrs(&self, collection: &str, attrs: &[(&str, FieldType)]) {
        for (n, t) in attrs {
            self.store
                .define_attribute(collection, AttributeSpec::new(*n, *t))
                .await
                .unwrap_or_else(|e| panic!("define {n}: {e}"));
        }
    }

    pub async fn run(&self, op: Value) -> Result<Output, QueryError> {
        self.run_as(op, Scope::default(), VarContext::anonymous())
            .await
    }

    pub async fn run_as(
        &self,
        op: Value,
        scope: Scope,
        vars: VarContext,
    ) -> Result<Output, QueryError> {
        let op: Operation = serde_json::from_value(op).expect("valid operation JSON");
        self.store.execute(op, scope, vars).await
    }

    pub async fn ok(&self, op: Value) -> Output {
        self.run(op).await.unwrap_or_else(|e| panic!("{e}"))
    }

    pub async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    pub async fn cleanup(self) {
        let TestDb {
            admin, pool, name, ..
        } = self;
        // a leaked connection must not hang the suite
        let _ = tokio::time::timeout(Duration::from_secs(5), pool.close()).await;
        let _ = sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
        )))
        .execute(&admin)
        .await;
    }
}

pub fn scope(v: Value) -> Scope {
    serde_json::from_value(v).unwrap()
}

pub fn all_types() -> Vec<(&'static str, FieldType)> {
    vec![
        ("s", FieldType::String),
        ("t", FieldType::Text),
        ("i", FieldType::Integer),
        ("b", FieldType::Bigint),
        ("flag", FieldType::Boolean),
        ("d", FieldType::Decimal),
        ("ts", FieldType::Timestamp),
        ("u", FieldType::Uuid),
        ("j", FieldType::Json),
    ]
}
