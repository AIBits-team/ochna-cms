//! The policy evaluator.
//!
//! [`PolicySnapshot`] is an immutable in-memory index of every permission row;
//! [`PolicyEngine`] holds the current snapshot behind an `ArcSwap`, so
//! resolution on the request path is a lock-free hash lookup. Snapshots are
//! rebuilt from the database by [`PolicyEngine::reload`], and (optionally) on
//! `NOTIFY ochna_auth` so that all nodes converge within milliseconds of a
//! permission change.
//!
//! Resolution rules ([`PolicySnapshot::resolve`]):
//!
//! * admins (and only authenticated admins) get everything, unrestricted;
//! * a caller with a role gets exactly that role's permission row for
//!   (collection, action), or `None` (deny);
//! * a caller without a role (anonymous) gets the Public permissions, i.e. rows
//!   with `role_id IS NULL`;
//! * there is no implicit inheritance from Public to authenticated roles;
//! * the engine is fail-closed: before the first load it denies non-admins;
//! * an agent gets the **intersection** of its owner's role and its cap role
//!   (see [`PolicySnapshot::resolve`] and ADR-010).
//!
//! The `filter` is opaque JSON in the Ochna filter language. This crate never
//! interprets it; the query crate combines it with the caller's own filter.

use std::{collections::HashMap, fmt, str::FromStr, sync::Arc, time::Duration};

use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Row, postgres::PgListener};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::{
    accountability::Accountability,
    error::{AuthError, Result},
};

/// PostgreSQL NOTIFY channel used to announce permission changes.
pub const NOTIFY_CHANNEL: &str = "ochna_auth";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Create,
    Read,
    Update,
    Delete,
    /// Publish, unpublish and schedule items of a collection with a content
    /// workflow (ADR-013). A separate right from `update`: whoever may edit
    /// content need not be allowed to make it public. The permission's row
    /// `filter` limits which items may be published; `fields`, `validation`
    /// and `presets` do not apply.
    Publish,
}

impl Action {
    pub const ALL: [Action; 5] = [
        Action::Create,
        Action::Read,
        Action::Update,
        Action::Delete,
        Action::Publish,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Action::Create => "create",
            Action::Read => "read",
            Action::Update => "update",
            Action::Delete => "delete",
            Action::Publish => "publish",
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Action {
    type Err = AuthError;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "create" => Ok(Action::Create),
            "read" => Ok(Action::Read),
            "update" => Ok(Action::Update),
            "delete" => Ok(Action::Delete),
            "publish" => Ok(Action::Publish),
            other => Err(AuthError::invalid(format!("unknown action '{other}'"))),
        }
    }
}

/// One stored permission row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionRecord {
    pub id: Uuid,
    /// `None` = the Public pseudo role.
    pub role_id: Option<Uuid>,
    pub collection: String,
    pub action: Action,
    /// `None` = all fields.
    pub fields: Option<Vec<String>>,
    /// Row-level filter (Ochna filter language), opaque here.
    pub filter: Option<Value>,
    pub validation: Option<Value>,
    pub presets: Option<Value>,
}

/// What the caller may do for one (collection, action).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedPermission {
    /// `None` = all fields; `Some(vec![])` = no fields.
    pub fields: Option<Vec<String>>,
    /// `None` = all rows.
    pub filter: Option<Value>,
    pub validation: Option<Value>,
    /// Defaults applied on create/update; always a JSON object (possibly empty).
    pub presets: Value,
}

impl ResolvedPermission {
    /// Everything, unrestricted (what admins get).
    pub fn unrestricted() -> Self {
        ResolvedPermission {
            fields: None,
            filter: None,
            validation: None,
            presets: json!({}),
        }
    }

    pub fn allows_field(&self, field: &str) -> bool {
        match &self.fields {
            None => true,
            Some(list) => list.iter().any(|f| f == field),
        }
    }

    pub fn is_unrestricted(&self) -> bool {
        self.fields.is_none() && self.filter.is_none() && self.validation.is_none()
    }
}

impl From<&PermissionRecord> for ResolvedPermission {
    fn from(p: &PermissionRecord) -> Self {
        ResolvedPermission {
            fields: p.fields.clone(),
            filter: p.filter.clone(),
            validation: p.validation.clone(),
            presets: p.presets.clone().unwrap_or_else(|| json!({})),
        }
    }
}

type Key = (Option<Uuid>, String, Action);

