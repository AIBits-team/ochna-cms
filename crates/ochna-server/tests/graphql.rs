//! The GraphQL adapter over HTTP, against a real PostgreSQL.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

async fn gql(c: &Client, query: &str, vars: Value) -> (StatusCode, Value) {
    c.post("/graphql", json!({"query": query, "variables": vars}))
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn smoke() {
    let env = Env::new().await;
    env.article_collection().await;
    let (s, b) = gql(
        &env.admin,
        r#"mutation { create_article(data: {title: "Hi", views: 3}) { id title views } }"#,
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    println!("{b}");
    let (s, b) = gql(
        &env.admin,
        "{ article_list(filter: {title: {_icontains: \"h\"}}) { items { id title } total_count } }",
        json!({}),
    )
    .await;
    println!("{s} {b}");
    env.cleanup().await;
}
