//! Connecting to the flex database over TCP and over a Unix domain socket.
//!
//! The Unix socket tests do not depend on how the test server is deployed
//! (CI uses a PostgreSQL container whose socket directory is not reachable):
//! a small forwarder listens on a real Unix socket named like PostgreSQL's
//! (`<dir>/.s.PGSQL.<port>`) and relays to the server's TCP address, so the
//! whole client side (URL forms, sqlx socket connect, authentication,
//! migrations, queries) runs over `AF_UNIX`. When the test server itself
//! exposes a socket directory on this machine, it is also connected to directly.

mod common;

use std::path::{Path, PathBuf};

use common::*;
use ochna_flex::{FlexConfig, FlexStore, Transport, connect, parse_url, transport_of};
use ochna_schema::FieldType;
use serde_json::json;
use tokio::net::{TcpStream, UnixListener};
use uuid::Uuid;

/// `(userinfo, host, port)` of TEST_DATABASE_URL (`postgres://user[:pass]@host:port/db`).
fn tcp_parts() -> (String, String, u16) {
    let url = test_url();
    let rest = url
        .strip_prefix("postgres://")
        .or_else(|| url.strip_prefix("postgresql://"))
        .expect("TEST_DATABASE_URL must be a postgres:// URL");
    let (auth, tail) = rest.rsplit_once('@').unwrap_or(("postgres", rest));
    let hostport = tail.split('/').next().unwrap();
    let (host, port) = hostport.rsplit_once(':').unwrap_or((hostport, "5432"));
    (auth.to_string(), host.to_string(), port.parse().unwrap())
}

/// `user=u&password=p` query parameters for `user[:password]`.
fn user_params(auth: &str) -> String {
    match auth.split_once(':') {
        Some((u, p)) => format!("user={u}&password={p}"),
        None => format!("user={auth}"),
    }
}

struct Forwarder {
    dir: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl Forwarder {
    /// Listen on `<tmp>/ochna-flex-<uuid>/.s.PGSQL.<fake_port>`.
    async fn start(fake_port: u16) -> Forwarder {
        let dir = std::env::temp_dir().join(format!("ochna-flex-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let listener = UnixListener::bind(dir.join(format!(".s.PGSQL.{fake_port}"))).unwrap();
        let (_, host, port) = tcp_parts();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut client, _)) = listener.accept().await else {
                    return;
                };
                let target = format!("{host}:{port}");
                tokio::spawn(async move {
                    if let Ok(mut server) = TcpStream::connect(target).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
            }
        });
        Forwarder { dir, task }
    }

    fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn crud_over(store: &FlexStore, collection: &str) {
    store
        .create_collection(collection, Default::default())
        .await
        .unwrap();
    store
        .define_attribute(
            collection,
            ochna_flex::AttributeSpec::new("title", FieldType::String),
        )
        .await
        .unwrap();
    let out = store
        .execute(
            serde_json::from_value(json!({"op": "create", "collection": collection,
                "items": [{"title": "over a socket", "n": 1}]}))
            .unwrap(),
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap();
    let id = out.rows[0]["id"].as_str().unwrap().to_string();
    let read = store
        .execute(
            serde_json::from_value(json!({"op": "read", "collection": collection,
                "filter": {"title": {"_contains": "socket"}}, "total_count": true}))
            .unwrap(),
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(read.total_count, Some(1));
    assert_eq!(read.rows[0]["id"], id.as_str());
}

#[tokio::test]
async fn tcp_url_connects_migrates_and_serves() {
    let db = TestDb::create().await;
    let (auth, host, port) = tcp_parts();
    let url = format!("postgres://{auth}@{host}:{port}/{}", db.name);
    let cfg = FlexConfig::new(url);
    let pool = connect(&cfg).await.unwrap();
    let t = transport_of(&parse_url(&cfg.database_url).unwrap());
    assert!(matches!(t, Transport::Tcp { .. }), "{t}");
    // migrations ran, and running them again is harmless
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.tables WHERE table_name LIKE 'flex_%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(tables, 4 + 9);
    ochna_flex::migrate(&pool).await.unwrap();
    crud_over(&FlexStore::new(pool.clone(), cfg.registry_ttl), "tcp_c").await;
    pool.close().await;
    db.cleanup().await;
}

#[tokio::test]
async fn migrations_can_be_switched_off() {
    let db = TestDb::create().await;
    let (auth, host, port) = tcp_parts();
    // a database that was never migrated
    let empty = format!("{}_empty", db.name);
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE \"{empty}\"")))
        .execute(&db.pool)
        .await
        .unwrap_or_else(|_| panic!("create {empty}"));
    let mut cfg = FlexConfig::new(format!("postgres://{auth}@{host}:{port}/{empty}"));
    cfg.migrate = false;
    let pool = connect(&cfg).await.unwrap();
    let has: bool = sqlx::query_scalar("SELECT to_regclass('flex_entities') IS NOT NULL")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!has);
    pool.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE \"{empty}\" WITH (FORCE)"
    )))
    .execute(&db.pool)
    .await
    .unwrap();
    db.cleanup().await;
}