/// Immutable index of all permissions. Pure: no I/O.
#[derive(Debug, Default)]
pub struct PolicySnapshot {
    map: HashMap<Key, PermissionRecord>,
    /// Monotonic counter of loads of the owning engine (0 = never loaded).
    pub version: u64,
}

impl PolicySnapshot {
    /// Build a snapshot. If the input holds duplicates for one
    /// (role, collection, action) - which the database forbids - the first one wins.
    pub fn new(records: impl IntoIterator<Item = PermissionRecord>) -> Self {
        let mut map = HashMap::new();
        for r in records {
            map.entry((r.role_id, r.collection.clone(), r.action))
                .or_insert(r);
        }
        PolicySnapshot { map, version: 0 }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// See the module documentation for the rules.
    ///
    /// For an agent ([`Accountability::agent_id`] set) the result is the
    /// intersection of two sides, the owner's role and the agent's cap role:
    ///
    /// * the action is allowed only if both sides allow it;
    /// * `fields` is the intersection (in the owner's order);
    /// * `filter` and `validation` are the `_and` of both sides;
    /// * `presets` are the owner's, then the cap's applied on top (the cap
    ///   wins on a conflicting key).
    ///
    /// A side with `admin_access` allows everything, except that an admin
    /// owner counts as unrestricted only when the agent has a cap role: an
    /// admin-owned agent without a cap gets just the stored rows of the
    /// owner's role (normally none). The agent is a full admin only when both
    /// the owner's role and the cap role have `admin_access`. A cap of `None`
    /// adds no restriction for a non-admin owner. An agent caller without its
    /// [`AgentCap`](crate::AgentCap) is denied.
    pub fn resolve(
        &self,
        who: &Accountability,
        collection: &str,
        action: Action,
    ) -> Option<ResolvedPermission> {
        if who.is_effective_admin() {
            return Some(ResolvedPermission::unrestricted());
        }
        if who.agent_id.is_some() {
            return self.resolve_agent(who, collection, action);
        }
        // `who.role_id == None` is the Public role, which is stored as NULL.
        self.stored(who.role_id, collection, action)
    }

    fn stored(
        &self,
        role_id: Option<Uuid>,
        collection: &str,
        action: Action,
    ) -> Option<ResolvedPermission> {
        self.map
            .get(&(role_id, collection.to_string(), action))
            .map(ResolvedPermission::from)
    }

    fn resolve_agent(
        &self,
        who: &Accountability,
        collection: &str,
        action: Action,
    ) -> Option<ResolvedPermission> {
        let cap = who.agent_cap.as_ref()?;
        let owner_side = if cap.owner_admin && cap.cap_role_id.is_some() {
            ResolvedPermission::unrestricted()
        } else {
            self.stored(who.role_id, collection, action)?
        };
        let cap_side = match cap.cap_role_id {
            None => ResolvedPermission::unrestricted(),
            Some(_) if cap.cap_admin => ResolvedPermission::unrestricted(),
            Some(role) => self.stored(Some(role), collection, action)?,
        };
        Some(intersect(owner_side, cap_side))
    }
}

/// Both permissions at once: see [`PolicySnapshot::resolve`].
pub fn intersect(a: ResolvedPermission, b: ResolvedPermission) -> ResolvedPermission {
    let fields = match (a.fields, b.fields) {
        (None, other) | (other, None) => other,
        (Some(x), Some(y)) => Some(x.into_iter().filter(|f| y.contains(f)).collect()),
    };
    let and = |x: Option<Value>, y: Option<Value>| match (x, y) {
        (None, other) | (other, None) => other,
        (Some(x), Some(y)) => Some(json!({ "_and": [x, y] })),
    };
    let mut presets = match a.presets {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    if let Value::Object(m) = b.presets {
        presets.extend(m);
    }
    ResolvedPermission {
        fields,
        filter: and(a.filter, b.filter),
        validation: and(a.validation, b.validation),
        presets: Value::Object(presets),
    }
}

struct Inner {
    snapshot: ArcSwap<PolicySnapshot>,
    /// Serialises reloads so an older query result can never overwrite a
    /// newer one.
    reload_lock: Mutex<()>,
}

/// Shared handle to the current policy. Cheap to clone.
#[derive(Clone)]
pub struct PolicyEngine {
    inner: Arc<Inner>,
}

impl fmt::Debug for PolicyEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = self.snapshot();
        f.debug_struct("PolicyEngine")
            .field("permissions", &s.len())
            .field("version", &s.version)
            .finish()
    }
}

