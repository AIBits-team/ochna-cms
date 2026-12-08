//! Authentication end to end: login, refresh rotation, logout, token expiry,
//! API tokens, the anonymous caller and the first-administrator bootstrap.

mod common;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use common::*;
use ochna_auth::{JwtCodec, SecretString};
use ochna_schema::sync::SyncConfig;
use serde_json::{Value, json};

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("<no error code>")
}

#[tokio::test(flavor = "multi_thread")]
async fn login_refresh_logout() {
    let env = Env::new().await;
    let anon = &env.anon;

    let (s, b) = anon
        .post(
            "/auth/login",
            json!({"email": ADMIN_EMAIL, "password": ADMIN_PASSWORD}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let data = &b["data"];
    let access = data["access_token"].as_str().unwrap().to_string();
    let refresh = data["refresh_token"].as_str().unwrap().to_string();
    assert!(refresh.starts_with("ochna_rt_"));
    assert_eq!(data["expires_in"], 900);

    // The access token works.
    let me = Client::bearer(&env.node, &access);
    let (s, b) = me.get("/users/me").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["email"], ADMIN_EMAIL);
    assert_eq!(b["data"]["admin"], true);
    assert_eq!(b["data"]["app_access"], true);
    assert_eq!(b["data"]["role"]["name"], "Administrator");
    assert!(b["data"].get("password_hash").is_none());

    // Refresh rotates: new pair, the old refresh token is used up.
    let (s, b) = anon
        .post("/auth/refresh", json!({"refresh_token": refresh}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let refresh2 = b["data"]["refresh_token"].as_str().unwrap().to_string();
    assert_ne!(refresh2, refresh);
    let access2 = b["data"]["access_token"].as_str().unwrap().to_string();
    let (s, _) = Client::bearer(&env.node, &access2).get("/users/me").await;
    assert_eq!(s, StatusCode::OK);

    // Reusing the old token is theft: 401 token_invalid and the whole session dies.
    let (s, b) = anon
        .post("/auth/refresh", json!({"refresh_token": refresh}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_invalid"));
    let (s, b) = anon
        .post("/auth/refresh", json!({"refresh_token": refresh2}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_invalid"));

    // Logout revokes the session; it is idempotent and silent about unknown tokens.
    let (_, b) = anon
        .post(
            "/auth/login",
            json!({"email": ADMIN_EMAIL, "password": ADMIN_PASSWORD}),
        )
        .await;
    let rt = b["data"]["refresh_token"].as_str().unwrap().to_string();
    let r = anon
        .request(
            Method::POST,
            "/auth/logout",
            &[("content-type", "application/json")],
            json!({"refresh_token": rt}).to_string().into(),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(r.body.is_empty(), "204 has an empty body");
    let (s, b) = anon
        .post("/auth/refresh", json!({"refresh_token": rt}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_invalid"));
    let (s, _) = anon
        .post("/auth/logout", json!({"refresh_token": rt}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = anon
        .post("/auth/logout", json!({"refresh_token": "ochna_rt_unknown"}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // Malformed bodies.
    let (s, b) = anon.post("/auth/login", json!({"email": "x"})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "validation_error")
    );
    let (s, b) = anon
        .post(
            "/auth/login",
            json!({"email": "a", "password": "b", "extra": 1}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "validation_error")
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_credentials_are_indistinguishable() {
    let env = Env::new().await;
    let (user_id, _) = env.user("sus", None).await;
    let email = format!("{}@example.com", "invited");
    let (s, _) = env.admin.post("/users", json!({"email": email})).await; // invited: no password
    assert_eq!(s, StatusCode::CREATED);

    let mut seen = Vec::new();
    for (label, body) in [
        (
            "wrong password",
            json!({"email": ADMIN_EMAIL, "password": "nope nope nope"}),
        ),
        (
            "unknown user",
            json!({"email": "ghost@example.com", "password": ADMIN_PASSWORD}),
        ),
        (
            "invited user",
            json!({"email": email, "password": ADMIN_PASSWORD}),
        ),
    ] {
        let (s, b) = env.anon.post("/auth/login", body).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{label}: {b}");
        assert_eq!(code(&b), "invalid_credentials", "{label}");
        seen.push(b["error"]["message"].clone());
    }
    // A suspended user looks the same.
    let (s, _) = env
        .admin
        .patch(&format!("/users/{user_id}"), json!({"status": "suspended"}))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, b) = env
        .anon
        .post(
            "/auth/login",
            json!({"email": "sus0@example.com", "password": ADMIN_PASSWORD}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNAUTHORIZED, "invalid_credentials")
    );
    seen.push(b["error"]["message"].clone());
    assert!(
        seen.windows(2).all(|w| w[0] == w[1]),
        "messages differ: {seen:?}"
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn repeated_failures_are_throttled_with_retry_after() {
    let env = Env::new().await;
    let body = json!({"email": "victim@example.com", "password": "wrong wrong wrong"});
    // 5 free failures; the 6th is still checked but starts the lockout.
    for i in 0..6 {
        let (s, b) = env.anon.post("/auth/login", body.clone()).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "attempt {i}: {b}");
    }
    let r = env
        .anon
        .request(
            Method::POST,
            "/auth/login",
            &[("content-type", "application/json")],
            body.to_string().into(),
        )
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    let b = r.json();
    assert_eq!(code(&b), "too_many_attempts");
    let header: u64 = r.headers["retry-after"].to_str().unwrap().parse().unwrap();
    assert!(header >= 1);
    assert_eq!(b["error"]["details"]["retry_after"], header);
    // Another account is not affected.
    let (s, _) = env
        .anon
        .post(
            "/auth/login",
            json!({"email": ADMIN_EMAIL, "password": ADMIN_PASSWORD}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn anonymous_and_malformed_credentials() {
    let env = Env::new().await;

    // Anonymous: endpoints that need a login say so.
    for uri in ["/users/me", "/schema", "/roles", "/openapi.json"] {
        let (s, b) = env.anon.get(uri).await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::UNAUTHORIZED, "unauthenticated"),
            "{uri}"
        );
    }
    // /health and /ready stay open.
    assert_eq!(env.anon.get("/health").await.0, StatusCode::OK);
    assert_eq!(env.anon.get("/ready").await.0, StatusCode::OK);

    // A credential that is present but bad is never downgraded to anonymous,
    // even on a route that anonymous callers may use.
    env.article_collection().await;
    env.permissions(
        "public",
        json!([{"collection": "article", "action": "read"}]),
    )
    .await;
    assert_eq!(env.anon.get("/items/article").await.0, StatusCode::OK);
    for (label, header) in [
        ("garbage", "Bearer not-a-token"),
        ("basic", "Basic dXNlcjpwYXNz"),
        ("empty bearer", "Bearer "),
        ("bad api token", "Bearer ochna_pat_doesnotexist"),
        ("jwt shaped", "Bearer aaa.bbb.ccc"),
    ] {
        let r = env
            .anon
            .request(
                Method::GET,
                "/items/article",
                &[("authorization", header)],
                Default::default(),
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{label}");
        assert_eq!(code(&r.json()), "token_invalid", "{label}");
    }

    // A well-formed token signed with another key is invalid, not anonymous.
    let forger = JwtCodec::new(
        &SecretString::new("another-secret-another-secret-0123456789"),
        "ochna",
        Duration::from_secs(900),
        Duration::ZERO,
    )
    .unwrap();
    let (forged, _) = forger
        .issue(uuid::Uuid::new_v4(), None, true, true)
        .unwrap();
    let (s, b) = Client::bearer(&env.node, forged)
        .get("/items/article")
        .await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_invalid"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_access_and_refresh_tokens() {
    let mut opts = test_options();
    opts.auth.access_ttl = Duration::from_secs(1);
    opts.auth.refresh_ttl = Duration::from_secs(2);
    let env = Env::with_options(opts).await;

    let (_, b) = env
        .anon
        .post(
            "/auth/login",
            json!({"email": ADMIN_EMAIL, "password": ADMIN_PASSWORD}),
        )
        .await;
    let access = b["data"]["access_token"].as_str().unwrap().to_string();
    let refresh = b["data"]["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(b["data"]["expires_in"], 1);
    let client = Client::bearer(&env.node, &access);
    assert_eq!(client.get("/users/me").await.0, StatusCode::OK);

    tokio::time::sleep(Duration::from_millis(2200)).await;

    // Clients refresh on token_expired, so it must be distinguishable.
    let (s, b) = client.get("/users/me").await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_expired"));
    let (s, b) = env
        .anon
        .post("/auth/refresh", json!({"refresh_token": refresh}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_expired"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn api_tokens() {
    let env = Env::new().await;
    env.article_collection().await;
    let role = env.role("reader").await;
    env.permissions(
        &role,
        json!([{"collection": "article", "action": "read", "fields": ["title"]}]),
    )
    .await;
    let (user_id, _) = env.user("tok", Some(&role)).await;
    env.article(json!({"title": "A", "secret": "s"})).await;

    // The secret is returned once, at creation.
    let (s, b) = env
        .admin
        .post("/tokens", json!({"name": "ci", "user_id": user_id}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let secret = b["data"]["token"].as_str().unwrap().to_string();
    let token_id = b["data"]["id"].as_str().unwrap().to_string();
    assert!(secret.starts_with("ochna_pat_"));
    assert_eq!(b["data"]["user_id"], user_id);
    assert_eq!(b["data"]["name"], "ci");
    assert_eq!(b["data"]["revoked_at"], Value::Null);
    assert!(b["data"].get("token_hash").is_none());
    let (s, listed) = env.admin.get(&format!("/tokens?user_id={user_id}")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(listed["data"].as_array().unwrap().len(), 1);
    assert!(!listed.to_string().contains(&secret), "secret listed again");
    assert!(listed["data"][0].get("token").is_none());

    // It acts as the user, with the user's role.
    let api = Client::bearer(&env.node, &secret);
    let (s, b) = api.get("/items/article").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"][0]["title"], "A");
    assert!(b["data"][0].get("secret").is_none());
    let (s, b) = api.get("/users/me").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"]["id"], user_id);
    assert_eq!(b["data"]["role"]["name"], "reader");
    // ... and its role is looked up at use time: new permissions apply at once.
    env.permissions(&role, json!([])).await;
    let (s, b) = api.get("/items/article").await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    // An API token of a non-admin cannot reach admin endpoints.
    assert_eq!(api.get("/roles").await.0, StatusCode::FORBIDDEN);

    // Revoking it (idempotent) ends it.
    let (s, _) = env.admin.delete(&format!("/tokens/{token_id}")).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = env.admin.delete(&format!("/tokens/{token_id}")).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, b) = api.get("/users/me").await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_invalid"));
    let (_, listed) = env.admin.get(&format!("/tokens?user_id={user_id}")).await;
    assert_ne!(listed["data"][0]["revoked_at"], Value::Null);

    // Expiry.
    let (s, b) = env
        .admin
        .post(
            "/tokens",
            json!({"name": "short", "user_id": user_id,
                   "expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let short = b["data"]["token"].as_str().unwrap().to_string();
    let short_id = b["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        Client::bearer(&env.node, &short).get("/users/me").await.0,
        StatusCode::OK
    );
    sqlx::query(
        "UPDATE ochna_api_tokens SET expires_at = now() - interval '1 second' WHERE id = $1::uuid",
    )
    .bind(&short_id)
    .execute(&env.db.pool(1).await)
    .await
    .unwrap();
    let (s, b) = Client::bearer(&env.node, &short).get("/users/me").await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_expired"));

    // Expiry in the past is refused at creation; default owner is the caller.
    let (s, b) = env
        .admin
        .post(
            "/tokens",
            json!({"name": "past", "expires_at": "2001-01-01T00:00:00Z"}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "invalid_input")
    );
    let (s, b) = env.admin.post("/tokens", json!({"name": "mine"})).await;
    assert_eq!(s, StatusCode::CREATED);
    let mine = Client::bearer(&env.node, b["data"]["token"].as_str().unwrap());
    let (_, me) = mine.get("/users/me").await;
    assert_eq!(me["data"]["email"], ADMIN_EMAIL);

    // A token of a suspended user stops working at once.
    let (s, b) = env
        .admin
        .post("/tokens", json!({"name": "again", "user_id": user_id}))
        .await;
    assert_eq!(s, StatusCode::CREATED);
    let again = Client::bearer(&env.node, b["data"]["token"].as_str().unwrap());
    assert_eq!(again.get("/users/me").await.0, StatusCode::OK);
    env.admin
        .patch(&format!("/users/{user_id}"), json!({"status": "suspended"}))
        .await;
    let (s, b) = again.get("/users/me").await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_invalid"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn me_for_a_user_without_role() {
    let env = Env::new().await;
    let (id, client) = env.user("norole", None).await;
    let (s, b) = client.get("/users/me").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        b["data"],
        json!({"id": id, "email": "norole0@example.com", "first_name": null, "last_name": null,
               "role": null, "admin": false, "app_access": false,
               "approve_change_sets": "none"})
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn suspension_and_password_change_end_sessions() {
    let env = Env::new().await;
    let (id, _) = env.user("sess", None).await;
    let login = |pw: &'static str| {
        let anon = env.anon.clone();
        async move {
            anon.post(
                "/auth/login",
                json!({"email": "sess0@example.com", "password": pw}),
            )
            .await
        }
    };
    let (_, b) = login(ADMIN_PASSWORD).await;
    let rt = b["data"]["refresh_token"].as_str().unwrap().to_string();
    // Setting a new password through the admin API revokes all sessions.
    let (s, _) = env
        .admin
        .patch(
            &format!("/users/{id}"),
            json!({"password": "a brand new password"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, b) = env
        .anon
        .post("/auth/refresh", json!({"refresh_token": rt}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_invalid"));
    assert_eq!(login(ADMIN_PASSWORD).await.0, StatusCode::UNAUTHORIZED);
    let (s, b) = env
        .anon
        .post(
            "/auth/login",
            json!({"email": "sess0@example.com", "password": "a brand new password"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let rt2 = b["data"]["refresh_token"].as_str().unwrap().to_string();
    // Suspending also ends them.
    env.admin
        .patch(&format!("/users/{id}"), json!({"status": "suspended"}))
        .await;
    let (s, b) = env
        .anon
        .post("/auth/refresh", json!({"refresh_token": rt2}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::UNAUTHORIZED, "token_invalid"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn first_administrator_bootstrap_is_idempotent() {
    let db = TestDb::create().await;
    let mut opts = test_options();
    opts.admin = Some(ochna_server::AdminBootstrap {
        email: "Root@Example.com".into(),
        password: "the very first password".into(),
    });
    let node = db
        .node_opts("n1", SyncConfig::default(), opts.clone())
        .await;
    let (s, b) = Client::new(&node)
        .post(
            "/auth/login",
            json!({"email": "root@example.com", "password": "the very first password"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let admin = Client::bearer(&node, b["data"]["access_token"].as_str().unwrap());
    let (_, me) = admin.get("/users/me").await;
    assert_eq!(me["data"]["admin"], true);
    drop(node);

    // A second start with another password changes nothing: users exist.
    opts.admin = Some(ochna_server::AdminBootstrap {
        email: "other@example.com".into(),
        password: "a different password".into(),
    });
    let node = db.node_opts("n2", SyncConfig::default(), opts).await;
    let anon = Client::new(&node);
    let (s, _) = anon
        .post(
            "/auth/login",
            json!({"email": "other@example.com", "password": "a different password"}),
        )
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = anon
        .post(
            "/auth/login",
            json!({"email": "root@example.com", "password": "the very first password"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM ochna_users")
        .fetch_one(&db.pool(1).await)
        .await
        .unwrap();
    assert_eq!(n, 1);
    drop(node);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn weak_bootstrap_password_stops_startup() {
    let db = TestDb::create().await;
    let mut opts = test_options();
    opts.admin = Some(ochna_server::AdminBootstrap {
        email: "root@example.com".into(),
        password: "short".into(),
    });
    let r = ochna_server::Node::start_with_pool(
        db.pool(5).await,
        "n1".into(),
        SyncConfig::default(),
        opts,
    )
    .await;
    assert!(
        r.is_err(),
        "a weak bootstrap password must not start the server"
    );
    db.cleanup().await;
}
