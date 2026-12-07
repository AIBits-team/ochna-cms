//! Who is making a request.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{AuthError, Result};

/// The authenticated (or anonymous) caller of an operation. Produced by
/// [`crate::AuthService::verify_bearer`] and consumed by the policy engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accountability {
    /// The user; [`Uuid::nil`] for anonymous callers.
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
        }
    }

    pub fn is_anonymous(&self) -> bool {
        self.user_id.is_nil()
    }

    pub fn with_ip(mut self, ip: Option<String>) -> Self {
        self.ip = ip;
        self
    }

    /// `Err(Forbidden)` unless the caller is an admin.
    pub fn require_admin(&self) -> Result<()> {
        if self.admin && !self.is_anonymous() {
            Ok(())
        } else {
            Err(AuthError::Forbidden)
        }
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
        };
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(serde_json::from_str::<Accountability>(&json).unwrap(), a);
    }
}
