//! Who may do what, on top of the existing permission model.
//!
//! There is no new permission system: Omni uses three reserved pseudo
//! collections in the ordinary role permissions (`PUT /roles/{id}/permissions`):
//!
//! | Collection | create | read | update | delete |
//! | --- | --- | --- | --- | --- |
//! | `ochna_omni_channels` | connect a channel | list / get | edit, validate, re-key | remove |
//! | `ochna_omni_posts` | write a post (it only proposes) | list / get posts and deliveries | edit, cancel | unused |
//! | `ochna_omni_publish` | unused | unused | **the publish ability**: approve, reject, reschedule, retry, unpublish | unused |
//!
//! Administrators have everything. Field lists, row filters, validation and
//! presets of these permissions are NOT evaluated (there are no items to
//! filter); only "allowed or not" counts. Agents follow ADR-010 (owner role
//! intersected with the cap role), and in addition:
//!
//! * an agent never manages channels (they hold credentials);
//! * an agent has the publish ability only at autonomy `publish`; below that
//!   it can create posts (propose), nothing more.

use ochna_audit::Actor;
use ochna_auth::{Accountability, Action, AutonomyLevel, PolicyEngine};

use crate::model::Caller;

pub const CHANNELS: &str = "ochna_omni_channels";
pub const POSTS: &str = "ochna_omni_posts";
pub const PUBLISH: &str = "ochna_omni_publish";

/// What one caller may do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Access {
    pub channels_read: bool,
    pub channels_create: bool,
    pub channels_update: bool,
    pub channels_delete: bool,
    pub posts_read: bool,
    pub posts_create: bool,
    pub posts_update: bool,
    pub publish: bool,
}

impl Access {
    pub fn resolve(who: &Accountability, policy: &PolicyEngine) -> Access {
        if who.is_anonymous() {
            return Access::default();
        }
        let allow = |collection: &str, action: Action| policy.is_allowed(who, collection, action);
        let agent = who.is_agent();
        Access {
            channels_read: allow(CHANNELS, Action::Read),
            channels_create: !agent && allow(CHANNELS, Action::Create),
            channels_update: !agent && allow(CHANNELS, Action::Update),
            channels_delete: !agent && allow(CHANNELS, Action::Delete),
            posts_read: allow(POSTS, Action::Read),
            posts_create: allow(POSTS, Action::Create),
            posts_update: allow(POSTS, Action::Update),
            publish: allow(PUBLISH, Action::Update)
                && who
                    .autonomy
                    .map(|level| level.allows(AutonomyLevel::Publish))
                    .unwrap_or(true),
        }
    }

    pub fn caller(&self, who: &Accountability) -> Caller {
        Caller {
            actor: Actor::from_accountability(who),
            ip: who.ip.clone(),
            can_approve: self.publish,
        }
    }

    pub fn any(&self) -> bool {
        *self != Access::default()
    }
}

#[cfg(test)]
mod tests {
    use ochna_auth::{PermissionRecord, PolicyEngine};
    use uuid::Uuid;

    use super::*;

    fn perm(role: Uuid, collection: &str, action: Action) -> PermissionRecord {
        PermissionRecord {
            id: Uuid::new_v4(),
            role_id: Some(role),
            collection: collection.into(),
            action,
            fields: None,
            filter: None,
            validation: None,
            presets: None,
        }
    }

    #[test]
    fn roles_get_exactly_what_they_were_granted() {
        let role = Uuid::new_v4();
        let policy = PolicyEngine::from_records(vec![
            perm(role, POSTS, Action::Create),
            perm(role, POSTS, Action::Read),
        ]);
        let editor = Accountability::user(Uuid::new_v4(), Some(role), false, true);
        let a = Access::resolve(&editor, &policy);
        assert!(a.posts_create && a.posts_read);
        assert!(!a.publish && !a.channels_read && !a.posts_update);
        assert!(!a.caller(&editor).can_approve);
    }

    #[test]
    fn publish_ability_is_its_own_permission() {
        let role = Uuid::new_v4();
        let policy = PolicyEngine::from_records(vec![perm(role, PUBLISH, Action::Update)]);
        let who = Accountability::user(Uuid::new_v4(), Some(role), false, true);
        assert!(Access::resolve(&who, &policy).publish);
        // the posts permissions are not implied
        assert!(!Access::resolve(&who, &policy).posts_create);
    }

    #[test]
    fn admins_have_everything_and_anonymous_nothing() {
        let policy = PolicyEngine::new();
        let admin = Accountability::user(Uuid::new_v4(), Some(Uuid::new_v4()), true, true);
        let a = Access::resolve(&admin, &policy);
        assert!(a.channels_create && a.posts_create && a.publish);
        assert!(!Access::resolve(&Accountability::anonymous(), &policy).any());
    }
}
