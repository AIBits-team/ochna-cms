//! Measurements for ADR-008. Not a test: it prints timings.
//!
//!   cargo run --release -p ochna-flex --example flex_bench
//!
//! Environment (all optional except a reachable PostgreSQL in TEST_DATABASE_URL):
//!   TEST_DATABASE_URL     superuser URL of the server (TCP); databases are created and dropped
//!   FLEX_BENCH_N          entities per variant (default 10000)
//!   FLEX_BENCH_READS      repetitions of each read measurement (default 2000)
//!   FLEX_BENCH_PING       round trips of the transport measurement (default 20000)
//!   FLEX_BENCH_ONLY       `transports` skips the storage variants
//!   FLEX_BENCH_PEER_URL   a Unix socket URL using peer authentication; only connected and checked
//!
//! Four storage variants hold the same 10-attribute records, each in its own
//! database: `eav` (value tables only), `eav+doc` (value tables + JSONB
//! projection), `jsonb` (one `(id, doc jsonb)` table with an expression index on
//! the filtered attribute) and `typed` (a real table through the typed Ochna path
//! with a btree index on the filtered column). All but `jsonb` run through the
//! Operation IR end to end; `jsonb` is hand-written SQL, the best case for it.

use std::{str::FromStr, time::Instant};

use ochna_flex::{AttributeSpec, CollectionOptions, FlexStore};
use ochna_query::{Operation, Scope, VarContext};
use ochna_schema::{
    ApplyOptions, Change, CollectionDef, FieldDef, FieldType, SchemaService, SchemaSnapshot,
};
use serde_json::{Value, json};
use sqlx::{
    AssertSqlSafe, PgPool, Row,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use uuid::Uuid;

const ATTRS: [(&str, FieldType); 10] = [
    ("s0", FieldType::String),
    ("s1", FieldType::String),
    ("s2", FieldType::String),
    ("n0", FieldType::Integer),
    ("n1", FieldType::Bigint),
    ("d0", FieldType::Decimal),
    ("f0", FieldType::Boolean),
    ("t0", FieldType::Timestamp),
    ("u0", FieldType::Uuid),
    ("j0", FieldType::Json),
];

fn env_num(k: &str, d: usize) -> usize {
    std::env::var(k)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(d)
}

fn record(i: usize) -> Value {
    json!({
        "s0": format!("title {i}"),
        "s1": format!("cat{}", i % 50),
        "s2": format!("user{}", i % 977),
        "n0": i % 1000,
        "n1": (i as i64) * 1000,
        "d0": format!("{}.{:02}", i % 500, i % 100),
        "f0": i.is_multiple_of(2),
        "t0": format!("2026-{:02}-{:02}T{:02}:{:02}:00.000000Z", 1 + (i / 40000) % 12, 1 + (i / 1440) % 28, (i / 60) % 24, i % 60),
        "u0": Uuid::from_u128(i as u128 + 1).to_string(),
        "j0": {"k": i % 10, "tags": ["a", "b"]},
    })
}

/// Tiny deterministic generator (no rand dependency).
struct Rng(u64);
impl Rng {
    fn next(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound as u64) as usize
    }
}

#[derive(Default)]
struct Stat(Vec<f64>);
impl Stat {
    fn push(&mut self, since: Instant) {
        self.0.push(since.elapsed().as_secs_f64() * 1e6);
    }
    fn report(&mut self) -> String {
        self.0.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let n = self.0.len();
        let mean = self.0.iter().sum::<f64>() / n as f64;
        format!(
            "mean {:>8.0} us  p50 {:>8.0}  p99 {:>8.0}",
            mean,
            self.0[n / 2],
            self.0[(n * 99 / 100).min(n - 1)]
        )
    }
}

async fn admin(base: &PgConnectOptions) -> PgPool {
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(base.clone())
        .await
        .expect("connect to TEST_DATABASE_URL")
}

async fn make_db(admin: &PgPool, base: &PgConnectOptions, tag: &str) -> (String, PgPool) {
    let name = format!("flex_bench_{tag}_{}", Uuid::new_v4().simple());
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
        .execute(admin)
        .await
        .unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(base.clone().database(&name))
        .await
        .unwrap();
    (name, pool)
}