impl Default for PolicyEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl PolicyEngine {
    /// An empty engine (denies everything except for admins) until [`reload`](Self::reload).
    pub fn new() -> Self {
        Self::from_records(Vec::new())
    }

    /// An engine preloaded with the given permissions (tests, embedding).
    pub fn from_records(records: Vec<PermissionRecord>) -> Self {
        PolicyEngine {
            inner: Arc::new(Inner {
                snapshot: ArcSwap::from_pointee(PolicySnapshot::new(records)),
                reload_lock: Mutex::new(()),
            }),
        }
    }

    /// The current snapshot. Keep it for the duration of a request so that
    /// every check in that request sees the same permissions.
    pub fn snapshot(&self) -> Arc<PolicySnapshot> {
        self.inner.snapshot.load_full()
    }

    pub fn resolve(
        &self,
        who: &Accountability,
        collection: &str,
        action: Action,
    ) -> Option<ResolvedPermission> {
        self.inner.snapshot.load().resolve(who, collection, action)
    }

    /// Whether the action is allowed at all (ignoring field/filter limits).
    pub fn is_allowed(&self, who: &Accountability, collection: &str, action: Action) -> bool {
        self.resolve(who, collection, action).is_some()
    }

    /// Replace the snapshot with the database's current permissions.
    pub async fn reload(&self, pool: &PgPool) -> Result<()> {
        let _guard = self.inner.reload_lock.lock().await;
        let rows = sqlx::query(
            "SELECT id, role_id, collection, action, fields, filter, validation, presets \
             FROM ochna_permissions",
        )
        .fetch_all(pool)
        .await?;
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let action: String = row.try_get("action")?;
            let Ok(action) = action.parse::<Action>() else {
                tracing::warn!(action = %action, "ignoring permission row with unknown action");
                continue;
            };
            records.push(PermissionRecord {
                id: row.try_get("id")?,
                role_id: row.try_get("role_id")?,
                collection: row.try_get("collection")?,
                action,
                fields: row.try_get("fields")?,
                filter: row.try_get("filter")?,
                validation: row.try_get("validation")?,
                presets: row.try_get("presets")?,
            });
        }
        let mut snap = PolicySnapshot::new(records);
        snap.version = self.inner.snapshot.load().version + 1;
        self.inner.snapshot.store(Arc::new(snap));
        Ok(())
    }

    /// Start listening for `NOTIFY ochna_auth` and reload on every
    /// notification (bursts are coalesced). `LISTEN` is established before this
    /// returns, followed by an initial reload, so no change can fall into the
    /// gap. A full reload also runs every `fallback_poll` as a safety net
    /// (notifications are lost while a connection is down).
    ///
    /// Dropping the returned handle stops the listener.
    pub async fn start_listener(
        &self,
        pool: &PgPool,
        fallback_poll: Duration,
    ) -> Result<ListenerHandle> {
        let mut listener = PgListener::connect_with(pool).await?;
        listener.listen(NOTIFY_CHANNEL).await?;
        self.reload(pool).await?;
        let notify = Arc::new(tokio::sync::Notify::new());

        // Task 1 only ever waits on the connection (never cancelled mid-read)
        // and turns notifications into a wake-up; `Notify` coalesces bursts.
        let wake = Arc::clone(&notify);
        let receiver = tokio::spawn(async move {
            loop {
                // `Some`: a notification. `None`: the connection was lost and
                // re-established under us, so notifications may have been missed:
                // reload in both cases.
                match listener.try_recv().await {
                    Ok(_) => wake.notify_one(),
                    Err(e) => {
                        tracing::warn!(error = %e, "policy listener error; retrying");
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
            }
        });

        // Task 2 reloads on wake-ups and, as a safety net, every `fallback_poll`.
        let (engine, pool) = (self.clone(), pool.clone());
        let reloader = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = notify.notified() => {
                        // let the rest of a burst arrive, then reload once
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    _ = tokio::time::sleep(fallback_poll) => {}
                }
                if let Err(e) = engine.reload(&pool).await {
                    tracing::warn!(error = %e, "policy reload failed");
                }
            }
        });
        Ok(ListenerHandle {
            tasks: [receiver, reloader],
        })
    }
}

/// Keeps the background listener alive; aborts it on drop.
#[derive(Debug)]
pub struct ListenerHandle {
    tasks: [tokio::task::JoinHandle<()>; 2],
}

