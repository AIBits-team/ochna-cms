//! Stored change sets and the people (or programs) behind them.

use std::{fmt, str::FromStr};

use chrono::{DateTime, Utc};
use ochna_auth::AutonomyLevel;
use ochna_schema::OpClass;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    op::{ChangeOp, OpKind},
    plan::{Decision, PlanReport},
};

/// Lifecycle state of a change set.
///
/// `proposed -> applied | failed | rejected`; an applied set becomes `undone`
/// when its undo set is applied. `approved` and `superseded` are reserved:
/// approval and apply happen in one transaction today, so `approved` is never
/// visible, and nothing supersedes a set yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Proposed,
    Approved,
    Applied,
    Rejected,
    Failed,
    Undone,
    Superseded,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Proposed => "proposed",
            Status::Approved => "approved",
            Status::Applied => "applied",
            Status::Rejected => "rejected",
            Status::Failed => "failed",
            Status::Undone => "undone",
            Status::Superseded => "superseded",
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Status {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "proposed" => Status::Proposed,
            "approved" => Status::Approved,
            "applied" => Status::Applied,
            "rejected" => Status::Rejected,
            "failed" => Status::Failed,
            "undone" => Status::Undone,
            "superseded" => Status::Superseded,
            other => return Err(format!("unknown change set status '{other}'")),
        })
    }
}

/// How the author authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorKind {
    /// A person signed in (JWT).
    User,
    /// A static API token: automation, treated as non-human.
    ApiToken,
    /// An agent account (agent accounts land separately; reserved).
    Agent,
}

impl AuthorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthorKind::User => "user",
            AuthorKind::ApiToken => "api_token",
            AuthorKind::Agent => "agent",
        }
    }

    /// A person (as opposed to automation). Only automated authors' sets can
    /// auto-apply; a person's sets wait for an explicit approve.
    pub fn is_human(self) -> bool {
        self == AuthorKind::User
    }
}

impl FromStr for AuthorKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "user" => AuthorKind::User,
            "api_token" => AuthorKind::ApiToken,
            "agent" => AuthorKind::Agent,
            other => return Err(format!("unknown author kind '{other}'")),
        })
    }
}

/// Who proposes a change set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Author {
    pub kind: AuthorKind,
    /// The user (account) whose permissions apply: at plan time and again at
    /// apply time, whoever approves.
    pub id: Uuid,
    /// The person an agent acts for (informational; grants nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<Uuid>,
    /// The author's autonomy level, if it has one. Set by the server from the
    /// account, never from the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy: Option<AutonomyLevel>,
}

impl Author {
    pub fn user(id: Uuid) -> Self {
        Author {
            kind: AuthorKind::User,
            id,
            on_behalf_of: None,
            autonomy: None,
        }
    }

    pub fn api_token(id: Uuid, autonomy: Option<AutonomyLevel>) -> Self {
        Author {
            kind: AuthorKind::ApiToken,
            id,
            on_behalf_of: None,
            autonomy,
        }
    }
}

/// What a caller submits.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub reason: String,
    pub ops: Vec<ChangeOp>,
}

/// One stored operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredOp {
    pub seq: usize,
    pub kind: OpKind,
    pub class: OpClass,
    pub payload: ChangeOp,
    /// Operations that undo this one (filled when applied). `None` before
    /// apply, or when no inverse could be built.
    pub inverse: Option<Vec<ChangeOp>>,
}

/// A stored change set with its operations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangeSet {
    pub id: Uuid,
    pub title: String,
    pub reason: String,
    pub status: Status,
    pub risk: OpClass,
    pub author: Author,
    pub base_schema_version: i64,
    pub plan: Option<PlanReport>,
    pub decision: Option<Decision>,
    pub created_at: DateTime<Utc>,
    pub decided_by: Option<Uuid>,
    pub decided_at: Option<DateTime<Utc>>,
    pub applied_at: Option<DateTime<Utc>>,
    pub undo_of: Option<Uuid>,
    pub error: Option<String>,
    pub ops: Vec<StoredOp>,
}

/// The answer to a proposal (or an undo request).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Proposed {
    pub change_set: ChangeSet,
    pub plan: PlanReport,
    pub decision: Decision,
    /// The set was applied right away (auto-apply, or an undo by an admin).
    pub applied: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_and_kind_strings() {
        for s in [
            Status::Proposed,
            Status::Approved,
            Status::Applied,
            Status::Rejected,
            Status::Failed,
            Status::Undone,
            Status::Superseded,
        ] {
            assert_eq!(s.as_str().parse::<Status>().unwrap(), s);
        }
        for k in [AuthorKind::User, AuthorKind::ApiToken, AuthorKind::Agent] {
            assert_eq!(k.as_str().parse::<AuthorKind>().unwrap(), k);
        }
        assert!(AuthorKind::User.is_human() && !AuthorKind::ApiToken.is_human());
    }
}
