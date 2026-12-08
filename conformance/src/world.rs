//! A throw-away node: a fresh PostgreSQL database, an in-process `ochna-server`
//! [`Node`], and every principal of a fixture ready to send requests.

use std::{collections::BTreeMap, str::FromStr};

use axum::{
    body::Body,
    http::{Method, Request},
};
use http_body_util::BodyExt;
use ochna_auth::{AuthConfig, PasswordParams};
use ochna_flex::{FlexConfig, FlexStore};
use ochna_schema::{SchemaSnapshot, sync::SyncConfig};
use ochna_server::{CorsPolicy, Node, ServerOptions};
use serde_json::{Value as Json, json};
use sqlx::{
    AssertSqlSafe, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use tower::ServiceExt;
use uuid::Uuid;

use crate::scenario::Fixture;

const JWT_SECRET: &str = "conformance-test-secret-0123456789abcdef";
const ADMIN_EMAIL: &str = "admin@conformance.test";
const PASSWORD: &str = "correct horse battery staple";
const DEFAULT_URL: &str = "postgres://postgres@127.0.0.1:5433/ochna_test";

/// Where the suite finds PostgreSQL (`TEST_DATABASE_URL`, a superuser: it
/// creates and drops one database per run).
pub fn test_url() -> String {
    std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| DEFAULT_URL.to_string())
}

/// A raw HTTP reply.
pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Json {
        serde_json::from_slice(&self.body).unwrap_or(Json::Null)
    }
}

/// One principal: an in-process HTTP client that is anonymous or carries a
/// bearer token.
#[derive(Clone)]
pub struct Client {
    router: axum::Router,
    token: Option<String>,
}

impl Client {
    pub async fn request(
        &self,
        method: &str,
        uri: &str,
        headers: &[(String, String)],
        body: Vec<u8>,
    ) -> Reply {
        let mut req = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).expect("http method"))
            .uri(uri);
        if let Some(t) = &self.token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        for (k, v) in headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = self
            .router
            .clone()
            .oneshot(req.body(Body::from(body)).expect("request"))
            .await
            .expect("the router is infallible");
        let status = resp.status().as_u16();
        let body = resp
            .into_body()
            .collect()
            .await
            .expect("response body")
            .to_bytes()
            .to_vec();
        Reply { status, body }
    }

    /// A JSON request; the body, when present, is sent as `application/json`.
    pub async fn json(&self, method: &str, uri: &str, body: Option<&Json>) -> (u16, Json) {
        let headers: Vec<(String, String)> = body
            .iter()
            .map(|_| ("content-type".to_string(), "application/json".to_string()))
            .collect();
        let r = self
            .request(
                method,
                uri,
                &headers,
                body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
            )
            .await;
        (r.status, r.json())
    }
}

/// A node on its own database with all the fixture's principals.
pub struct World {
    admin_pool: PgPool,
    db_name: String,
    /// The pool of the node under test, also used to seed and to count rows.
    pub pool: PgPool,
    /// The flex database (only when the fixture is a flex one) and its name.
    flex: Option<(PgPool, String)>,
    pub node: Node,
    /// `admin`, `anon`, `bogus` (an invalid token), every user and every API token by name.
    clients: BTreeMap<String, Client>,
    /// Seed row key -> id.
    pub rows: BTreeMap<String, String>,
    /// User name -> id.
    pub users: BTreeMap<String, String>,
}

fn test_options() -> ServerOptions {
    let mut auth = AuthConfig::new(JWT_SECRET);
    auth.password = PasswordParams::insecure_fast_for_tests();
    let mut opts = ServerOptions::new(auth);
    opts.cors = CorsPolicy::Permissive;
    opts
}

/// The URL of database `name` on the server `url` points to.
fn flex_url(url: &str, name: &str) -> String {
    let (head, query) = match url.split_once('?') {
        Some((h, q)) => (h, format!("?{q}")),
        None => (url, String::new()),
    };
    let base = head.rsplit_once('/').map_or(head, |(b, _)| b);
    format!("{base}/{name}{query}")
}

/// The PostgreSQL type a flex value of `ty` is cast to when seeding.
fn flex_cast(ty: ochna_schema::FieldType) -> &'static str {
    use ochna_schema::FieldType::*;
    match ty {
        String => "varchar(255)",
        Text => "text",
        Integer => "integer",
        Bigint => "bigint",
        Boolean => "boolean",
        Decimal => "numeric",
        Timestamp => "timestamptz",
        Uuid => "uuid",
        Json => "jsonb",
    }
}

