//! Who may approve change sets (ADR-015): a per-role ability scoped by the
//! risk class of the change set.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    accountability::Accountability,
    error::{AuthError, Result},
    service::AuthService,
};

/// The highest risk class of change set a role may approve, besides what
/// administrators may always approve. Ordered `None < Instant < Rewrite <
/// Destructive`, the same order as the schema planner's classes. Permission
/// changes are outside this scale: only administrators approve them.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalLevel {
    /// May not approve change sets (the default).
    #[default]
    None,
    /// `instant` change sets: metadata and additive changes with no table
    /// rewrite (a new nullable field, item writes).
    Instant,
    /// Also `rewrite` changes (a column type change that rewrites the table).
    Rewrite,
    /// Also `destructive` changes (drops, item deletes, and so undoing a
    /// change that added something).
    Destructive,
}

impl ApprovalLevel {
    pub const ALL: [ApprovalLevel; 4] = [
        ApprovalLevel::None,
        ApprovalLevel::Instant,
        ApprovalLevel::Rewrite,
        ApprovalLevel::Destructive,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalLevel::None => "none",
            ApprovalLevel::Instant => "instant",
            ApprovalLevel::Rewrite => "rewrite",
            ApprovalLevel::Destructive => "destructive",
        }
    }

    /// Whether this level covers a change set of risk class `risk`.
    pub fn covers(self, risk: ApprovalLevel) -> bool {
        self != ApprovalLevel::None && self >= risk
    }
}

impl fmt::Display for ApprovalLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ApprovalLevel {
    type Err = AuthError;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "none" => Ok(ApprovalLevel::None),
            "instant" => Ok(ApprovalLevel::Instant),
            "rewrite" => Ok(ApprovalLevel::Rewrite),
            "destructive" => Ok(ApprovalLevel::Destructive),
            other => Err(AuthError::invalid(format!(
                "unknown approval level '{other}' (expected none, instant, rewrite or destructive)"
            ))),
        }
    }
}

impl AuthService {
    /// The highest risk class `who` may approve right now (role re-read from
    /// the database): administrators `Destructive` (they may also approve
    /// permission changes, see [`Accountability::is_effective_admin`]), other
    /// people their role's `approve_change_sets`, agents and anonymous callers
    /// `None`: agents never approve.
    pub async fn approval_level(&self, who: &Accountability) -> Result<ApprovalLevel> {
        if who.is_anonymous() || who.is_agent() {
            return Ok(ApprovalLevel::None);
        }
        if who.is_effective_admin() {
            return Ok(ApprovalLevel::Destructive);
        }
        let Some(role) = who.role_id else {
            return Ok(ApprovalLevel::None);
        };
        let level: Option<String> =
            sqlx::query_scalar("SELECT approve_change_sets FROM ochna_roles WHERE id = $1")
                .bind(role)
                .fetch_optional(self.pool())
                .await?;
        level.map_or(Ok(ApprovalLevel::None), |l| l.parse())
    }

    /// The people who may approve change sets of risk class `risk`: active
    /// users whose role has an administrator or a covering
    /// `approve_change_sets`. For the admin UI ("who can approve this?").
    pub async fn list_approvers(&self, risk: ApprovalLevel) -> Result<Vec<Uuid>> {
        let allowed: Vec<&str> = ApprovalLevel::ALL
            .iter()
            .filter(|l| l.covers(risk))
            .map(|l| l.as_str())
            .collect();
        Ok(sqlx::query_scalar(
            "SELECT u.id FROM ochna_users u JOIN ochna_roles r ON r.id = u.role_id \
             WHERE u.status = 'active' AND (r.admin_access OR r.approve_change_sets = ANY($1)) \
             ORDER BY u.email",
        )
        .bind(&allowed)
        .fetch_all(self.pool())
        .await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_ordered_and_cover_by_rank() {
        use ApprovalLevel::*;
        assert!(None < Instant && Instant < Rewrite && Rewrite < Destructive);
        assert!(Rewrite.covers(Instant) && Rewrite.covers(Rewrite));
        assert!(!Instant.covers(Rewrite));
        assert!(
            !None.covers(None),
            "no ability covers nothing, not even the lowest class"
        );
        for l in ApprovalLevel::ALL {
            assert_eq!(l.as_str().parse::<ApprovalLevel>().unwrap(), l);
        }
        assert!("everything".parse::<ApprovalLevel>().is_err());
    }
}
