//! The plan report of a change set and the pure decision policy.

use chrono::{DateTime, Utc};
use ochna_auth::AutonomyLevel;
use ochna_schema::OpClass;
use serde::{Deserialize, Serialize};

use crate::op::OpKind;

/// Whether the author may perform one operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionVerdict {
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The author may propose this operation but not perform it alone: it is
    /// applied only on the approval of a human administrator, whose rights
    /// it then runs with (schema operations proposed by an agent that is not
    /// an administrator; ADR-012 amendment). Always needs a person.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_approver: bool,
}

impl PermissionVerdict {
    pub fn allowed() -> Self {
        PermissionVerdict {
            allowed: true,
            reason: None,
            needs_approver: false,
        }
    }

    pub fn denied(reason: impl Into<String>) -> Self {
        PermissionVerdict {
            allowed: false,
            reason: Some(reason.into()),
            needs_approver: false,
        }
    }

    /// Allowed to propose; applied only with a human administrator's
    /// approval (see [`PermissionVerdict::needs_approver`]).
    pub fn approver_needed(reason: impl Into<String>) -> Self {
        PermissionVerdict {
            allowed: true,
            reason: Some(reason.into()),
            needs_approver: true,
        }
    }
}

/// One step of the schema planner, for the preview.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepPreview {
    pub kind: String,
    pub class: OpClass,
    pub description: String,
    pub sql: Vec<String>,
}

/// The plan of one operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpPlan {
    pub seq: usize,
    pub kind: OpKind,
    /// Marked as a draft (item creates and updates only).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub draft: bool,
    pub summary: String,
    /// Planner class. Item creates/updates/restores, permission and publish
    /// operations are `instant`; item deletes are `destructive`.
    pub class: OpClass,
    /// Rows written by an item operation, or rows of the table a schema
    /// operation touches (0 for a new collection).
    pub affected_rows: u64,
    pub permission: PermissionVerdict,
    /// Why the operation cannot be applied as it stands (it failed in the dry
    /// run). `None` means it ran cleanly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Notes that do not block the plan (for example "applying is not
    /// supported yet").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// An inverse could be built from the before-state (undo is possible).
    pub reversible: bool,
    /// Schema planner steps (with SQL) of a schema operation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<StepPreview>,
}

/// The result of planning (dry-running) a change set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanReport {
    /// Schema version the plan was computed against.
    pub base_schema_version: i64,
    pub ops: Vec<OpPlan>,
    /// The most dangerous class of all operations.
    pub risk: OpClass,
    /// Every operation ran cleanly in the dry run.
    pub valid: bool,
    /// The author has permission for every operation.
    pub permitted: bool,
    /// The fixed rule applies: a person must approve whatever the autonomy level.
    pub requires_human: bool,
    /// Why `requires_human` is set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    pub planned_at: DateTime<Utc>,
}

impl PlanReport {
    /// Assemble a report from per-operation plans, deriving the summary flags.
    pub fn from_ops(base_schema_version: i64, ops: Vec<OpPlan>) -> Self {
        let risk = ops
            .iter()
            .map(|o| o.class)
            .max()
            .unwrap_or(OpClass::Instant);
        let valid = ops.iter().all(|o| o.error.is_none());
        let permitted = ops.iter().all(|o| o.permission.allowed);
        let reasons = fixed_rule_reasons(&ops);
        PlanReport {
            base_schema_version,
            risk,
            valid,
            permitted,
            requires_human: !reasons.is_empty(),
            reasons,
            ops,
            planned_at: Utc::now(),
        }
    }

    /// What must stay the same between the stored plan and a re-plan for an
    /// apply to go ahead after the schema moved: per operation its class,
    /// whether it is permitted (and whether only with an approver's rights)
    /// and whether it ran cleanly.
    pub fn signature(&self) -> Vec<(usize, OpClass, bool, bool, bool)> {
        self.ops
            .iter()
            .map(|o| {
                (
                    o.seq,
                    o.class,
                    o.permission.allowed,
                    o.permission.needs_approver,
                    o.error.is_none(),
                )
            })
            .collect()
    }
}

