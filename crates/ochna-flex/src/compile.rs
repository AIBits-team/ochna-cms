//! Operation IR -> SQL over the EAV tables.
//!
//! The filter language is the same as for typed collections; this module only
//! decides what a condition means on EAV storage. For an attribute `A` stored in
//! value table `V`:
//!
//! ```text
//! {A: {_eq: x}}       EXISTS (SELECT 1 FROM V v WHERE v.entity_id = e.id AND v.attr_id = <A> AND v.value = x)
//! {A: {_neq: x}}      NOT EXISTS (... v.value = x)      -- an absent value is "not x", as IS DISTINCT FROM
//! {A: {_null: true}}  NOT EXISTS (... no value row ...)
//! ```
//!
//! "No row" is NULL, so `_neq`, `_nin`, `_null` and `_empty: true` are
//! negated existence tests; all other operators are positive existence tests.
//! Every positive test starts with `(attr_id, value)`, the leading columns of
//! the value table's secondary index, so the planner can drive the semi-join
//! from the index. Sorts are `LEFT JOIN`s on `(entity_id, attr_id)` (single
//! valued, so rows are never multiplied) and follow PostgreSQL's NULL ordering
//! exactly like the typed compiler. Identifiers come from constants and the
//! registry's integer ids; every value is a bind parameter.

use ochna_query::{
    Bind, Condition, FieldSelector, Filter, MAX_LIMIT, Op, QueryError, ReadOp, Result, Scope,
    SortSpec, Target, VarContext, check_operator_for,
    coerce::{Mode, coerce, escape_like},
    ir::{MAX_BATCH, MAX_SORT_KEYS},
};
use ochna_schema::FieldType;
use serde_json::Value as Json;

use crate::{
    registry::{AttributeDef, CollectionMeta},
    value::table,
};

/// Most bind parameters PostgreSQL accepts in one statement.
const MAX_BINDS: usize = 65_535;
/// Text values are indexed by this many leading characters (see the migration).
const TEXT_PREFIX: usize = 200;

pub(crate) const SYSTEM: [(&str, FieldType); 3] = [
    ("id", FieldType::Uuid),
    ("created_at", FieldType::Timestamp),
    ("updated_at", FieldType::Timestamp),
];

#[derive(Clone, Copy)]
pub(crate) enum Fld<'a> {
    Sys(&'static str, FieldType),
    Attr(&'a AttributeDef),
}

impl Fld<'_> {
    pub fn name(&self) -> &str {
        match self {
            Fld::Sys(n, _) => n,
            Fld::Attr(a) => &a.name,
        }
    }
    pub fn ty(&self) -> FieldType {
        match self {
            Fld::Sys(_, t) => *t,
            Fld::Attr(a) => a.value_type,
        }
    }
    pub fn is_system(&self) -> bool {
        matches!(self, Fld::Sys(..))
    }
}

/// A field that a read returns.
#[derive(Clone)]
pub(crate) enum OutField {
    Id,
    CreatedAt,
    UpdatedAt,
    Attr(AttributeDef),
}

/// SQL text plus its binds.
#[derive(Default)]
pub(crate) struct Sql {
    pub binds: Vec<Bind>,
}

impl Sql {
    fn bind(&mut self, b: Bind) -> String {
        self.binds.push(b);
        self.binds[self.binds.len() - 1].placeholder(self.binds.len())
    }
}

pub(crate) struct ReadPlan {
    pub sql: String,
    pub binds: Vec<Bind>,
    pub count: Option<(String, Vec<Bind>)>,
    pub out: Vec<OutField>,
}

pub(crate) struct Cx<'a> {
    pub meta: &'a CollectionMeta,
    pub scope: &'a Scope,
    pub vars: &'a VarContext,
}

pub(crate) fn ts_text(col: &str) -> String {
    format!("to_char({col} AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')")
}

