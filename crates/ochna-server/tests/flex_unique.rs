//! Unique fields on flex collections (ADR-018) over HTTP: the same 409
//! `conflict` as typed collections, through every write path, under
//! concurrency, and through schema changes (adding, removing and retyping a
//! unique field, with and without existing duplicates).

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

/// The registry's definition of a field (main database), via `GET /schema`.
async fn field_def(env: &Env, collection: &str, field: &str) -> Option<Value> {
    let (_, b) = env.admin.get("/schema").await;
    b["collections"]
        .as_array()?
        .iter()
        .find(|c| c["name"] == collection)?["fields"]
        .as_array()?
        .iter()
        .find(|f| f["name"] == field)
        .cloned()
}

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("<no error code>")
}

const FIELDS: &str = r#"[
    {"name": "slug", "type": "string", "unique": true},
    {"name": "n", "type": "integer", "unique": true},
    {"name": "note", "type": "string"}
]"#;

async fn pair(env: &Env) {
    let fields: Value = serde_json::from_str(FIELDS).unwrap();
    for (name, mode) in [("tu", "typed"), ("fu", "flex")] {
        let (s, b) = env
            .admin
            .post(
                "/schema/collections",
                json!({"name": name, "mode": mode, "fields": fields}),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        assert_eq!(b["collection"]["fields"][0]["unique"], true, "{b}");
    }
}

/// Typed and flex answer a unique violation identically: status, code,
/// message and the constraint (apart from the collection's name).
#[tokio::test(flavor = "multi_thread")]
async fn a_unique_violation_is_the_same_409_as_in_a_typed_collection() {
    let env = Env::with_flex().await;
    pair(&env).await;
    let mut transcripts: Vec<Vec<String>> = Vec::new();
    for c in ["tu", "fu"] {
        let mut log = Vec::new();
        let mut note = |step: &str, s: StatusCode, b: &Value| {
            let mut b = b.clone();
            if let Some(d) = b.get_mut("data") {
                // ids and timestamps differ per row
                if let Some(o) = d.as_object_mut() {
                    o.remove("id");
                    o.remove("created_at");
                    o.remove("updated_at");
                }
            }
            log.push(format!("{step}: {s} {}", b.to_string().replace(c, "COLL")));
        };
        let uri = format!("/items/{c}");
        let (s, a) = env
            .admin
            .post(&uri, json!({"slug": "a", "n": 1, "note": "x"}))
            .await;
        note("create a", s, &a);
        let (s, b) = env
            .admin
            .post(&uri, json!({"slug": "b", "n": 2, "note": "x"}))
            .await;
        note("create b", s, &b);
        let bid = b["data"]["id"].as_str().unwrap().to_string();
        let (s, b) = env.admin.post(&uri, json!({"slug": "a", "n": 3})).await;
        note("create duplicate slug", s, &b);
        let (s, b) = env.admin.post(&uri, json!({"slug": "c", "n": 2})).await;
        note("create duplicate n", s, &b);
        let (s, b) = env
            .admin
            .post(
                &format!("{uri}?batch=true"),
                json!([{"slug": "d", "n": 4}, {"slug": "d", "n": 5}]),
            )
            .await;
        note("batch with an internal duplicate", s, &b);
        let (s, b) = env
            .admin
            .patch(&format!("{uri}/{bid}"), json!({"slug": "a"}))
            .await;
        note("update to a taken value", s, &b);
        let (s, b) = env
            .admin
            .patch(&format!("{uri}/{bid}"), json!({"slug": "b", "note": "y"}))
            .await;
        note("update keeping its own value", s, &b);
        // two rows without a value never collide
        let (s, b) = env.admin.post(&uri, json!({"note": "none 1"})).await;
        note("create without unique values", s, &b);
        let (s, b) = env.admin.post(&uri, json!({"note": "none 2"})).await;
        note("create without unique values again", s, &b);
        // nothing from the failed writes is visible
        let (s, b) = env
            .admin
            .get(&format!("{uri}?sort=n&meta=total_count&fields=slug,n"))
            .await;
        note("state", s, &b);
        // a freed value can be reused
        let (s, _) = env.admin.delete(&format!("{uri}/{bid}")).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, b) = env.admin.post(&uri, json!({"slug": "b", "n": 2})).await;
        note("reuse after delete", s, &b);
        transcripts.push(log);
    }
    for (t, f) in transcripts[0].iter().zip(&transcripts[1]) {
        assert_eq!(t, f, "typed and flex differ");
    }
    // spot-check what the transcript says
    assert!(
        transcripts[1]
            .iter()
            .any(|l| l.starts_with("create duplicate slug: 409 Conflict")
                && l.contains("\"code\":\"conflict\"")
                && l.contains("COLL_slug_key")),
        "{:#?}",
        transcripts[1]
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_creates_and_updates_have_one_winner() {
    let env = Env::with_flex().await;
    pair(&env).await;
    for round in 0..12 {
        let mut tasks = Vec::new();
        for i in 0..5 {
            let c = env.admin.clone();
            tasks.push(tokio::spawn(async move {
                c.post(
                    "/items/fu",
                    json!({"slug": format!("race{round}"), "n": 1000 * round + i}),
                )
                .await
            }));
        }
        let mut statuses = Vec::new();
        for t in tasks {
            let (s, b) = t.await.unwrap();
            if s != StatusCode::CREATED && s != StatusCode::CONFLICT {
                panic!("round {round}: {s} {b}");
            }
            statuses.push(s);
        }
        let created = statuses
            .iter()
            .filter(|s| **s == StatusCode::CREATED)
            .count();
        let conflicts = statuses
            .iter()
            .filter(|s| **s == StatusCode::CONFLICT)
            .count();
        assert_eq!((created, conflicts), (1, 4), "round {round}: {statuses:?}");
    }
    // updates racing for one value: rows 0..5 all try to become "target"
    let mut ids = Vec::new();
    for i in 0..5 {
        let (_, b) = env
            .admin
            .post("/items/fu", json!({"slug": format!("u{i}"), "n": 100 + i}))
            .await;
        ids.push(b["data"]["id"].as_str().unwrap().to_string());
    }
    let mut tasks = Vec::new();
    for id in ids {
        let c = env.admin.clone();
        tasks.push(tokio::spawn(async move {
            c.patch(&format!("/items/fu/{id}"), json!({"slug": "target"}))
                .await
                .0
        }));
    }
    let mut ok = 0;
    for t in tasks {
        match t.await.unwrap() {
            StatusCode::OK => ok += 1,
            StatusCode::CONFLICT => {}
            other => panic!("{other}"),
        }
    }
    assert_eq!(ok, 1);
    let (_, b) = env
        .admin
        .get(&list_uri(
            "fu",
            &json!({"slug": "target"}),
            "meta=total_count",
        ))
        .await;
    assert_eq!(b["meta"]["total_count"], 1);
    // the flex database agrees: no duplicate value in the table
    let flex = env.flex_pool().await;
    let dups: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM (SELECT attr_id, value FROM flex_v_string GROUP BY attr_id, value HAVING count(*) > 1) d",
    )
    .fetch_one(&flex)
    .await
    .unwrap();
    assert_eq!(dups, 0);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn schema_changes_on_unique_fields() {
    let env = Env::with_flex().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "f", "mode": "flex", "fields": [
                {"name": "code", "type": "string"}, {"name": "n", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    for (code_v, n) in [("a", "1"), ("a", "01"), ("b", "2")] {
        let (s, b) = env
            .admin
            .post("/items/f", json!({"code": code_v, "n": n}))
            .await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
    }
    let fields = "/schema/collections/f/fields";

    // making a field with duplicates unique: rewrite class, needs confirm, then refused whole
    let (s, b) = env
        .admin
        .patch(
            &format!("{fields}/code?dry_run=true"),
            json!({"unique": true}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["class"], "rewrite", "{b}");
    let (s, b) = env
        .admin
        .patch(&format!("{fields}/code"), json!({"unique": true}))
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_eq!(code(&b), "confirmation_required", "{b}");
    let (s, b) = env
        .admin
        .patch(
            &format!("{fields}/code?confirm=true"),
            json!({"unique": true}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_ne!(code(&b), "confirmation_required", "{b}");
    // nothing changed on either side
    assert_eq!(field_def(&env, "f", "code").await.unwrap()["unique"], false);
    let flex = env.flex_pool().await;
    let idx: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_indexes WHERE indexname LIKE 'flex\\_u\\_%'")
            .fetch_one(&flex)
            .await
            .unwrap();
    assert_eq!(idx, 0);
    let (s, _) = env.admin.post("/items/f", json!({"code": "a"})).await;
    assert_eq!(s, StatusCode::CREATED, "still not unique");

    // after cleaning up, it works and is enforced
    let (s, _) = env
        .admin
        .delete_with("/items/f", json!({"filter": {"code": {"_eq": "a"}}}))
        .await;
    assert!(s.is_success(), "{s}");
    let (s, b) = env
        .admin
        .patch(
            &format!("{fields}/code?confirm=true"),
            json!({"unique": true}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = env.admin.post("/items/f", json!({"code": "b"})).await;
    assert_eq!((s, code(&b)), (StatusCode::CONFLICT, "conflict"));

    // a new unique field on a populated collection: fine while nobody has a value
    let (s, b) = env
        .admin
        .post(
            fields,
            json!({"name": "ext", "type": "string", "unique": true}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, b) = env
        .admin
        .post("/items/f", json!({"code": "z", "ext": "e"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, b) = env
        .admin
        .post("/items/f", json!({"code": "y", "ext": "e"}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::CONFLICT, "conflict"));
    // ... but a unique field with a default cannot be added to several rows
    let (s, b) = env
        .admin
        .post(
            &format!("{fields}?confirm=true"),
            json!({"name": "dflt", "type": "string", "unique": true, "nullable": false, "default": "d"}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert!(
        field_def(&env, "f", "dflt").await.is_none(),
        "the registry did not keep the refused field"
    );

    // a type change keeps it unique; strings "7" and "07" collide as integers: refused, nothing changed
    for (c, n) in [("p", "7"), ("q", "07")] {
        let (s, b) = env.admin.post("/items/f", json!({"code": c, "n": n})).await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
    }
    let (s, b) = env
        .admin
        .patch(
            &format!("{fields}/n?confirm=true"),
            json!({"unique": true, "type": "integer"}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    let n = field_def(&env, "f", "n").await.unwrap();
    assert_eq!(
        (n["type"].as_str(), n["unique"].as_bool()),
        (Some("string"), Some(false))
    );
    let (_, b) = env
        .admin
        .get("/items/f?filter=%7B%22n%22%3A%7B%22_eq%22%3A%2207%22%7D%7D")
        .await;
    assert_eq!(
        b["data"].as_array().unwrap().len(),
        1,
        "values are untouched: {b}"
    );
    // ext: retype to text keeps the guarantee (index moves tables)
    let (s, b) = env
        .admin
        .patch(
            &format!("{fields}/ext?confirm=true"),
            json!({"type": "text"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = env
        .admin
        .post("/items/f", json!({"code": "x", "ext": "e"}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::CONFLICT, "conflict"));
    // removing unique lifts it, dropping the field drops the index
    let (s, _) = env
        .admin
        .patch(&format!("{fields}/ext"), json!({"unique": false}))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = env
        .admin
        .post("/items/f", json!({"code": "w", "ext": "e"}))
        .await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, _) = env
        .admin
        .delete(&format!("{fields}/code?confirm=true"))
        .await;
    assert_eq!(s, StatusCode::OK);
    let idx: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_indexes WHERE indexname LIKE 'flex\\_u\\_%'")
            .fetch_one(&flex)
            .await
            .unwrap();
    assert_eq!(idx, 0, "no unique attributes left, no indexes left");
    env.cleanup().await;
}

/// The registry (main database) and the flex database never disagree about
/// which attributes are unique.
#[tokio::test(flavor = "multi_thread")]
async fn the_registry_and_the_indexes_agree() {
    let env = Env::with_flex().await;
    pair(&env).await;
    let flex = env.flex_pool().await;
    let unique_attrs: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM flex_attributes WHERE collection = 'fu' AND is_unique AND retired_at IS NULL ORDER BY name",
    )
    .fetch_all(&flex)
    .await
    .unwrap();
    assert_eq!(unique_attrs, vec!["n", "slug"]);
    let indexes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes i JOIN flex_attributes a ON i.indexname = 'flex_u_' || a.id \
         WHERE a.collection = 'fu' AND a.is_unique AND a.retired_at IS NULL",
    )
    .fetch_one(&flex)
    .await
    .unwrap();
    assert_eq!(indexes, 2);
    for f in ["slug", "n"] {
        assert_eq!(field_def(&env, "fu", f).await.unwrap()["unique"], true);
    }
    assert_eq!(
        field_def(&env, "fu", "note").await.unwrap()["unique"],
        false
    );
    // dropping the collection removes its indexes, so the name can be reused
    let (s, _) = env
        .admin
        .delete("/schema/collections/fu?confirm=true")
        .await;
    assert_eq!(s, StatusCode::OK);
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_indexes WHERE indexname LIKE 'flex\\_u\\_%'")
            .fetch_one(&flex)
            .await
            .unwrap();
    assert_eq!(left, 0);
    env.cleanup().await;
}
