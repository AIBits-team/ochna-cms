//! The change set service: propose, plan, decide, approve / reject, apply in
//! one transaction, undo.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use ochna_auth::{Accountability, ApprovalLevel, AuthService, AutonomyLevel, UserStatus};
use ochna_schema::{OpClass, SchemaService, service::DDL_LOCK_KEY, store};
use sqlx::{PgConnection, PgPool, Row, postgres::PgRow};
use tracing::{info, warn};
use uuid::Uuid;

use crate::{
    error::{ChangeSetError, Result},
    exec::{Executor, Mode, is_human_admin, static_class},
    gate::{Event, ItemGate},
    model::{Author, AuthorKind, ChangeSet, Proposal, Proposed, Status, StoredOp},
    op::{ChangeOp, OpKind},
    plan::{Decision, PlanReport, decide},
};

/// Most operations in one proposal.
pub const MAX_OPS: usize = 200;
/// Most operations in a generated undo set (inverses of drops carry rows).
pub const MAX_UNDO_OPS: usize = 5000;
pub const MAX_TITLE_CHARS: usize = 200;
pub const MAX_REASON_CHARS: usize = 4000;

/// Filter for [`ChangeSetService::list`].
#[derive(Debug, Clone, Default)]
pub struct ListFilter {
    pub status: Option<Status>,
    /// Only sets of this author (a user, token owner or agent id).
    pub author_id: Option<Uuid>,
    /// Only sets this user authored or one of their agents authored on their
    /// behalf.
    pub mine: Option<Uuid>,
    /// Only sets of this risk class.
    pub risk: Option<OpClass>,
    /// Only sets this user authored, or one of their agents authored on
    /// their behalf (the person who asked).
    pub person: Option<Uuid>,
    /// Only sets this agent authored.
    pub agent: Option<Uuid>,
    /// 1..=200, default 50.
    pub limit: Option<u32>,
    pub offset: u64,
}

#[derive(Clone)]
pub struct ChangeSetService {
    pool: PgPool,
    schema: SchemaService,
    auth: AuthService,
    gate: Arc<dyn ItemGate>,
}

const SET_COLUMNS: &str = "id, title, reason, status, risk, author_kind, author_id, on_behalf_of, \
     autonomy, base_schema_version, plan, decision, created_at, decided_by, decided_at, \
     applied_at, undo_of, error";

impl ChangeSetService {
    /// `gate` is the enforcement point item writes go through (in the server:
    /// its `Enforcer`).
    pub fn new(schema: SchemaService, auth: AuthService, gate: Arc<dyn ItemGate>) -> Self {
        ChangeSetService {
            pool: schema.pool().clone(),
            schema,
            auth,
            gate,
        }
    }

