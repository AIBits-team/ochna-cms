//! Who is making a request.
//!
//! A caller is anonymous, a user (logged in or through an API token) or an
//! agent acting on behalf of its owner (through an agent token). See
//! [`Accountability::actor`] and ADR-010.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{AuthError, Result};

/// How much an agent may do on its own. Ordered: `Suggest < Draft < Edit <
/// Publish`. Stored per agent (default [`AutonomyLevel::Draft`]) and carried
/// in [`Accountability::autonomy`]; the change-set engine decides what each
/// level allows. Parsed and displayed as the lowercase names, which is also
/// the serde form.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum AutonomyLevel {
    /// Only propose changes; a human applies them.
    Suggest,
    /// Write drafts / change sets that a human reviews (the default).
    #[default]
    Draft,
    /// Apply edits directly, but not publish.
    Edit,
    /// Apply and publish without review.
    Publish,
}

impl AutonomyLevel {
    pub const ALL: [AutonomyLevel; 4] = [
        AutonomyLevel::Suggest,
        AutonomyLevel::Draft,
        AutonomyLevel::Edit,
        AutonomyLevel::Publish,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            AutonomyLevel::Suggest => "suggest",
            AutonomyLevel::Draft => "draft",
            AutonomyLevel::Edit => "edit",
            AutonomyLevel::Publish => "publish",
        }
    }

    /// Whether this level is at least `other` (`Edit.allows(Draft)` is true).
    pub fn allows(self, other: AutonomyLevel) -> bool {
        self >= other
    }
}

impl fmt::Display for AutonomyLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AutonomyLevel {
    type Err = AuthError;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "suggest" => Ok(AutonomyLevel::Suggest),
            "draft" => Ok(AutonomyLevel::Draft),
            "edit" => Ok(AutonomyLevel::Edit),
            "publish" => Ok(AutonomyLevel::Publish),
            other => Err(AuthError::invalid(format!(
                "unknown autonomy level '{other}' (expected suggest, draft, edit or publish)"
            ))),
        }
    }
}

/// The permission cap of an agent caller, resolved when its token is verified.
/// Present exactly when [`Accountability::agent_id`] is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCap {
    /// The owner's role has `admin_access`.
    pub owner_admin: bool,
    /// The agent's cap role; `None` = no extra cap (the owner's role only).
    pub cap_role_id: Option<Uuid>,
    /// The cap role has `admin_access`.
    pub cap_admin: bool,
}

/// Who is acting, in one value (for audit records and logs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Actor {
    Anonymous,
    /// A user: interactive session or one of their API tokens.
    User {
        id: Uuid,
    },
    /// An agent acting on behalf of its owner.
    Agent {
        id: Uuid,
        owner: Uuid,
    },
}

/// The authenticated (or anonymous) caller of an operation. Produced by
/// [`crate::AuthService::verify_bearer`] and consumed by the policy engine.
///
/// For an agent, `user_id` / `role_id` are its **owner's** (so `$CURRENT_USER`
/// in permission filters is the owner), `agent_id` / `on_behalf_of` /
/// `autonomy` / `agent_cap` are set, and `admin` is true only when both the
/// owner's role and the agent's cap role have `admin_access`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accountability {
    /// The user; [`Uuid::nil`] for anonymous callers. For an agent: its owner.
    pub user_id: Uuid,
    /// The user's role. `None` means the built-in Public pseudo role: the
    /// caller gets exactly the permissions stored with `role_id IS NULL`.
    pub role_id: Option<Uuid>,
    /// Unrestricted access (the role has `admin_access`).
    pub admin: bool,
    /// The role may use the admin app.
    pub app_access: bool,
    /// Client address, filled in by the transport layer.
    pub ip: Option<String>,
    /// The agent making the request, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<Uuid>,
    /// The user the agent acts for (its owner; equals `user_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<Uuid>,
    /// The agent's autonomy level; `None` for humans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy: Option<AutonomyLevel>,
    /// The agent's permission cap; used by the policy engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_cap: Option<AgentCap>,
}

impl Accountability {
    /// An unauthenticated caller: Public role, no admin rights.
    pub fn anonymous() -> Self {
        Accountability {
            user_id: Uuid::nil(),
            role_id: None,
            admin: false,
            app_access: false,
            ip: None,
            agent_id: None,
            on_behalf_of: None,
            autonomy: None,
            agent_cap: None,
        }
    }

    /// A user with the given role flags (no agent).
    pub fn user(user_id: Uuid, role_id: Option<Uuid>, admin: bool, app_access: bool) -> Self {
        Accountability {
            user_id,
            role_id,
            admin,
            app_access,
            ..Self::anonymous()
        }
    }

    pub fn is_anonymous(&self) -> bool {
        self.user_id.is_nil()
    }

    /// True when an agent is acting.
    pub fn is_agent(&self) -> bool {
        self.agent_id.is_some()
    }

