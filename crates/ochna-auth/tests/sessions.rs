//! Login, refresh rotation, API tokens, bearer verification, password changes.

mod common;

use std::time::Duration;

use chrono::Utc;
use common::{PASSWORD, TestDb};
use ochna_auth::{
    API_TOKEN_PREFIX, Accountability, AuthError, NewRole, NewUser, UserStatus, UserUpdate,
    bearer_from_header,
};
use sqlx::PgPool;
use uuid::Uuid;

async fn tokens_active(pool: &PgPool) -> i64 {
    common::count(
        pool,
        "SELECT count(*) FROM ochna_refresh_tokens WHERE revoked_at IS NULL",
    )
    .await
}

#[tokio::test]
async fn login_success_and_generic_failures() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let u = svc
        .create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();

    let pair = svc
        .login(
            " Alice@Example.com ",
            PASSWORD,
            Some("10.0.0.1"),
            Some("test-agent"),
        )
        .await
        .unwrap();
    assert_eq!(pair.expires_in, 900);
    assert!(pair.refresh_token.expose().starts_with("ochna_rt_"));
    assert_eq!(pair.access_token.expose().matches('.').count(), 2);

    // last_login_at is set; ip and user agent are recorded with the refresh token
    assert!(svc.get_user(u.id).await.unwrap().last_login_at.is_some());
    let (ip, ua): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT ip, user_agent FROM ochna_refresh_tokens")
            .fetch_one(svc.pool())
            .await
            .unwrap();
    assert_eq!(ip.as_deref(), Some("10.0.0.1"));
    assert_eq!(ua.as_deref(), Some("test-agent"));

    // every failure mode is the same error
    svc.create_user(NewUser::new("sus@example.com", PASSWORD))
        .await
        .unwrap();
    let sus = svc.get_user_by_email("sus@example.com").await.unwrap();
    svc.suspend_user(sus.id).await.unwrap();
    for (email, pw) in [
        ("alice@example.com", "wrong password here"),
        ("nobody@example.com", PASSWORD),
        ("sus@example.com", PASSWORD), // right password, suspended
        ("not an email", PASSWORD),
        ("", ""),
        ("alice@example.com", &"x".repeat(5000)),
        ("alice@example.com", &"é€".repeat(3000)), // multi-byte, oversized
    ] {
        let err = svc.login(email, pw, None, None).await.unwrap_err();
        assert!(
            matches!(err, AuthError::InvalidCredentials),
            "{email}: {err:?}"
        );
        assert_eq!(err.to_string(), "invalid email or password");
        assert_eq!(err.code(), "invalid_credentials");
    }
    db.cleanup().await;
}

#[tokio::test]
async fn failed_login_throttling_end_to_end() {
    let db = TestDb::create().await;
    let svc = db
        .service_with(|c| {
            c.throttle.free_failures = 3;
            c.throttle.base_delay = Duration::from_secs(60);
        })
        .await;
    svc.create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();

    for _ in 0..4 {
        // 3 free failures, the 4th locks
        assert!(matches!(
            svc.login(
                "alice@example.com",
                "wrong password!!",
                Some("1.2.3.4"),
                None
            )
            .await,
            Err(AuthError::InvalidCredentials)
        ));
    }
    // now even the correct password is refused (and no credential check happens)
    match svc
        .login("alice@example.com", PASSWORD, Some("1.2.3.4"), None)
        .await
    {
        Err(AuthError::TooManyAttempts { retry_after }) => {
            assert!(
                retry_after > Duration::from_secs(50) && retry_after <= Duration::from_secs(60)
            );
        }
        other => panic!("expected throttle, got {other:?}"),
    }
    // another IP is unaffected
    svc.login("alice@example.com", PASSWORD, Some("5.6.7.8"), None)
        .await
        .unwrap();
    db.cleanup().await;
}

#[tokio::test]
async fn successful_login_resets_failure_count() {
    let db = TestDb::create().await;
    let svc = db.service_with(|c| c.throttle.free_failures = 3).await;
    svc.create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    for _ in 0..3 {
        let _ = svc
            .login("alice@example.com", "wrong password!!", None, None)
            .await;
    }
    svc.login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    for _ in 0..3 {
        assert!(matches!(
            svc.login("alice@example.com", "wrong password!!", None, None)
                .await,
            Err(AuthError::InvalidCredentials)
        ));
    }
    db.cleanup().await;
}