/// Total size (tables + indexes + toast) of everything in schema `public`.
async fn size_mb(pool: &PgPool) -> f64 {
    let bytes: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(pg_total_relation_size(c.oid)), 0)::bigint FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relkind = 'r'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    bytes as f64 / 1_048_576.0
}

enum Kind {
    Flex(FlexStore),
    Typed(std::sync::Arc<SchemaSnapshot>),
    Jsonb,
}

struct Variant {
    name: &'static str,
    pool: PgPool,
    kind: Kind,
    ids: Vec<Uuid>,
}

impl Variant {
    async fn op(&self, op: Value) -> ochna_query::Output {
        let op: Operation = serde_json::from_value(op).unwrap();
        match &self.kind {
            Kind::Flex(s) => {
                s.execute(op, Scope::default(), VarContext::anonymous())
                    .await
            }
            Kind::Typed(schema) => {
                ochna_query::execute(
                    &self.pool,
                    schema,
                    op,
                    Scope::default(),
                    VarContext::anonymous(),
                )
                .await
            }
            Kind::Jsonb => unreachable!(),
        }
        .unwrap()
    }

    async fn insert(&mut self, n: usize, batch: usize) -> f64 {
        let started = Instant::now();
        let mut i = 0;
        while i < n {
            let end = (i + batch).min(n);
            let items: Vec<Value> = (i..end).map(record).collect();
            match &self.kind {
                Kind::Jsonb => {
                    let ids: Vec<Uuid> = (i..end).map(|_| Uuid::new_v4()).collect();
                    let docs: Vec<String> = items.iter().map(|v| v.to_string()).collect();
                    sqlx::query("INSERT INTO doc_t (id, doc) SELECT a, b::jsonb FROM UNNEST($1::uuid[], $2::text[]) t(a, b)")
                        .bind(&ids)
                        .bind(&docs)
                        .execute(&self.pool)
                        .await
                        .unwrap();
                    self.ids.extend(ids);
                }
                _ => {
                    let out = self
                        .op(json!({"op": "create", "collection": "bench", "items": items}))
                        .await;
                    self.ids.extend(
                        out.rows
                            .iter()
                            .map(|r| Uuid::parse_str(r["id"].as_str().unwrap()).unwrap()),
                    );
                }
            }
            i = end;
        }
        started.elapsed().as_secs_f64()
    }

    async fn point(&self, id: Uuid) {
        match &self.kind {
            Kind::Jsonb => {
                let _: Value = sqlx::query("SELECT to_jsonb(t) FROM doc_t t WHERE id = $1")
                    .bind(id)
                    .fetch_one(&self.pool)
                    .await
                    .unwrap()
                    .try_get(0)
                    .unwrap();
            }
            _ => {
                let out = self
                    .op(json!({"op": "read", "collection": "bench", "filter": {"id": id}, "limit": 1}))
                    .await;
                assert_eq!(out.rows.len(), 1);
            }
        }
    }

    /// `n0 = v`, first 20 by id.
    async fn filter_eq(&self, v: usize) -> usize {
        match &self.kind {
            Kind::Jsonb => sqlx::query(
                "SELECT to_jsonb(t) FROM doc_t t WHERE (doc->>'n0')::int = $1 ORDER BY id LIMIT 20",
            )
            .bind(v as i32)
            .fetch_all(&self.pool)
            .await
            .unwrap()
            .len(),
            _ => self
                .op(json!({"op": "read", "collection": "bench", "filter": {"n0": v}, "limit": 20}))
                .await
                .rows
                .len(),
        }
    }

    /// Top 20 by `n0` (all rows are candidates).
    async fn top_n(&self, desc: bool) -> usize {
        match &self.kind {
            Kind::Jsonb => sqlx::query(if desc {
                "SELECT to_jsonb(t) FROM doc_t t ORDER BY (doc->>'n0')::int DESC, id LIMIT 20"
            } else {
                "SELECT to_jsonb(t) FROM doc_t t ORDER BY (doc->>'n0')::int ASC, id LIMIT 20"
            })
            .fetch_all(&self.pool)
            .await
            .unwrap()
            .len(),
            _ => self
                .op(json!({"op": "read", "collection": "bench", "sort": [{"field": "n0", "desc": desc}], "limit": 20}))
                .await
                .rows
                .len(),
        }
    }