/// The fixed rule: destructive steps and permission changes always need a
/// person, at every autonomy level; so do operations the author may only
/// propose (an approver supplies the rights).
fn fixed_rule_reasons(ops: &[OpPlan]) -> Vec<String> {
    let mut out = Vec::new();
    for o in ops {
        if o.permission.needs_approver {
            out.push(format!(
                "operation {} ({}) needs an approver's rights: the author may propose it, \
                 the approval of a person who may approve it applies it",
                o.seq, o.summary
            ));
        }
        if o.class == OpClass::Destructive {
            out.push(format!(
                "operation {} is destructive ({}): destructive steps always need a person",
                o.seq, o.summary
            ));
        }
        if o.kind == OpKind::Permission {
            out.push(format!(
                "operation {} changes permissions: permission changes always need a person",
                o.seq
            ));
        }
    }
    out
}

/// What happens to a planned change set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Decision {
    /// May be applied without a person.
    AutoApply,
    /// Waits for a person to approve (or reject) it.
    NeedsApproval { reasons: Vec<String> },
    /// Cannot be applied as it stands (denied or failing operations).
    Refused { reasons: Vec<String> },
}

/// The decision policy. Pure: the same plan and level always give the same
/// decision.
///
/// 1. Any denied or failing operation: `Refused`.
/// 2. The fixed rule (destructive steps, permission changes): `NeedsApproval`
///    at every level.
/// 3. No level (`None`, e.g. a human author or an account without a level)
///    and `suggest`: `NeedsApproval`.
/// 4. `draft`: auto-apply only if every operation is an item create/update
///    marked `"draft": true`.
/// 5. `edit`: auto-apply if every operation is an item create/update/restore
///    or an `instant` schema step.
/// 6. `publish`: like `edit`, publish operations included.
///
/// `rewrite` schema steps always need a person (only `instant` ones are
/// covered by `edit`/`publish`).
pub fn decide(plan: &PlanReport, autonomy: Option<AutonomyLevel>) -> Decision {
    let mut refused = Vec::new();
    for o in &plan.ops {
        if !o.permission.allowed {
            refused.push(format!(
                "operation {} is not permitted: {}",
                o.seq,
                o.permission
                    .reason
                    .as_deref()
                    .unwrap_or("permission denied")
            ));
        }
        if let Some(e) = &o.error {
            refused.push(format!("operation {} fails: {e}", o.seq));
        }
    }
    if plan.ops.is_empty() {
        refused.push("the change set has no operations".into());
    }
    if !refused.is_empty() {
        return Decision::Refused { reasons: refused };
    }

    let fixed = fixed_rule_reasons(&plan.ops);
    if !fixed.is_empty() {
        return Decision::NeedsApproval { reasons: fixed };
    }

    let level = match autonomy {
        None => {
            return Decision::NeedsApproval {
                reasons: vec!["the author has no autonomy level: a person approves".into()],
            };
        }
        Some(AutonomyLevel::Suggest) => {
            return Decision::NeedsApproval {
                reasons: vec!["autonomy level 'suggest': nothing applies on its own".into()],
            };
        }
        Some(l) => l,
    };

    let mut reasons = Vec::new();
    for o in &plan.ops {
        if let Some(why) = needs_person(o, level) {
            reasons.push(format!("operation {} ({}): {why}", o.seq, o.summary));
        }
    }
    if reasons.is_empty() {
        Decision::AutoApply
    } else {
        Decision::NeedsApproval { reasons }
    }
}

