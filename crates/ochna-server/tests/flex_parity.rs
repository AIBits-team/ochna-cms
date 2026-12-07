//! Permission parity: the same scenarios run against a typed collection and a
//! flex collection with the same fields and the same permissions, and the
//! transcripts (status, error code and message, bodies with ids and timestamps
//! normalised) must be identical, line by line. The flex backend must give the
//! same answers as the typed one for every role: field and row scopes, presets,
//! validation, the post-write scope check and its rollback, bulk writes.

mod common;

use std::collections::HashMap;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

const FIELDS: &str = r#"[
    {"name": "title", "type": "string", "nullable": false},
    {"name": "body", "type": "text"},
    {"name": "views", "type": "integer", "nullable": false, "default": 0},
    {"name": "owner", "type": "uuid"},
    {"name": "status", "type": "string"},
    {"name": "secret", "type": "string"}
]"#;

/// Replaces ids and timestamps by stable placeholders so that two runs on
/// different collections can be compared.
struct Normalizer {
    collection: String,
    ids: HashMap<String, String>,
}

impl Normalizer {
    fn new(collection: &str) -> Self {
        Normalizer {
            collection: collection.to_string(),
            ids: HashMap::new(),
        }
    }

    fn string(&mut self, s: &str) -> String {
        if uuid::Uuid::parse_str(s).is_ok() {
            let n = self.ids.len();
            return self
                .ids
                .entry(s.to_string())
                .or_insert_with(|| format!("<id{n}>"))
                .clone();
        }
        s.replace(&self.collection, "COLL")
    }

    fn value(&mut self, v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(self.string(s)),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.value(x)).collect()),
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, x)| {
                        let nv = if k == "created_at" || k == "updated_at" {
                            json!("<ts>")
                        } else {
                            self.value(x)
                        };
                        (k.clone(), nv)
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

/// One run of the scenario against one collection.
struct Run<'a> {
    env: &'a Env,
    coll: String,
    norm: Normalizer,
    log: Vec<String>,
}

