//! The data model: who did something ([`Actor`]), what is written
//! ([`ActivityRecord`], [`RevisionRecord`]) and what is read back
//! ([`Activity`], [`Revision`]).

use chrono::{DateTime, Utc};
use ochna_auth::Accountability;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::error::{AuditError, Result};

/// Well-known action names. Actions are `<area>.<verb>` in lower case; the
/// database refuses anything else.
pub mod actions {
    pub const ITEM_CREATE: &str = "item.create";
    pub const ITEM_UPDATE: &str = "item.update";
    pub const ITEM_DELETE: &str = "item.delete";
    /// Content workflow (ADR-013): the status of an item changed, or its
    /// schedule was set. The item's revision records the new status.
    pub const ITEM_PUBLISH: &str = "item.publish";
    pub const ITEM_UNPUBLISH: &str = "item.unpublish";
    pub const ITEM_SCHEDULE: &str = "item.schedule";
    /// Content versions (ADR-017): an edit of a published item was saved as a
    /// pending draft version (the published item is unchanged), or a pending
    /// draft version was discarded.
    pub const ITEM_DRAFT: &str = "item.draft";
    pub const ITEM_DRAFT_DISCARD: &str = "item.draft_discard";
    pub const SCHEMA_APPLY: &str = "schema.apply";
    pub const PERMISSION_CHANGE: &str = "permission.change";
    pub const AUTH_LOGIN: &str = "auth.login";
    /// Change set lifecycle (ADR-012). The activity's `change_set_id` is the
    /// set; the item writes and schema changes it applies carry the same id.
    pub const CHANGE_SET_PROPOSE: &str = "change_set.propose";
    pub const CHANGE_SET_APPROVE: &str = "change_set.approve";
    pub const CHANGE_SET_REJECT: &str = "change_set.reject";
    pub const CHANGE_SET_APPLY: &str = "change_set.apply";
    pub const CHANGE_SET_UNDO: &str = "change_set.undo";
    /// An agent's daily budget (ADR-015) refused a request. Keyed under the
    /// pseudo collection `$agents` (item = the agent id); recorded for the
    /// first refusal of a day and every 100th after it.
    pub const AGENT_BUDGET_EXCEEDED: &str = "agent.budget_exceeded";
}

/// The pseudo collection under which schema revisions are stored: the item key
/// is the collection name, the data the collection definition after the change.
pub const SCHEMA_COLLECTION: &str = "$schema";

/// What kind of principal acted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    /// A signed-in user (JWT).
    User,
    /// An AI agent account acting for its owner (ADR-010).
    Agent,
    /// A static API token.
    Token,
    /// No credential: the Public role.
    Anonymous,
    /// The server itself (bootstrap, background jobs, migrations).
    System,
}

impl ActorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ActorKind::User => "user",
            ActorKind::Agent => "agent",
            ActorKind::Token => "token",
            ActorKind::Anonymous => "anonymous",
            ActorKind::System => "system",
        }
    }

    pub fn parse(s: &str) -> Option<ActorKind> {
        Some(match s {
            "user" => ActorKind::User,
            "agent" => ActorKind::Agent,
            "token" => ActorKind::Token,
            "anonymous" => ActorKind::Anonymous,
            "system" => ActorKind::System,
            _ => return None,
        })
    }
}

impl std::fmt::Display for ActorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who performed an action. Deliberately independent of `ochna-auth`'s types
/// so that the log does not change shape when new principals appear.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub kind: ActorKind,
    /// The user, token or agent id; [`Uuid::nil`] for anonymous and system.
    pub id: Uuid,
    /// The user an agent (or token) acted for, when there is one.
    pub on_behalf_of: Option<Uuid>,
}

impl Actor {
    pub fn anonymous() -> Actor {
        Actor {
            kind: ActorKind::Anonymous,
            id: Uuid::nil(),
            on_behalf_of: None,
        }
    }

    pub fn system() -> Actor {
        Actor {
            kind: ActorKind::System,
            id: Uuid::nil(),
            on_behalf_of: None,
        }
    }