impl ListenerHandle {
    pub fn stop(&self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl Drop for ListenerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(
        role: Option<Uuid>,
        collection: &str,
        action: Action,
        fields: Option<Vec<&str>>,
        filter: Option<Value>,
    ) -> PermissionRecord {
        PermissionRecord {
            id: Uuid::new_v4(),
            role_id: role,
            collection: collection.into(),
            action,
            fields: fields.map(|f| f.into_iter().map(String::from).collect()),
            filter,
            validation: None,
            presets: None,
        }
    }

    fn user(role: Option<Uuid>, admin: bool) -> Accountability {
        Accountability::user(Uuid::new_v4(), role, admin, true)
    }

    #[test]
    fn role_gets_only_its_own_permissions() {
        let (editor, viewer) = (Uuid::new_v4(), Uuid::new_v4());
        let snap = PolicySnapshot::new(vec![
            rec(Some(editor), "articles", Action::Read, None, None),
            rec(
                Some(editor),
                "articles",
                Action::Update,
                Some(vec!["title"]),
                None,
            ),
            rec(
                Some(viewer),
                "articles",
                Action::Read,
                Some(vec!["title", "body"]),
                None,
            ),
        ]);
        let ed = user(Some(editor), false);
        let vw = user(Some(viewer), false);
        assert!(snap.resolve(&ed, "articles", Action::Read).is_some());
        assert!(snap.resolve(&ed, "articles", Action::Update).is_some());
        assert!(snap.resolve(&ed, "articles", Action::Delete).is_none());
        assert!(snap.resolve(&ed, "articles", Action::Create).is_none());
        assert!(snap.resolve(&ed, "other", Action::Read).is_none());
        assert!(snap.resolve(&vw, "articles", Action::Update).is_none());
        let r = snap.resolve(&vw, "articles", Action::Read).unwrap();
        assert_eq!(r.fields, Some(vec!["title".into(), "body".into()]));
        assert!(r.allows_field("body") && !r.allows_field("secret"));
    }

    #[test]
    fn fields_none_means_all_and_empty_means_none() {
        let role = Uuid::new_v4();
        let snap = PolicySnapshot::new(vec![
            rec(Some(role), "a", Action::Read, None, None),
            rec(Some(role), "b", Action::Read, Some(vec![]), None),
        ]);
        let u = user(Some(role), false);
        let a = snap.resolve(&u, "a", Action::Read).unwrap();
        assert!(a.allows_field("anything"));
        let b = snap.resolve(&u, "b", Action::Read).unwrap();
        assert!(!b.allows_field("anything"));
    }

    #[test]
    fn filter_validation_and_presets_pass_through_untouched() {
        let role = Uuid::new_v4();
        let filter = json!({"owner": {"_eq": "$CURRENT_USER"}, "_weird": [1, {"x": null}]});
        let mut r = rec(
            Some(role),
            "posts",
            Action::Update,
            None,
            Some(filter.clone()),
        );
        r.validation = Some(json!({"title": {"_nempty": true}}));
        r.presets = Some(json!({"status": "draft"}));
        let snap = PolicySnapshot::new(vec![r]);
        let got = snap
            .resolve(&user(Some(role), false), "posts", Action::Update)
            .unwrap();
        assert_eq!(got.filter, Some(filter));
        assert_eq!(got.validation, Some(json!({"title": {"_nempty": true}})));
        assert_eq!(got.presets, json!({"status": "draft"}));
    }

    #[test]
    fn presets_default_to_empty_object() {
        let role = Uuid::new_v4();
        let snap = PolicySnapshot::new(vec![rec(Some(role), "a", Action::Read, None, None)]);
        let r = snap
            .resolve(&user(Some(role), false), "a", Action::Read)
            .unwrap();
        assert_eq!(r.presets, json!({}));
    }

    #[test]
    fn admin_bypasses_everything_even_with_no_rows() {
        let snap = PolicySnapshot::default();
        let admin = user(Some(Uuid::new_v4()), true);
        for a in Action::ALL {
            let r = snap.resolve(&admin, "anything_at_all", a).unwrap();
            assert_eq!(r, ResolvedPermission::unrestricted());
            assert!(r.is_unrestricted());
        }
        // admin without a role too
        assert!(
            snap.resolve(&user(None, true), "x", Action::Delete)
                .is_some()
        );
    }

    #[test]
    fn admin_ignores_restrictive_rows() {
        let role = Uuid::new_v4();
        let snap = PolicySnapshot::new(vec![rec(
            Some(role),
            "a",
            Action::Read,
            Some(vec!["id"]),
            Some(json!({"x": {"_eq": 1}})),
        )]);
        let admin = user(Some(role), true);
        assert!(
            snap.resolve(&admin, "a", Action::Read)
                .unwrap()
                .is_unrestricted()
        );
    }

    #[test]
    fn anonymous_flag_forgery_is_not_admin() {
        let snap = PolicySnapshot::default();
        let mut forged = Accountability::anonymous();
        forged.admin = true;
        assert!(snap.resolve(&forged, "a", Action::Read).is_none());
    }

    #[test]
    fn anonymous_gets_public_permissions_only() {
        let role = Uuid::new_v4();
        let snap = PolicySnapshot::new(vec![
            rec(None, "pages", Action::Read, Some(vec!["title"]), None),
            rec(Some(role), "drafts", Action::Read, None, None),
        ]);
        let anon = Accountability::anonymous();
        assert_eq!(
            snap.resolve(&anon, "pages", Action::Read).unwrap().fields,
            Some(vec!["title".into()])
        );
        assert!(snap.resolve(&anon, "drafts", Action::Read).is_none());
        assert!(snap.resolve(&anon, "pages", Action::Create).is_none());
    }

    #[test]
    fn roles_do_not_inherit_public() {
        let role = Uuid::new_v4();
        let snap = PolicySnapshot::new(vec![rec(None, "pages", Action::Read, None, None)]);
        assert!(
            snap.resolve(&user(Some(role), false), "pages", Action::Read)
                .is_none()
        );
    }

    #[test]
    fn user_without_role_is_treated_as_public() {
        let snap = PolicySnapshot::new(vec![rec(None, "pages", Action::Read, None, None)]);
        assert!(
            snap.resolve(&user(None, false), "pages", Action::Read)
                .is_some()
        );
    }

    #[test]
    fn empty_engine_denies_non_admins() {
        let e = PolicyEngine::new();
        assert!(!e.is_allowed(&Accountability::anonymous(), "a", Action::Read));
        assert!(e.is_allowed(&user(None, true), "a", Action::Read));
    }

    #[test]
    fn engine_snapshot_is_stable_across_swaps() {
        let role = Uuid::new_v4();
        let e = PolicyEngine::from_records(vec![rec(Some(role), "a", Action::Read, None, None)]);
        let before = e.snapshot();
        e.inner.snapshot.store(Arc::new(PolicySnapshot::default()));
        // A request that captured `before` still sees the old permissions...
        assert!(
            before
                .resolve(&user(Some(role), false), "a", Action::Read)
                .is_some()
        );
        // ...while new requests see the new state.
        assert!(!e.is_allowed(&user(Some(role), false), "a", Action::Read));
    }

    fn agent(
        owner_role: Option<Uuid>,
        owner_admin: bool,
        cap: Option<Uuid>,
        cap_admin: bool,
    ) -> Accountability {
        let owner = Uuid::new_v4();
        Accountability {
            agent_id: Some(Uuid::new_v4()),
            on_behalf_of: Some(owner),
            autonomy: Some(crate::AutonomyLevel::Draft),
            agent_cap: Some(crate::AgentCap {
                owner_admin,
                cap_role_id: cap,
                cap_admin,
            }),
            ..Accountability::user(owner, owner_role, owner_admin && cap_admin, true)
        }
    }

    #[test]
    fn agent_action_matrix_needs_both_roles() {
        let (owner, cap) = (Uuid::new_v4(), Uuid::new_v4());
        let snap = PolicySnapshot::new(vec![
            // both allow read
            rec(Some(owner), "a", Action::Read, None, None),
            rec(Some(cap), "a", Action::Read, None, None),
            // owner allows update, cap does not
            rec(Some(owner), "a", Action::Update, None, None),
            // cap allows delete, owner does not
            rec(Some(cap), "a", Action::Delete, None, None),
        ]);
        let ag = agent(Some(owner), false, Some(cap), false);
        assert!(snap.resolve(&ag, "a", Action::Read).is_some());
        assert!(snap.resolve(&ag, "a", Action::Update).is_none());
        assert!(snap.resolve(&ag, "a", Action::Delete).is_none());
        assert!(snap.resolve(&ag, "a", Action::Create).is_none());
        // no cap: exactly the owner's role
        let nocap = agent(Some(owner), false, None, false);
        assert!(snap.resolve(&nocap, "a", Action::Update).is_some());
        assert!(snap.resolve(&nocap, "a", Action::Delete).is_none());
        // an agent without its cap information is denied everything
        let mut broken = ag.clone();
        broken.agent_cap = None;
        assert!(snap.resolve(&broken, "a", Action::Read).is_none());
    }

    #[test]
    fn agent_fields_filters_validation_presets_combine() {
        let (owner, cap) = (Uuid::new_v4(), Uuid::new_v4());
        let mut o = rec(
            Some(owner),
            "p",
            Action::Update,
            Some(vec!["title", "body", "status"]),
            Some(json!({"author": {"_eq": "$CURRENT_USER"}})),
        );
        o.validation = Some(json!({"title": {"_nempty": true}}));
        o.presets = Some(json!({"status": "draft", "lang": "en"}));
        let mut c = rec(
            Some(cap),
            "p",
            Action::Update,
            Some(vec!["body", "title", "secret"]),
            Some(json!({"status": {"_neq": "published"}})),
        );
        c.validation = Some(json!({"body": {"_nnull": true}}));
        c.presets = Some(json!({"status": "review"}));
        let snap = PolicySnapshot::new(vec![o, c]);
        let r = snap
            .resolve(
                &agent(Some(owner), false, Some(cap), false),
                "p",
                Action::Update,
            )
            .unwrap();
        assert_eq!(r.fields, Some(vec!["title".into(), "body".into()]));
        assert_eq!(
            r.filter,
            Some(json!({"_and": [
                {"author": {"_eq": "$CURRENT_USER"}},
                {"status": {"_neq": "published"}}
            ]}))
        );
        assert_eq!(
            r.validation,
            Some(json!({"_and": [{"title": {"_nempty": true}}, {"body": {"_nnull": true}}]}))
        );
        assert_eq!(r.presets, json!({"status": "review", "lang": "en"}));
    }

    #[test]
    fn intersect_edge_cases() {
        let all = ResolvedPermission::unrestricted();
        let none_fields = ResolvedPermission {
            fields: Some(vec![]),
            ..ResolvedPermission::unrestricted()
        };
        assert_eq!(intersect(all.clone(), all.clone()), all);
        assert_eq!(
            intersect(all.clone(), none_fields.clone()).fields,
            Some(vec![])
        );
        assert_eq!(intersect(none_fields, all).fields, Some(vec![]));
    }

    #[test]
    fn agents_are_admin_only_with_admin_owner_and_admin_cap() {
        let (owner, cap) = (Uuid::new_v4(), Uuid::new_v4());
        let snap = PolicySnapshot::new(vec![
            rec(Some(cap), "a", Action::Read, Some(vec!["title"]), None),
            rec(
                Some(owner),
                "a",
                Action::Read,
                Some(vec!["title", "body"]),
                None,
            ),
        ]);
        // admin owner + admin cap: unrestricted
        let both = agent(Some(owner), true, Some(cap), true);
        assert!(both.is_effective_admin());
        assert!(
            snap.resolve(&both, "zzz", Action::Delete)
                .unwrap()
                .is_unrestricted()
        );
        // admin owner + non-admin cap: the cap's permissions, not admin
        let capped = agent(Some(owner), true, Some(cap), false);
        assert!(!capped.is_effective_admin());
        assert_eq!(
            snap.resolve(&capped, "a", Action::Read).unwrap().fields,
            Some(vec!["title".into()])
        );
        assert!(snap.resolve(&capped, "zzz", Action::Read).is_none());
        // admin owner, no cap: only the owner role's stored rows (safe default)
        let mut forged = agent(Some(owner), true, None, false);
        forged.admin = true; // a forged flag does not help
        assert!(!forged.is_effective_admin());
        assert!(snap.resolve(&forged, "zzz", Action::Read).is_none());
        assert_eq!(
            snap.resolve(&forged, "a", Action::Read).unwrap().fields,
            Some(vec!["title".into(), "body".into()])
        );
        // non-admin owner + admin cap: the owner's permissions, not admin
        let owner_only = agent(Some(owner), false, Some(cap), true);
        assert!(!owner_only.is_effective_admin());
        assert_eq!(
            snap.resolve(&owner_only, "a", Action::Read).unwrap().fields,
            Some(vec!["title".into(), "body".into()])
        );
        assert!(snap.resolve(&owner_only, "zzz", Action::Read).is_none());
    }

    #[test]
    fn action_parsing() {
        for a in Action::ALL {
            assert_eq!(a.as_str().parse::<Action>().unwrap(), a);
        }
        assert!("Read".parse::<Action>().is_err());
        assert!("share".parse::<Action>().is_err());
        assert_eq!(serde_json::to_string(&Action::Read).unwrap(), "\"read\"");
    }
}