    /// A page of 100 whole entities in id order, from a random offset.
    async fn page(&self, offset: usize) -> usize {
        match &self.kind {
            Kind::Jsonb => {
                sqlx::query("SELECT to_jsonb(t) FROM doc_t t ORDER BY id LIMIT 100 OFFSET $1")
                    .bind(offset as i64)
                    .fetch_all(&self.pool)
                    .await
                    .unwrap()
                    .len()
            }
            _ => self
                .op(json!({"op": "read", "collection": "bench", "limit": 100, "offset": offset}))
                .await
                .rows
                .len(),
        }
    }

    /// `f0 = true` with total count, 1 row (a count over half the table).
    async fn count_half(&self) -> u64 {
        match &self.kind {
            Kind::Jsonb => sqlx::query_scalar::<_, i64>("SELECT count(*) FROM doc_t WHERE (doc->>'f0')::boolean")
                .fetch_one(&self.pool)
                .await
                .unwrap() as u64,
            _ => self
                .op(json!({"op": "read", "collection": "bench", "filter": {"f0": true}, "limit": 1, "total_count": true}))
                .await
                .total_count
                .unwrap(),
        }
    }

    async fn update_one(&self, id: Uuid, v: usize) {
        match &self.kind {
            Kind::Jsonb => {
                sqlx::query("UPDATE doc_t SET doc = jsonb_set(doc, '{s0}', to_jsonb($2::text)) WHERE id = $1")
                    .bind(id)
                    .bind(format!("edited {v}"))
                    .execute(&self.pool)
                    .await
                    .unwrap();
            }
            _ => {
                let out = self
                    .op(json!({"op": "update", "collection": "bench", "target": {"id": id}, "patch": {"s0": format!("edited {v}")}}))
                    .await;
                assert_eq!(out.rows.len(), 1);
            }
        }
    }
}

async fn build(admin: &PgPool, base: &PgConnectOptions, name: &'static str) -> Variant {
    let (_db, pool) = make_db(admin, base, &name.replace('+', "_")).await;
    let kind = match name {
        "eav" | "eav+doc" => {
            ochna_flex::migrate(&pool).await.unwrap();
            let store = FlexStore::new(pool.clone(), std::time::Duration::from_secs(60));
            store
                .create_collection(
                    "bench",
                    CollectionOptions {
                        infer_attributes: false,
                        projection: name == "eav+doc",
                    },
                )
                .await
                .unwrap();
            for (n, t) in ATTRS {
                store
                    .define_attribute("bench", AttributeSpec::new(n, t))
                    .await
                    .unwrap();
            }
            Kind::Flex(store)
        }
        "typed" => {
            ochna_db::run_migrations(&pool).await.unwrap();
            let service = SchemaService::start(pool.clone(), "bench").await.unwrap();
            let fields = ATTRS.iter().map(|(n, t)| FieldDef::new(*n, *t)).collect();
            service
                .apply(
                    Change::CreateCollection(CollectionDef::new("bench", fields)),
                    ApplyOptions::default(),
                )
                .await
                .unwrap();
            sqlx::query("CREATE INDEX ON c_bench (n0)")
                .execute(&pool)
                .await
                .unwrap();
            Kind::Typed(service.snapshot())
        }
        "jsonb" => {
            sqlx::query("CREATE TABLE doc_t (id uuid PRIMARY KEY, doc jsonb NOT NULL)")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("CREATE INDEX ON doc_t (((doc->>'n0')::int))")
                .execute(&pool)
                .await
                .unwrap();
            Kind::Jsonb
        }
        _ => unreachable!(),
    };
    Variant {
        name,
        pool,
        kind,
        ids: Vec::new(),
    }
}