    /// Run this crate's migrations.
    pub async fn migrate(&self) -> Result<Vec<&'static str>> {
        crate::migrate::migrate(&self.pool).await
    }

    // ------------------------------------------------------------ propose

    /// Store a proposal, plan it (dry run with the author's permissions) and
    /// decide it. A refused set is stored as `rejected`. A set that may
    /// auto-apply is applied right away, but only for a non-human author:
    /// a person's sets wait for an explicit approve.
    pub async fn propose(&self, proposal: Proposal, author: Author) -> Result<Proposed> {
        validate_proposal(&proposal, MAX_OPS)?;
        let (set, plan, decision) = self
            .create(
                proposal.title,
                proposal.reason,
                proposal.ops,
                author.clone(),
                None,
            )
            .await?;
        if decision == Decision::AutoApply && !author.kind.is_human() {
            let applied = self.apply_inner(set.id, None).await?;
            return Ok(Proposed {
                change_set: applied,
                plan,
                decision,
                applied: true,
            });
        }
        Ok(Proposed {
            change_set: set,
            plan,
            decision,
            applied: false,
        })
    }

    async fn create(
        &self,
        title: String,
        reason: String,
        ops: Vec<ChangeOp>,
        author: Author,
        undo_of: Option<Uuid>,
    ) -> Result<(ChangeSet, PlanReport, Decision)> {
        let who = self.accountability(&author).await?;
        let (plan, _) = self.trial(&who, &ops, undo_of.is_some()).await?;
        let decision = decide(&plan, author.autonomy);
        let id = Uuid::new_v4();
        let (status, error) = match &decision {
            Decision::Refused { reasons } => (
                Status::Rejected,
                Some(format!("refused: {}", reasons.join("; "))),
            ),
            _ => (Status::Proposed, None),
        };

        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO ochna_change_sets (id, title, reason, status, risk, author_kind, \
             author_id, on_behalf_of, autonomy, base_schema_version, plan, decision, undo_of, \
             error, decided_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, \
             CASE WHEN $4 = 'rejected' THEN now() END)",
        )
        .bind(id)
        .bind(&title)
        .bind(&reason)
        .bind(status.as_str())
        .bind(plan.risk.as_str())
        .bind(author.kind.as_str())
        .bind(author.id)
        .bind(author.on_behalf_of)
        .bind(author.autonomy.map(AutonomyLevel::as_str))
        .bind(plan.base_schema_version)
        .bind(serde_json::to_value(&plan)?)
        .bind(serde_json::to_value(&decision)?)
        .bind(undo_of)
        .bind(&error)
        .execute(&mut *tx)
        .await?;
        for (seq, op) in ops.iter().enumerate() {
            sqlx::query(
                "INSERT INTO ochna_change_ops (change_set_id, seq, kind, payload, class) \
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(id)
            .bind(seq_i32(seq)?)
            .bind(op.kind().as_str())
            .bind(serde_json::to_value(op)?)
            .bind(plan.ops[seq].class.as_str())
            .execute(&mut *tx)
            .await?;
        }
        let summary = serde_json::json!({
            "title": title,
            "status": status.as_str(),
            "risk": plan.risk.as_str(),
            "decision": decision_outcome(&decision),
            "ops": ops.len(),
            "undo_of": undo_of,
        });
        self.event(&mut tx, &who, id, Event::Propose, summary)
            .await?;
        tx.commit().await?;
        info!(change_set = %id, status = %status, risk = plan.risk.as_str(), ops = ops.len(), "change set proposed");
        let set = self.get(id).await?;
        Ok((set, plan, decision))
    }

    // --------------------------------------------------------------- plan

    /// Re-plan a proposed set against the current schema and permissions,
    /// store and return the new plan (and decision).
    pub async fn plan(&self, id: Uuid) -> Result<(PlanReport, Decision)> {
        let set = self.get(id).await?;
        if set.status != Status::Proposed {
            return Err(ChangeSetError::InvalidState(format!(
                "change set is {}; only a proposed set can be planned",
                set.status
            )));
        }
        let who = self.accountability(&set.author).await?;
        let ops: Vec<ChangeOp> = set.ops.iter().map(|o| o.payload.clone()).collect();
        let (plan, _) = self.trial(&who, &ops, set.undo_of.is_some()).await?;
        let decision = decide(&plan, set.author.autonomy);
        self.store_plan(id, &plan, &decision, None).await?;
        Ok((plan, decision))
    }

    /// Dry run: execute everything in a transaction that is always rolled
    /// back. Classes, permission verdicts, affected rows and failures are
    /// exact because the real code paths run, against real data.
    async fn trial(
        &self,
        who: &Accountability,
        ops: &[ChangeOp],
        is_undo: bool,
    ) -> Result<(PlanReport, Vec<Option<Vec<ChangeOp>>>)> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout = '2s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout = '30s'")
            .execute(&mut *tx)
            .await?;
        // Hold the DDL lock so the base version cannot move during the run.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(DDL_LOCK_KEY)
            .execute(&mut *tx)
            .await?;
        let base = store::current_version_conn(&mut tx).await?;
        let outcomes = self
            .executor(who, None, None, is_undo)
            .run(&mut tx, ops, Mode::Trial)
            .await;
        // Never keep anything from a dry run.
        tx.rollback().await?;
        let outcomes = outcomes?;
        let inverses = outcomes.iter().map(|o| o.inverse.clone()).collect();
        let plan = PlanReport::from_ops(base, outcomes.into_iter().map(|o| o.plan).collect());
        Ok((plan, inverses))
    }

    fn executor<'a>(
        &'a self,
        who: &'a Accountability,
        approver: Option<&'a Accountability>,
        change_set: Option<Uuid>,
        is_undo: bool,
    ) -> Executor<'a> {
        Executor {
            schema: &self.schema,
            gate: self.gate.as_ref(),
            who,
            approver,
            change_set,
            is_undo,
        }
    }

    /// Record a lifecycle step through the gate (the activity log).
    async fn event(
        &self,
        conn: &mut PgConnection,
        who: &Accountability,
        id: Uuid,
        event: Event,
        summary: serde_json::Value,
    ) -> Result<()> {
        self.gate
            .event(conn, who, id, event, summary)
            .await
            .map_err(|e| ChangeSetError::Internal(format!("activity log: {e}")))
    }

    async fn store_plan(
        &self,
        id: Uuid,
        plan: &PlanReport,
        decision: &Decision,
        error: Option<&str>,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE ochna_change_sets SET plan = $2, decision = $3, risk = $4, \
             base_schema_version = $5, error = $6 WHERE id = $1",
        )
        .bind(id)
        .bind(serde_json::to_value(plan)?)
        .bind(serde_json::to_value(decision)?)
        .bind(plan.risk.as_str())
        .bind(plan.base_schema_version)
        .bind(error)
        .execute(&mut *tx)
        .await?;
        for o in &plan.ops {
            sqlx::query(
                "UPDATE ochna_change_ops SET class = $3 WHERE change_set_id = $1 AND seq = $2",
            )
            .bind(id)
            .bind(seq_i32(o.seq)?)
            .bind(o.class.as_str())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    // ----------------------------------------------------------- decide

    /// A person approves: the set is applied now, with the AUTHOR's
    /// permissions (not the approver's), except operations the author may
    /// only propose (schema operations of a non-administrator agent), which
    /// run with the approval's authority.
    ///
    /// Who may approve (ADR-015): a human administrator, or a person whose
    /// role has the `approve_change_sets` ability covering the set's risk
    /// class. Never an agent; never permission changes without an
    /// administrator; and a designated approver never approves a set they
    /// proposed themselves or that their own agent proposed (separation of
    /// duties; administrators are exempt, they could make the change
    /// directly).
    pub async fn approve(&self, id: Uuid, approver: &Accountability) -> Result<ChangeSet> {
        let level = self.approval_level(approver).await?;
        if approver.is_agent() {
            return Err(ChangeSetError::Forbidden(
                "agents cannot approve change sets: a person approves".into(),
            ));
        }
        if level == ApprovalLevel::None {
            return Err(ChangeSetError::Forbidden(
                "only an administrator or a designated approver can approve change sets".into(),
            ));
        }
        let set = self.get(id).await?;
        if set.status == Status::Proposed {
            check_approval(&set, approver, level)?;
        }
        self.apply_inner(id, Some((approver, level))).await
    }

    /// What `who` may approve right now (their role re-read): see
    /// [`ApprovalLevel`].
    pub async fn approval_level(&self, who: &Accountability) -> Result<ApprovalLevel> {
        Ok(self.auth.approval_level(who).await?)
    }

    /// Whether `who` may see `set` (and its plan, operations and activity):
    /// administrators, the author (for an agent's set also the owner) and
    /// designated approvers, who review other people's proposals.
    pub async fn can_view(&self, set: &ChangeSet, who: &Accountability) -> Result<bool> {
        if who.is_effective_admin() || is_author(set, who) {
            return Ok(true);
        }
        Ok(self.approval_level(who).await? != ApprovalLevel::None)
    }

    /// The change sets `who` may see (see [`Self::can_view`]), newest first:
    /// everything for administrators and designated approvers, otherwise
    /// their own (and, for a person, their agents').
    pub async fn list_visible(
        &self,
        who: &Accountability,
        filter: ListFilter,
    ) -> Result<Vec<ChangeSet>> {
        let sees_all =
            who.is_effective_admin() || self.approval_level(who).await? != ApprovalLevel::None;
        self.list(ListFilter {
            author_id: if sees_all { None } else { who.agent_id },
            mine: (!sees_all && !who.is_agent()).then_some(who.user_id),
            ..filter
        })
        .await
    }

    /// Reject a proposed set: an administrator, or the author withdrawing it.
    pub async fn reject(
        &self,
        id: Uuid,
        by: &Accountability,
        note: Option<String>,
    ) -> Result<ChangeSet> {
        let set = self.get(id).await?;
        if !by.is_effective_admin()
            && !is_author(&set, by)
            && self.approval_level(by).await? == ApprovalLevel::None
        {
            return Err(ChangeSetError::Forbidden(
                "only an administrator, a designated approver or the author can reject a change set"
                    .into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let n = sqlx::query(
            "UPDATE ochna_change_sets SET status = 'rejected', decided_by = $2, \
             decided_at = now(), error = $3 WHERE id = $1 AND status = 'proposed'",
        )
        .bind(id)
        .bind(by.user_id)
        .bind(note.as_ref().map(|n| truncate(n, MAX_REASON_CHARS)))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n == 0 {
            return Err(ChangeSetError::InvalidState(format!(
                "change set is {}; only a proposed set can be rejected",
                set.status
            )));
        }
        let summary = serde_json::json!({
            "note": note.map(|n| truncate(&n, MAX_REASON_CHARS)),
        });
        self.event(&mut tx, by, id, Event::Reject, summary).await?;
        tx.commit().await?;
        info!(change_set = %id, by = %by.user_id, "change set rejected");
        self.get(id).await
    }

    // ------------------------------------------------------------ apply

    /// Apply a proposed set without a person. Allowed only when the policy
    /// says so: the author is not a person and [`decide`] gives `AutoApply`
    /// for the stored plan and the author's level.
    pub async fn apply(&self, id: Uuid) -> Result<ChangeSet> {
        self.apply_inner(id, None).await
    }

    /// One transaction: lock the set, take the DDL lock, compare the schema
    /// version with the plan's (re-plan if it moved; a different plan is a
    /// conflict and the set goes back to `proposed`), run every operation
    /// with the author's permissions, store the inverses, mark the set
    /// applied (and the set it undoes as undone), commit.
    async fn apply_inner(
        &self,
        id: Uuid,
        approval: Option<(&Accountability, ApprovalLevel)>,
    ) -> Result<ChangeSet> {
        let approver = approval.map(|(a, _)| a);
        let decided_by = approver.map(|a| a.user_id);
        let mut tx = self.pool.begin().await?;
        let set = load_set(&mut tx, id, true)
            .await?
            .ok_or_else(|| not_found(id))?;
        if set.status != Status::Proposed {
            return Err(ChangeSetError::InvalidState(format!(
                "change set is {}; only a proposed set can be applied",
                set.status
            )));
        }
        let stored_plan = set
            .plan
            .clone()
            .ok_or_else(|| ChangeSetError::Internal("change set without a plan".into()))?;
        if decided_by.is_none() {
            let auto = !set.author.kind.is_human()
                && decide(&stored_plan, set.author.autonomy) == Decision::AutoApply;
            if !auto {
                return Err(ChangeSetError::Forbidden(
                    "this change set needs a person's approval".into(),
                ));
            }
        }

        sqlx::query("SET LOCAL lock_timeout = '2s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(DDL_LOCK_KEY)
            .execute(&mut *tx)
            .await?;

        let who = match self.accountability(&set.author).await {
            Ok(w) => w,
            Err(e) => {
                drop(tx);
                return Err(self.fail(id, decided_by, e).await);
            }
        };
        let ops: Vec<ChangeOp> = set.ops.iter().map(|o| o.payload.clone()).collect();
        let current = store::current_version_conn(&mut tx).await?;

        if current != stored_plan.base_schema_version {
            sqlx::query("SAVEPOINT ochna_change_replan")
                .execute(&mut *tx)
                .await?;
            let outcomes = self
                .executor(&who, approver, None, set.undo_of.is_some())
                .run(&mut tx, &ops, Mode::Trial)
                .await?;
            sqlx::query("ROLLBACK TO SAVEPOINT ochna_change_replan")
                .execute(&mut *tx)
                .await?;
            let replan =
                PlanReport::from_ops(current, outcomes.into_iter().map(|o| o.plan).collect());
            if replan.signature() != stored_plan.signature() {
                tx.rollback().await?;
                let decision = decide(&replan, set.author.autonomy);
                let message = format!(
                    "the schema changed since this change set was planned (version {} -> {current}) \
                     and the plan is different now; review the new plan and approve again",
                    stored_plan.base_schema_version
                );
                self.store_plan(id, &replan, &decision, Some(&message))
                    .await?;
                warn!(change_set = %id, "change set apply conflict: plan changed");
                return Err(ChangeSetError::Conflict {
                    message,
                    plan: Box::new(replan),
                });
            }
        }

        let outcomes = match self
            .executor(&who, approver, Some(id), set.undo_of.is_some())
            .run(&mut tx, &ops, Mode::Apply)
            .await
        {
            Ok(o) => o,
            Err(e) => {
                drop(tx); // rolls everything back
                return Err(self.fail(id, decided_by, e).await);
            }
        };

        let risk = outcomes
            .iter()
            .map(|o| o.plan.class)
            .max()
            .unwrap_or(OpClass::Instant);
        // The authority was checked against the stored plan; what really ran
        // must not be riskier than the approver's ability covers.
        if let Some((a, level)) = approval
            && !is_human_admin(a)
            && !level.covers(level_of(risk))
        {
            drop(tx); // rolls everything back; the set stays proposed
            return Err(ChangeSetError::ApprovalDenied {
                code: "approval_level_too_low",
                message: format!(
                    "this change set turned out to be '{}' when applied, above what your role \
                     may approve ('{level}'); nothing was applied",
                    risk.as_str()
                ),
            });
        }

        let finish = async {
            for o in &outcomes {
                sqlx::query(
                    "UPDATE ochna_change_ops SET inverse = $3, class = $4 \
                     WHERE change_set_id = $1 AND seq = $2",
                )
                .bind(id)
                .bind(seq_i32(o.plan.seq)?)
                .bind(o.inverse.as_ref().map(serde_json::to_value).transpose()?)
                .bind(o.plan.class.as_str())
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query(
                "UPDATE ochna_change_sets SET status = 'applied', applied_at = now(), \
                 decided_by = $2, decided_at = now(), base_schema_version = $3, risk = $4, \
                 error = NULL WHERE id = $1",
            )
            .bind(id)
            .bind(decided_by)
            .bind(current)
            .bind(risk.as_str())
            .execute(&mut *tx)
            .await?;
            if let Some(original) = set.undo_of {
                let n = sqlx::query(
                    "UPDATE ochna_change_sets SET status = 'undone' \
                     WHERE id = $1 AND status = 'applied'",
                )
                .bind(original)
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if n == 0 {
                    return Err(ChangeSetError::InvalidState(format!(
                        "change set {original} is no longer applied; this undo is stale"
                    )));
                }
            }
            if let Some(a) = approver {
                let summary = serde_json::json!({ "title": set.title, "risk": risk.as_str() });
                self.event(&mut tx, a, id, Event::Approve, summary).await?;
            }
            let summary = serde_json::json!({
                "title": set.title,
                "risk": risk.as_str(),
                "ops": outcomes.len(),
                "auto": approver.is_none(),
                "approved_by": decided_by,
                "undo_of": set.undo_of,
            });
            self.event(&mut tx, &who, id, Event::Apply, summary).await?;
            Ok::<_, ChangeSetError>(())
        };
        if let Err(e) = finish.await {
            drop(tx);
            return Err(self.fail(id, decided_by, e).await);
        }
        tx.commit().await?;
        info!(change_set = %id, decided_by = ?decided_by, "change set applied");
        if set.ops.iter().any(|o| o.kind == OpKind::Schema)
            && let Err(e) = self.schema.refresh_if_stale().await
        {
            warn!(error = %e, "post-apply snapshot refresh failed; sync loop will retry");
        }
        self.get(id).await
    }

    /// Record a failed apply (outside the rolled-back transaction).
    async fn fail(&self, id: Uuid, decided_by: Option<Uuid>, e: ChangeSetError) -> ChangeSetError {
        let message = truncate(&e.to_string(), MAX_REASON_CHARS);
        if let Err(db) = sqlx::query(
            "UPDATE ochna_change_sets SET status = 'failed', error = $2, decided_by = $3, \
             decided_at = now() WHERE id = $1 AND status = 'proposed'",
        )
        .bind(id)
        .bind(&message)
        .bind(decided_by)
        .execute(&self.pool)
        .await
        {
            warn!(change_set = %id, error = %db, "could not record the failed apply");
        }
        warn!(change_set = %id, error = %message, "change set apply failed and was rolled back");
        e
    }

    // ------------------------------------------------------------- undo

    /// Undo an applied set: a new change set made of the stored inverses in
    /// reverse order, authored by the requester. It is planned, and applied
    /// right away when the requester is a person with administrator rights
    /// (clicking undo is the approval, also for destructive inverse steps
    /// such as dropping a collection the set created); otherwise it is
    /// returned as proposed and waits for approval like any other set.
    pub async fn undo(&self, id: Uuid, by: &Accountability, requester: Author) -> Result<Proposed> {
        let original = self.get(id).await?;
        let level = self.approval_level(by).await?;
        if !by.is_effective_admin() && !is_author(&original, by) && level == ApprovalLevel::None {
            return Err(ChangeSetError::Forbidden(
                "only an administrator, a designated approver or the author can undo a change set"
                    .into(),
            ));
        }
        if original.status != Status::Applied {
            return Err(ChangeSetError::InvalidState(format!(
                "change set is {}; only an applied set can be undone",
                original.status
            )));
        }
        let mut ops = Vec::new();
        for op in original.ops.iter().rev() {
            match &op.inverse {
                Some(inv) => ops.extend(inv.iter().cloned()),
                None => {
                    return Err(ChangeSetError::Validation(format!(
                        "operation {} ({}) has no inverse and cannot be undone",
                        op.seq,
                        op.payload.summary()
                    )));
                }
            }
        }
        if ops.is_empty() {
            return Err(ChangeSetError::Validation(
                "nothing to undo: no operation of this set changed anything".into(),
            ));
        }
        if ops.len() > MAX_UNDO_OPS {
            return Err(ChangeSetError::Validation(format!(
                "the undo would have {} operations (at most {MAX_UNDO_OPS})",
                ops.len()
            )));
        }
        let title = truncate(&format!("Undo: {}", original.title), MAX_TITLE_CHARS);
        let reason = format!("undo of change set {id}");
        let person = requester.kind.is_human() && !by.is_agent();
        let (set, plan, decision) = self.create(title, reason, ops, requester, Some(id)).await?;
        let mut tx = self.pool.begin().await?;
        let summary = serde_json::json!({ "undo_set": set.id, "status": set.status.as_str() });
        self.event(&mut tx, by, id, Event::Undo, summary).await?;
        tx.commit().await?;
        // Clicking undo is the approval for a person who could approve the
        // undo set: an administrator, or a designated approver whose ability
        // covers its risk class (dropping what the set added is destructive).
        // Separation of duties does not apply: the undo only reverses what
        // was already approved.
        let applies_now = person
            && set.status == Status::Proposed
            && (is_human_admin(by) || level.covers(level_of(plan.risk)));
        if applies_now {
            let applied = self.apply_inner(set.id, Some((by, level))).await?;
            return Ok(Proposed {
                change_set: applied,
                plan,
                decision,
                applied: true,
            });
        }
        Ok(Proposed {
            change_set: set,
            plan,
            decision,
            applied: false,
        })
    }

    // ------------------------------------------------------------- read

    pub async fn get(&self, id: Uuid) -> Result<ChangeSet> {
        let mut conn = self.pool.acquire().await?;
        load_set(&mut conn, id, false)
            .await?
            .ok_or_else(|| not_found(id))
    }

    /// Newest first.
    pub async fn list(&self, f: ListFilter) -> Result<Vec<ChangeSet>> {
        let limit = i64::from(f.limit.unwrap_or(50).clamp(1, 200));
        let offset = i64::try_from(f.offset).unwrap_or(i64::MAX);
        let sql = format!(
            "SELECT {SET_COLUMNS} FROM ochna_change_sets \
             WHERE ($1::text IS NULL OR status = $1) AND ($2::uuid IS NULL OR author_id = $2) \
             AND ($5::uuid IS NULL OR author_id = $5 \
                  OR (author_kind = 'agent' AND on_behalf_of = $5)) \
             AND ($6::text IS NULL OR risk = $6) \
             AND ($7::uuid IS NULL OR author_id = $7 \
                  OR (author_kind = 'agent' AND on_behalf_of = $7)) \
             AND ($8::uuid IS NULL OR (author_kind = 'agent' AND author_id = $8)) \
             ORDER BY created_at DESC, id LIMIT $3 OFFSET $4"
        );
        let mut conn = self.pool.acquire().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(f.status.map(Status::as_str))
            .bind(f.author_id)
            .bind(limit)
            .bind(offset)
            .bind(f.mine)
            .bind(f.risk.map(OpClass::as_str))
            .bind(f.person)
            .bind(f.agent)
            .fetch_all(&mut *conn)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let mut set = set_from_row(r)?;
            set.ops = load_ops(&mut conn, set.id).await?;
            out.push(set);
        }
        Ok(out)
    }

    /// The author's permissions as they are NOW (role and status re-read), so
    /// a revoked permission or a suspended account stops a pending set. For
    /// an agent: the same resolution as its token (owner's role intersected
    /// with the cap role, current autonomy level); a paused agent or an
    /// inactive owner is refused.
    async fn accountability(&self, author: &Author) -> Result<Accountability> {
        if author.kind == AuthorKind::Agent {
            return match self.auth.agent_accountability(author.id).await {
                Ok(who) => Ok(who),
                Err(ochna_auth::AuthError::Forbidden) => Err(ChangeSetError::Forbidden(
                    "the agent is paused or its owner's account is not active".into(),
                )),
                Err(e) => Err(e.into()),
            };
        }
        let user_id = author.id;
        let user = self.auth.get_user(user_id).await?;
        if user.status != UserStatus::Active {
            return Err(ChangeSetError::Forbidden(
                "the author's account is not active".into(),
            ));
        }
        let (admin, app_access) = match user.role_id {
            Some(r) => {
                let role = self.auth.get_role(r).await?;
                (role.admin_access, role.app_access)
            }
            None => (false, false),
        };
        Ok(Accountability::user(
            user_id,
            user.role_id,
            admin,
            app_access,
        ))
    }
}

/// Whether `who` authored `set`: the agent itself for an agent's set (and
/// the owner it acted for), the user for a user's or token's set.
pub fn is_author(set: &ChangeSet, who: &Accountability) -> bool {
    if who.is_anonymous() {
        return false;
    }
    match who.agent_id {
        Some(agent) => set.author.kind == AuthorKind::Agent && set.author.id == agent,
        None => match set.author.kind {
            AuthorKind::Agent => set.author.on_behalf_of == Some(who.user_id),
            _ => set.author.id == who.user_id,
        },
    }
}

/// The approval scale position of a planner class.
pub fn level_of(class: OpClass) -> ApprovalLevel {
    match class {
        OpClass::Instant => ApprovalLevel::Instant,
        OpClass::Rewrite => ApprovalLevel::Rewrite,
        OpClass::Destructive => ApprovalLevel::Destructive,
    }
}

/// Whether `who` (a person with approval `level`, role already looked up) may
/// approve the proposed `set`; the rule of ADR-015. Administrators may
/// approve anything; a designated approver only sets whose risk class their
/// ability covers, without permission changes, and never their own proposals
/// (nor those of their agents). An undo set is exempt from the last rule.
pub fn check_approval(set: &ChangeSet, who: &Accountability, level: ApprovalLevel) -> Result<()> {
    if who.is_agent() || level == ApprovalLevel::None {
        return Err(ChangeSetError::Forbidden(
            "only an administrator or a designated approver can approve change sets".into(),
        ));
    }
    if is_human_admin(who) {
        return Ok(());
    }
    if set.undo_of.is_none() && is_author(set, who) {
        return Err(ChangeSetError::ApprovalDenied {
            code: "separation_of_duties",
            message: "you cannot approve a change set that you or your agent proposed: \
                      another approver must review it"
                .into(),
        });
    }
    if set.ops.iter().any(|o| o.kind == OpKind::Permission) {
        return Err(ChangeSetError::ApprovalDenied {
            code: "approval_level_too_low",
            message: "permission changes need an administrator".into(),
        });
    }
    let risk = set
        .plan
        .as_ref()
        .map_or(level_of(set.risk), |p| level_of(p.risk));
    if !level.covers(risk) {
        return Err(ChangeSetError::ApprovalDenied {
            code: "approval_level_too_low",
            message: format!(
                "your role may approve up to '{level}' change sets; this one is '{risk}'"
            ),
        });
    }
    Ok(())
}

/// One answer of [`Abilities`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Ability {
    pub allowed: bool,
    /// Why not (a machine code such as `separation_of_duties`), when not allowed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl Ability {
    fn yes() -> Self {
        Ability {
            allowed: true,
            code: None,
            reason: None,
        }
    }

    fn no(code: &str, reason: impl Into<String>) -> Self {
        Ability {
            allowed: false,
            code: Some(code.into()),
            reason: Some(reason.into()),
        }
    }
}

/// What the caller may do with one change set right now, so a UI does not
/// have to re-implement the rules.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Abilities {
    pub approve: Ability,
    pub reject: Ability,
    pub undo: Ability,
    /// An undo would be applied at once (not left proposed for someone else).
    pub undo_applies_now: bool,
}

/// [`Abilities`] of `who` (approval `level` looked up once) on `set`.
pub fn abilities(set: &ChangeSet, who: &Accountability, level: ApprovalLevel) -> Abilities {
    let admin = is_human_admin(who);
    let approve = if set.status != Status::Proposed {
        Ability::no("invalid_state", format!("the change set is {}", set.status))
    } else {
        match check_approval(set, who, level) {
            Ok(()) => Ability::yes(),
            Err(e) => Ability::no(e.code(), e.to_string()),
        }
    };
    let reject = if set.status != Status::Proposed {
        Ability::no("invalid_state", format!("the change set is {}", set.status))
    } else if who.is_effective_admin() || is_author(set, who) || level != ApprovalLevel::None {
        Ability::yes()
    } else {
        Ability::no(
            "forbidden",
            "only an administrator, a designated approver or the author can reject",
        )
    };
    let undo = if set.status != Status::Applied {
        Ability::no("invalid_state", format!("the change set is {}", set.status))
    } else if set.ops.iter().any(|o| o.inverse.is_none()) {
        Ability::no(
            "not_reversible",
            "an operation of this change set cannot be undone",
        )
    } else if who.is_effective_admin() || is_author(set, who) || level != ApprovalLevel::None {
        Ability::yes()
    } else {
        Ability::no(
            "forbidden",
            "only an administrator, a designated approver or the author can undo",
        )
    };
    let undo_risk = set
        .ops
        .iter()
        .filter_map(|o| o.inverse.as_ref())
        .flatten()
        .map(static_class)
        .max()
        .unwrap_or(OpClass::Instant);
    Abilities {
        approve,
        reject,
        undo_applies_now: undo.allowed
            && !who.is_agent()
            && (admin || level.covers(level_of(undo_risk))),
        undo,
    }
}

fn decision_outcome(d: &Decision) -> &'static str {
    match d {
        Decision::AutoApply => "auto_apply",
        Decision::NeedsApproval { .. } => "needs_approval",
        Decision::Refused { .. } => "refused",
    }
}

fn validate_proposal(p: &Proposal, max_ops: usize) -> Result<()> {
    if p.ops.is_empty() {
        return Err(ChangeSetError::Validation(
            "a change set needs at least one operation".into(),
        ));
    }
    if p.ops.len() > max_ops {
        return Err(ChangeSetError::Validation(format!(
            "a change set can have at most {max_ops} operations"
        )));
    }
    if p.title.chars().count() > MAX_TITLE_CHARS {
        return Err(ChangeSetError::Validation(format!(
            "title is longer than {MAX_TITLE_CHARS} characters"
        )));
    }
    if p.reason.chars().count() > MAX_REASON_CHARS {
        return Err(ChangeSetError::Validation(format!(
            "reason is longer than {MAX_REASON_CHARS} characters"
        )));
    }
    Ok(())
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn seq_i32(seq: usize) -> Result<i32> {
    i32::try_from(seq).map_err(|_| ChangeSetError::Internal("too many operations".into()))
}

fn not_found(id: Uuid) -> ChangeSetError {
    ChangeSetError::NotFound(format!("change set {id} not found"))
}

async fn load_set(
    conn: &mut PgConnection,
    id: Uuid,
    for_update: bool,
) -> Result<Option<ChangeSet>> {
    let sql = format!(
        "SELECT {SET_COLUMNS} FROM ochna_change_sets WHERE id = $1{}",
        if for_update { " FOR UPDATE" } else { "" }
    );
    let Some(row) = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
    else {
        return Ok(None);
    };
    let mut set = set_from_row(&row)?;
    set.ops = load_ops(conn, id).await?;
    Ok(Some(set))
}

async fn load_ops(conn: &mut PgConnection, id: Uuid) -> Result<Vec<StoredOp>> {
    let rows = sqlx::query(
        "SELECT seq, kind, payload, inverse, class FROM ochna_change_ops \
         WHERE change_set_id = $1 ORDER BY seq",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter()
        .map(|r| {
            let seq: i32 = r.try_get("seq")?;
            let kind: String = r.try_get("kind")?;
            let class: String = r.try_get("class")?;
            let inverse: Option<serde_json::Value> = r.try_get("inverse")?;
            Ok(StoredOp {
                seq: usize::try_from(seq).unwrap_or(0),
                kind: serde_json::from_value(serde_json::Value::String(kind))?,
                class: parse_class(&class)?,
                payload: serde_json::from_value(r.try_get("payload")?)?,
                inverse: inverse.map(serde_json::from_value).transpose()?,
            })
        })
        .collect()
}

fn parse_class(s: &str) -> Result<OpClass> {
    serde_json::from_value(serde_json::Value::String(s.to_string()))
        .map_err(|_| ChangeSetError::Internal(format!("unknown class '{s}'")))
}

fn set_from_row(r: &PgRow) -> Result<ChangeSet> {
    let status: String = r.try_get("status")?;
    let risk: String = r.try_get("risk")?;
    let kind: String = r.try_get("author_kind")?;
    let autonomy: Option<String> = r.try_get("autonomy")?;
    let plan: serde_json::Value = r.try_get("plan")?;
    let decision: Option<serde_json::Value> = r.try_get("decision")?;
    let plan = match plan {
        serde_json::Value::Object(m) if m.is_empty() => None,
        v => Some(serde_json::from_value(v)?),
    };
    Ok(ChangeSet {
        id: r.try_get("id")?,
        title: r.try_get("title")?,
        reason: r.try_get("reason")?,
        status: status.parse().map_err(ChangeSetError::Internal)?,
        risk: parse_class(&risk)?,
        author: Author {
            kind: kind
                .parse::<AuthorKind>()
                .map_err(ChangeSetError::Internal)?,
            id: r.try_get("author_id")?,
            on_behalf_of: r.try_get("on_behalf_of")?,
            autonomy: autonomy
                .as_deref()
                .and_then(|s| s.parse::<AutonomyLevel>().ok()),
        },
        base_schema_version: r.try_get("base_schema_version")?,
        plan,
        decision: decision.map(serde_json::from_value).transpose()?,
        created_at: r.try_get::<DateTime<Utc>, _>("created_at")?,
        decided_by: r.try_get("decided_by")?,
        decided_at: r.try_get("decided_at")?,
        applied_at: r.try_get("applied_at")?,
        undo_of: r.try_get("undo_of")?,
        error: r.try_get("error")?,
        ops: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposals_are_bounded() {
        let op: ChangeOp = serde_json::from_value(serde_json::json!({
            "kind": "item_delete", "collection": "a", "key": Uuid::nil()
        }))
        .unwrap();
        let mut p = Proposal {
            title: "t".into(),
            reason: String::new(),
            ops: vec![],
        };
        assert!(validate_proposal(&p, MAX_OPS).is_err());
        p.ops = vec![op.clone(); MAX_OPS];
        assert!(validate_proposal(&p, MAX_OPS).is_ok());
        p.ops.push(op);
        assert!(validate_proposal(&p, MAX_OPS).is_err());
        p.ops.truncate(1);
        p.title = "x".repeat(MAX_TITLE_CHARS + 1);
        assert!(validate_proposal(&p, MAX_OPS).is_err());
    }
}