    /// Who is acting.
    pub fn actor(&self) -> Actor {
        match self.agent_id {
            _ if self.is_anonymous() => Actor::Anonymous,
            Some(id) => Actor::Agent {
                id,
                owner: self.on_behalf_of.unwrap_or(self.user_id),
            },
            None => Actor::User { id: self.user_id },
        }
    }

    pub fn with_ip(mut self, ip: Option<String>) -> Self {
        self.ip = ip;
        self
    }

    /// `Err(Forbidden)` unless the caller is an admin. An agent is an admin
    /// only if both its owner's role and its cap role have `admin_access`.
    pub fn require_admin(&self) -> Result<()> {
        if self.is_effective_admin() {
            Ok(())
        } else {
            Err(AuthError::Forbidden)
        }
    }

    /// The `admin` flag, checked against forgery: never for anonymous callers,
    /// and for agents only with an admin owner and an admin cap role.
    pub fn is_effective_admin(&self) -> bool {
        if !self.admin || self.is_anonymous() {
            return false;
        }
        if self.agent_id.is_some() {
            return self
                .agent_cap
                .as_ref()
                .is_some_and(|c| c.owner_admin && c.cap_admin && c.cap_role_id.is_some());
        }
        true
    }
}

impl Default for Accountability {
    fn default() -> Self {
        Self::anonymous()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anonymous_has_no_rights() {
        let a = Accountability::anonymous();
        assert!(a.is_anonymous());
        assert!(!a.admin && !a.app_access);
        assert_eq!(a.role_id, None);
        assert!(matches!(a.require_admin(), Err(AuthError::Forbidden)));
        assert_eq!(a.actor(), Actor::Anonymous);
    }

    #[test]
    fn anonymous_can_never_be_admin_even_if_flag_forged() {
        let mut a = Accountability::anonymous();
        a.admin = true;
        assert!(a.require_admin().is_err());
    }

    #[test]
    fn serde_round_trip() {
        let a = Accountability {
            user_id: Uuid::new_v4(),
            role_id: Some(Uuid::new_v4()),
            admin: false,
            app_access: true,
            ip: Some("10.0.0.1".into()),
            ..Default::default()
        };
        let json = serde_json::to_string(&a).unwrap();
        // the agent fields are left out for humans
        assert!(!json.contains("agent"));
        assert_eq!(serde_json::from_str::<Accountability>(&json).unwrap(), a);
        // and the old wire form (without them) still parses
        let old = r#"{"user_id":"00000000-0000-0000-0000-000000000001","role_id":null,"admin":false,"app_access":false,"ip":null}"#;
        let parsed: Accountability = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.agent_id, None);
        assert_eq!(parsed.autonomy, None);
    }

    #[test]
    fn agent_actor_and_admin_rule() {
        let (agent, owner) = (Uuid::new_v4(), Uuid::new_v4());
        let mut a = Accountability {
            agent_id: Some(agent),
            on_behalf_of: Some(owner),
            autonomy: Some(AutonomyLevel::Edit),
            agent_cap: Some(AgentCap {
                owner_admin: true,
                cap_role_id: None,
                cap_admin: false,
            }),
            ..Accountability::user(owner, None, true, true)
        };
        assert_eq!(a.actor(), Actor::Agent { id: agent, owner });
        assert!(a.is_agent());
        // admin owner, no cap: not admin even with the flag set
        assert!(a.require_admin().is_err());
        // admin owner, admin cap: admin
        a.agent_cap = Some(AgentCap {
            owner_admin: true,
            cap_role_id: Some(Uuid::new_v4()),
            cap_admin: true,
        });
        assert!(a.require_admin().is_ok());
        // an agent without its cap is never admin
        a.agent_cap = None;
        assert!(a.require_admin().is_err());
        let json = serde_json::to_value(Actor::Agent { id: agent, owner }).unwrap();
        assert_eq!(json["type"], "agent");
    }

    #[test]
    fn autonomy_levels() {
        for l in AutonomyLevel::ALL {
            assert_eq!(l.as_str().parse::<AutonomyLevel>().unwrap(), l);
            assert_eq!(l.to_string(), l.as_str());
            assert_eq!(serde_json::to_value(l).unwrap(), l.as_str());
        }
        assert!(AutonomyLevel::Suggest < AutonomyLevel::Draft);
        assert!(AutonomyLevel::Draft < AutonomyLevel::Edit);
        assert!(AutonomyLevel::Edit < AutonomyLevel::Publish);
        assert!(AutonomyLevel::Publish.allows(AutonomyLevel::Edit));
        assert!(!AutonomyLevel::Draft.allows(AutonomyLevel::Edit));
        assert_eq!(AutonomyLevel::default(), AutonomyLevel::Draft);
        assert!("Draft".parse::<AutonomyLevel>().is_err());
        assert!("admin".parse::<AutonomyLevel>().is_err());
    }
}