    pub fn user(id: Uuid) -> Actor {
        Actor {
            kind: ActorKind::User,
            id,
            on_behalf_of: None,
        }
    }

    /// The actor behind a request.
    ///
    /// A user's JWT and their API tokens both resolve to the user, so both are
    /// recorded as [`ActorKind::User`]. An agent (ADR-010) is recorded as
    /// [`ActorKind::Agent`] with `on_behalf_of` set to its owner.
    pub fn from_accountability(who: &Accountability) -> Actor {
        match who.actor() {
            ochna_auth::Actor::Anonymous => Actor::anonymous(),
            ochna_auth::Actor::User { id } => Actor::user(id),
            ochna_auth::Actor::Agent { id, owner } => Actor {
                kind: ActorKind::Agent,
                id,
                on_behalf_of: Some(owner),
            },
        }
    }
}

impl From<&Accountability> for Actor {
    fn from(who: &Accountability) -> Self {
        Actor::from_accountability(who)
    }
}

/// One activity to append.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityRecord {
    pub actor: Actor,
    /// `<area>.<verb>`, see [`actions`].
    pub action: String,
    pub collection: Option<String>,
    pub item_key: Option<String>,
    /// The change set this activity belongs to (Phase 2.5 change sets).
    pub change_set_id: Option<Uuid>,
    pub ip: Option<String>,
    /// Free-form, small, action specific; `{}` when there is nothing to say.
    pub summary: Value,
}

impl ActivityRecord {
    pub fn new(actor: Actor, action: impl Into<String>) -> Self {
        ActivityRecord {
            actor,
            action: action.into(),
            collection: None,
            item_key: None,
            change_set_id: None,
            ip: None,
            summary: Value::Object(Default::default()),
        }
    }

    pub fn item(mut self, collection: impl Into<String>, key: impl Into<String>) -> Self {
        self.collection = Some(collection.into());
        self.item_key = Some(key.into());
        self
    }

    pub fn collection(mut self, collection: impl Into<String>) -> Self {
        self.collection = Some(collection.into());
        self
    }

    pub fn ip(mut self, ip: Option<String>) -> Self {
        self.ip = ip;
        self
    }

    pub fn change_set(mut self, id: Option<Uuid>) -> Self {
        self.change_set_id = id;
        self
    }

    pub fn summary(mut self, summary: Value) -> Self {
        self.summary = summary;
        self
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if !valid_action(&self.action) {
            return Err(AuditError::Invalid(format!(
                "action '{}' must look like 'area.verb' (lower case)",
                self.action
            )));
        }
        Ok(())
    }
}

/// `^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$`, the same rule as the table's CHECK.
pub fn valid_action(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|p| {
            let mut c = p.chars();
            matches!(c.next(), Some('a'..='z'))
                && c.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
        })
}

/// A revision to append with an activity. The version is assigned by
/// [`crate::AuditService::record`] (previous version of the item + 1).
#[derive(Debug, Clone, PartialEq)]
pub struct RevisionRecord {
    pub collection: String,
    pub item_key: String,
    /// The full item after the write; `None` for a delete.
    pub data: Option<Value>,
    /// The fields that changed (new values); `None` when not applicable.
    pub delta: Option<Value>,
}

/// Ids assigned to what [`crate::AuditService::record`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recorded {
    pub activity_id: i64,
    pub revision_id: Option<i64>,
    pub version: Option<i32>,
}

/// A stored activity.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Activity {
    pub id: i64,
    pub at: DateTime<Utc>,
    pub actor: Actor,
    pub action: String,
    pub collection: Option<String>,
    pub item: Option<String>,
    pub change_set_id: Option<Uuid>,
    pub ip: Option<String>,
    pub summary: Value,
    /// The revision written with this activity, if any.
    pub revision_id: Option<i64>,
}

/// A stored revision, with the activity that produced it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Revision {
    pub id: i64,
    pub activity_id: i64,
    pub collection: String,
    pub item: String,
    pub version: i32,
    pub data: Option<Value>,
    pub delta: Option<Value>,
    pub at: DateTime<Utc>,
    pub action: String,
    pub actor: Actor,
}