impl<'a> Cx<'a> {
    pub fn field(&self, name: &str) -> Result<Fld<'a>> {
        if let Some((n, ty)) = SYSTEM.iter().find(|(n, _)| *n == name) {
            return Ok(Fld::Sys(n, *ty));
        }
        self.meta
            .attribute(name)
            .map(Fld::Attr)
            .ok_or_else(|| QueryError::UnknownField {
                collection: self.meta.name.clone(),
                field: name.to_string(),
            })
    }

    // ----- permissions -----

    fn readable(&self, f: &Fld) -> bool {
        f.is_system()
            || self
                .scope
                .readable_fields
                .as_ref()
                .is_none_or(|l| l.iter().any(|x| x == f.name()))
    }

    pub fn check_readable(&self, f: &Fld) -> Result<()> {
        if self.readable(f) {
            Ok(())
        } else {
            Err(not_allowed(f.name(), "not readable"))
        }
    }

    pub fn writable(&self, name: &str) -> Result<()> {
        if SYSTEM.iter().any(|(n, _)| *n == name) {
            return Err(not_allowed(name, "system column is read-only"));
        }
        let ok = self
            .scope
            .writable_fields
            .as_ref()
            .is_none_or(|l| l.iter().any(|f| f == name));
        if ok {
            Ok(())
        } else {
            Err(not_allowed(name, "not writable"))
        }
    }

    /// Readable output fields in definition order (system columns first).
    pub fn readable_out(&self) -> Vec<OutField> {
        let mut out = vec![OutField::Id, OutField::CreatedAt, OutField::UpdatedAt];
        out.extend(
            self.meta
                .attributes
                .values()
                .filter(|a| self.readable(&Fld::Attr(a)))
                .map(|a| OutField::Attr(a.clone())),
        );
        out
    }

    // ----- filters -----

    fn filter_sql(&self, f: &Filter, sql: &mut Sql, user: bool) -> Result<String> {
        let f = f.substitute(self.vars)?;
        self.node(&f, sql, user)
    }

    fn node(&self, f: &Filter, sql: &mut Sql, user: bool) -> Result<String> {
        Ok(match f {
            Filter::And(v) if v.is_empty() => "TRUE".to_string(),
            Filter::Or(v) if v.is_empty() => "FALSE".to_string(),
            Filter::And(v) => format!("({})", self.join(v, " AND ", sql, user)?),
            Filter::Or(v) => format!("({})", self.join(v, " OR ", sql, user)?),
            // Every leaf below is a two-valued boolean, so plain NOT is exact.
            Filter::Not(inner) => format!("NOT {}", self.node(inner, sql, user)?),
            Filter::Cond(c) => self.cond(c, sql, user)?,
        })
    }

    fn join(&self, v: &[Filter], sep: &str, sql: &mut Sql, user: bool) -> Result<String> {
        let parts = v
            .iter()
            .map(|f| self.node(f, sql, user))
            .collect::<Result<Vec<_>>>()?;
        Ok(parts.join(sep))
    }

    fn cond(&self, c: &Condition, sql: &mut Sql, user: bool) -> Result<String> {
        let f = self.field(&c.field)?;
        if user {
            self.check_readable(&f)?;
        }
        check_operator_for(f.name(), f.ty(), &c.op)?;
        match f {
            Fld::Sys(name, ty) => {
                let q = format!("e.{name}");
                Ok(match &c.op {
                    Op::Neq(v) => {
                        let ph = val(f.name(), ty, v, sql)?;
                        format!("{q} IS DISTINCT FROM {ph}")
                    }
                    Op::Nin(l) if l.is_empty() => "TRUE".into(),
                    Op::Nin(l) => format!(
                        "NOT ({})",
                        pred(&q, f.name(), ty, &Op::In(l.clone()), sql, false)?
                    ),
                    Op::IsNull => format!("{q} IS NULL"),
                    Op::NotNull => format!("{q} IS NOT NULL"),
                    op => pred(&q, f.name(), ty, op, sql, false)?,
                })
            }
            Fld::Attr(a) => {
                let ty = a.value_type;
                let guard = ty == FieldType::Text;
                let exists = |p: Option<String>| -> String {
                    let extra = p.map(|p| format!(" AND {p}")).unwrap_or_default();
                    format!(
                        "EXISTS (SELECT 1 FROM {} v WHERE v.entity_id = e.id AND v.attr_id = {}{extra})",
                        table(ty),
                        a.id
                    )
                };
                let name = &a.name;
                Ok(match &c.op {
                    Op::Neq(v) => format!(
                        "NOT {}",
                        exists(Some(pred(
                            "v.value",
                            name,
                            ty,
                            &Op::Eq(v.clone()),
                            sql,
                            guard
                        )?))
                    ),
                    Op::Nin(l) if l.is_empty() => "TRUE".into(),
                    Op::Nin(l) => format!(
                        "NOT {}",
                        exists(Some(pred(
                            "v.value",
                            name,
                            ty,
                            &Op::In(l.clone()),
                            sql,
                            guard
                        )?))
                    ),
                    Op::IsNull => format!("NOT {}", exists(None)),
                    Op::NotNull => exists(None),
                    Op::Empty(true) => format!(
                        "NOT {}",
                        exists(Some(pred(
                            "v.value",
                            name,
                            ty,
                            &Op::Empty(false),
                            sql,
                            guard
                        )?))
                    ),
                    op => exists(Some(pred("v.value", name, ty, op, sql, guard)?)),
                })
            }
        }
    }

    /// `e.collection = $n AND <extra> AND <user filter> AND <scope filter>`.
    pub fn where_clause(
        &self,
        extra: Option<String>,
        user: Option<&Filter>,
        sql: &mut Sql,
    ) -> Result<String> {
        let mut parts = vec![format!(
            "e.collection = {}",
            sql.bind(Bind::Text(self.meta.name.clone()))
        )];
        parts.extend(extra);
        if let Some(f) = user.filter(|f| !f.is_empty()) {
            parts.push(self.filter_sql(f, sql, true)?);
        }
        if let Some(f) = self.scope.filter.as_ref().filter(|f| !f.is_empty()) {
            parts.push(self.filter_sql(f, sql, false)?);
        }
        Ok(parts.join(" AND "))
    }

    // ----- read -----

    pub fn read(&self, op: &ReadOp) -> Result<ReadPlan> {
        if op.limit > MAX_LIMIT {
            return Err(QueryError::LimitExceeded(format!(
                "limit must be at most {MAX_LIMIT}"
            )));
        }
        let offset = i64::try_from(op.offset)
            .map_err(|_| QueryError::LimitExceeded("offset is too large".into()))?;
        if op.sort.len() > MAX_SORT_KEYS {
            return Err(QueryError::LimitExceeded(format!(
                "at most {MAX_SORT_KEYS} sort keys are allowed"
            )));
        }
        let out = match &op.fields {
            None => self.readable_out(),
            Some(sel) => {
                let mut out: Vec<OutField> = Vec::new();
                for s in sel {
                    let FieldSelector::Field(name) = s else {
                        let FieldSelector::Nested { field, .. } = s else {
                            unreachable!()
                        };
                        return Err(QueryError::NotSupported(format!(
                            "selecting fields of related records ('{field}') is not supported yet"
                        )));
                    };
                    let f = self.field(name)?;
                    self.check_readable(&f)?;
                    let of = match f {
                        Fld::Sys("id", _) => OutField::Id,
                        Fld::Sys("created_at", _) => OutField::CreatedAt,
                        Fld::Sys(_, _) => OutField::UpdatedAt,
                        Fld::Attr(a) => OutField::Attr(a.clone()),
                    };
                    let dup = out.iter().any(|x| match (x, &of) {
                        (OutField::Id, OutField::Id)
                        | (OutField::CreatedAt, OutField::CreatedAt)
                        | (OutField::UpdatedAt, OutField::UpdatedAt) => true,
                        (OutField::Attr(a), OutField::Attr(b)) => a.id == b.id,
                        _ => false,
                    });
                    if !dup {
                        out.push(of);
                    }
                }
                if out.is_empty() {
                    return Err(QueryError::InvalidOperation(
                        "fields must not be empty (omit it to select everything)".into(),
                    ));
                }
                out
            }
        };

        let mut sql = Sql::default();
        let where_sql = self.where_clause(None, op.filter.as_ref(), &mut sql)?;
        let where_binds = sql.binds.clone();

        let single_attr_sort = match op.sort.as_slice() {
            [s] => match self.field(&s.field)? {
                Fld::Attr(a) => Some((a, s.desc)),
                Fld::Sys(..) => None,
            },
            _ => None,
        };
        let text = if let Some((a, desc)) = single_attr_sort {
            self.check_readable(&Fld::Attr(a))?;
            // k rows are enough from each branch: the page is the window
            // [offset, offset + limit) of their concatenation.
            let k = sql.bind(Bind::I64(offset.saturating_add(i64::from(op.limit))));
            let limit = sql.bind(Bind::I64(i64::from(op.limit)));
            let offset = sql.bind(Bind::I64(offset));
            sorted_by_attribute(a, desc, &where_sql, &k, &limit, &offset)
        } else {
            let (joins, order) = self.order_by(&op.sort)?;
            let limit = sql.bind(Bind::I64(i64::from(op.limit)));
            let offset = sql.bind(Bind::I64(offset));
            format!(
                "SELECT e.id, {} AS created_at, {} AS updated_at, e.doc FROM flex_entities e{joins} \
                 WHERE {where_sql} ORDER BY {order} LIMIT {limit} OFFSET {offset}",
                ts_text("e.created_at"),
                ts_text("e.updated_at"),
            )
        };
        let count = op.total_count.then(|| {
            (
                format!("SELECT count(*) FROM flex_entities e WHERE {where_sql}"),
                where_binds,
            )
        });
        check_binds(&sql.binds)?;
        Ok(ReadPlan {
            sql: text,
            binds: sql.binds,
            count,
            out,
        })
    }

    /// `LEFT JOIN`s for attribute sort keys and the `ORDER BY` list (always
    /// ending in `e.id` so that pagination is stable).
    fn order_by(&self, sort: &[SortSpec]) -> Result<(String, String)> {
        let mut joins = String::new();
        let mut order = Vec::new();
        for (i, s) in sort.iter().enumerate() {
            let f = self.field(&s.field)?;
            self.check_readable(&f)?;
            let dir = if s.desc { "DESC" } else { "ASC" };
            match f {
                Fld::Sys(name, _) => order.push(format!("e.{name} {dir}")),
                Fld::Attr(a) => {
                    joins.push_str(&format!(
                        " LEFT JOIN {} s{i} ON s{i}.entity_id = e.id AND s{i}.attr_id = {}",
                        table(a.value_type),
                        a.id
                    ));
                    order.push(format!("s{i}.value {dir}"));
                }
            }
        }
        if !sort.iter().any(|s| s.field == "id") {
            order.push("e.id ASC".to_string());
        }
        Ok((joins, order.join(", ")))
    }

    /// The ids an update or delete applies to, locked (`FOR UPDATE`) in id
    /// order so concurrent writers of the same entities cannot deadlock.
    pub fn target_ids(&self, t: &Target) -> Result<(String, Vec<Bind>)> {
        let mut sql = Sql::default();
        let (extra, user) = match t {
            Target::Id(u) => (Some(format!("e.id = {}", sql.bind(Bind::Uuid(*u)))), None),
            Target::Ids(ids) => {
                if ids.len() > MAX_BATCH {
                    return Err(QueryError::LimitExceeded(format!(
                        "at most {MAX_BATCH} ids are allowed"
                    )));
                }
                (
                    Some(format!(
                        "e.id = ANY({})",
                        sql.bind(Bind::UuidArray(ids.clone()))
                    )),
                    None,
                )
            }
            Target::Filter(f) => {
                if f.is_empty() {
                    return Err(QueryError::InvalidOperation(
                        "a filter target must contain at least one condition".into(),
                    ));
                }
                (None, Some(f))
            }
        };
        let w = self.where_clause(extra, user, &mut sql)?;
        check_binds(&sql.binds)?;
        Ok((
            format!("SELECT e.id FROM flex_entities e WHERE {w} ORDER BY e.id FOR UPDATE OF e"),
            sql.binds,
        ))
    }
}