/// Why `level` does not cover this operation (`None` if it does).
fn needs_person(o: &OpPlan, level: AutonomyLevel) -> Option<String> {
    // Only `instant` operations ever apply on their own.
    if o.class != OpClass::Instant && o.kind != OpKind::Schema {
        return Some(format!(
            "classed '{}': only instant operations apply on their own",
            o.class.as_str()
        ));
    }
    match level {
        AutonomyLevel::Suggest => Some("autonomy level 'suggest'".into()),
        AutonomyLevel::Draft => {
            let draftable = matches!(o.kind, OpKind::ItemCreate | OpKind::ItemUpdate);
            if draftable && o.draft {
                None
            } else {
                Some("autonomy level 'draft' covers only item writes marked \"draft\"".into())
            }
        }
        AutonomyLevel::Edit | AutonomyLevel::Publish => match o.kind {
            OpKind::ItemCreate | OpKind::ItemUpdate | OpKind::ItemRestore => None,
            OpKind::Schema if o.class == OpClass::Instant => None,
            OpKind::Schema => Some(format!(
                "schema step classed '{}': only instant schema steps apply on their own",
                o.class.as_str()
            )),
            OpKind::Publish if level == AutonomyLevel::Publish => None,
            OpKind::Publish => Some("publishing needs autonomy level 'publish'".into()),
            // Destructive and permission operations are caught by the fixed
            // rule before we get here; keep them refused for safety.
            OpKind::ItemDelete => Some("deletes always need a person".into()),
            OpKind::Permission => Some("permission changes always need a person".into()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(kind: OpKind, class: OpClass, draft: bool) -> OpPlan {
        OpPlan {
            seq: 0,
            kind,
            draft,
            summary: kind.as_str().into(),
            class,
            affected_rows: 0,
            permission: PermissionVerdict::allowed(),
            error: None,
            warnings: vec![],
            reversible: true,
            steps: vec![],
        }
    }

    fn plan(ops: Vec<OpPlan>) -> PlanReport {
        let ops = ops
            .into_iter()
            .enumerate()
            .map(|(i, mut o)| {
                o.seq = i;
                o
            })
            .collect();
        PlanReport::from_ops(1, ops)
    }

    fn auto(p: &PlanReport, l: Option<AutonomyLevel>) -> bool {
        decide(p, l) == Decision::AutoApply
    }

    fn needs(p: &PlanReport, l: Option<AutonomyLevel>) -> bool {
        matches!(decide(p, l), Decision::NeedsApproval { .. })
    }

    const LEVELS: [Option<AutonomyLevel>; 5] = [
        None,
        Some(AutonomyLevel::Suggest),
        Some(AutonomyLevel::Draft),
        Some(AutonomyLevel::Edit),
        Some(AutonomyLevel::Publish),
    ];
    const CLASSES: [OpClass; 3] = [OpClass::Instant, OpClass::Rewrite, OpClass::Destructive];
    const KINDS: [OpKind; 7] = [
        OpKind::Schema,
        OpKind::ItemCreate,
        OpKind::ItemUpdate,
        OpKind::ItemDelete,
        OpKind::ItemRestore,
        OpKind::Permission,
        OpKind::Publish,
    ];

    /// The full truth table for a single-operation change set:
    /// every level x every class x every kind x draft flag.
    #[test]
    fn truth_table_single_operation() {
        for level in LEVELS {
            for class in CLASSES {
                for kind in KINDS {
                    for draft in [false, true] {
                        let p = plan(vec![op(kind, class, draft)]);
                        let d = decide(&p, level);
                        let expected_auto = class == OpClass::Instant
                            && kind != OpKind::Permission
                            && match level {
                                None | Some(AutonomyLevel::Suggest) => false,
                                Some(AutonomyLevel::Draft) => {
                                    draft && matches!(kind, OpKind::ItemCreate | OpKind::ItemUpdate)
                                }
                                Some(AutonomyLevel::Edit) => matches!(
                                    kind,
                                    OpKind::Schema
                                        | OpKind::ItemCreate
                                        | OpKind::ItemUpdate
                                        | OpKind::ItemRestore
                                ),
                                Some(AutonomyLevel::Publish) => matches!(
                                    kind,
                                    OpKind::Schema
                                        | OpKind::ItemCreate
                                        | OpKind::ItemUpdate
                                        | OpKind::ItemRestore
                                        | OpKind::Publish
                                ),
                            };
                        let case = format!("{level:?} {class:?} {kind:?} draft={draft}: {d:?}");
                        if expected_auto {
                            assert_eq!(d, Decision::AutoApply, "{case}");
                        } else {
                            assert!(matches!(d, Decision::NeedsApproval { .. }), "{case}");
                        }
                        // The fixed rule shows in the plan itself.
                        assert_eq!(
                            p.requires_human,
                            class == OpClass::Destructive || kind == OpKind::Permission,
                            "{case}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn fixed_rule_holds_at_every_level_even_mixed_with_auto_ops() {
        for level in LEVELS {
            let p = plan(vec![
                op(OpKind::ItemCreate, OpClass::Instant, true),
                op(OpKind::Schema, OpClass::Destructive, false),
            ]);
            assert!(needs(&p, level), "{level:?}");
            let p = plan(vec![
                op(OpKind::ItemUpdate, OpClass::Instant, true),
                op(OpKind::Permission, OpClass::Instant, false),
            ]);
            match decide(&p, level) {
                Decision::NeedsApproval { reasons } => {
                    assert!(
                        reasons.iter().any(|r| r.contains("permission")),
                        "{reasons:?}"
                    )
                }
                other => panic!("{level:?}: {other:?}"),
            }
            let p = plan(vec![op(OpKind::ItemDelete, OpClass::Destructive, false)]);
            assert!(needs(&p, level), "{level:?}");
        }
    }

    #[test]
    fn one_uncovered_operation_holds_back_the_whole_set() {
        let p = plan(vec![
            op(OpKind::ItemCreate, OpClass::Instant, false),
            op(OpKind::Schema, OpClass::Instant, false),
        ]);
        assert!(auto(&p, Some(AutonomyLevel::Edit)));
        assert!(needs(&p, Some(AutonomyLevel::Draft)));
        let p = plan(vec![
            op(OpKind::ItemCreate, OpClass::Instant, false),
            op(OpKind::Schema, OpClass::Rewrite, false),
        ]);
        assert!(needs(&p, Some(AutonomyLevel::Edit)) && needs(&p, Some(AutonomyLevel::Publish)));
        let p = plan(vec![
            op(OpKind::ItemCreate, OpClass::Instant, false),
            op(OpKind::Publish, OpClass::Instant, false),
        ]);
        assert!(needs(&p, Some(AutonomyLevel::Edit)));
        assert!(auto(&p, Some(AutonomyLevel::Publish)));
    }

    #[test]
    fn denied_or_failing_operations_are_refused_at_every_level() {
        for level in LEVELS {
            let mut denied = op(OpKind::ItemUpdate, OpClass::Instant, false);
            denied.permission = PermissionVerdict::denied("field 'body' is not writable");
            let p = plan(vec![denied]);
            assert!(!p.permitted);
            match decide(&p, level) {
                Decision::Refused { reasons } => assert!(reasons[0].contains("body")),
                other => panic!("{other:?}"),
            }
            let mut failing = op(OpKind::Schema, OpClass::Destructive, false);
            failing.error = Some("collection 'x' does not exist".into());
            let p = plan(vec![failing]);
            assert!(!p.valid);
            assert!(matches!(decide(&p, level), Decision::Refused { .. }));
        }
        assert!(matches!(
            decide(&plan(vec![]), Some(AutonomyLevel::Publish)),
            Decision::Refused { .. }
        ));
    }

    #[test]
    fn operations_needing_an_approver_always_need_a_person() {
        for level in LEVELS {
            let mut o = op(OpKind::Schema, OpClass::Instant, false);
            o.permission =
                PermissionVerdict::approver_needed("schema changes need an administrator");
            let p = plan(vec![o]);
            assert!(p.permitted && p.requires_human);
            assert!(needs(&p, level), "{level:?}");
            let mut q = p.clone();
            q.ops[0].permission = PermissionVerdict::allowed();
            assert_ne!(p.signature(), q.signature());
        }
    }

    #[test]
    fn risk_is_the_maximum_class_and_signature_tracks_changes() {
        let p = plan(vec![
            op(OpKind::ItemCreate, OpClass::Instant, false),
            op(OpKind::Schema, OpClass::Rewrite, false),
        ]);
        assert_eq!(p.risk, OpClass::Rewrite);
        let mut q = p.clone();
        q.ops[1].class = OpClass::Destructive;
        assert_ne!(p.signature(), q.signature());
        let mut r = p.clone();
        r.ops[0].affected_rows = 99;
        assert_eq!(p.signature(), r.signature());
    }

    #[test]
    fn decision_json_shape() {
        assert_eq!(
            serde_json::to_value(Decision::AutoApply).unwrap(),
            serde_json::json!({"outcome": "auto_apply"})
        );
        assert_eq!(
            serde_json::to_value(Decision::NeedsApproval {
                reasons: vec!["x".into()]
            })
            .unwrap(),
            serde_json::json!({"outcome": "needs_approval", "reasons": ["x"]})
        );
    }
}
