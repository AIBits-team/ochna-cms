//! Plain data types of the service API. None of them ever carries a password
//! hash or a stored token hash.

use std::{fmt, str::FromStr};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;

use crate::{
    error::{AuthError, Result},
    secret::SecretString,
};

/// Name of the built-in unauthenticated pseudo role.
pub const PUBLIC_ROLE_NAME: &str = "Public";
/// Name of the built-in administrator role created by `bootstrap_admin`.
pub const ADMIN_ROLE_NAME: &str = "Administrator";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Role {
    /// [`Uuid::nil`] for the Public pseudo role (which has no database row;
    /// its permissions are stored with `role_id IS NULL`).
    pub id: Uuid,
    pub name: String,
    pub description: String,
    pub admin_access: bool,
    pub app_access: bool,
    /// Built-in role: cannot be deleted, renamed or demoted.
    pub is_system: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Role {
    /// The built-in Public pseudo role: what unauthenticated callers are.
    pub fn public() -> Role {
        Role {
            id: Uuid::nil(),
            name: PUBLIC_ROLE_NAME.into(),
            description: "Permissions of unauthenticated requests".into(),
            admin_access: false,
            app_access: false,
            is_system: true,
            created_at: DateTime::<Utc>::UNIX_EPOCH,
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
        }
    }

    pub fn is_public(&self) -> bool {
        self.id.is_nil()
    }

    pub(crate) fn from_row(row: &PgRow) -> Result<Role> {
        Ok(Role {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            description: row.try_get("description")?,
            admin_access: row.try_get("admin_access")?,
            app_access: row.try_get("app_access")?,
            is_system: row.try_get("is_system")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }
}

pub(crate) const ROLE_COLUMNS: &str =
    "id, name, description, admin_access, app_access, is_system, created_at, updated_at";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewRole {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub admin_access: bool,
    #[serde(default)]
    pub app_access: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoleUpdate {
    pub name: Option<String>,
    pub description: Option<String>,
    pub admin_access: Option<bool>,
    pub app_access: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserStatus {
    Active,
    Suspended,
    Invited,
}

impl UserStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            UserStatus::Active => "active",
            UserStatus::Suspended => "suspended",
            UserStatus::Invited => "invited",
        }
    }
}

impl fmt::Display for UserStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for UserStatus {
    type Err = AuthError;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "active" => Ok(UserStatus::Active),
            "suspended" => Ok(UserStatus::Suspended),
            "invited" => Ok(UserStatus::Invited),
            other => Err(AuthError::invalid(format!("unknown user status '{other}'"))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: Uuid,
    pub email: String,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub status: UserStatus,
    pub role_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_login_at: Option<DateTime<Utc>>,
}

impl User {
    pub(crate) fn from_row(row: &PgRow) -> Result<User> {
        let status: String = row.try_get("status")?;
        Ok(User {
            id: row.try_get("id")?,
            email: row.try_get("email")?,
            first_name: row.try_get("first_name")?,
            last_name: row.try_get("last_name")?,
            status: status.parse()?,
            role_id: row.try_get("role_id")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            last_login_at: row.try_get("last_login_at")?,
        })
    }
}

/// Explicit column list: never `SELECT *`, so `password_hash` cannot leak in.
pub(crate) const USER_COLUMNS: &str = "id, email, first_name, last_name, status, role_id, \
                                       created_at, updated_at, last_login_at";

#[derive(Debug, Clone)]
pub struct NewUser {
    pub email: String,
    /// `None` creates an `invited` user that cannot log in until a password is set.
    pub password: Option<SecretString>,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub role_id: Option<Uuid>,
}

impl NewUser {
    pub fn new(email: impl Into<String>, password: impl Into<SecretString>) -> Self {
        NewUser {
            email: email.into(),
            password: Some(password.into()),
            first_name: None,
            last_name: None,
            role_id: None,
        }
    }

    pub fn with_role(mut self, role_id: Uuid) -> Self {
        self.role_id = Some(role_id);
        self
    }
}

/// Partial update. For nullable fields the outer `Option` means "change it",
/// the inner one is the new value (`Some(None)` clears it).
#[derive(Debug, Clone, Default)]
pub struct UserUpdate {
    pub email: Option<String>,
    pub first_name: Option<Option<String>>,
    pub last_name: Option<Option<String>>,
    pub role_id: Option<Option<Uuid>>,
    pub status: Option<UserStatus>,
}

/// A permission to store. `fields: None` (or containing `"*"`) means all fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionInput {
    pub collection: String,
    pub action: crate::policy::Action,
    #[serde(default)]
    pub fields: Option<Vec<String>>,
    /// Opaque filter in the Ochna filter language (must be a JSON object).
    #[serde(default)]
    pub filter: Option<Value>,
    #[serde(default)]
    pub validation: Option<Value>,
    #[serde(default)]
    pub presets: Option<Value>,
}

impl PermissionInput {
    pub fn new(collection: impl Into<String>, action: crate::policy::Action) -> Self {
        PermissionInput {
            collection: collection.into(),
            action,
            fields: None,
            filter: None,
            validation: None,
            presets: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiTokenInfo {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    /// First 8 characters of the random part of the token, for display.
    pub prefix: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

impl ApiTokenInfo {
    pub(crate) fn from_row(row: &PgRow) -> Result<ApiTokenInfo> {
        Ok(ApiTokenInfo {
            id: row.try_get("id")?,
            user_id: row.try_get("user_id")?,
            name: row.try_get("name")?,
            prefix: row.try_get("prefix")?,
            created_at: row.try_get("created_at")?,
            expires_at: row.try_get("expires_at")?,
            last_used_at: row.try_get("last_used_at")?,
            revoked_at: row.try_get("revoked_at")?,
        })
    }
}

pub(crate) const API_TOKEN_COLUMNS: &str =
    "id, user_id, name, prefix, created_at, expires_at, last_used_at, revoked_at";

/// Returned once at creation: the only time the plaintext token exists.
#[derive(Debug, Clone)]
pub struct CreatedApiToken {
    pub info: ApiTokenInfo,
    pub token: SecretString,
}

/// Result of a successful login or refresh.
#[derive(Debug, Clone)]
pub struct TokenPair {
    pub access_token: SecretString,
    pub refresh_token: SecretString,
    /// Lifetime of the access token in seconds.
    pub expires_in: u64,
}

impl Serialize for TokenPair {
    /// Serialises the real tokens: this is what goes on the wire to the client.
    /// (`Debug` stays redacted.)
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = s.serialize_struct("TokenPair", 3)?;
        st.serialize_field("access_token", self.access_token.expose())?;
        st.serialize_field("refresh_token", self.refresh_token.expose())?;
        st.serialize_field("expires_in", &self.expires_in)?;
        st.end()
    }
}

/// What `bootstrap_admin` did.
#[derive(Debug, Clone)]
pub struct BootstrapOutcome {
    /// The built-in Administrator role (created if missing).
    pub admin_role_id: Uuid,
    /// The first user, if this call created it.
    pub created_user: Option<User>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_role_is_a_pseudo_role() {
        let p = Role::public();
        assert!(p.is_public());
        assert_eq!(p.name, "Public");
        assert!(!p.admin_access);
    }

    #[test]
    fn token_pair_debug_is_redacted_but_serialises() {
        let tp = TokenPair {
            access_token: SecretString::new("AAA.BBB.CCC"),
            refresh_token: SecretString::new("ochna_rt_secretvalue"),
            expires_in: 900,
        };
        let dbg = format!("{tp:?}");
        assert!(!dbg.contains("AAA") && !dbg.contains("secretvalue"));
        let json = serde_json::to_value(&tp).unwrap();
        assert_eq!(json["access_token"], "AAA.BBB.CCC");
        assert_eq!(json["expires_in"], 900);
    }

    #[test]
    fn new_user_debug_hides_password() {
        let u = NewUser::new("a@b.co", "supersecretpassword");
        assert!(!format!("{u:?}").contains("supersecretpassword"));
    }

    #[test]
    fn status_round_trip() {
        for s in [
            UserStatus::Active,
            UserStatus::Suspended,
            UserStatus::Invited,
        ] {
            assert_eq!(s.as_str().parse::<UserStatus>().unwrap(), s);
        }
        assert!("deleted".parse::<UserStatus>().is_err());
    }
}