/// The page of a read sorted by exactly one attribute, planned so that
/// PostgreSQL can walk the value table's `(attr_id, value, entity_id)` index in
/// order and stop after `k` rows instead of sorting the whole collection.
///
/// A `LEFT JOIN ... ORDER BY s.value` cannot do that (the sort key comes from
/// the nullable side), so the two groups are queried separately and merged:
/// entities that have a value (index-ordered, ties by id through an incremental
/// sort) and entities that have none. PostgreSQL's NULL ordering decides which
/// group comes first: NULLs are largest, so last for `ASC` and first for `DESC`.
/// The group that comes second is only evaluated when the first one cannot fill
/// the window by itself, and a required attribute has no second group at all.
///
/// The one case that stays linear in the collection size is `DESC` on an
/// optional attribute: the entities without a value come first, and finding out
/// that there are none means checking every entity.
fn sorted_by_attribute(
    a: &AttributeDef,
    desc: bool,
    where_sql: &str,
    k: &str,
    limit: &str,
    offset: &str,
) -> String {
    let dir = if desc { "DESC" } else { "ASC" };
    let tbl = table(a.value_type);
    let pg = a.value_type.pg_type();
    let attr = a.id;
    let cols = format!(
        "e.id AS id, {} AS created_at, {} AS updated_at, e.doc AS doc",
        ts_text("e.created_at"),
        ts_text("e.updated_at")
    );
    let with_value = format!(
        "FROM flex_entities e JOIN {tbl} v ON v.entity_id = e.id AND v.attr_id = {attr} WHERE {where_sql}"
    );
    if a.required {
        return format!(
            "SELECT {cols} {with_value} ORDER BY v.value {dir}, e.id ASC LIMIT {limit} OFFSET {offset}"
        );
    }
    let without_value = format!(
        "FROM flex_entities e WHERE {where_sql} AND NOT EXISTS \
         (SELECT 1 FROM {tbl} v WHERE v.entity_id = e.id AND v.attr_id = {attr})"
    );
    let gate = |first: &str| format!("(SELECT count(*) FROM (SELECT 1 {first} LIMIT {k}) g) < {k}");
    let v_branch = |extra: &str| {
        format!(
            "SELECT {} AS grp, {cols}, v.value AS sv {with_value}{extra} ORDER BY v.value {dir}, e.id ASC LIMIT {k}",
            if desc { 1 } else { 0 }
        )
    };
    let n_branch = |extra: &str| {
        format!(
            "SELECT {} AS grp, {cols}, NULL::{pg} AS sv {without_value}{extra} ORDER BY e.id ASC LIMIT {k}",
            if desc { 0 } else { 1 }
        )
    };
    let (first, second) = if desc {
        (
            n_branch(""),
            v_branch(&format!(" AND {}", gate(&without_value))),
        )
    } else {
        (
            v_branch(""),
            n_branch(&format!(" AND {}", gate(&with_value))),
        )
    };
    format!(
        "SELECT id, created_at, updated_at, doc FROM (({first}) UNION ALL ({second})) u \
         ORDER BY grp, sv {dir}, id ASC LIMIT {limit} OFFSET {offset}"
    )
}