/// Filters of [`crate::AuditService::list_activity`]; every set field must match.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActivityFilter {
    pub collection: Option<String>,
    pub item_key: Option<String>,
    pub actor_id: Option<Uuid>,
    pub actor_kind: Option<ActorKind>,
    /// Exact action, or a prefix when it ends with `.*` (`item.*`).
    pub action: Option<String>,
    pub change_set_id: Option<Uuid>,
    /// `at >= since`.
    pub since: Option<DateTime<Utc>>,
    /// `at < until`.
    pub until: Option<DateTime<Utc>>,
}

/// Most rows one read returns.
pub const MAX_PAGE: i64 = 1000;
pub const DEFAULT_PAGE: i64 = 100;

/// Offset paging; newest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub limit: i64,
    pub offset: i64,
    /// Also count all matching rows.
    pub total_count: bool,
}

impl Default for Page {
    fn default() -> Self {
        Page {
            limit: DEFAULT_PAGE,
            offset: 0,
            total_count: false,
        }
    }
}

impl Page {
    pub(crate) fn validate(&self) -> Result<()> {
        if !(0..=MAX_PAGE).contains(&self.limit) {
            return Err(AuditError::Invalid(format!(
                "limit must be between 0 and {MAX_PAGE}"
            )));
        }
        if self.offset < 0 {
            return Err(AuditError::Invalid("offset must not be negative".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actor_from_agent_accountability() {
        let owner = Uuid::new_v4();
        let agent = Uuid::new_v4();
        assert_eq!(
            Actor::from_accountability(&Accountability::anonymous()).kind,
            ActorKind::Anonymous
        );
        let user = Accountability::user(owner, None, false, true);
        assert_eq!(Actor::from_accountability(&user), Actor::user(owner));
        let mut who = Accountability::user(owner, None, false, true);
        who.agent_id = Some(agent);
        who.on_behalf_of = Some(owner);
        let a = Actor::from_accountability(&who);
        assert_eq!(a.kind, ActorKind::Agent);
        assert_eq!(a.id, agent);
        assert_eq!(a.on_behalf_of, Some(owner));
    }

    #[test]
    fn action_names() {
        for ok in [
            actions::ITEM_CREATE,
            actions::SCHEMA_APPLY,
            actions::AUTH_LOGIN,
            "a.b.c",
            "x1.y_2",
        ] {
            assert!(valid_action(ok), "{ok}");
        }
        for bad in [
            "item",
            "Item.create",
            "item.",
            ".x",
            "item.cre-ate",
            "1a.b",
            "",
        ] {
            assert!(!valid_action(bad), "{bad}");
        }
    }

    #[test]
    fn actor_from_accountability() {
        let anon = Accountability::anonymous();
        assert_eq!(Actor::from_accountability(&anon), Actor::anonymous());
        let mut who = Accountability::anonymous();
        who.user_id = Uuid::new_v4();
        let a = Actor::from(&who);
        assert_eq!(a.kind, ActorKind::User);
        assert_eq!(a.id, who.user_id);
        assert_eq!(a.on_behalf_of, None);
    }

    #[test]
    fn actor_kind_round_trip() {
        for k in [
            ActorKind::User,
            ActorKind::Agent,
            ActorKind::Token,
            ActorKind::Anonymous,
            ActorKind::System,
        ] {
            assert_eq!(ActorKind::parse(k.as_str()), Some(k));
            assert_eq!(serde_json::to_value(k).unwrap(), k.as_str());
        }
        assert_eq!(ActorKind::parse("robot"), None);
    }

    #[test]
    fn page_bounds() {
        assert!(Page::default().validate().is_ok());
        assert!(
            Page {
                limit: MAX_PAGE + 1,
                ..Page::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            Page {
                offset: -1,
                ..Page::default()
            }
            .validate()
            .is_err()
        );
    }
}