#[tokio::test]
async fn refresh_rotates_and_old_token_is_spent() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    svc.create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    let t1 = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();

    let t2 = svc
        .refresh(t1.refresh_token.expose(), Some("9.9.9.9"), Some("ua2"))
        .await
        .unwrap();
    assert_ne!(t1.refresh_token, t2.refresh_token);
    assert_ne!(t1.access_token, t2.access_token);
    let t3 = svc
        .refresh(t2.refresh_token.expose(), None, None)
        .await
        .unwrap();

    // same family throughout, old tokens linked to their successor
    let fams: i64 = common::count(
        svc.pool(),
        "SELECT count(DISTINCT family_id) FROM ochna_refresh_tokens",
    )
    .await;
    assert_eq!(fams, 1);
    assert_eq!(
        common::count(
            svc.pool(),
            "SELECT count(*) FROM ochna_refresh_tokens WHERE replaced_by IS NOT NULL"
        )
        .await,
        2
    );
    assert_eq!(tokens_active(svc.pool()).await, 1);
    // new access token is usable
    svc.verify_bearer(t3.access_token.expose()).await.unwrap();
    db.cleanup().await;
}

#[tokio::test]
async fn refresh_token_reuse_revokes_the_whole_family() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    svc.create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();

    // two independent sessions (two families)
    let a1 = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    let b1 = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    let a2 = svc
        .refresh(a1.refresh_token.expose(), None, None)
        .await
        .unwrap();
    let a3 = svc
        .refresh(a2.refresh_token.expose(), None, None)
        .await
        .unwrap();
    assert_eq!(tokens_active(svc.pool()).await, 2); // a3 and b1

    // an attacker (or a buggy client) replays the already-used a1
    let err = svc
        .refresh(a1.refresh_token.expose(), None, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::TokenInvalid), "{err:?}");

    // the whole family is dead, including the legitimately current token a3...
    assert!(matches!(
        svc.refresh(a3.refresh_token.expose(), None, None).await,
        Err(AuthError::TokenInvalid)
    ));
    // ...but the other session is untouched
    assert_eq!(tokens_active(svc.pool()).await, 1);
    svc.refresh(b1.refresh_token.expose(), None, None)
        .await
        .unwrap();
    db.cleanup().await;
}

#[tokio::test]
async fn concurrent_refresh_with_same_token_yields_one_winner_and_kills_family() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    svc.create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    let t1 = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    let tok = t1.refresh_token.expose().to_string();

    let (a, b) = tokio::join!(svc.refresh(&tok, None, None), svc.refresh(&tok, None, None));
    // exactly one rotation succeeded; the loser is treated as reuse
    assert_eq!([a.is_ok(), b.is_ok()].iter().filter(|x| **x).count(), 1);
    assert_eq!(
        tokens_active(svc.pool()).await,
        0,
        "reuse killed the family"
    );
    db.cleanup().await;
}

#[tokio::test]
async fn expired_unknown_and_malformed_refresh_tokens() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    svc.create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    let t1 = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();

    for bad in [
        "",
        "garbage",
        "ochna_rt_",
        "ochna_rt_does-not-exist",
        &"ochna_rt_".repeat(100),
    ] {
        assert!(matches!(
            svc.refresh(bad, None, None).await,
            Err(AuthError::TokenInvalid)
        ));
    }
    // an access token is not a refresh token
    assert!(matches!(
        svc.refresh(t1.access_token.expose(), None, None).await,
        Err(AuthError::TokenInvalid)
    ));

    sqlx::query("UPDATE ochna_refresh_tokens SET expires_at = now() - interval '1 second'")
        .execute(svc.pool())
        .await
        .unwrap();
    let err = svc
        .refresh(t1.refresh_token.expose(), None, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::TokenExpired), "{err:?}");
    assert_eq!(err.code(), "token_expired");

    assert_eq!(svc.purge_expired_tokens().await.unwrap(), 1);
    db.cleanup().await;
}