async fn workloads(n: usize, reads: usize) {
    let base = PgConnectOptions::from_str(&ochna_db::normalize_database_url(
        &std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL"),
    ))
    .unwrap();
    let admin = admin(&base).await;
    println!(
        "# workloads: N = {n} entities x 10 attributes, {reads} repetitions per read measurement, TCP loopback, 1 client\n"
    );
    println!(
        "{:<8} {:>9} {:>10} {:>9}",
        "variant", "insert/s", "insert s", "size MB"
    );
    let mut variants = Vec::new();
    for name in ["eav", "eav+doc", "jsonb", "typed"] {
        let mut v = build(&admin, &base, name).await;
        let secs = v.insert(n, 500).await;
        sqlx::query("ANALYZE").execute(&v.pool).await.unwrap();
        println!(
            "{:<8} {:>9.0} {:>10.2} {:>9.1}",
            v.name,
            n as f64 / secs,
            secs,
            size_mb(&v.pool).await
        );
        variants.push(v);
    }
    println!();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for (label, divisor) in [
        ("point read by id (whole entity)", 1),
        ("filter n0 = v, 20 rows", 1),
        ("top 20 by n0 asc (whole table)", 10),
        ("top 20 by n0 desc (whole table)", 10),
        ("page of 100 entities at random offset", 4),
        ("count where f0 = true (half the table)", 20),
        ("update one attribute of one entity", 1),
    ] {
        println!("## {label}");
        for v in &variants {
            let reps = (reads / divisor).max(20);
            let mut stat = Stat::default();
            // warm-up
            for _ in 0..(reps / 10).max(3) {
                run_one(v, label, &mut rng).await;
            }
            for _ in 0..reps {
                let t = Instant::now();
                run_one(v, label, &mut rng).await;
                stat.push(t);
            }
            println!("  {:<8} {}   (n={reps})", v.name, stat.report());
        }
    }
    for v in variants {
        v.pool.close().await;
    }
}

async fn run_one(v: &Variant, label: &str, rng: &mut Rng) {
    let n = v.ids.len();
    match label {
        l if l.starts_with("point") => v.point(v.ids[rng.next(n)]).await,
        l if l.starts_with("filter") => {
            assert!(v.filter_eq(rng.next(1000)).await > 0);
        }
        l if l.starts_with("top") => {
            assert_eq!(v.top_n(l.contains(" desc ")).await, 20);
        }
        l if l.starts_with("page") => {
            assert!(v.page(rng.next(n.saturating_sub(100).max(1))).await > 0);
        }
        l if l.starts_with("count") => {
            assert!(v.count_half().await > 0);
        }
        _ => v.update_one(v.ids[rng.next(n)], rng.next(1_000_000)).await,
    }
}