impl Run<'_> {
    fn rec(&mut self, label: &str, reply: (StatusCode, Value)) -> Value {
        let (s, b) = reply;
        let mut n = self.norm.value(&b);
        // The order of rows in a write response is not specified: sort them.
        if let Some(rows) = n.get_mut("data").and_then(Value::as_array_mut) {
            rows.sort_by_key(|r| r["title"].to_string());
        }
        self.log.push(format!("{label}: {} {n}", s.as_u16()));
        b
    }

    fn path(&self, rest: &str) -> String {
        format!("/items/{}{rest}", self.coll)
    }

    /// Admin's complete, sorted view of the collection, recorded.
    async fn dump(&mut self, label: &str) -> Vec<String> {
        let r = self
            .env
            .admin
            .get(&format!("{}?sort=title&limit=100", self.path("")))
            .await;
        let b = self.rec(&format!("{label} [admin dump]"), r);
        b["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect()
    }

    async fn clear(&mut self) {
        let ids = {
            let (_, b) = self
                .env
                .admin
                .get(&format!("{}?limit=100&fields=id", self.path("")))
                .await;
            b["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].clone())
                .collect::<Vec<_>>()
        };
        if !ids.is_empty() {
            let (s, b) = self
                .env
                .admin
                .delete_with(&self.path(""), json!({"keys": ids}))
                .await;
            assert!(s.is_success(), "clear: {s} {b}");
        }
    }

    /// Five rows, written by the administrator. Returns their ids.
    async fn seed(&mut self, alice: &str, bob: &str) -> Vec<String> {
        let rows = [
            json!({"title": "a", "status": "published", "owner": alice, "secret": "s1", "views": 1}),
            json!({"title": "b", "status": "draft", "owner": bob, "secret": "s2"}),
            json!({"title": "c", "status": "published", "owner": alice, "views": 5}),
            json!({"title": "d", "status": "draft", "owner": alice, "body": "text"}),
            json!({"title": "e", "status": "review"}),
        ];
        let mut ids = Vec::new();
        for r in rows {
            let (s, b) = self.env.admin.post(&self.path(""), r).await;
            assert_eq!(s, StatusCode::CREATED, "seed: {b}");
            let id = b["data"]["id"].as_str().unwrap().to_string();
            // register the id so that it gets the same placeholder in both runs
            self.norm.string(&id);
            ids.push(id);
        }
        ids
    }

    /// Everything a caller may try to read.
    async fn reads(&mut self, who: &str, c: &Client, ids: &[String]) {
        let p = |r: &Run, q: &str| r.path(q);
        let queries: Vec<(String, String)> = vec![
            ("list".into(), p(self, "?sort=title&meta=total_count")),
            (
                "list page".into(),
                p(self, "?sort=-title&limit=2&offset=1&meta=total_count"),
            ),
            (
                "filter status".into(),
                list_uri(&self.coll, &json!({"status": "published"}), "&sort=title"),
            ),
            (
                "filter views".into(),
                list_uri(&self.coll, &json!({"views": {"_gte": 1}}), "&sort=title"),
            ),
            (
                "filter or/not".into(),
                list_uri(
                    &self.coll,
                    &json!({"_or": [{"title": "a"}, {"_not": {"status": "draft"}}]}),
                    "&sort=title",
                ),
            ),
            ("fields title".into(), p(self, "?fields=title&sort=title")),
            (
                "fields secret".into(),
                p(self, "?fields=secret&sort=secret"),
            ),
            (
                "filter secret".into(),
                list_uri(&self.coll, &json!({"secret": "s1"}), ""),
            ),
            (
                "filter secret null".into(),
                list_uri(
                    &self.coll,
                    &json!({"secret": {"_null": true}}),
                    "&sort=title",
                ),
            ),
            ("sort secret".into(), p(self, "?sort=secret,title")),
            ("sort views".into(), p(self, "?sort=-views,title")),
            ("unknown field".into(), p(self, "?fields=nope")),
            (
                "filter unknown".into(),
                list_uri(&self.coll, &json!({"nope": 1}), ""),
            ),
        ];
        for (label, uri) in queries {
            let r = c.get(&uri).await;
            self.rec(&format!("{who} read {label}"), r);
        }
        for (i, id) in ids.iter().enumerate() {
            let r = c.get(&self.path(&format!("/{id}"))).await;
            self.rec(&format!("{who} get #{i}"), r);
        }
        let r = c
            .get(&self.path(&format!("/{}?fields=title,status", ids[0])))
            .await;
        self.rec(&format!("{who} get #0 fields"), r);
        let r = c
            .get(&self.path(&format!("/{}?fields=secret", ids[0])))
            .await;
        self.rec(&format!("{who} get #0 secret"), r);
    }

    async fn create(&mut self, who: &str, c: &Client, label: &str, body: Value) {
        let reply = c.post(&self.path(""), body).await;
        self.rec(&format!("{who} create {label}"), reply);
    }

    /// Everything a caller may try to change.
    async fn writes(&mut self, who: &str, c: &Client, ids: &[String], alice: &str, bob: &str) {
        self.create(who, c, "plain", json!({"title": "n1", "status": "draft"}))
            .await;
        self.create(
            who,
            c,
            "published",
            json!({"title": "n2", "status": "published"}),
        )
        .await;
        self.create(
            who,
            c,
            "foreign owner",
            json!({"title": "n3", "status": "draft", "owner": bob}),
        )
        .await;
        self.create(
            who,
            c,
            "own owner",
            json!({"title": "n4", "status": "draft", "owner": alice}),
        )
        .await;
        self.create(
            who,
            c,
            "views",
            json!({"title": "n5", "status": "draft", "views": 9}),
        )
        .await;
        self.create(who, c, "unknown field", json!({"title": "n6", "nope": 1}))
            .await;
        self.create(who, c, "no title", json!({"status": "draft"}))
            .await;
        self.create(
            who,
            c,
            "null title",
            json!({"title": null, "status": "draft"}),
        )
        .await;
        self.create(
            who,
            c,
            "bad type",
            json!({"title": "n7", "views": "x", "status": "draft"}),
        )
        .await;
        self.create(
            who,
            c,
            "secret",
            json!({"title": "n8", "secret": "z", "status": "draft"}),
        )
        .await;
        self.create(
            who,
            c,
            "batch with a bad row",
            json!([{"title": "n9", "status": "draft"}, {"title": "n10", "status": "published"}]),
        )
        .await;
        self.create(
            who,
            c,
            "batch ok",
            json!([{"title": "n11", "status": "draft"}, {"title": "n12", "status": "review"}]),
        )
        .await;
        self.create(who, c, "empty batch", json!([])).await;
        self.dump(&format!("{who} after creates")).await;

        for (label, idx, body) in [
            ("title", 0usize, json!({"title": "a2"})),
            ("status to review", 1, json!({"status": "review"})),
            ("status to published", 3, json!({"status": "published"})),
            ("owner away", 2, json!({"owner": bob})),
            ("owner null", 2, json!({"owner": null})),
            ("secret", 0, json!({"secret": "new"})),
            ("views", 0, json!({"views": 77})),
            ("null title", 0, json!({"title": null})),
            ("unknown", 0, json!({"nope": 1})),
            ("empty", 0, json!({})),
            ("foreign row", 1, json!({"title": "taken"})),
            ("own row", 3, json!({"title": "d2"})),
        ] {
            let r = c.patch(&self.path(&format!("/{}", ids[idx])), body).await;
            self.rec(&format!("{who} update {label} #{idx}"), r);
        }
        self.dump(&format!("{who} after updates")).await;

        let bulk: Vec<Value> = ids.iter().map(|i| json!(i)).collect();
        for (label, body) in [
            ("keys", json!({"keys": bulk, "data": {"status": "draft"}})),
            (
                "keys moving owner",
                json!({"keys": [ids[0], ids[2]], "data": {"owner": bob}}),
            ),
            (
                "filter",
                json!({"filter": {"status": "draft"}, "data": {"body": "bulk"}}),
            ),
            (
                "filter on hidden field",
                json!({"filter": {"secret": "s1"}, "data": {"body": "bulk2"}}),
            ),
            ("no target", json!({"keys": [], "data": {"body": "none"}})),
        ] {
            let r = c.patch(&self.path(""), body).await;
            self.rec(&format!("{who} bulk update {label}"), r);
        }
        self.dump(&format!("{who} after bulk updates")).await;

        for (label, uri) in [
            ("#4", self.path(&format!("/{}", ids[4]))),
            ("#3", self.path(&format!("/{}", ids[3]))),
            ("#1", self.path(&format!("/{}", ids[1]))),
        ] {
            let r = c.delete(&uri).await;
            self.rec(&format!("{who} delete {label}"), r);
        }
        self.dump(&format!("{who} after deletes")).await;
        for (label, body) in [
            ("keys", json!({"keys": [ids[0], ids[2]]})),
            ("filter", json!({"filter": {"status": "published"}})),
        ] {
            let r = c.delete_with(&self.path(""), body).await;
            self.rec(&format!("{who} bulk delete {label}"), r);
        }
        self.dump(&format!("{who} after bulk deletes")).await;
    }
}

struct Cast {
    alice: (String, Client),
    bob: (String, Client),
    carol: (String, Client),
    dave: (String, Client),
}

async fn permissions_for(env: &Env, coll: &str, cast: &Cast, roles: &Roles) {
    let c = coll;
    env.permissions(
        &roles.author,
        json!([
            {"collection": c, "action": "read", "filter": {"owner": "$CURRENT_USER"}},
            {"collection": c, "action": "create", "fields": ["title", "body", "status"],
             "presets": {"owner": "$CURRENT_USER"}, "filter": {"owner": "$CURRENT_USER"},
             "validation": {"status": {"_in": ["draft", "review"]}}},
            {"collection": c, "action": "update", "fields": ["title", "body", "status"],
             "filter": {"owner": "$CURRENT_USER"},
             "validation": {"status": {"_in": ["draft", "review"]}}},
            {"collection": c, "action": "delete",
             "filter": {"owner": "$CURRENT_USER", "status": "draft"}},
        ]),
    )
    .await;
    env.permissions(
        &roles.scoped,
        json!([
            {"collection": c, "action": "read"},
            {"collection": c, "action": "create", "filter": {"owner": "$CURRENT_USER"}},
            {"collection": c, "action": "update", "filter": {"owner": "$CURRENT_USER"}},
            {"collection": c, "action": "delete", "filter": {"owner": "$CURRENT_USER"}},
        ]),
    )
    .await;
    env.permissions(
        &roles.reader,
        json!([
            {"collection": c, "action": "read", "fields": ["title", "status", "views"],
             "filter": {"status": "published"}},
        ]),
    )
    .await;
    env.permissions(
        "public",
        json!([
            {"collection": c, "action": "read", "fields": ["title"],
             "filter": {"status": "published"}},
        ]),
    )
    .await;
    let _ = cast;
}

struct Roles {
    author: String,
    scoped: String,
    reader: String,
}

async fn transcript(env: &Env, coll: &str, cast: &Cast, roles: &Roles) -> Vec<String> {
    permissions_for(env, coll, cast, roles).await;
    let mut run = Run {
        env,
        coll: coll.to_string(),
        norm: Normalizer::new(coll),
        log: Vec::new(),
    };
    let (alice, bob) = (cast.alice.0.clone(), cast.bob.0.clone());
    // the users get their placeholders in a fixed order
    for u in [&alice, &bob, &cast.carol.0, &cast.dave.0] {
        run.norm.string(u);
    }
    let callers: Vec<(&str, Client)> = vec![
        ("anon", env.anon.clone()),
        ("alice", cast.alice.1.clone()),
        ("bob", cast.bob.1.clone()),
        ("carol", cast.carol.1.clone()),
        ("dave", cast.dave.1.clone()),
        ("admin", env.admin.clone()),
    ];
    for (who, c) in callers {
        let ids = run.seed(&alice, &bob).await;
        run.reads(who, &c, &ids).await;
        run.writes(who, &c, &ids, &alice, &bob).await;
        run.clear().await;
    }
    run.log
}

#[tokio::test(flavor = "multi_thread")]
async fn flex_and_typed_collections_answer_every_role_alike() {
    let env = Env::with_flex().await;
    let fields: Value = serde_json::from_str(FIELDS).unwrap();
    env.collection("ptyped", fields.clone()).await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "pflex", "mode": "flex", "fields": fields}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");

    let roles = Roles {
        author: env.role("author").await,
        scoped: env.role("scoped").await,
        reader: env.role("reader").await,
    };
    let cast = Cast {
        alice: env.user("alice", Some(&roles.author)).await,
        bob: env.user("bob", Some(&roles.author)).await,
        carol: env.user("carol", Some(&roles.scoped)).await,
        dave: env.user("dave", Some(&roles.reader)).await,
    };

    let typed = transcript(&env, "ptyped", &cast, &roles).await;
    let flex = transcript(&env, "pflex", &cast, &roles).await;
    assert_eq!(typed.len(), flex.len(), "same number of steps");
    assert!(
        typed.len() > 300,
        "the scenario is substantial: {}",
        typed.len()
    );

    let diffs: Vec<String> = typed
        .iter()
        .zip(&flex)
        .filter(|(t, f)| t != f)
        .map(|(t, f)| format!("typed: {t}\nflex : {f}"))
        .collect();
    assert!(
        diffs.is_empty(),
        "{} of {} steps differ:\n{}",
        diffs.len(),
        typed.len(),
        diffs.join("\n\n")
    );

    // the scenario is not vacuous: both successes and each kind of refusal occurred
    let all = typed.join("\n");
    for needle in [
        " 200 ",
        " 201 ",
        " 204 ",
        " 401 ",
        " 403 ",
        " 404 ",
        "\"validation_failed\"",
        "\"field_not_allowed\"",
        "\"forbidden\"",
        "\"unknown_field\"",
        "\"invalid_value\"",
    ] {
        assert!(all.contains(needle), "no step produced {needle}");
    }
    env.cleanup().await;
}