fn check_binds(binds: &[Bind]) -> Result<()> {
    if binds.len() > MAX_BINDS {
        return Err(QueryError::LimitExceeded(format!(
            "operation needs {} values, at most {MAX_BINDS} are supported",
            binds.len()
        )));
    }
    Ok(())
}

fn not_allowed(field: &str, reason: &str) -> QueryError {
    QueryError::FieldNotAllowed {
        field: field.to_string(),
        reason: reason.to_string(),
    }
}

fn val(name: &str, ty: FieldType, v: &Json, sql: &mut Sql) -> Result<String> {
    if v.is_null() {
        return Err(QueryError::InvalidValue {
            field: name.to_string(),
            message: "null is only valid with _null / _nnull".into(),
        });
    }
    Ok(sql.bind(coerce(ty, name, v, Mode::Filter)?))
}

fn like(
    name: &str,
    q: &str,
    case_insensitive: bool,
    v: &Json,
    pre: &str,
    post: &str,
    sql: &mut Sql,
) -> Result<String> {
    let Json::String(s) = v else {
        return Err(QueryError::InvalidValue {
            field: name.to_string(),
            message: "expected a string".into(),
        });
    };
    if s.contains('\0') {
        return Err(QueryError::InvalidValue {
            field: name.to_string(),
            message: "NUL characters are not allowed".into(),
        });
    }
    let ph = sql.bind(Bind::Text(format!("{pre}{}{post}", escape_like(s))));
    let op = if case_insensitive { "ILIKE" } else { "LIKE" };
    Ok(format!("{q} {op} {ph} ESCAPE '!'"))
}

