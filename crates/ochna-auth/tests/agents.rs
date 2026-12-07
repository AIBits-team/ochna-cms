//! Agents (ADR-010) against a real PostgreSQL: migration, CRUD, tokens,
//! permission intersection, pause, revocation and the never-admin rule.

mod common;

use common::{PASSWORD, TestDb};
use ochna_auth::{
    AGENT_TOKEN_PREFIX, Action, Actor, AgentStatus, AgentUpdate, AuthError, AutonomyLevel,
    NewAgent, NewRole, NewUser, PermissionInput, RoleUpdate, UserUpdate,
};
use serde_json::json;
use uuid::Uuid;

fn role(name: &str) -> NewRole {
    NewRole {
        name: name.into(),
        app_access: true,
        ..Default::default()
    }
}

fn agent(name: &str, owner: Uuid, cap: Option<Uuid>) -> NewAgent {
    NewAgent {
        name: name.into(),
        owner_user_id: owner,
        cap_role_id: cap,
        ..Default::default()
    }
}

#[tokio::test]
async fn migration_creates_agent_tables_with_constraints() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let pool = svc.pool().clone();
    let owner = svc
        .create_user(NewUser::new("o@example.com", PASSWORD))
        .await
        .unwrap();
    // defaults
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO ochna_agents (name, owner_user_id) VALUES ('x', $1) RETURNING id",
    )
    .bind(owner.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let (status, autonomy): (String, String) =
        sqlx::query_as("SELECT status, autonomy_level FROM ochna_agents WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((status.as_str(), autonomy.as_str()), ("active", "draft"));
    // check constraints
    for bad in [
        "UPDATE ochna_agents SET autonomy_level = 'admin' WHERE id = $1",
        "UPDATE ochna_agents SET status = 'deleted' WHERE id = $1",
        "UPDATE ochna_agents SET name = '  ' WHERE id = $1",
        "UPDATE ochna_agents SET max_runs_per_day = -1 WHERE id = $1",
    ] {
        assert!(
            sqlx::query(bad).bind(id).execute(&pool).await.is_err(),
            "{bad}"
        );
    }
    // re-running the migrations is a no-op
    assert!(ochna_auth::migrate(&pool).await.unwrap().is_empty());
    db.cleanup().await;
}

#[tokio::test]
async fn agent_crud_and_validation() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let editors = svc.create_role(role("Editors")).await.unwrap();
    let owner = svc
        .create_user(NewUser::new("o@example.com", PASSWORD).with_role(editors.id))
        .await
        .unwrap();
    let other = svc
        .create_user(NewUser::new("p@example.com", PASSWORD))
        .await
        .unwrap();

    let a = svc
        .create_agent(NewAgent {
            description: " writes drafts ".into(),
            max_runs_per_day: Some(10),
            ..agent(" Writer ", owner.id, Some(editors.id))
        })
        .await
        .unwrap();
    assert_eq!(a.name, "Writer");
    assert_eq!(a.description, "writes drafts");
    assert_eq!(a.status, AgentStatus::Active);
    assert_eq!(a.autonomy_level, AutonomyLevel::Draft);
    assert_eq!(a.cap_role_id, Some(editors.id));
    assert_eq!(a.max_runs_per_day, Some(10));
    assert_eq!(a.max_tokens_per_day, None);

    // unknown owner / cap role
    assert!(matches!(
        svc.create_agent(agent("x", Uuid::new_v4(), None)).await,
        Err(AuthError::NotFound("user"))
    ));
    assert!(matches!(
        svc.create_agent(agent("x", owner.id, Some(Uuid::new_v4())))
            .await,
        Err(AuthError::NotFound("role"))
    ));
    assert!(matches!(
        svc.create_agent(agent(" ", owner.id, None)).await,
        Err(AuthError::InvalidInput(_))
    ));
    assert!(matches!(
        svc.create_agent(NewAgent {
            max_tokens_per_day: Some(-5),
            ..agent("x", owner.id, None)
        })
        .await,
        Err(AuthError::InvalidInput(_))
    ));

    // update: autonomy, owner, clear the cap and a budget
    let u = svc
        .update_agent(
            a.id,
            AgentUpdate {
                autonomy_level: Some(AutonomyLevel::Publish),
                owner_user_id: Some(other.id),
                cap_role_id: Some(None),
                max_runs_per_day: Some(None),
                max_tokens_per_day: Some(Some(5000)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(u.autonomy_level, AutonomyLevel::Publish);
    assert_eq!(u.owner_user_id, other.id);
    assert_eq!(u.cap_role_id, None);
    assert_eq!(u.max_runs_per_day, None);
    assert_eq!(u.max_tokens_per_day, Some(5000));
    assert_eq!(u.name, "Writer");

    assert_eq!(
        svc.pause_agent(a.id).await.unwrap().status,
        AgentStatus::Paused
    );
    assert_eq!(
        svc.resume_agent(a.id).await.unwrap().status,
        AgentStatus::Active
    );
    assert_eq!(svc.list_agents(None).await.unwrap().len(), 1);
    assert_eq!(svc.list_agents(Some(other.id)).await.unwrap().len(), 1);
    assert!(svc.list_agents(Some(owner.id)).await.unwrap().is_empty());
    assert!(matches!(
        svc.update_agent(Uuid::new_v4(), AgentUpdate::default())
            .await,
        Err(AuthError::NotFound("agent"))
    ));

    // A cap role cannot be deleted while an agent uses it (that would widen
    // the agent's rights).
    let capper = svc.create_role(role("Cap")).await.unwrap();
    svc.update_agent(
        a.id,
        AgentUpdate {
            cap_role_id: Some(Some(capper.id)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        svc.delete_role(capper.id).await,
        Err(AuthError::RoleInUse)
    ));

    // deleting the owner deletes their agents
    svc.delete_user(other.id).await.unwrap();
    assert!(matches!(
        svc.get_agent(a.id).await,
        Err(AuthError::NotFound("agent"))
    ));
    svc.delete_role(capper.id).await.unwrap();
    db.cleanup().await;
}

#[tokio::test]
async fn agent_tokens_authenticate_as_the_agent() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let editors = svc.create_role(role("Editors")).await.unwrap();
    let owner = svc
        .create_user(NewUser::new("o@example.com", PASSWORD).with_role(editors.id))
        .await
        .unwrap();
    let a = svc
        .create_agent(NewAgent {
            autonomy_level: AutonomyLevel::Edit,
            ..agent("bot", owner.id, None)
        })
        .await
        .unwrap();

    let created = svc.create_agent_token(a.id, "run", None).await.unwrap();
    let plain = created.token.expose().to_string();
    assert!(plain.starts_with(AGENT_TOKEN_PREFIX));
    assert_eq!(created.info.prefix.len(), 8);
    // short-lived by default: about 24 hours
    let ttl = created.info.expires_at.unwrap() - chrono::Utc::now();
    assert!(ttl > chrono::Duration::hours(23) && ttl <= chrono::Duration::hours(24));
    // only the hash is stored
    let dump: String =
        sqlx::query_scalar("SELECT string_agg(t::text, ',') FROM ochna_agent_tokens t")
            .fetch_one(svc.pool())
            .await
            .unwrap();
    assert!(!dump.contains(&plain));

    let who = svc.verify_bearer(&plain).await.unwrap();
    assert_eq!(who.user_id, owner.id);
    assert_eq!(who.role_id, Some(editors.id));
    assert_eq!(who.agent_id, Some(a.id));
    assert_eq!(who.on_behalf_of, Some(owner.id));
    assert_eq!(who.autonomy, Some(AutonomyLevel::Edit));
    assert!(!who.admin);
    assert!(who.app_access);
    assert_eq!(
        who.actor(),
        Actor::Agent {
            id: a.id,
            owner: owner.id
        }
    );
    // A user's API token is a user, not an agent.
    let pat = svc.create_api_token(owner.id, "pat", None).await.unwrap();
    let human = svc.verify_bearer(pat.token.expose()).await.unwrap();
    assert_eq!(human.agent_id, None);
    assert_eq!(human.actor(), Actor::User { id: owner.id });
    // agent tokens are not listed as the owner's API tokens
    assert_eq!(svc.list_api_tokens(owner.id).await.unwrap().len(), 1);

    // unknown / tampered tokens
    assert!(matches!(
        svc.verify_bearer(&format!("{AGENT_TOKEN_PREFIX}nope"))
            .await,
        Err(AuthError::TokenInvalid)
    ));
    let mut tampered = plain.clone();
    tampered.pop();
    tampered.push('A');
    if tampered != plain {
        assert!(svc.verify_bearer(&tampered).await.is_err());
    }

    // explicit expiry, past expiry refused, expired token rejected
    assert!(matches!(
        svc.create_agent_token(
            a.id,
            "past",
            Some(chrono::Utc::now() - chrono::Duration::hours(1))
        )
        .await,
        Err(AuthError::InvalidInput(_))
    ));
    let short = svc
        .create_agent_token(
            a.id,
            "short",
            Some(chrono::Utc::now() + chrono::Duration::hours(1)),
        )
        .await
        .unwrap();
    sqlx::query(
        "UPDATE ochna_agent_tokens SET expires_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(short.info.id)
    .execute(svc.pool())
    .await
    .unwrap();
    assert!(matches!(
        svc.verify_bearer(short.token.expose()).await,
        Err(AuthError::TokenExpired)
    ));
    assert!(matches!(
        svc.create_agent_token(Uuid::new_v4(), "x", None).await,
        Err(AuthError::NotFound("agent"))
    ));
    assert_eq!(svc.list_agent_tokens(a.id).await.unwrap().len(), 2);

    // configurable default lifetime
    let svc2 = db
        .service_with(|c| c.agent_token_ttl = std::time::Duration::from_secs(600))
        .await;
    let t = svc2.create_agent_token(a.id, "ten", None).await.unwrap();
    let ttl = t.info.expires_at.unwrap() - chrono::Utc::now();
    assert!(ttl <= chrono::Duration::minutes(10) && ttl > chrono::Duration::minutes(9));
    db.cleanup().await;
}

#[tokio::test]
async fn pause_revoke_and_owner_status_apply_on_the_next_request() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let owner = svc
        .create_user(NewUser::new("o@example.com", PASSWORD))
        .await
        .unwrap();
    let a = svc
        .create_agent(agent("bot", owner.id, None))
        .await
        .unwrap();
    let t = svc.create_agent_token(a.id, "run", None).await.unwrap();
    let plain = t.token.expose().to_string();
    assert!(svc.verify_bearer(&plain).await.is_ok());

    // paused agent: 403
    svc.pause_agent(a.id).await.unwrap();
    let err = svc.verify_bearer(&plain).await.unwrap_err();
    assert!(matches!(err, AuthError::Forbidden));
    assert_eq!(err.http_status(), 403);
    svc.resume_agent(a.id).await.unwrap();
    assert!(svc.verify_bearer(&plain).await.is_ok());

    // suspended owner: 401
    svc.suspend_user(owner.id).await.unwrap();
    assert!(matches!(
        svc.verify_bearer(&plain).await,
        Err(AuthError::TokenInvalid)
    ));
    svc.activate_user(owner.id).await.unwrap();
    assert!(svc.verify_bearer(&plain).await.is_ok());

    // revoked token: 401 at once (idempotent; wrong agent id is 404)
    assert!(matches!(
        svc.revoke_agent_token(Uuid::new_v4(), t.info.id).await,
        Err(AuthError::NotFound(_))
    ));
    svc.revoke_agent_token(a.id, t.info.id).await.unwrap();
    svc.revoke_agent_token(a.id, t.info.id).await.unwrap();
    assert!(matches!(
        svc.verify_bearer(&plain).await,
        Err(AuthError::TokenInvalid)
    ));

    // deleted owner: the agent and its tokens are gone
    let t2 = svc.create_agent_token(a.id, "again", None).await.unwrap();
    svc.delete_user(owner.id).await.unwrap();
    assert!(matches!(
        svc.verify_bearer(t2.token.expose()).await,
        Err(AuthError::TokenInvalid)
    ));
    db.cleanup().await;
}

#[tokio::test]
async fn permissions_are_the_intersection_of_owner_and_cap() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let owner_role = svc.create_role(role("Editors")).await.unwrap();
    let cap_role = svc.create_role(role("AgentCap")).await.unwrap();
    svc.set_permissions(
        Some(owner_role.id),
        vec![
            PermissionInput {
                fields: Some(vec!["title".into(), "body".into(), "status".into()]),
                filter: Some(json!({"author": {"_eq": "$CURRENT_USER"}})),
                presets: Some(json!({"status": "draft", "lang": "en"})),
                ..PermissionInput::new("articles", Action::Update)
            },
            PermissionInput::new("articles", Action::Read),
            PermissionInput::new("articles", Action::Delete),
        ],
    )
    .await
    .unwrap();
    svc.set_permissions(
        Some(cap_role.id),
        vec![
            PermissionInput {
                fields: Some(vec!["body".into(), "title".into(), "secret".into()]),
                filter: Some(json!({"status": {"_neq": "published"}})),
                validation: Some(json!({"body": {"_nnull": true}})),
                presets: Some(json!({"status": "review"})),
                ..PermissionInput::new("articles", Action::Update)
            },
            PermissionInput::new("articles", Action::Read),
            PermissionInput::new("articles", Action::Create),
        ],
    )
    .await
    .unwrap();
    let owner = svc
        .create_user(NewUser::new("o@example.com", PASSWORD).with_role(owner_role.id))
        .await
        .unwrap();
    let a = svc
        .create_agent(agent("bot", owner.id, Some(cap_role.id)))
        .await
        .unwrap();
    let t = svc.create_agent_token(a.id, "run", None).await.unwrap();
    let who = svc.verify_bearer(t.token.expose()).await.unwrap();
    let p = svc.policy();

    // both allow: allowed; only one allows: denied
    assert!(p.is_allowed(&who, "articles", Action::Read));
    assert!(
        !p.is_allowed(&who, "articles", Action::Delete),
        "owner only"
    );
    assert!(!p.is_allowed(&who, "articles", Action::Create), "cap only");
    let upd = p.resolve(&who, "articles", Action::Update).unwrap();
    assert_eq!(upd.fields, Some(vec!["title".into(), "body".into()]));
    assert_eq!(
        upd.filter,
        Some(
            json!({"_and": [{"author": {"_eq": "$CURRENT_USER"}}, {"status": {"_neq": "published"}}]})
        )
    );
    assert_eq!(upd.validation, Some(json!({"body": {"_nnull": true}})));
    assert_eq!(upd.presets, json!({"status": "review", "lang": "en"}));

    // the owner alone keeps the wider rights
    let human = svc
        .verify_bearer(
            svc.create_api_token(owner.id, "pat", None)
                .await
                .unwrap()
                .token
                .expose(),
        )
        .await
        .unwrap();
    assert!(p.is_allowed(&human, "articles", Action::Delete));

    // Owner downgrade reduces the agent at once: move the owner to a role
    // without update rights.
    let viewers = svc.create_role(role("Viewers")).await.unwrap();
    svc.set_permissions(
        Some(viewers.id),
        vec![PermissionInput::new("articles", Action::Read)],
    )
    .await
    .unwrap();
    svc.update_user(
        owner.id,
        UserUpdate {
            role_id: Some(Some(viewers.id)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let who = svc.verify_bearer(t.token.expose()).await.unwrap();
    assert_eq!(who.role_id, Some(viewers.id));
    assert!(p.is_allowed(&who, "articles", Action::Read));
    assert!(!p.is_allowed(&who, "articles", Action::Update));

    // And shrinking the cap's permissions applies at once too.
    svc.set_permissions(Some(cap_role.id), vec![])
        .await
        .unwrap();
    assert!(!p.is_allowed(&who, "articles", Action::Read));
    db.cleanup().await;
}

#[tokio::test]
async fn agents_are_never_admin_through_the_owner_alone() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let admin = svc
        .create_admin_user("admin@example.com", PASSWORD)
        .await
        .unwrap();
    let admin_role = admin.role_id.unwrap();
    let cap = svc.create_role(role("Cap")).await.unwrap();
    svc.set_permissions(
        Some(cap.id),
        vec![PermissionInput {
            fields: Some(vec!["title".into()]),
            ..PermissionInput::new("articles", Action::Read)
        }],
    )
    .await
    .unwrap();

    let token_for = |cap: Option<Uuid>| {
        let svc = svc.clone();
        async move {
            let a = svc.create_agent(agent("bot", admin.id, cap)).await.unwrap();
            let t = svc.create_agent_token(a.id, "run", None).await.unwrap();
            (a.id, t.token.expose().to_string())
        }
    };

    // admin owner, no cap: NOT admin, and no data rights (admin role has no rows)
    let (_, tok) = token_for(None).await;
    let who = svc.verify_bearer(&tok).await.unwrap();
    assert!(!who.admin);
    assert!(who.require_admin().is_err());
    assert!(!svc.policy().is_allowed(&who, "articles", Action::Read));

    // admin owner, non-admin cap: the cap's permissions
    let (_, tok) = token_for(Some(cap.id)).await;
    let who = svc.verify_bearer(&tok).await.unwrap();
    assert!(!who.admin);
    let r = svc
        .policy()
        .resolve(&who, "articles", Action::Read)
        .unwrap();
    assert_eq!(r.fields, Some(vec!["title".into()]));
    assert!(!svc.policy().is_allowed(&who, "articles", Action::Delete));

    // admin owner, admin cap: admin
    let (agent_id, tok) = token_for(Some(admin_role)).await;
    let who = svc.verify_bearer(&tok).await.unwrap();
    assert!(who.admin);
    assert!(who.require_admin().is_ok());
    assert!(svc.policy().is_allowed(&who, "anything", Action::Delete));

    // Non-admin owner with an admin cap: just the owner's (empty) rights.
    let plain = svc
        .create_user(NewUser::new("plain@example.com", PASSWORD))
        .await
        .unwrap();
    svc.update_agent(
        agent_id,
        AgentUpdate {
            owner_user_id: Some(plain.id),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let who = svc.verify_bearer(&tok).await.unwrap();
    assert!(!who.admin && who.require_admin().is_err());
    assert!(!svc.policy().is_allowed(&who, "anything", Action::Read));

    // Demoting the cap role removes admin on the next request.
    svc.update_agent(
        agent_id,
        AgentUpdate {
            owner_user_id: Some(admin.id),
            cap_role_id: Some(Some(cap.id)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let promoted = svc
        .update_role(
            cap.id,
            RoleUpdate {
                admin_access: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(promoted.admin_access);
    assert!(svc.verify_bearer(&tok).await.unwrap().admin);
    svc.update_role(
        cap.id,
        RoleUpdate {
            admin_access: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(!svc.verify_bearer(&tok).await.unwrap().admin);
    db.cleanup().await;
}
