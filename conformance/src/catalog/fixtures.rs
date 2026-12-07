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

/// A collection with one field of every type, three rows.
pub fn things() -> Fixture {
    Fixture::new()
        .collection(
            "thing",
            json!([
                {"name": "label", "type": "string", "nullable": false},
                {"name": "note", "type": "text"},
                {"name": "qty", "type": "integer"},
                {"name": "big", "type": "bigint"},
                {"name": "ok", "type": "boolean"},
                {"name": "price", "type": "decimal"},
                {"name": "at", "type": "timestamp"},
                {"name": "ref", "type": "uuid"},
                {"name": "meta", "type": "json"},
                {"name": "code", "type": "string", "unique": true},
            ]),
        )
        .row("t1", "thing", json!({"label": "one", "note": "first", "qty": 1, "big": 9007199254740993_i64, "ok": true, "price": "12.50", "at": "2026-12-07T10:00:00Z", "ref": "00000000-0000-4000-8000-0000000000aa", "meta": {"k": 1, "a": [1, {"b": null}]}, "code": "c1"}))
        .row("t2", "thing", json!({"label": "three", "note": "third", "qty": 3, "big": 5, "ok": true, "price": "10.00", "at": "2026-01-01T00:00:00Z", "meta": {"k": 2}, "code": "c3"}))
        .row("t3", "thing", json!({"label": "two", "ok": false, "price": "0.99", "at": "2025-01-01T00:00:00Z", "code": "c2"}))
}

/// Articles plus every kind of principal the permission scenarios need.
///
/// Roles: `author` (row filter on the owner, presets, validation, a delete rule
/// with its own filter), `restricted` (field allow-lists only), `rowfilter`
/// (read filter, no field limit), `preset` (presets on create and update),
/// `scoped` (write rules whose filter can be violated by the write itself),
/// `blind` (may create but not read), `empty` (a role without permissions) and
/// the Public role. Users: `alice` and `bob` (author), `rita` (restricted),
/// `vera` (rowfilter), `preston` (preset), `sam` (scoped), `blind`, `nobody`
/// (empty) and `roleless` (no role at all). Tokens: `alice_pat` and `rita_pat`.
pub fn principals() -> Fixture {
    article_collection(Fixture::new())
        .role(
            "author",
            json!([
                {"collection": "article", "action": "read", "filter": {"owner": "$CURRENT_USER"}},
                {"collection": "article", "action": "create", "fields": ["title", "body", "status"],
                 "presets": {"owner": "$CURRENT_USER"}, "filter": {"owner": "$CURRENT_USER"},
                 "validation": {"status": {"_in": ["draft", "review"]}}},
                {"collection": "article", "action": "update", "fields": ["title", "body", "status"],
                 "filter": {"owner": "$CURRENT_USER"},
                 "validation": {"status": {"_in": ["draft", "review"]}}},
                {"collection": "article", "action": "delete",
                 "filter": {"owner": "$CURRENT_USER", "status": "draft"}},
            ]),
        )
        .role(
            "restricted",
            json!([
                {"collection": "article", "action": "read", "fields": ["title", "views", "status"]},
                {"collection": "article", "action": "create", "fields": ["title", "views", "status"]},
                {"collection": "article", "action": "update", "fields": ["title"]},
                {"collection": "article", "action": "delete"},
            ]),
        )
        .role(
            "rowfilter",
            json!([
                {"collection": "article", "action": "read", "filter": {"status": "published"}},
                {"collection": "article", "action": "update", "fields": ["title", "status"], "filter": {"status": "published"}},
                {"collection": "article", "action": "delete", "filter": {"status": "published"}},
            ]),
        )
        .role(
            "preset",
            json!([
                {"collection": "article", "action": "read"},
                {"collection": "article", "action": "create", "presets": {"status": "draft", "views": 1}},
                {"collection": "article", "action": "update", "presets": {"status": "review"}},
            ]),
        )
        .role(
            "scoped",
            json!([
                {"collection": "article", "action": "read"},
                {"collection": "article", "action": "create", "fields": ["title", "owner", "status"],
                 "filter": {"owner": "$CURRENT_USER"}},
                {"collection": "article", "action": "update", "fields": ["title", "status", "owner"],
                 "filter": {"status": "draft"}},
            ]),
        )
        .role(
            "blind",
            json!([{"collection": "article", "action": "create", "fields": ["title"]}]),
        )
        .role("empty", json!([]))
        .role(
            "public",
            json!([{"collection": "article", "action": "read", "fields": ["title", "status"],
                    "filter": {"status": "published"}}]),
        )
        .user("alice", Some("author"))
        .user("bob", Some("author"))
        .user("rita", Some("restricted"))
        .user("vera", Some("rowfilter"))
        .user("preston", Some("preset"))
        .user("sam", Some("scoped"))
        .user("blind", Some("blind"))
        .user("nobody", Some("empty"))
        .user("roleless", None)
        .token("alice_pat", "alice")
        .token("rita_pat", "rita")
        .row("a_draft", "article", json!({"title": "alice draft", "views": 1, "status": "draft", "owner": "$user:alice", "secret": "s1", "slug": "a1"}))
        .row("a_pub", "article", json!({"title": "alice published", "views": 2, "status": "published", "owner": "$user:alice", "secret": "s2", "slug": "a2"}))
        .row("b_draft", "article", json!({"title": "bob draft", "views": 3, "status": "draft", "owner": "$user:bob", "secret": "s3", "slug": "b1"}))
        .row("b_review", "article", json!({"title": "bob review", "views": 4, "status": "review", "owner": "$user:bob", "secret": "s4", "slug": "b2"}))
        .row("pub", "article", json!({"title": "public one", "views": 5, "status": "published", "secret": "s5", "slug": "p1"}))
        .row("draft", "article", json!({"title": "plain draft", "views": 6, "status": "draft", "secret": "s6", "slug": "p2"}))
}