#[tokio::test]
async fn refresh_tokens_are_stored_only_as_hashes() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    svc.create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    let t = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    let stored: Vec<u8> = sqlx::query_scalar("SELECT token_hash FROM ochna_refresh_tokens")
        .fetch_one(svc.pool())
        .await
        .unwrap();
    assert_eq!(stored.len(), 32);
    let secret = t.refresh_token.expose();
    assert!(
        !stored
            .windows(8)
            .any(|w| secret.as_bytes().windows(8).any(|s| s == w))
    );
    let dump: String =
        sqlx::query_scalar("SELECT string_agg(r::text, '|') FROM ochna_refresh_tokens r")
            .fetch_one(svc.pool())
            .await
            .unwrap();
    assert!(!dump.contains(secret));
    db.cleanup().await;
}

#[tokio::test]
async fn logout_revokes_the_session_family() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    svc.create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    let t1 = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    let other = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    let t2 = svc
        .refresh(t1.refresh_token.expose(), None, None)
        .await
        .unwrap();

    svc.logout(t2.refresh_token.expose()).await.unwrap();
    assert!(matches!(
        svc.refresh(t2.refresh_token.expose(), None, None).await,
        Err(AuthError::TokenInvalid)
    ));
    // idempotent and silent for unknown tokens
    svc.logout(t2.refresh_token.expose()).await.unwrap();
    svc.logout("ochna_rt_unknown").await.unwrap();
    svc.logout("junk").await.unwrap();
    // other session unaffected
    svc.refresh(other.refresh_token.expose(), None, None)
        .await
        .unwrap();
    db.cleanup().await;
}

#[tokio::test]
async fn suspending_a_user_kills_sessions_and_tokens() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let u = svc
        .create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    let t = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    let api = svc.create_api_token(u.id, "ci", None).await.unwrap();
    svc.verify_bearer(api.token.expose()).await.unwrap();

    let sus = svc.suspend_user(u.id).await.unwrap();
    assert_eq!(sus.status, UserStatus::Suspended);

    assert!(matches!(
        svc.refresh(t.refresh_token.expose(), None, None).await,
        Err(AuthError::TokenInvalid)
    ));
    assert!(matches!(
        svc.login("alice@example.com", PASSWORD, None, None).await,
        Err(AuthError::InvalidCredentials)
    ));
    assert!(matches!(
        svc.verify_bearer(api.token.expose()).await,
        Err(AuthError::TokenInvalid)
    ));

    // reactivation restores access (but not old refresh tokens)
    svc.activate_user(u.id).await.unwrap();
    svc.verify_bearer(api.token.expose()).await.unwrap();
    assert!(
        svc.refresh(t.refresh_token.expose(), None, None)
            .await
            .is_err()
    );
    svc.login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    db.cleanup().await;
}

#[tokio::test]
async fn change_password_revokes_all_refresh_tokens() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let u = svc
        .create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    let s1 = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    let s2 = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();

    // wrong current password
    assert!(matches!(
        svc.change_password(u.id, "not the password", "a brand new password")
            .await,
        Err(AuthError::InvalidCredentials)
    ));
    // weak new password
    assert!(matches!(
        svc.change_password(u.id, PASSWORD, "short").await,
        Err(AuthError::WeakPassword(_))
    ));
    assert_eq!(
        tokens_active(svc.pool()).await,
        2,
        "failed changes revoke nothing"
    );

    svc.change_password(u.id, PASSWORD, "a brand new password")
        .await
        .unwrap();
    assert_eq!(tokens_active(svc.pool()).await, 0);
    for s in [&s1, &s2] {
        assert!(
            svc.refresh(s.refresh_token.expose(), None, None)
                .await
                .is_err()
        );
    }
    assert!(
        svc.login("alice@example.com", PASSWORD, None, None)
            .await
            .is_err()
    );
    svc.login("alice@example.com", "a brand new password", None, None)
        .await
        .unwrap();
    assert!(matches!(
        svc.change_password(Uuid::new_v4(), PASSWORD, "whatever long pw")
            .await,
        Err(AuthError::NotFound("user"))
    ));
    db.cleanup().await;
}

#[tokio::test]
async fn change_password_current_password_guessing_is_throttled() {
    let db = TestDb::create().await;
    let svc = db.service_with(|c| c.throttle.free_failures = 2).await;
    let u = svc
        .create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    for _ in 0..3 {
        let _ = svc
            .change_password(u.id, "guess guess guess", "a brand new password")
            .await;
    }
    assert!(matches!(
        svc.change_password(u.id, PASSWORD, "a brand new password")
            .await,
        Err(AuthError::TooManyAttempts { .. })
    ));
    db.cleanup().await;
}

