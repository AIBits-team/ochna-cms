//! Shared fixtures.

use serde_json::json;

use crate::scenario::Fixture;

/// The `article` collection used by most scenarios, administrator only.
pub fn article_collection(f: Fixture) -> Fixture {
    f.collection(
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
}

/// Eight articles. Titles and views are chosen so that every sort used by the
/// scenarios has a unique key (ties would be broken by id).
pub fn articles() -> Fixture {
    article_collection(Fixture::new())
        .row("alpha", "article", json!({"title": "alpha", "body": "Rust intro", "views": 10, "status": "published", "secret": "s-alpha", "slug": "alpha"}))
        .row("beta", "article", json!({"title": "beta", "body": "Rust and SOAP", "views": 20, "status": "published", "secret": "s-beta", "slug": "beta"}))
        .row("gamma", "article", json!({"title": "gamma", "views": 30, "status": "draft", "secret": "s-gamma", "slug": "gamma"}))
        .row("delta", "article", json!({"title": "Delta", "views": 40, "status": "draft", "slug": "delta"}))
        .row("epsilon", "article", json!({"title": "epsilon", "views": 50, "status": "review", "slug": "epsilon"}))
        .row("zeta", "article", json!({"title": "zeta", "body": "", "views": 0}))
        .row("eta", "article", json!({"title": "eta", "body": "has text", "views": 5, "owner": "00000000-0000-4000-8000-0000000000aa"}))
}