#[tokio::test]
async fn every_unix_socket_url_form_works() {
    let db = TestDb::create().await;
    let (auth, _, _) = tcp_parts();
    let fwd = Forwarder::start(54329).await;
    let dir = fwd.dir().to_str().unwrap().to_string();
    let encoded = dir.replace('/', "%2F");
    let up = user_params(&auth);
    let forms = [
        // socket directory percent-encoded in the host
        format!("postgres://{auth}@{encoded}:54329/{}", db.name),
        // socket directory in the `host` parameter (the URL needs some host
        // before the path when it carries a user: `user@/db` does not parse)
        format!(
            "postgres://{auth}@localhost/{}?host={dir}&port=54329",
            db.name
        ),
        // no authority at all: user and password as parameters
        format!("postgres:///{}?host={dir}&port=54329&{up}", db.name),
        // the libpq form without `//`
        format!("postgres:{}?host={dir}&port=54329&{up}", db.name),
    ];
    for (i, url) in forms.iter().enumerate() {
        let cfg = FlexConfig::new(url.clone());
        let t = transport_of(&parse_url(url).unwrap());
        assert_eq!(
            t,
            Transport::Unix {
                socket: dir.clone().into()
            },
            "{url}"
        );
        let pool = connect(&cfg).await.unwrap_or_else(|e| panic!("{url}: {e}"));
        crud_over(
            &FlexStore::new(pool.clone(), cfg.registry_ttl),
            &format!("sock_{i}"),
        )
        .await;
        pool.close().await;
    }
    db.cleanup().await;
}

#[tokio::test]
async fn the_socket_port_names_the_socket_file() {
    let db = TestDb::create().await;
    let (auth, _, _) = tcp_parts();
    let fwd = Forwarder::start(54330).await;
    let dir = fwd.dir().to_str().unwrap();
    // the default port 5432 looks for `.s.PGSQL.5432`, which does not exist
    let wrong = FlexConfig::new(format!(
        "postgres:///{}?host={dir}&{}",
        db.name,
        user_params(&auth)
    ));
    let e = connect(&wrong).await.unwrap_err();
    assert!(
        e.to_string().contains("database error") || e.to_string().contains("No such file"),
        "{e}"
    );
    let right = FlexConfig::new(format!(
        "postgres:///{}?host={dir}&port=54330&{}",
        db.name,
        user_params(&auth)
    ));
    connect(&right).await.unwrap().close().await;
    db.cleanup().await;
}

#[tokio::test]
async fn the_real_server_socket_when_it_is_on_this_machine() {
    let db = TestDb::create().await;
    let (auth, _, port) = tcp_parts();
    let dirs: String = sqlx::query_scalar("SHOW unix_socket_directories")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let real_port: String = sqlx::query_scalar("SHOW port")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let found = dirs
        .split(',')
        .map(|d| d.trim().to_string())
        .find(|d| Path::new(d).join(format!(".s.PGSQL.{real_port}")).exists());
    // A container server (CI) has a socket directory that this machine cannot
    // see; there the forwarder tests above cover the client side.
    if let Some(dir) = found {
        let url = format!(
            "postgres:///{}?host={dir}&port={real_port}&{}",
            db.name,
            user_params(&auth)
        );
        let pool = connect(&FlexConfig::new(url)).await.unwrap();
        let tcp_addr: Option<String> = sqlx::query_scalar("SELECT inet_client_addr()::text")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(
            tcp_addr.is_none(),
            "a Unix socket client has no TCP address: {tcp_addr:?}"
        );
        crud_over(
            &FlexStore::new(pool.clone(), std::time::Duration::from_millis(50)),
            "real_sock",
        )
        .await;
        pool.close().await;
        eprintln!("verified direct Unix socket {dir} (server port {port})");
    }
    db.cleanup().await;
}