#[tokio::test]
async fn password_hash_is_upgraded_on_login_when_params_change() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    svc.create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    let before: String = sqlx::query_scalar("SELECT password_hash FROM ochna_users")
        .fetch_one(svc.pool())
        .await
        .unwrap();
    assert!(before.contains("m=64,"));

    // same database, stronger configuration
    let svc2 = db
        .service_with(|c| {
            c.password = ochna_auth::PasswordParams {
                m_cost_kib: 128,
                t_cost: 2,
                p_cost: 1,
            }
        })
        .await;
    svc2.login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    let after: String = sqlx::query_scalar("SELECT password_hash FROM ochna_users")
        .fetch_one(svc.pool())
        .await
        .unwrap();
    assert!(after.contains("m=128,t=2,p=1"), "{after}");
    // still logs in with either configuration
    svc.login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    db.cleanup().await;
}

#[tokio::test]
async fn api_tokens_lifecycle() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let role = svc
        .create_role(NewRole {
            name: "Robots".into(),
            app_access: false,
            ..Default::default()
        })
        .await
        .unwrap();
    let u = svc
        .create_user(NewUser::new("bot@example.com", PASSWORD).with_role(role.id))
        .await
        .unwrap();

    let created = svc
        .create_api_token(u.id, " ci token ", None)
        .await
        .unwrap();
    let plain = created.token.expose().to_string();
    assert!(plain.starts_with(API_TOKEN_PREFIX));
    assert_eq!(created.info.name, "ci token");
    assert_eq!(created.info.prefix.len(), 8);
    assert!(plain.contains(&created.info.prefix));
    assert!(
        !format!("{created:?}").contains(&plain),
        "Debug must redact"
    );

    // only the hash is stored
    let dump: String =
        sqlx::query_scalar("SELECT string_agg(t::text, '|') FROM ochna_api_tokens t")
            .fetch_one(svc.pool())
            .await
            .unwrap();
    assert!(!dump.contains(&plain));

    let who = svc.verify_bearer(&plain).await.unwrap();
    assert_eq!(
        who,
        Accountability {
            user_id: u.id,
            role_id: Some(role.id),
            admin: false,
            app_access: false,
            ip: None,
            ..Default::default()
        }
    );
    let who = svc
        .verify_bearer_from(&plain, Some("10.1.1.1"))
        .await
        .unwrap();
    assert_eq!(who.ip.as_deref(), Some("10.1.1.1"));

    // last_used_at recorded
    let listed = svc.list_api_tokens(u.id).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].last_used_at.is_some());

    // wrong secret / near miss / truncated
    let mut near = plain.clone();
    near.pop();
    near.push(if plain.ends_with('A') { 'B' } else { 'A' });
    for bad in [
        near.as_str(),
        "ochna_pat_",
        "ochna_pat_nope",
        &plain[..plain.len() - 1],
    ] {
        assert!(
            matches!(svc.verify_bearer(bad).await, Err(AuthError::TokenInvalid)),
            "{bad}"
        );
    }

    // role changes take effect immediately for API tokens
    svc.update_role(
        role.id,
        ochna_auth::RoleUpdate {
            admin_access: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(svc.verify_bearer(&plain).await.unwrap().admin);

    // revoke
    svc.revoke_api_token(created.info.id).await.unwrap();
    assert!(matches!(
        svc.verify_bearer(&plain).await,
        Err(AuthError::TokenInvalid)
    ));
    svc.revoke_api_token(created.info.id).await.unwrap(); // idempotent
    assert!(matches!(
        svc.revoke_api_token(Uuid::new_v4()).await,
        Err(AuthError::NotFound(_))
    ));

    // validation
    assert!(svc.create_api_token(u.id, "  ", None).await.is_err());
    assert!(
        svc.create_api_token(u.id, "x", Some(Utc::now() - chrono::Duration::hours(1)))
            .await
            .is_err()
    );
    assert!(matches!(
        svc.create_api_token(Uuid::new_v4(), "x", None).await,
        Err(AuthError::NotFound("user"))
    ));
    db.cleanup().await;
}

#[tokio::test]
async fn api_token_expiry_and_user_deletion() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let u = svc
        .create_user(NewUser::new("bot@example.com", PASSWORD))
        .await
        .unwrap();
    let t = svc
        .create_api_token(u.id, "short", Some(Utc::now() + chrono::Duration::hours(1)))
        .await
        .unwrap();
    svc.verify_bearer(t.token.expose()).await.unwrap();
    sqlx::query("UPDATE ochna_api_tokens SET expires_at = now() - interval '1 second'")
        .execute(svc.pool())
        .await
        .unwrap();
    let err = svc.verify_bearer(t.token.expose()).await.unwrap_err();
    assert!(matches!(err, AuthError::TokenExpired), "{err:?}");

    let t2 = svc.create_api_token(u.id, "x", None).await.unwrap();
    svc.delete_user(u.id).await.unwrap(); // cascades
    assert!(matches!(
        svc.verify_bearer(t2.token.expose()).await,
        Err(AuthError::TokenInvalid)
    ));
    assert_eq!(
        common::count(svc.pool(), "SELECT count(*) FROM ochna_api_tokens").await,
        0
    );
    db.cleanup().await;
}