/// The deterministic id of the n-th seed row.
fn seed_id(n: usize) -> String {
    format!("00000000-0000-4000-8000-{:012x}", 0x1000 + n)
}

fn ident_ok(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Replace `"$row:k"` and `"$user:n"` strings (deep) by ids.
pub fn substitute(v: &mut Json, rows: &BTreeMap<String, String>, users: &BTreeMap<String, String>) {
    match v {
        Json::String(s) => {
            if let Some(k) = s.strip_prefix("$row:") {
                *s = rows
                    .get(k)
                    .unwrap_or_else(|| panic!("scenario refers to unknown seed row '{k}'"))
                    .clone();
            } else if let Some(k) = s.strip_prefix("$user:") {
                *s = users
                    .get(k)
                    .unwrap_or_else(|| panic!("scenario refers to unknown user '{k}'"))
                    .clone();
            }
        }
        Json::Array(a) => a.iter_mut().for_each(|x| substitute(x, rows, users)),
        Json::Object(o) => o.values_mut().for_each(|x| substitute(x, rows, users)),
        _ => {}
    }
}

impl World {
    /// Create the database, start the node and build everything in `fixture`.
    pub async fn build(fixture: &Fixture) -> World {
        let url = test_url();
        let base = PgConnectOptions::from_str(&ochna_db::normalize_database_url(&url))
            .expect("TEST_DATABASE_URL must be a valid postgres URL");
        let admin_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(base.clone())
            .await
            .unwrap_or_else(|e| {
                panic!(
                    "cannot connect to PostgreSQL at {url}: {e}\n\
                     start one with crates/scripts/test-pg.sh start and set TEST_DATABASE_URL"
                )
            });
        let db_name = format!("ochna_conf_{}", Uuid::new_v4().simple());
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{db_name}\"")))
            .execute(&admin_pool)
            .await
            .expect("create the conformance database");
        let pool = PgPoolOptions::new()
            .max_connections(6)
            .connect_with(base.clone().database(&db_name))
            .await
            .expect("connect to the conformance database");
        let mut opts = test_options();
        let mut flex = None;
        if fixture.flex {
            let name = format!("ochna_conf_flex_{}", Uuid::new_v4().simple());
            sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
                .execute(&admin_pool)
                .await
                .expect("create the conformance flex database");
            let fpool = PgPoolOptions::new()
                .max_connections(4)
                .connect_with(base.clone().database(&name))
                .await
                .expect("connect to the conformance flex database");
            opts.flex = Some(FlexConfig::new(flex_url(&url, &name)));
            flex = Some((fpool, name));
        }
        let node = Node::start_with_pool(pool.clone(), "conf".into(), SyncConfig::default(), opts)
            .await
            .expect("start the node");

        let anon = Client {
            router: node.router.clone(),
            token: None,
        };
        node.auth
            .bootstrap_admin(ADMIN_EMAIL, PASSWORD)
            .await
            .expect("bootstrap the administrator");
        let admin = login(&anon, &node, ADMIN_EMAIL).await;
        let mut clients = BTreeMap::new();
        clients.insert("anon".to_string(), anon.clone());
        clients.insert("admin".to_string(), admin.clone());
        // A credential that does not exist: never downgraded to anonymous.
        clients.insert(
            "bogus".to_string(),
            Client {
                router: node.router.clone(),
                token: Some("ochna_pat_this-token-does-not-exist-0000000000".to_string()),
            },
        );

        let mut w = World {
            admin_pool,
            db_name,
            pool,
            flex,
            node,
            clients,
            rows: BTreeMap::new(),
            users: BTreeMap::new(),
        };
        w.apply(fixture, &anon, &admin).await;
        w.finish_seeding().await;
        w
    }

    async fn apply(&mut self, f: &Fixture, anon: &Client, admin: &Client) {
        for c in &f.collections {
            let mut body = json!({"name": c.name, "fields": c.fields});
            if f.flex {
                body["mode"] = json!("flex");
            }
            if c.workflow {
                body["workflow"] = json!("draft_publish");
            }
            let (s, b) = admin.json("POST", "/schema/collections", Some(&body)).await;
            assert_eq!(s, 201, "create collection {}: {b}", c.name);
        }
        let mut role_ids = BTreeMap::new();
        for r in &f.roles {
            let id = if r.name == "public" {
                "public".to_string()
            } else {
                let (s, b) = admin
                    .json(
                        "POST",
                        "/roles",
                        Some(&json!({"name": r.name, "app_access": false})),
                    )
                    .await;
                assert_eq!(s, 201, "create role {}: {b}", r.name);
                b["data"]["id"].as_str().expect("role id").to_string()
            };
            let (s, b) = admin
                .json(
                    "PUT",
                    &format!("/roles/{id}/permissions"),
                    Some(&r.permissions),
                )
                .await;
            assert_eq!(s, 200, "set permissions of {}: {b}", r.name);
            role_ids.insert(r.name, id);
        }
        for u in &f.users {
            let email = format!("{}@conformance.test", u.name);
            let mut body = json!({"email": email, "password": PASSWORD});
            if let Some(role) = u.role {
                body["role_id"] = json!(
                    role_ids
                        .get(role)
                        .unwrap_or_else(|| panic!("user {} has unknown role {role}", u.name))
                );
            }
            let (s, b) = admin.json("POST", "/users", Some(&body)).await;
            assert_eq!(s, 201, "create user {}: {b}", u.name);
            self.users.insert(
                u.name.to_string(),
                b["data"]["id"].as_str().unwrap().to_string(),
            );
            let client = login(anon, &self.node, &email).await;
            self.clients.insert(u.name.to_string(), client);
        }
        for t in &f.tokens {
            let user_id = self
                .users
                .get(t.user)
                .unwrap_or_else(|| panic!("token {} of unknown user {}", t.name, t.user))
                .clone();
            let (s, b) = admin
                .json(
                    "POST",
                    "/tokens",
                    Some(&json!({"name": t.name, "user_id": user_id})),
                )
                .await;
            assert_eq!(s, 201, "create token {}: {b}", t.name);
            self.clients.insert(
                t.name.to_string(),
                Client {
                    router: self.node.router.clone(),
                    token: Some(
                        b["data"]["token"]
                            .as_str()
                            .expect("token secret")
                            .to_string(),
                    ),
                },
            );
        }
        for (n, row) in f.seed.iter().enumerate() {
            self.rows.insert(row.key.to_string(), seed_id(n));
        }
        for (n, row) in f.seed.iter().enumerate() {
            let mut data = row.data.clone();
            substitute(&mut data, &self.rows, &self.users);
            let obj = data.as_object_mut().expect("seed data is an object");
            obj.insert("id".into(), json!(seed_id(n)));
            // Distinct, ordered timestamps unless the row sets its own.
            let ts = format!("2026-01-01T00:{:02}:{:02}Z", (n / 60) % 60, n % 60);
            obj.entry("created_at").or_insert(json!(ts));
            obj.entry("updated_at").or_insert(json!(ts));
            let cols: Vec<&String> = obj.keys().collect();
            assert!(
                ident_ok(row.collection) && cols.iter().all(|c| ident_ok(c)),
                "bad identifier in seed row {}",
                row.key
            );
            if f.flex {
                self.seed_flex(row.collection, &data, row.key).await;
                continue;
            }
            let col_list = cols
                .iter()
                .map(|c| format!("\"{c}\""))
                .collect::<Vec<_>>()
                .join(", ");
            let table = format!("\"c_{}\"", row.collection);
            let sql = format!(
                "INSERT INTO {table} ({col_list}) SELECT {col_list} FROM jsonb_populate_record(NULL::{table}, $1::jsonb)"
            );
            sqlx::query(AssertSqlSafe(sql))
                .bind(&data)
                .execute(&self.pool)
                .await
                .unwrap_or_else(|e| panic!("seed row {}: {e}", row.key));
        }
    }

    /// Insert a seed row of a flex collection straight into the flex database
    /// (entity, one value row per non-null field), with its deterministic id and
    /// timestamps. The projection is rebuilt once all rows are in
    /// ([`World::finish_seeding`]).
    async fn seed_flex(&self, collection: &str, data: &Json, key: &str) {
        let (fpool, _) = self
            .flex
            .as_ref()
            .expect("a flex fixture has a flex database");
        let obj = data.as_object().expect("seed data is an object");
        let id: Uuid = obj["id"].as_str().expect("id").parse().expect("uuid id");
        sqlx::query(
            "INSERT INTO flex_entities (id, collection, created_at, updated_at) \
             VALUES ($1, $2, CAST($3 AS text)::timestamptz, CAST($4 AS text)::timestamptz)",
        )
        .bind(id)
        .bind(collection)
        .bind(obj["created_at"].as_str().expect("created_at"))
        .bind(obj["updated_at"].as_str().expect("updated_at"))
        .execute(fpool)
        .await
        .unwrap_or_else(|e| panic!("seed entity {key}: {e}"));
        let snapshot = self.snapshot();
        let def = snapshot.collection(collection).expect("seeded collection");
        for (name, value) in obj {
            if value.is_null() || ["id", "created_at", "updated_at"].contains(&name.as_str()) {
                continue;
            }
            let field = def
                .field(name)
                .unwrap_or_else(|| panic!("seed row {key}: unknown field {name}"));
            let table = ochna_flex::value::table(field.field_type);
            let text = match value {
                Json::String(s) => s.clone(),
                other => other.to_string(),
            };
            let attr: i32 = sqlx::query_scalar(
                "SELECT id FROM flex_attributes WHERE collection = $1 AND name = $2 AND retired_at IS NULL",
            )
            .bind(collection)
            .bind(name)
            .fetch_one(fpool)
            .await
            .unwrap_or_else(|e| panic!("seed row {key}: attribute {name}: {e}"));
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {table} (entity_id, attr_id, value) VALUES ($1, $2, CAST($3 AS text)::{})",
                flex_cast(field.field_type)
            )))
            .bind(id)
            .bind(attr)
            .bind(text)
            .execute(fpool)
            .await
            .unwrap_or_else(|e| panic!("seed row {key}: value of {name}: {e}"));
        }
    }

    /// Build the JSONB projection of every flex collection after seeding.
    async fn finish_seeding(&self) {
        let Some((fpool, _)) = &self.flex else { return };
        let store = FlexStore::new(fpool.clone(), std::time::Duration::from_millis(50));
        for c in self.snapshot().collections.values().filter(|c| c.is_flex()) {
            store
                .set_projection(&c.name, true)
                .await
                .unwrap_or_else(|e| panic!("projection of {}: {e}", c.name));
        }
    }

    /// The client of a principal (`admin`, `anon`, a user or a token name).
    pub fn client(&self, who: &str) -> &Client {
        self.clients
            .get(who)
            .unwrap_or_else(|| panic!("scenario uses unknown principal '{who}'"))
    }

    pub fn snapshot(&self) -> SchemaSnapshot {
        (*self.node.service.snapshot()).clone()
    }

    /// Number of rows in a collection, counted by PostgreSQL itself (in the
    /// flex database for a flex collection).
    pub async fn db_count(&self, collection: &str) -> i64 {
        assert!(ident_ok(collection));
        if let Some((fpool, _)) = &self.flex
            && self
                .snapshot()
                .collection(collection)
                .is_some_and(|c| c.is_flex())
        {
            return sqlx::query_scalar("SELECT count(*) FROM flex_entities WHERE collection = $1")
                .bind(collection)
                .fetch_one(fpool)
                .await
                .unwrap_or_else(|e| panic!("count {collection}: {e}"));
        }
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT count(*) FROM \"c_{collection}\""
        )))
        .fetch_one(&self.pool)
        .await
        .unwrap_or_else(|e| panic!("count {collection}: {e}"))
    }

    /// Drop the node and the database.
    pub async fn close(self) {
        let World {
            admin_pool,
            db_name,
            pool,
            flex,
            node,
            ..
        } = self;
        drop(node);
        pool.close().await;
        if let Some((fpool, name)) = flex {
            fpool.close().await;
            let _ = sqlx::query(AssertSqlSafe(format!(
                "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
            )))
            .execute(&admin_pool)
            .await;
        }
        let _ = sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS \"{db_name}\" WITH (FORCE)"
        )))
        .execute(&admin_pool)
        .await;
        admin_pool.close().await;
    }
}

async fn login(anon: &Client, node: &Node, email: &str) -> Client {
    let (s, b) = anon
        .json(
            "POST",
            "/auth/login",
            Some(&json!({"email": email, "password": PASSWORD})),
        )
        .await;
    assert_eq!(s, 200, "login of {email}: {b}");
    Client {
        router: node.router.clone(),
        token: Some(
            b["data"]["access_token"]
                .as_str()
                .expect("access token")
                .to_string(),
        ),
    }
}