async fn transports(pings: usize) {
    let base_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let base = PgConnectOptions::from_str(&ochna_db::normalize_database_url(&base_url)).unwrap();
    let admin = admin(&base).await;
    let dirs: String = sqlx::query_scalar("SHOW unix_socket_directories")
        .fetch_one(&admin)
        .await
        .unwrap();
    let port: String = sqlx::query_scalar("SHOW port")
        .fetch_one(&admin)
        .await
        .unwrap();
    let dir = dirs.split(',').map(str::trim).find(|d| {
        std::path::Path::new(d)
            .join(format!(".s.PGSQL.{port}"))
            .exists()
    });
    println!("\n# transports: one connection, sequential");
    let Some(dir) = dir else {
        println!("  (no Unix socket of the server is reachable from this machine; skipped)");
        return;
    };
    let (db, pool0) = make_db(&admin, &base, "transport").await;
    ochna_flex::migrate(&pool0).await.unwrap();
    pool0.close().await;
    // Both transports are measured in alternating rounds, so that load from
    // other processes on the machine hits them equally; a round's result is its mean.
    let rounds = 7;
    let per_round = (pings / rounds).max(100);
    let mut setups = Vec::new();
    for (label, opts) in [
        ("tcp loopback", base.clone().database(&db)),
        (
            "unix socket",
            base.clone()
                .database(&db)
                .socket(dir)
                .port(port.parse().unwrap()),
        ),
    ] {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        let store = FlexStore::new(pool.clone(), std::time::Duration::from_secs(60));
        let coll = label.replace(' ', "_");
        store
            .create_collection(
                &coll,
                CollectionOptions {
                    infer_attributes: false,
                    projection: true,
                },
            )
            .await
            .unwrap();
        for (n, t) in ATTRS {
            store
                .define_attribute(&coll, AttributeSpec::new(n, t))
                .await
                .unwrap();
        }
        let created = store
            .execute(
                serde_json::from_value(json!({"op": "create", "collection": coll, "items": (0..200).map(record).collect::<Vec<_>>()})).unwrap(),
                Scope::default(),
                VarContext::anonymous(),
            )
            .await
            .unwrap();
        let ids: Vec<String> = created
            .rows
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect();
        setups.push((
            label,
            pool,
            store,
            coll,
            ids,
            [Vec::new(), Vec::new(), Vec::new()],
        ));
    }
    let mut rng = Rng(42);
    for _round in 0..rounds {
        for (_, pool, store, coll, ids, means) in setups.iter_mut() {
            let mut ping = Stat::default();
            for _ in 0..per_round {
                let t = Instant::now();
                sqlx::query("SELECT 1").execute(&*pool).await.unwrap();
                ping.push(t);
            }
            let mut read = Stat::default();
            for _ in 0..per_round / 4 {
                let op: Operation = serde_json::from_value(json!({"op": "read", "collection": coll, "filter": {"id": ids[rng.next(ids.len())]}, "limit": 1})).unwrap();
                let t = Instant::now();
                let out = store
                    .execute(op, Scope::default(), VarContext::anonymous())
                    .await
                    .unwrap();
                read.push(t);
                assert_eq!(out.rows.len(), 1);
            }
            let mut bulk = Stat::default();
            for i in 0..5 {
                let items: Vec<Value> = (0..100).map(|j| record(i * 100 + j)).collect();
                let op: Operation = serde_json::from_value(
                    json!({"op": "create", "collection": coll, "items": items}),
                )
                .unwrap();
                let t = Instant::now();
                store
                    .execute(op, Scope::default(), VarContext::anonymous())
                    .await
                    .unwrap();
                bulk.push(t);
            }
            for (slot, st) in means.iter_mut().zip([&ping, &read, &bulk]) {
                slot.push(st.0.iter().sum::<f64>() / st.0.len() as f64);
            }
        }
    }
    println!(
        "  {rounds} alternating rounds; per round {per_round} x SELECT 1, {} x point read, 5 x create(100 entities x 10 attrs); the table shows the median / min / max of the round means (us)",
        per_round / 4
    );
    for (label, pool, _store, _coll, _ids, means) in setups {
        for (what, m) in ["SELECT 1", "point read", "create 100x10"]
            .iter()
            .zip(means)
        {
            let mut m = m;
            m.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!(
                "  {label:<13} {what:<14} median {:>8.0}   min {:>8.0}   max {:>8.0}",
                m[m.len() / 2],
                m[0],
                m[m.len() - 1]
            );
        }
        pool.close().await;
    }
    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE \"{db}\" WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .unwrap();
    if let Ok(peer) = std::env::var("FLEX_BENCH_PEER_URL") {
        let pool = ochna_flex::connect(&ochna_flex::FlexConfig {
            migrate: false,
            ..ochna_flex::FlexConfig::new(peer)
        })
        .await
        .unwrap();
        let who: (String, Option<String>) =
            sqlx::query_as("SELECT current_user::text, inet_client_addr()::text")
                .fetch_one(&pool)
                .await
                .unwrap();
        println!(
            "  peer auth over the socket: connected as {} (client address {:?}, no password in the URL)",
            who.0, who.1
        );
    }
}

#[tokio::main]
async fn main() {
    let n = env_num("FLEX_BENCH_N", 10_000);
    let reads = env_num("FLEX_BENCH_READS", 2_000);
    let pings = env_num("FLEX_BENCH_PING", 20_000);
    println!("rustc/profile: run with --release for meaningful numbers\n");
    let only = std::env::var("FLEX_BENCH_ONLY").unwrap_or_default();
    if only != "transports" {
        workloads(n, reads).await;
    }
    transports(pings).await;
    // best-effort cleanup of the variant databases
    let base = PgConnectOptions::from_str(&ochna_db::normalize_database_url(
        &std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .unwrap();
    let admin = admin(&base).await;
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT datname::text FROM pg_database WHERE datname LIKE 'flex\\_bench\\_%'",
    )
    .fetch_all(&admin)
    .await
    .unwrap();
    for d in names {
        let _ = sqlx::query(AssertSqlSafe(format!("DROP DATABASE \"{d}\" WITH (FORCE)")))
            .execute(&admin)
            .await;
    }
    let _ = Value::Null;
}