#[tokio::test]
async fn verify_bearer_jwt_paths() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let role = svc
        .create_role(NewRole {
            name: "Editors".into(),
            app_access: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let u = svc
        .create_user(NewUser::new("alice@example.com", PASSWORD).with_role(role.id))
        .await
        .unwrap();
    let pair = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();

    let who = svc.verify_bearer(pair.access_token.expose()).await.unwrap();
    assert_eq!(who.user_id, u.id);
    assert_eq!(who.role_id, Some(role.id));
    assert!(!who.admin && who.app_access);

    for bad in [
        "",
        "abc",
        "a.b.c",
        "ochna_rt_x",
        pair.refresh_token.expose(),
    ] {
        assert!(
            matches!(svc.verify_bearer(bad).await, Err(AuthError::TokenInvalid)),
            "{bad}"
        );
    }
    // a token signed with another service's key is rejected
    let other = common::TestDb::create().await;
    let svc2 = other
        .service_with(|c| c.jwt_secret = "a-completely-different-secret-value-123".into())
        .await;
    svc2.create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    let foreign = svc2
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    assert!(matches!(
        svc.verify_bearer(foreign.access_token.expose()).await,
        Err(AuthError::TokenInvalid)
    ));
    other.cleanup().await;
    db.cleanup().await;
}

#[tokio::test]
async fn expired_access_token_is_token_expired() {
    let db = TestDb::create().await;
    let svc = db
        .service_with(|c| c.access_ttl = Duration::from_secs(1))
        .await;
    svc.create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    let pair = svc
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    assert_eq!(pair.expires_in, 1);
    svc.verify_bearer(pair.access_token.expose()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert!(matches!(
        svc.verify_bearer(pair.access_token.expose()).await,
        Err(AuthError::TokenExpired)
    ));
    db.cleanup().await;
}

#[tokio::test]
async fn jwt_revalidation_makes_suspension_immediate() {
    let db = TestDb::create().await;
    let strict = db.service_with(|c| c.revalidate_jwt = true).await;
    let u = strict
        .create_user(NewUser::new("alice@example.com", PASSWORD))
        .await
        .unwrap();
    let pair = strict
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    strict
        .verify_bearer(pair.access_token.expose())
        .await
        .unwrap();

    // a stateless node still accepts the JWT until expiry (documented trade-off)
    let lax = db.service().await;
    strict.suspend_user(u.id).await.unwrap();
    assert!(lax.verify_bearer(pair.access_token.expose()).await.is_ok());
    assert!(matches!(
        strict.verify_bearer(pair.access_token.expose()).await,
        Err(AuthError::TokenInvalid)
    ));

    // role demotion is also immediate in strict mode
    strict.activate_user(u.id).await.unwrap();
    let admin_role = strict.bootstrap_admin_role().await.unwrap();
    strict
        .update_user(
            u.id,
            UserUpdate {
                role_id: Some(Some(admin_role)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let admin_pair = strict
        .login("alice@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    assert!(
        strict
            .verify_bearer(admin_pair.access_token.expose())
            .await
            .unwrap()
            .admin
    );
    strict
        .update_user(
            u.id,
            UserUpdate {
                role_id: Some(None),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let who = strict
        .verify_bearer(admin_pair.access_token.expose())
        .await
        .unwrap();
    assert!(!who.admin);
    assert_eq!(who.role_id, None);
    db.cleanup().await;
}

#[test]
fn authorization_header_helper() {
    assert_eq!(bearer_from_header("Bearer x.y.z"), Some("x.y.z"));
}