/// The positive operators over the column expression `q`. `guard`: `q` is a
/// `text` value, whose index covers only the first [`TEXT_PREFIX`] characters,
/// so an equality also compares the prefix (a cheap index condition) before the
/// exact comparison.
fn pred(q: &str, name: &str, ty: FieldType, op: &Op, sql: &mut Sql, guard: bool) -> Result<String> {
    let eq = |ph: &str| {
        if guard {
            format!("(left({q}, {TEXT_PREFIX}) = left({ph}, {TEXT_PREFIX}) AND {q} = {ph})")
        } else {
            format!("{q} = {ph}")
        }
    };
    Ok(match op {
        Op::Eq(v) => eq(&val(name, ty, v, sql)?),
        Op::Lt(v) => format!("{q} < {}", val(name, ty, v, sql)?),
        Op::Lte(v) => format!("{q} <= {}", val(name, ty, v, sql)?),
        Op::Gt(v) => format!("{q} > {}", val(name, ty, v, sql)?),
        Op::Gte(v) => format!("{q} >= {}", val(name, ty, v, sql)?),
        Op::Between(a, b) => {
            let a = val(name, ty, a, sql)?;
            let b = val(name, ty, b, sql)?;
            format!("{q} BETWEEN {a} AND {b}")
        }
        Op::In(l) if l.is_empty() => "FALSE".to_string(),
        Op::In(l) => {
            let phs = l
                .iter()
                .map(|v| val(name, ty, v, sql))
                .collect::<Result<Vec<_>>>()?;
            if guard {
                let lefts: Vec<String> = phs
                    .iter()
                    .map(|p| format!("left({p}, {TEXT_PREFIX})"))
                    .collect();
                format!(
                    "(left({q}, {TEXT_PREFIX}) IN ({}) AND {q} IN ({}))",
                    lefts.join(", "),
                    phs.join(", ")
                )
            } else {
                format!("{q} IN ({})", phs.join(", "))
            }
        }
        Op::Contains(v) if ty == FieldType::Json => format!("{q} @> {}", val(name, ty, v, sql)?),
        Op::Contains(v) => like(name, q, false, v, "%", "%", sql)?,
        Op::IContains(v) => like(name, q, true, v, "%", "%", sql)?,
        Op::StartsWith(v) => like(name, q, false, v, "", "%", sql)?,
        Op::IStartsWith(v) => like(name, q, true, v, "", "%", sql)?,
        Op::EndsWith(v) => like(name, q, false, v, "%", "", sql)?,
        Op::Empty(false) => format!("{q} <> ''"),
        // Handled by the caller as negations of the operators above.
        Op::Neq(_) | Op::Nin(_) | Op::IsNull | Op::NotNull | Op::Empty(true) => {
            return Err(QueryError::Internal(format!(
                "operator {} reached the positive compiler",
                op.name()
            )));
        }
    })
}
