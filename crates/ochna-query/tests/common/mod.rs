//! Shared helpers: a throw-away database per test with the schema registry
//! migrated, and collections created through `ochna_schema`.

#![allow(dead_code)]

use std::str::FromStr;

use ochna_query::{Operation, Output, QueryError, Scope, VarContext, execute};
use ochna_schema::{ApplyOptions, Change, CollectionDef, FieldDef, SchemaService};
use serde_json::Value;
use sqlx::{
    AssertSqlSafe, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use uuid::Uuid;

const DEFAULT_TEST_URL: &str = "postgres://postgres@127.0.0.1:5434/ochna_query_test";

pub fn test_url() -> String {
    std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| DEFAULT_TEST_URL.to_string())
}

pub struct TestDb {
    admin: PgPool,
    pub pool: PgPool,
    pub service: SchemaService,
    name: String,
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
            .unwrap_or_else(|e| panic!("cannot connect to test PostgreSQL at {url}: {e}"));
        // Hex only, generated here: safe to interpolate.
        let name = format!("ochna_q_{}", Uuid::new_v4().simple());
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
            .execute(&admin)
            .await
            .expect("create test database");
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .connect_with(base.database(&name))
            .await
            .expect("connect to test database");
        ochna_db::run_migrations(&pool).await.expect("migrations");
        let service = SchemaService::start(pool.clone(), "test-node")
            .await
            .expect("schema service");
        TestDb {
            admin,
            pool,
            service,
            name,
        }
    }

    pub async fn collection(&self, name: &str, fields: Vec<FieldDef>) {
        self.service
            .apply(
                Change::CreateCollection(CollectionDef::new(name, fields)),
                ApplyOptions::default(),
            )
            .await
            .expect("create collection");
    }

    pub fn snapshot(&self) -> std::sync::Arc<ochna_schema::SchemaSnapshot> {
        self.service.snapshot()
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
        execute(&self.pool, &self.snapshot(), op, scope, vars).await
    }

    pub async fn ok(&self, op: Value) -> Output {
        self.run(op).await.unwrap_or_else(|e| panic!("{e}"))
    }

    pub async fn count_rows(&self, collection: &str) -> i64 {
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT count(*) FROM \"c_{collection}\""
        )))
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    pub async fn cleanup(self) {
        let TestDb {
            admin, pool, name, ..
        } = self;
        pool.close().await;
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

/// `field` of every row, as strings.
pub fn col(out: &Output, field: &str) -> Vec<String> {
    out.rows
        .iter()
        .map(|r| match &r[field] {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .collect()
}

pub fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

pub fn names(out: &Output) -> Vec<String> {
    sorted(col(out, "name"))
}

pub fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}
