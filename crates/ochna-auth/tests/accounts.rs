//! Roles, users, bootstrap.

mod common;

use common::{PASSWORD, TestDb};
use ochna_auth::{
    ADMIN_ROLE_NAME, AuthError, NewRole, NewUser, Role, RoleUpdate, UserStatus, UserUpdate,
};
use uuid::Uuid;

fn new_role(name: &str) -> NewRole {
    NewRole {
        name: name.into(),
        description: "d".into(),
        admin_access: false,
        app_access: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn role_crud_and_uniqueness() {
    let db = TestDb::create().await;
    let svc = db.service().await;

    let editors = svc.create_role(new_role("Editors")).await.unwrap();
    assert_eq!(editors.name, "Editors");
    assert!(!editors.admin_access && editors.app_access && !editors.is_system);

    // case-insensitive uniqueness
    assert!(matches!(
        svc.create_role(new_role("editors")).await,
        Err(AuthError::RoleExists)
    ));
    // reserved names
    assert!(matches!(
        svc.create_role(new_role("Public")).await,
        Err(AuthError::InvalidInput(_))
    ));
    assert!(matches!(
        svc.create_role(new_role("administrator")).await,
        Err(AuthError::InvalidInput(_))
    ));

    let other = svc.create_role(new_role("Writers")).await.unwrap();
    // rename onto an existing name
    let r = svc
        .update_role(
            other.id,
            RoleUpdate {
                name: Some("EDITORS".into()),
                ..Default::default()
            },
        )
        .await;
    assert!(matches!(r, Err(AuthError::RoleExists)));

    let updated = svc
        .update_role(
            editors.id,
            RoleUpdate {
                description: Some("can edit".into()),
                admin_access: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.description, "can edit");
    assert!(updated.admin_access);
    assert!(updated.app_access, "untouched fields stay");
    assert!(updated.updated_at >= editors.updated_at);

    assert_eq!(svc.get_role(editors.id).await.unwrap().name, "Editors");
    assert_eq!(svc.list_roles().await.unwrap().len(), 2);
    assert!(matches!(
        svc.get_role(Uuid::new_v4()).await,
        Err(AuthError::NotFound("role"))
    ));
    assert!(matches!(
        svc.update_role(Uuid::new_v4(), RoleUpdate::default()).await,
        Err(AuthError::NotFound("role"))
    ));

    svc.delete_role(other.id).await.unwrap();
    assert!(matches!(
        svc.delete_role(other.id).await,
        Err(AuthError::NotFound("role"))
    ));
    assert!(Role::public().is_public());
    db.cleanup().await;
}

#[tokio::test]
async fn cannot_delete_role_with_users() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let role = svc.create_role(new_role("Editors")).await.unwrap();
    let user = svc
        .create_user(NewUser::new("ed@example.com", PASSWORD).with_role(role.id))
        .await
        .unwrap();

    assert!(matches!(
        svc.delete_role(role.id).await,
        Err(AuthError::RoleInUse)
    ));
    assert!(svc.get_role(role.id).await.is_ok());

    // after the user leaves the role, deletion works
    svc.update_user(
        user.id,
        UserUpdate {
            role_id: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    svc.delete_role(role.id).await.unwrap();
    db.cleanup().await;
}

#[tokio::test]
async fn builtin_role_is_protected() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let out = svc
        .bootstrap_admin("root@example.com", PASSWORD)
        .await
        .unwrap();
    let admin = svc.get_role(out.admin_role_id).await.unwrap();
    assert!(admin.is_system && admin.admin_access && admin.app_access);
    assert_eq!(admin.name, ADMIN_ROLE_NAME);

    assert!(matches!(
        svc.delete_role(admin.id).await,
        Err(AuthError::RoleInUse)
    ));
    assert!(
        svc.update_role(
            admin.id,
            RoleUpdate {
                admin_access: Some(false),
                ..Default::default()
            }
        )
        .await
        .is_err()
    );
    assert!(
        svc.update_role(
            admin.id,
            RoleUpdate {
                name: Some("Boss".into()),
                ..Default::default()
            }
        )
        .await
        .is_err()
    );
    db.cleanup().await;
}

#[tokio::test]
async fn user_lifecycle() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let role = svc.create_role(new_role("Editors")).await.unwrap();

    let mut nu = NewUser::new("  Alice@Example.COM ", PASSWORD).with_role(role.id);
    nu.first_name = Some(" Alice ".into());
    let u = svc.create_user(nu).await.unwrap();
    assert_eq!(u.email, "alice@example.com");
    assert_eq!(u.first_name.as_deref(), Some("Alice"));
    assert_eq!(u.status, UserStatus::Active);
    assert_eq!(u.role_id, Some(role.id));
    assert!(u.last_login_at.is_none());

    // the password hash is stored as argon2id and nothing else
    let hash: String = sqlx::query_scalar("SELECT password_hash FROM ochna_users WHERE id = $1")
        .bind(u.id)
        .fetch_one(svc.pool())
        .await
        .unwrap();
    assert!(hash.starts_with("$argon2id$"));
    assert!(!hash.contains(PASSWORD));

    // duplicate (case-insensitively)
    assert!(matches!(
        svc.create_user(NewUser::new("ALICE@example.com", PASSWORD))
            .await,
        Err(AuthError::UserExists)
    ));
    // weak password / bad email / unknown role
    assert!(matches!(
        svc.create_user(NewUser::new("b@example.com", "short"))
            .await,
        Err(AuthError::WeakPassword(_))
    ));
    assert!(matches!(
        svc.create_user(NewUser::new("b@example.com", "b@example.com"))
            .await,
        Err(AuthError::WeakPassword(_))
    ));
    assert!(matches!(
        svc.create_user(NewUser::new("not-an-email", PASSWORD))
            .await,
        Err(AuthError::InvalidInput(_))
    ));
    assert!(matches!(
        svc.create_user(NewUser::new("c@example.com", PASSWORD).with_role(Uuid::new_v4()))
            .await,
        Err(AuthError::NotFound("role"))
    ));

    // update
    let upd = svc
        .update_user(
            u.id,
            UserUpdate {
                email: Some("Alice.New@Example.com".into()),
                first_name: Some(None),
                last_name: Some(Some("Smith".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(upd.email, "alice.new@example.com");
    assert_eq!(upd.first_name, None);
    assert_eq!(upd.last_name.as_deref(), Some("Smith"));
    assert_eq!(upd.role_id, Some(role.id), "untouched");
    assert!(matches!(
        svc.update_user(Uuid::new_v4(), UserUpdate::default()).await,
        Err(AuthError::NotFound("user"))
    ));

    // email conflicts on update
    svc.create_user(NewUser::new("bob@example.com", PASSWORD))
        .await
        .unwrap();
    assert!(matches!(
        svc.update_user(
            u.id,
            UserUpdate {
                email: Some("bob@example.com".into()),
                ..Default::default()
            }
        )
        .await,
        Err(AuthError::UserExists)
    ));

    assert_eq!(
        svc.get_user_by_email(" BOB@example.com")
            .await
            .unwrap()
            .email,
        "bob@example.com"
    );
    assert_eq!(svc.list_users(10, 0).await.unwrap().len(), 2);

    // invited user (no password) cannot log in
    let inv = svc
        .create_user(NewUser {
            email: "invitee@example.com".into(),
            password: None,
            first_name: None,
            last_name: None,
            role_id: None,
        })
        .await
        .unwrap();
    assert_eq!(inv.status, UserStatus::Invited);
    assert!(matches!(
        svc.login("invitee@example.com", PASSWORD, None, None).await,
        Err(AuthError::InvalidCredentials)
    ));
    // setting a password activates the invitation
    svc.set_password(inv.id, PASSWORD).await.unwrap();
    assert_eq!(
        svc.get_user(inv.id).await.unwrap().status,
        UserStatus::Active
    );
    svc.login("invitee@example.com", PASSWORD, None, None)
        .await
        .unwrap();

    svc.delete_user(inv.id).await.unwrap();
    assert!(matches!(
        svc.get_user(inv.id).await,
        Err(AuthError::NotFound("user"))
    ));
    db.cleanup().await;
}

#[tokio::test]
async fn bootstrap_admin_is_idempotent() {
    let db = TestDb::create().await;
    let svc = db.service().await;

    let first = svc
        .bootstrap_admin("Root@Example.com", PASSWORD)
        .await
        .unwrap();
    let user = first.created_user.expect("first call creates the user");
    assert_eq!(user.email, "root@example.com");
    assert_eq!(user.role_id, Some(first.admin_role_id));

    // second call (e.g. next startup, different args): no change
    let second = svc
        .bootstrap_admin("other@example.com", "another long password")
        .await
        .unwrap();
    assert!(second.created_user.is_none());
    assert_eq!(second.admin_role_id, first.admin_role_id);
    assert_eq!(svc.list_users(10, 0).await.unwrap().len(), 1);
    assert_eq!(svc.list_roles().await.unwrap().len(), 1);

    // the admin can log in and is an admin
    let pair = svc
        .login("root@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    let who = svc.verify_bearer(pair.access_token.expose()).await.unwrap();
    assert!(who.admin && who.app_access);
    assert_eq!(who.role_id, Some(first.admin_role_id));
    db.cleanup().await;
}

#[tokio::test]
async fn bootstrap_admin_concurrent_creates_exactly_one_user() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let mut handles = vec![];
    for i in 0..6 {
        let svc = svc.clone();
        handles.push(tokio::spawn(async move {
            svc.bootstrap_admin(&format!("root{i}@example.com"), PASSWORD)
                .await
        }));
    }
    let mut created = 0;
    for h in handles {
        if h.await.unwrap().unwrap().created_user.is_some() {
            created += 1;
        }
    }
    assert_eq!(created, 1);
    assert_eq!(
        common::count(svc.pool(), "SELECT count(*) FROM ochna_users").await,
        1
    );
    assert_eq!(
        common::count(svc.pool(), "SELECT count(*) FROM ochna_roles").await,
        1
    );
    db.cleanup().await;
}

#[tokio::test]
async fn bootstrap_rejects_weak_password_only_when_it_would_create() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    assert!(matches!(
        svc.bootstrap_admin("root@example.com", "weak").await,
        Err(AuthError::WeakPassword(_))
    ));
    assert_eq!(
        common::count(svc.pool(), "SELECT count(*) FROM ochna_users").await,
        0
    );
    svc.bootstrap_admin("root@example.com", PASSWORD)
        .await
        .unwrap();
    // later startups with a (now stale/empty) password are harmless
    svc.bootstrap_admin("root@example.com", "").await.unwrap();
    db.cleanup().await;
}
