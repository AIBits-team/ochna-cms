//! Operation IR -> parameterised SQL.
//!
//! Safety rules, all enforced here:
//!
//! * identifiers (table and column names) only ever come from the validated
//!   [`SchemaSnapshot`], are looked up by name (a name that is not in the
//!   snapshot is an error, never passed through) and are always quoted;
//! * every value, including limit and offset, is a bind parameter (`$n`);
//! * the only literals in the SQL text are constants of this module.
//!
//! SQL shape: rows are converted to JSON inside PostgreSQL with
//! `to_jsonb(record)` over a per-column expression list, so decimals can be
//! rendered as exact strings, timestamps as RFC 3339 UTC and uuids as text.

use ochna_schema::{
    CollectionDef, FieldType, SchemaSnapshot,
    ident::{quote_ident, table_name},
};
use serde_json::Value as Json;

use crate::{
    coerce::{Bind, Mode, coerce, escape_like},
    error::{QueryError, Result},
    filter::{Condition, Filter, Op, VarContext},
    ir::*,
};

/// Most bind parameters PostgreSQL accepts in one statement.
pub const MAX_BINDS: usize = 65_535;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Read,
    Create,
    Update,
    Delete,
}

/// A compiled statement: SQL text with `$n` placeholders and its binds.
/// Every statement returns exactly one column, a JSON object per row.
#[derive(Debug, Clone, PartialEq)]
pub struct Compiled {
    pub kind: OpKind,
    pub sql: String,
    pub binds: Vec<Bind>,
    /// For reads with `total_count`: a `SELECT count(*)` over the same filter.
    pub count: Option<CountQuery>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CountQuery {
    pub sql: String,
    pub binds: Vec<Bind>,
}

/// Validate `op` against `schema`, apply `scope`, substitute `vars` and
/// produce SQL.
pub fn compile(
    schema: &SchemaSnapshot,
    op: &Operation,
    scope: &Scope,
    vars: &VarContext,
) -> Result<Compiled> {
    let name = op.collection();
    let coll = schema
        .collection(name)
        .ok_or_else(|| QueryError::UnknownCollection(name.to_string()))?;
    let cx = Cx {
        coll,
        table: quote_ident(&table_name(&coll.name)),
        scope,
        vars,
    };
    let compiled = match op {
        Operation::Read(o) => cx.read(o)?,
        Operation::Create(o) => cx.create(o)?,
        Operation::Update(o) => cx.update(o)?,
        Operation::Delete(o) => cx.delete(o)?,
    };
    if compiled.binds.len() > MAX_BINDS {
        return Err(QueryError::LimitExceeded(format!(
            "operation needs {} values, at most {MAX_BINDS} are supported",
            compiled.binds.len()
        )));
    }
    Ok(compiled)
}

// ---------------------------------------------------------------------------
// columns
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Col<'a> {
    name: &'a str,
    ty: FieldType,
    nullable: bool,
    system: bool,
}

const SYSTEM: [(&str, FieldType); 3] = [
    ("id", FieldType::Uuid),
    ("created_at", FieldType::Timestamp),
    ("updated_at", FieldType::Timestamp),
];

// ---------------------------------------------------------------------------
// SQL builder
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Sql {
    binds: Vec<Bind>,
}

impl Sql {
    /// Register a bind and return its placeholder expression.
    fn bind(&mut self, b: Bind) -> String {
        self.binds.push(b);
        self.binds[self.binds.len() - 1].placeholder(self.binds.len())
    }
}

struct Cx<'a> {
    coll: &'a CollectionDef,
    /// Quoted physical table name.
    table: String,
    scope: &'a Scope,
    vars: &'a VarContext,
}

impl<'a> Cx<'a> {
    fn col(&self, name: &str) -> Result<Col<'a>> {
        if let Some((n, ty)) = SYSTEM.iter().find(|(n, _)| *n == name) {
            return Ok(Col {
                name: n,
                ty: *ty,
                nullable: false,
                system: true,
            });
        }
        self.coll
            .field(name)
            .map(|f| Col {
                name: &f.name,
                ty: f.field_type,
                nullable: f.nullable,
                system: false,
            })
            .ok_or_else(|| QueryError::UnknownField {
                collection: self.coll.name.clone(),
                field: name.to_string(),
            })
    }

    fn qcol(&self, c: &Col) -> String {
        format!("{}.{}", self.table, quote_ident(c.name))
    }

    // ----- permissions -----

    fn readable(&self, c: &Col) -> bool {
        c.system
            || self
                .scope
                .readable_fields
                .as_ref()
                .is_none_or(|l| l.iter().any(|f| f == c.name))
    }

    fn check_readable(&self, c: &Col) -> Result<()> {
        if self.readable(c) {
            Ok(())
        } else {
            Err(QueryError::not_allowed(c.name, "not readable"))
        }
    }

    fn check_writable(&self, name: &str) -> Result<Col<'a>> {
        let c = self.col(name)?;
        if c.system {
            return Err(QueryError::not_allowed(name, "system column is read-only"));
        }
        let allowed = self
            .scope
            .writable_fields
            .as_ref()
            .is_none_or(|l| l.iter().any(|f| f == name));
        if !allowed {
            return Err(QueryError::not_allowed(name, "not writable"));
        }
        Ok(c)
    }

    /// Readable columns in definition order (system columns first).
    fn readable_columns(&self) -> Vec<Col<'a>> {
        SYSTEM
            .iter()
            .map(|(n, _)| self.col(n).expect("system column"))
            .chain(self.coll.fields.iter().map(|f| Col {
                name: &f.name,
                ty: f.field_type,
                nullable: f.nullable,
                system: false,
            }))
            .filter(|c| self.readable(c))
            .collect()
    }

    // ----- output expression -----

    /// `(SELECT to_jsonb(x) FROM (SELECT <expr> AS "name", ...) x)`
    fn row_expr(&self, cols: &[Col]) -> String {
        let items: Vec<String> = cols
            .iter()
            .map(|c| {
                let q = self.qcol(c);
                let expr = match c.ty {
                    FieldType::Uuid | FieldType::Decimal => format!("{q}::text"),
                    FieldType::Timestamp => format!(
                        "to_char({q} AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
                    ),
                    _ => q,
                };
                format!("{expr} AS {}", quote_ident(c.name))
            })
            .collect();
        format!("(SELECT to_jsonb(x) FROM (SELECT {}) x)", items.join(", "))
    }

    // ----- filters -----

    /// Substitute variables, validate and render. `user_filter`: also enforce
    /// that every referenced field is readable (the scope's own filter is
    /// trusted and may reference fields the caller cannot read).
    fn filter_sql(&self, f: &Filter, sql: &mut Sql, user_filter: bool) -> Result<String> {
        let f = f.substitute(self.vars)?;
        self.node(&f, sql, user_filter)
    }

    fn node(&self, f: &Filter, sql: &mut Sql, user: bool) -> Result<String> {
        Ok(match f {
            Filter::And(v) if v.is_empty() => "TRUE".to_string(),
            Filter::Or(v) if v.is_empty() => "FALSE".to_string(),
            Filter::And(v) => format!("({})", self.join(v, " AND ", sql, user)?),
            Filter::Or(v) => format!("({})", self.join(v, " OR ", sql, user)?),
            Filter::Not(inner) => {
                format!("NOT COALESCE({}, FALSE)", self.node(inner, sql, user)?)
            }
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
        let col = self.col(&c.field)?;
        if user {
            self.check_readable(&col)?;
        }
        check_operator(&col, &c.op)?;
        let q = self.qcol(&col);
        let ty = col.ty;
        let val = |v: &Json, sql: &mut Sql| -> Result<String> {
            if v.is_null() {
                return Err(QueryError::invalid_value(
                    col.name,
                    "null is only valid with _null / _nnull",
                ));
            }
            Ok(sql.bind(coerce(ty, col.name, v, Mode::Filter)?))
        };
        let text = |v: &Json, pre: &str, post: &str, sql: &mut Sql| -> Result<String> {
            let Json::String(s) = v else {
                return Err(QueryError::invalid_value(col.name, "expected a string"));
            };
            if s.contains('\0') {
                return Err(QueryError::invalid_value(
                    col.name,
                    "NUL characters are not allowed",
                ));
            }
            Ok(sql.bind(Bind::Text(format!("{pre}{}{post}", escape_like(s)))))
        };
        Ok(match &c.op {
            Op::Eq(v) => format!("{q} = {}", val(v, sql)?),
            Op::Neq(v) => format!("{q} IS DISTINCT FROM {}", val(v, sql)?),
            Op::Lt(v) => format!("{q} < {}", val(v, sql)?),
            Op::Lte(v) => format!("{q} <= {}", val(v, sql)?),
            Op::Gt(v) => format!("{q} > {}", val(v, sql)?),
            Op::Gte(v) => format!("{q} >= {}", val(v, sql)?),
            Op::In(list) if list.is_empty() => "FALSE".to_string(),
            Op::Nin(list) if list.is_empty() => "TRUE".to_string(),
            Op::In(list) => {
                let ph = list
                    .iter()
                    .map(|v| val(v, sql))
                    .collect::<Result<Vec<_>>>()?;
                format!("{q} IN ({})", ph.join(", "))
            }
            Op::Nin(list) => {
                let ph = list
                    .iter()
                    .map(|v| val(v, sql))
                    .collect::<Result<Vec<_>>>()?;
                format!("COALESCE({q} NOT IN ({}), TRUE)", ph.join(", "))
            }
            Op::IsNull => format!("{q} IS NULL"),
            Op::NotNull => format!("{q} IS NOT NULL"),
            Op::Contains(v) if ty == FieldType::Json => format!("{q} @> {}", val(v, sql)?),
            Op::Contains(v) => format!("{q} LIKE {} ESCAPE '!'", text(v, "%", "%", sql)?),
            Op::IContains(v) => format!("{q} ILIKE {} ESCAPE '!'", text(v, "%", "%", sql)?),
            Op::StartsWith(v) => format!("{q} LIKE {} ESCAPE '!'", text(v, "", "%", sql)?),
            Op::IStartsWith(v) => format!("{q} ILIKE {} ESCAPE '!'", text(v, "", "%", sql)?),
            Op::EndsWith(v) => format!("{q} LIKE {} ESCAPE '!'", text(v, "%", "", sql)?),
            Op::Between(a, b) => {
                let a = val(a, sql)?;
                let b = val(b, sql)?;
                format!("{q} BETWEEN {a} AND {b}")
            }
            Op::Empty(true) => format!("({q} IS NULL OR {q} = '')"),
            Op::Empty(false) => format!("({q} IS NOT NULL AND {q} <> '')"),
        })
    }

    /// WHERE conditions: the optional extra condition, the user filter and the
    /// scope filter, ANDed. Returns `None` when there is nothing to filter on.
    fn where_clause(
        &self,
        extra: Option<String>,
        user: Option<&Filter>,
        sql: &mut Sql,
    ) -> Result<Option<String>> {
        let mut parts = Vec::new();
        parts.extend(extra);
        if let Some(f) = user.filter(|f| !f.is_empty()) {
            parts.push(self.filter_sql(f, sql, true)?);
        }
        if let Some(f) = self.scope.filter.as_ref().filter(|f| !f.is_empty()) {
            parts.push(self.filter_sql(f, sql, false)?);
        }
        Ok((!parts.is_empty()).then(|| parts.join(" AND ")))
    }

    // ----- read -----

    fn read(&self, op: &ReadOp) -> Result<Compiled> {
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

        let cols = match &op.fields {
            None => self.readable_columns(),
            Some(sel) => {
                let mut cols: Vec<Col> = Vec::new();
                for s in sel {
                    match s {
                        FieldSelector::Field(name) => {
                            let c = self.col(name)?;
                            self.check_readable(&c)?;
                            if !cols.iter().any(|x| x.name == c.name) {
                                cols.push(c);
                            }
                        }
                        FieldSelector::Nested { field, .. } => {
                            return Err(QueryError::NotSupported(format!(
                                "selecting fields of related records ('{field}') is not supported yet"
                            )));
                        }
                    }
                }
                if cols.is_empty() {
                    return Err(QueryError::InvalidOperation(
                        "fields must not be empty (omit it to select everything)".into(),
                    ));
                }
                cols
            }
        };

        let mut sql = Sql::default();
        let where_sql = self.where_clause(None, op.filter.as_ref(), &mut sql)?;
        let where_text = where_sql
            .as_ref()
            .map(|w| format!(" WHERE {w}"))
            .unwrap_or_default();
        let where_binds = sql.binds.clone();

        let mut order = Vec::new();
        for s in &op.sort {
            let c = self.col(&s.field)?;
            self.check_readable(&c)?;
            order.push(format!(
                "{} {}",
                self.qcol(&c),
                if s.desc { "DESC" } else { "ASC" }
            ));
        }
        // Deterministic order, so that pagination is stable.
        if !op.sort.iter().any(|s| s.field == "id") {
            order.push(format!("{}.\"id\" ASC", self.table));
        }

        let limit = sql.bind(Bind::I64(i64::from(op.limit)));
        let offset = sql.bind(Bind::I64(offset));
        let text = format!(
            "SELECT {} AS \"row\" FROM {}{where_text} ORDER BY {} LIMIT {limit} OFFSET {offset}",
            self.row_expr(&cols),
            self.table,
            order.join(", ")
        );
        let count = op.total_count.then(|| CountQuery {
            sql: format!("SELECT count(*) FROM {}{where_text}", self.table),
            binds: where_binds,
        });
        Ok(Compiled {
            kind: OpKind::Read,
            sql: text,
            binds: sql.binds,
            count,
        })
    }

    // ----- writes -----

    /// Fully merged record: client values (checked against `writable_fields`)
    /// overridden by the scope's presets.
    fn merged(&self, client: &Record) -> Result<Vec<(Col<'a>, Json)>> {
        let mut out: Vec<(Col<'a>, Json)> = Vec::new();
        for (k, v) in client {
            let c = self.check_writable(k)?;
            out.push((c, v.clone()));
        }
        for (k, v) in &self.scope.presets {
            let c = self.col(k)?;
            if c.system {
                return Err(QueryError::InvalidOperation(format!(
                    "preset for system column '{k}' is not allowed"
                )));
            }
            let v = self.vars.resolve(v)?;
            out.retain(|(x, _)| x.name != c.name);
            out.push((c, v));
        }
        Ok(out)
    }

    fn bind_value(&self, c: &Col, v: &Json, sql: &mut Sql) -> Result<String> {
        if v.is_null() {
            if !c.nullable {
                return Err(QueryError::invalid_value(c.name, "must not be null"));
            }
            return Ok(sql.bind(Bind::Null(c.ty)));
        }
        Ok(sql.bind(coerce(c.ty, c.name, v, Mode::Write)?))
    }

    fn create(&self, op: &CreateOp) -> Result<Compiled> {
        if op.items.is_empty() {
            return Err(QueryError::InvalidOperation(
                "items must contain at least one record".into(),
            ));
        }
        if op.items.len() > MAX_BATCH {
            return Err(QueryError::LimitExceeded(format!(
                "at most {MAX_BATCH} items can be created at once"
            )));
        }
        let rows = op
            .items
            .iter()
            .map(|item| self.merged(item))
            .collect::<Result<Vec<_>>>()?;

        // Required fields must be present in every item.
        for f in &self.coll.fields {
            let required = !f.nullable && f.default.as_ref().is_none_or(|d| d.is_null());
            if required
                && rows
                    .iter()
                    .any(|r| !r.iter().any(|(c, _)| c.name == f.name))
            {
                return Err(QueryError::MissingField(f.name.clone()));
            }
        }

        // Column set: union over all items, in definition order.
        let used: Vec<Col> = self
            .coll
            .fields
            .iter()
            .filter(|f| rows.iter().any(|r| r.iter().any(|(c, _)| c.name == f.name)))
            .map(|f| self.col(&f.name).expect("own field"))
            .collect();

        let mut sql = Sql::default();
        let (col_list, values) = if used.is_empty() {
            // No data at all: every column takes its default.
            let v = vec!["(DEFAULT)".to_string(); rows.len()];
            ("\"id\"".to_string(), v)
        } else {
            let mut values = Vec::new();
            for row in &rows {
                let mut cells = Vec::new();
                for c in &used {
                    match row.iter().find(|(x, _)| x.name == c.name) {
                        Some((_, v)) => cells.push(self.bind_value(c, v, &mut sql)?),
                        None => cells.push("DEFAULT".to_string()),
                    }
                }
                values.push(format!("({})", cells.join(", ")));
            }
            (
                used.iter()
                    .map(|c| quote_ident(c.name))
                    .collect::<Vec<_>>()
                    .join(", "),
                values,
            )
        };
        let text = format!(
            "INSERT INTO {} ({col_list}) VALUES {} RETURNING {} AS \"row\"",
            self.table,
            values.join(", "),
            self.row_expr(&self.readable_columns()),
        );
        Ok(Compiled {
            kind: OpKind::Create,
            sql: text,
            binds: sql.binds,
            count: None,
        })
    }

    fn target_condition(&self, t: &Target, sql: &mut Sql) -> Result<Option<String>> {
        let id = self.qcol(&self.col("id")?);
        Ok(match t {
            Target::Id(u) => Some(format!("{id} = {}", sql.bind(Bind::Uuid(*u)))),
            Target::Ids(ids) => {
                if ids.len() > MAX_BATCH {
                    return Err(QueryError::LimitExceeded(format!(
                        "at most {MAX_BATCH} ids are allowed"
                    )));
                }
                Some(format!(
                    "{id} = ANY({})",
                    sql.bind(Bind::UuidArray(ids.clone()))
                ))
            }
            Target::Filter(f) => {
                if f.is_empty() {
                    return Err(QueryError::InvalidOperation(
                        "a filter target must contain at least one condition".into(),
                    ));
                }
                None
            }
        })
    }

    fn update(&self, op: &UpdateOp) -> Result<Compiled> {
        let merged = self.merged(&op.patch)?;
        if merged.is_empty() {
            return Err(QueryError::InvalidOperation(
                "patch must change at least one field".into(),
            ));
        }
        let mut sql = Sql::default();
        let mut sets = Vec::new();
        for f in &self.coll.fields {
            if let Some((c, v)) = merged.iter().find(|(c, _)| c.name == f.name) {
                let ph = self.bind_value(c, v, &mut sql)?;
                sets.push(format!("{} = {ph}", quote_ident(c.name)));
            }
        }
        sets.push("\"updated_at\" = now()".to_string());

        let extra = self.target_condition(&op.target, &mut sql)?;
        let user = match &op.target {
            Target::Filter(f) => Some(f),
            _ => None,
        };
        let where_sql = self.where_clause(extra, user, &mut sql)?;
        let text = format!(
            "UPDATE {} SET {} WHERE {} RETURNING {} AS \"row\"",
            self.table,
            sets.join(", "),
            where_sql.unwrap_or_else(|| "FALSE".into()),
            self.row_expr(&self.readable_columns()),
        );
        Ok(Compiled {
            kind: OpKind::Update,
            sql: text,
            binds: sql.binds,
            count: None,
        })
    }

    fn delete(&self, op: &DeleteOp) -> Result<Compiled> {
        let mut sql = Sql::default();
        let extra = self.target_condition(&op.target, &mut sql)?;
        let user = match &op.target {
            Target::Filter(f) => Some(f),
            _ => None,
        };
        let where_sql = self.where_clause(extra, user, &mut sql)?;
        let text = format!(
            "DELETE FROM {} WHERE {} RETURNING {} AS \"row\"",
            self.table,
            where_sql.unwrap_or_else(|| "FALSE".into()),
            self.row_expr(&self.readable_columns()),
        );
        Ok(Compiled {
            kind: OpKind::Delete,
            sql: text,
            binds: sql.binds,
            count: None,
        })
    }
}

/// Operator / field type compatibility.
fn check_operator(col: &Col, op: &Op) -> Result<()> {
    check_operator_for(col.name, col.ty, op)
}

/// Whether `op` may be applied to a field named `name` of type `ty`.
///
/// This is the type rule of the filter language, exposed so that other
/// storage backends (the Flex EAV store) apply exactly the same rule as the
/// typed-table compiler.
pub fn check_operator_for(name: &str, ty: FieldType, op: &Op) -> Result<()> {
    use FieldType::*;
    let ordered = matches!(ty, String | Text | Integer | Bigint | Decimal | Timestamp);
    let texty = matches!(ty, String | Text);
    let ok = match op {
        Op::Eq(_) | Op::Neq(_) | Op::IsNull | Op::NotNull => true,
        Op::Lt(_) | Op::Lte(_) | Op::Gt(_) | Op::Gte(_) | Op::Between(..) => ordered,
        Op::In(_) | Op::Nin(_) => ty != Json,
        Op::Contains(_) => texty || ty == Json,
        Op::IContains(_) | Op::StartsWith(_) | Op::IStartsWith(_) | Op::EndsWith(_) => texty,
        Op::Empty(_) => texty,
    };
    if ok {
        Ok(())
    } else {
        Err(QueryError::InvalidOperator(format!(
            "operator {} is not supported for field '{name}' of type {ty}",
            op.name(),
        )))
    }
}

#[cfg(test)]
mod tests {
    use ochna_schema::FieldDef;
    use serde_json::json;
    use uuid::Uuid;

    use super::*;

    fn schema() -> SchemaSnapshot {
        let post = CollectionDef::new(
            "post",
            vec![
                FieldDef::new("title", FieldType::String).not_null(),
                FieldDef::new("body", FieldType::Text),
                FieldDef::new("views", FieldType::Integer),
                FieldDef::new("big", FieldType::Bigint),
                FieldDef::new("price", FieldType::Decimal),
                FieldDef::new("published", FieldType::Boolean),
                FieldDef::new("published_at", FieldType::Timestamp),
                FieldDef::new("author", FieldType::Uuid),
                FieldDef::new("meta", FieldType::Json),
                FieldDef::new("slug", FieldType::String).unique(),
            ],
        );
        let order = CollectionDef::new("order", vec![FieldDef::new("note", FieldType::Text)]);
        SchemaSnapshot::new(1, [post, order])
    }

    fn vars() -> VarContext {
        VarContext::anonymous()
    }

    fn read(v: Json) -> ReadOp {
        let mut m = v;
        m["collection"] = json!("post");
        serde_json::from_value(m).unwrap()
    }

    fn compile_read(v: Json, scope: &Scope) -> Result<Compiled> {
        compile(&schema(), &Operation::Read(read(v)), scope, &vars())
    }

    fn filter_of(filter: Json) -> Result<Compiled> {
        compile_read(json!({"filter": filter}), &Scope::default())
    }

    fn placeholders(sql: &str) -> usize {
        let bytes = sql.as_bytes();
        let mut max = 0;
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'$' {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > i + 1 {
                    max = max.max(sql[i + 1..j].parse::<usize>().unwrap());
                }
                i = j;
            } else {
                i += 1;
            }
        }
        max
    }

    #[test]
    fn plain_read() {
        let c = compile_read(json!({}), &Scope::default()).unwrap();
        assert_eq!(c.kind, OpKind::Read);
        assert!(
            c.sql
                .starts_with("SELECT (SELECT to_jsonb(x) FROM (SELECT ")
        );
        assert!(c.sql.contains("\"c_post\".\"id\"::text AS \"id\""));
        assert!(c.sql.contains("\"c_post\".\"price\"::text AS \"price\""));
        assert!(
            c.sql
                .contains("to_char(\"c_post\".\"created_at\" AT TIME ZONE 'UTC'")
        );
        assert!(
            c.sql
                .contains("FROM \"c_post\" ORDER BY \"c_post\".\"id\" ASC LIMIT $1 OFFSET $2")
        );
        assert_eq!(c.binds, vec![Bind::I64(100), Bind::I64(0)]);
        assert!(c.count.is_none());
    }

    #[test]
    fn table_names_are_quoted_even_for_sql_words() {
        let op = Operation::Read(ReadOp::new("order"));
        let c = compile(&schema(), &op, &Scope::default(), &vars()).unwrap();
        assert!(c.sql.contains("FROM \"c_order\""));
    }

    #[test]
    fn placeholders_match_binds_everywhere() {
        let f = json!({"_and": [
            {"title": {"_in": ["a", "b", "c"]}},
            {"_or": [{"views": {"_between": [1, 5]}}, {"price": {"_gt": "1.5"}}]},
            {"_not": {"body": {"_icontains": "x"}}},
            {"published_at": {"_lte": "2026-01-01T00:00:00Z"}},
            {"id": {"_nin": [Uuid::nil()]}}
        ]});
        let c = compile_read(
            json!({"filter": f, "total_count": true, "limit": 5, "offset": 10}),
            &Scope::default(),
        )
        .unwrap();
        assert_eq!(placeholders(&c.sql), c.binds.len());
        let count = c.count.unwrap();
        assert_eq!(placeholders(&count.sql), count.binds.len());
        assert_eq!(count.binds.len(), c.binds.len() - 2);
        assert!(
            count
                .sql
                .starts_with("SELECT count(*) FROM \"c_post\" WHERE")
        );
        // the limit and offset are the last binds
        assert_eq!(
            &c.binds[c.binds.len() - 2..],
            &[Bind::I64(5), Bind::I64(10)]
        );
    }

    #[test]
    fn every_operator_compiles() {
        let cases = [
            (json!({"title": {"_eq": "x"}}), "= $1"),
            (json!({"title": {"_neq": "x"}}), "IS DISTINCT FROM $1"),
            (json!({"views": {"_lt": 1}}), "< $1"),
            (json!({"views": {"_lte": 1}}), "<= $1"),
            (json!({"views": {"_gt": 1}}), "> $1"),
            (json!({"views": {"_gte": 1}}), ">= $1"),
            (json!({"views": {"_in": [1, 2]}}), "IN ($1, $2)"),
            (
                json!({"views": {"_nin": [1, 2]}}),
                "COALESCE(\"c_post\".\"views\" NOT IN ($1, $2), TRUE)",
            ),
            (json!({"views": {"_null": true}}), "\"views\" IS NULL"),
            (json!({"views": {"_nnull": true}}), "\"views\" IS NOT NULL"),
            (json!({"title": {"_contains": "x"}}), "LIKE $1 ESCAPE '!'"),
            (json!({"title": {"_icontains": "x"}}), "ILIKE $1 ESCAPE '!'"),
            (
                json!({"title": {"_starts_with": "x"}}),
                "LIKE $1 ESCAPE '!'",
            ),
            (
                json!({"title": {"_istarts_with": "x"}}),
                "ILIKE $1 ESCAPE '!'",
            ),
            (json!({"title": {"_ends_with": "x"}}), "LIKE $1 ESCAPE '!'"),
            (json!({"views": {"_between": [1, 2]}}), "BETWEEN $1 AND $2"),
            (json!({"body": {"_empty": true}}), "IS NULL OR"),
            (json!({"meta": {"_contains": {"a": 1}}}), "@> $1"),
        ];
        for (f, needle) in cases {
            let c = filter_of(f.clone()).unwrap_or_else(|e| panic!("{f}: {e}"));
            assert!(c.sql.contains(needle), "{f}\n{}\nmissing {needle}", c.sql);
        }
    }

    #[test]
    fn like_patterns_are_escaped_and_bound() {
        let c = filter_of(json!({"title": {"_contains": "50%_off!"}})).unwrap();
        assert_eq!(c.binds[0], Bind::Text("%50!%!_off!!%".into()));
        let c = filter_of(json!({"title": {"_starts_with": "ab"}})).unwrap();
        assert_eq!(c.binds[0], Bind::Text("ab%".into()));
        let c = filter_of(json!({"title": {"_ends_with": "ab"}})).unwrap();
        assert_eq!(c.binds[0], Bind::Text("%ab".into()));
    }

    #[test]
    fn typed_binds() {
        let u = Uuid::new_v4();
        let c = filter_of(json!({"_and": [
            {"price": "9.90"}, {"published": true}, {"author": u.to_string()},
            {"big": 5}, {"published_at": "2026-01-01T00:00:00+01:00"}, {"meta": {"_eq": {"a": 1}}}
        ]}))
        .unwrap();
        assert_eq!(c.binds[0], Bind::Numeric("9.90".into()));
        assert_eq!(c.binds[1], Bind::Bool(true));
        assert_eq!(c.binds[2], Bind::Uuid(u));
        assert_eq!(c.binds[3], Bind::I64(5));
        assert_eq!(
            c.binds[4],
            Bind::Timestamp("2025-12-31T23:00:00.000000Z".into())
        );
        assert_eq!(c.binds[5], Bind::Json(json!({"a": 1})));
        assert!(c.sql.contains("= CAST($1 AS numeric)"));
        assert!(c.sql.contains("= CAST($5 AS timestamptz)"));
    }

    #[test]
    fn not_and_empty_lists() {
        let c = filter_of(json!({"_not": {"title": "x"}})).unwrap();
        assert!(c.sql.contains("NOT COALESCE("));
        let c = filter_of(json!({"title": {"_in": []}})).unwrap();
        assert!(c.sql.contains("WHERE FALSE"));
        let c = filter_of(json!({"title": {"_nin": []}})).unwrap();
        assert!(c.sql.contains("WHERE TRUE"));
        let c = filter_of(json!({"_or": []})).unwrap();
        assert!(c.sql.contains("WHERE FALSE"));
        let c = filter_of(json!({})).unwrap();
        assert!(!c.sql.contains("WHERE"));
    }

    #[test]
    fn unknown_names_are_rejected() {
        let e = filter_of(json!({"nope": 1})).unwrap_err();
        assert_eq!(e.code(), "unknown_field");
        let e = compile(
            &schema(),
            &Operation::Read(ReadOp::new("nope")),
            &Scope::default(),
            &vars(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "unknown_collection");
        let e = compile_read(json!({"sort": [{"field": "nope"}]}), &Scope::default()).unwrap_err();
        assert_eq!(e.code(), "unknown_field");
        let e = compile_read(json!({"fields": ["nope"]}), &Scope::default()).unwrap_err();
        assert_eq!(e.code(), "unknown_field");
    }

    #[test]
    fn injection_in_names_is_rejected_not_passed_through() {
        for evil in [
            "title\" = 1 OR \"1\"=\"1",
            "title; DROP TABLE c_post",
            "c_post.title",
            "\"; --",
            "title\0",
            "",
        ] {
            assert_eq!(
                filter_of(json!({ evil: 1 })).unwrap_err().code(),
                "unknown_field",
                "{evil:?}"
            );
            assert_eq!(
                compile_read(json!({"sort": [{"field": evil}]}), &Scope::default())
                    .unwrap_err()
                    .code(),
                "unknown_field"
            );
            assert_eq!(
                compile_read(json!({"fields": [evil]}), &Scope::default())
                    .unwrap_err()
                    .code(),
                "unknown_field"
            );
        }
        let op = Operation::Read(ReadOp::new("post\"; DROP TABLE c_post; --"));
        assert_eq!(
            compile(&schema(), &op, &Scope::default(), &vars())
                .unwrap_err()
                .code(),
            "unknown_collection"
        );
    }

    #[test]
    fn injection_in_values_is_only_ever_a_bind() {
        let evil = "x'; DROP TABLE c_post; --";
        let c = filter_of(json!({"_or": [
            {"title": evil},
            {"title": {"_contains": evil}},
            {"title": {"_in": [evil]}},
            {"title": {"_between": [evil, evil]}}
        ]}))
        .unwrap();
        assert!(!c.sql.contains("DROP"));
        assert!(!c.sql.contains(evil));
        assert!(
            c.binds
                .iter()
                .any(|b| matches!(b, Bind::Text(s) if s.contains("DROP")))
        );
        // and in writes
        let op = Operation::Create(CreateOp {
            collection: "post".into(),
            items: vec![
                json!({"title": evil, "body": evil})
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
        });
        let c = compile(&schema(), &op, &Scope::default(), &vars()).unwrap();
        assert!(!c.sql.contains("DROP"));
        assert_eq!(c.binds.len(), 2);
    }

    #[test]
    fn invalid_operators_for_type() {
        for f in [
            json!({"published": {"_gt": true}}),
            json!({"author": {"_lt": "x"}}),
            json!({"meta": {"_in": [1]}}),
            json!({"views": {"_contains": 1}}),
            json!({"views": {"_empty": true}}),
            json!({"price": {"_icontains": "1"}}),
            json!({"meta": {"_starts_with": "a"}}),
            json!({"published_at": {"_ends_with": "a"}}),
        ] {
            let e = filter_of(f.clone()).unwrap_err();
            assert_eq!(e.code(), "invalid_operator", "{f}");
        }
    }

    #[test]
    fn invalid_values_for_type() {
        for f in [
            json!({"views": "abc"}),
            json!({"views": 1.5}),
            json!({"published": "maybe"}),
            json!({"price": "1e5"}),
            json!({"author": "not-a-uuid"}),
            json!({"published_at": "yesterday"}),
            json!({"title": 5}),
            json!({"title": {"_contains": 5}}),
            json!({"views": {"_in": [1, "x"]}}),
            json!({"views": {"_between": [1, null]}}),
            json!({"title": {"_eq": ["a"]}}),
        ] {
            let e = filter_of(f.clone()).unwrap_err();
            assert_eq!(e.code(), "invalid_value", "{f}");
        }
    }

    #[test]
    fn system_columns_are_filterable_and_sortable() {
        let c = compile_read(
            json!({
                "filter": {"created_at": {"_gte": "2026-01-01T00:00:00Z"}, "id": {"_in": [Uuid::nil()]}},
                "sort": [{"field": "updated_at", "desc": true}]
            }),
            &Scope::default(),
        )
        .unwrap();
        assert!(
            c.sql
                .contains("ORDER BY \"c_post\".\"updated_at\" DESC, \"c_post\".\"id\" ASC")
        );
        assert!(c.binds.contains(&Bind::Uuid(Uuid::nil())));
        // sorting by id explicitly does not add a second id key
        let c = compile_read(
            json!({"sort": [{"field": "id", "desc": true}]}),
            &Scope::default(),
        )
        .unwrap();
        assert!(c.sql.contains("ORDER BY \"c_post\".\"id\" DESC LIMIT"));
    }

    #[test]
    fn limits() {
        assert_eq!(
            compile_read(json!({"limit": 1001}), &Scope::default())
                .unwrap_err()
                .code(),
            "limit_exceeded"
        );
        compile_read(json!({"limit": 1000}), &Scope::default()).unwrap();
        compile_read(json!({"limit": 0}), &Scope::default()).unwrap();
        let sorts: Vec<Json> = (0..17).map(|_| json!({"field": "title"})).collect();
        assert_eq!(
            compile_read(json!({"sort": sorts}), &Scope::default())
                .unwrap_err()
                .code(),
            "limit_exceeded"
        );
        assert_eq!(
            compile_read(json!({"offset": u64::MAX}), &Scope::default())
                .unwrap_err()
                .code(),
            "limit_exceeded"
        );
    }

    #[test]
    fn field_selection() {
        let c = compile_read(
            json!({"fields": ["title", "id", "title"]}),
            &Scope::default(),
        )
        .unwrap();
        assert!(
            c.sql
                .contains("AS \"title\", \"c_post\".\"id\"::text AS \"id\")")
        );
        assert_eq!(c.sql.matches("AS \"title\"").count(), 1);
        assert!(!c.sql.contains("\"body\""));
        let e = compile_read(json!({"fields": []}), &Scope::default()).unwrap_err();
        assert_eq!(e.code(), "invalid_operation");
        let e =
            compile_read(json!({"fields": [{"author": ["name"]}]}), &Scope::default()).unwrap_err();
        assert_eq!(e.code(), "not_supported");
    }

    // ----- scope -----

    fn scope(v: Json) -> Scope {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn scope_filter_is_anded_into_where() {
        let s = scope(json!({"filter": {"published": true}}));
        let c = compile_read(json!({"filter": {"title": "x"}}), &s).unwrap();
        assert!(
            c.sql
                .contains("WHERE \"c_post\".\"title\" = $1 AND \"c_post\".\"published\" = $2")
        );
        assert_eq!(c.binds[..2], [Bind::Text("x".into()), Bind::Bool(true)]);
        // the count query carries the scope too
        let c = compile_read(json!({"total_count": true}), &s).unwrap();
        assert!(c.count.unwrap().sql.contains("\"published\" = $1"));
        // scope-only
        let c = compile_read(json!({}), &s).unwrap();
        assert!(c.sql.contains("WHERE \"c_post\".\"published\" = $1"));
    }

    #[test]
    fn scope_variables_are_substituted() {
        let s = scope(json!({"filter": {"author": "$CURRENT_USER"}}));
        let u = Uuid::new_v4();
        let c = compile(
            &schema(),
            &Operation::Read(read(json!({}))),
            &s,
            &VarContext::for_user(u, None),
        )
        .unwrap();
        assert_eq!(c.binds[0], Bind::Uuid(u));
        // no user -> error at compile
        let e = compile_read(json!({}), &s).unwrap_err();
        assert_eq!(e.code(), "unresolved_variable");
        // user filters may use variables too
        let e = compile_read(
            json!({"filter": {"author": "$CURRENT_ROLE"}}),
            &Scope::default(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "unresolved_variable");
        let c = compile_read(
            json!({"filter": {"published_at": {"_lt": "$NOW"}}}),
            &Scope::default(),
        )
        .unwrap();
        assert!(matches!(c.binds[0], Bind::Timestamp(_)));
    }

    #[test]
    fn readable_fields_restrict_selection() {
        let s = scope(json!({"readable_fields": ["title", "views"]}));
        let c = compile_read(json!({}), &s).unwrap();
        assert!(c.sql.contains("AS \"title\"") && c.sql.contains("AS \"views\""));
        assert!(c.sql.contains("AS \"id\"") && c.sql.contains("AS \"created_at\""));
        assert!(!c.sql.contains("\"body\"") && !c.sql.contains("\"price\""));
        let e = compile_read(json!({"fields": ["title", "body"]}), &s).unwrap_err();
        assert_eq!(e.code(), "field_not_allowed");
        compile_read(json!({"fields": ["title", "id"]}), &s).unwrap();
    }

    #[test]
    fn non_readable_fields_cannot_be_probed_via_filter_or_sort() {
        let s = scope(json!({"readable_fields": ["title"]}));
        let e = compile_read(json!({"filter": {"body": {"_contains": "secret"}}}), &s).unwrap_err();
        assert_eq!(e.code(), "field_not_allowed");
        let e = compile_read(json!({"sort": [{"field": "body"}]}), &s).unwrap_err();
        assert_eq!(e.code(), "field_not_allowed");
        // the trusted scope filter itself may use hidden fields
        let s = scope(json!({"readable_fields": ["title"], "filter": {"published": true}}));
        compile_read(json!({}), &s).unwrap();
    }

    // ----- create -----

    fn create(items: Json) -> Operation {
        serde_json::from_value(json!({"op": "create", "collection": "post", "items": items}))
            .unwrap()
    }

    #[test]
    fn single_and_bulk_insert() {
        let c = compile(
            &schema(),
            &create(
                json!([{"title": "a", "views": 1}, {"title": "b"}, {"title": "c", "views": null}]),
            ),
            &Scope::default(),
            &vars(),
        )
        .unwrap();
        assert_eq!(c.kind, OpKind::Create);
        assert!(c.sql.starts_with(
            "INSERT INTO \"c_post\" (\"title\", \"views\") VALUES ($1, $2), ($3, DEFAULT), ($4, $5) RETURNING"
        ), "{}", c.sql);
        assert_eq!(
            c.binds,
            vec![
                Bind::Text("a".into()),
                Bind::I64(1),
                Bind::Text("b".into()),
                Bind::Text("c".into()),
                Bind::Null(FieldType::Integer),
            ]
        );
        assert_eq!(placeholders(&c.sql), c.binds.len());
    }

    #[test]
    fn insert_with_no_data_uses_defaults() {
        let schema = SchemaSnapshot::new(
            1,
            [CollectionDef::new(
                "t",
                vec![FieldDef::new("a", FieldType::Text)],
            )],
        );
        let op: Operation =
            serde_json::from_value(json!({"op": "create", "collection": "t", "items": [{}, {}]}))
                .unwrap();
        let c = compile(&schema, &op, &Scope::default(), &vars()).unwrap();
        assert!(
            c.sql
                .starts_with("INSERT INTO \"c_t\" (\"id\") VALUES (DEFAULT), (DEFAULT) RETURNING")
        );
        assert!(c.binds.is_empty());
    }

    #[test]
    fn create_validation() {
        let s = Scope::default();
        let code = |items: Json| {
            compile(&schema(), &create(items), &s, &vars())
                .unwrap_err()
                .code()
        };
        assert_eq!(code(json!([])), "invalid_operation");
        assert_eq!(code(json!([{"body": "no title"}])), "missing_field");
        assert_eq!(
            code(json!([{"title": "a"}, {"body": "x"}])),
            "missing_field"
        );
        assert_eq!(code(json!([{"title": null}])), "invalid_value");
        assert_eq!(code(json!([{"title": "a", "nope": 1}])), "unknown_field");
        assert_eq!(code(json!([{"title": "a", "views": "x"}])), "invalid_value");
        assert_eq!(code(json!([{"title": "a".repeat(256)}])), "invalid_value");
        assert_eq!(
            code(json!([{"title": "a", "views": 3_000_000_000_i64}])),
            "invalid_value"
        );
        // system columns are never writable
        for sys in ["id", "created_at", "updated_at"] {
            assert_eq!(
                code(json!([{"title": "a", sys: null}])),
                "field_not_allowed",
                "{sys}"
            );
        }
        let many: Vec<Json> = (0..=MAX_BATCH).map(|_| json!({"title": "a"})).collect();
        assert_eq!(code(Json::Array(many)), "limit_exceeded");
    }

    #[test]
    fn bind_count_is_capped() {
        // 100 text fields x 1000 items = 100k binds > 65535
        let fields: Vec<FieldDef> = (0..100)
            .map(|i| FieldDef::new(format!("f{i}"), FieldType::Text))
            .collect();
        let schema = SchemaSnapshot::new(1, [CollectionDef::new("wide", fields)]);
        let item: serde_json::Map<String, Json> =
            (0..100).map(|i| (format!("f{i}"), json!("x"))).collect();
        let mut op = CreateOp {
            collection: "wide".into(),
            items: vec![item; MAX_BATCH],
        };
        let e = compile(
            &schema,
            &Operation::Create(op.clone()),
            &Scope::default(),
            &vars(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "limit_exceeded");
        op.items.truncate(600);
        let c = compile(&schema, &Operation::Create(op), &Scope::default(), &vars()).unwrap();
        assert_eq!(c.binds.len(), 60_000);
    }

    #[test]
    fn writable_fields_and_presets() {
        let s = scope(json!({
            "writable_fields": ["title"],
            "presets": {"author": "$CURRENT_USER", "published": false}
        }));
        let u = Uuid::new_v4();
        let v = VarContext::for_user(u, None);
        let c = compile(&schema(), &create(json!([{"title": "a"}])), &s, &v).unwrap();
        assert!(
            c.sql.contains("(\"title\", \"published\", \"author\")"),
            "{}",
            c.sql
        );
        assert_eq!(
            c.binds,
            vec![Bind::Text("a".into()), Bind::Bool(false), Bind::Uuid(u)]
        );
        // non-writable client field rejected, even though a preset covers another one
        let e = compile(
            &schema(),
            &create(json!([{"title": "a", "body": "x"}])),
            &s,
            &v,
        )
        .unwrap_err();
        assert_eq!(e.code(), "field_not_allowed");
        // a client value for a preset field is rejected when not writable...
        let e = compile(
            &schema(),
            &create(json!([{"title": "a", "author": Uuid::nil()}])),
            &s,
            &v,
        )
        .unwrap_err();
        assert_eq!(e.code(), "field_not_allowed");
        // ...and overridden when writable
        let s2 = scope(json!({"presets": {"author": "$CURRENT_USER"}}));
        let c = compile(
            &schema(),
            &create(json!([{"title": "a", "author": Uuid::nil()}])),
            &s2,
            &v,
        )
        .unwrap();
        assert_eq!(c.binds[1], Bind::Uuid(u));
        assert_eq!(c.binds.len(), 2);
        // unresolved variable in a preset
        let e = compile(&schema(), &create(json!([{"title": "a"}])), &s, &vars()).unwrap_err();
        assert_eq!(e.code(), "unresolved_variable");
        // a preset can satisfy a required field
        let s3 = scope(json!({"presets": {"title": "forced"}}));
        compile(&schema(), &create(json!([{}])), &s3, &vars()).unwrap();
        // presets on unknown or system fields are a configuration error
        let bad = scope(json!({"presets": {"nope": 1}}));
        assert_eq!(
            compile(&schema(), &create(json!([{"title": "a"}])), &bad, &vars())
                .unwrap_err()
                .code(),
            "unknown_field"
        );
        let bad = scope(json!({"presets": {"id": "x"}}));
        assert_eq!(
            compile(&schema(), &create(json!([{"title": "a"}])), &bad, &vars())
                .unwrap_err()
                .code(),
            "invalid_operation"
        );
    }

    // ----- update / delete -----

    fn update(target: Json, patch: Json) -> Operation {
        serde_json::from_value(
            json!({"op": "update", "collection": "post", "target": target, "patch": patch}),
        )
        .unwrap()
    }
    fn delete(target: Json) -> Operation {
        serde_json::from_value(json!({"op": "delete", "collection": "post", "target": target}))
            .unwrap()
    }

    #[test]
    fn update_by_id_sets_updated_at_and_ands_scope() {
        let id = Uuid::new_v4();
        let s = scope(json!({"filter": {"published": true}}));
        let c = compile(
            &schema(),
            &update(json!({"id": id}), json!({"title": "n", "views": 3})),
            &s,
            &vars(),
        )
        .unwrap();
        assert_eq!(c.kind, OpKind::Update);
        assert!(c.sql.starts_with(
            "UPDATE \"c_post\" SET \"title\" = $1, \"views\" = $2, \"updated_at\" = now() WHERE \"c_post\".\"id\" = $3 AND \"c_post\".\"published\" = $4 RETURNING"
        ), "{}", c.sql);
        assert_eq!(c.binds[2], Bind::Uuid(id));
        assert_eq!(placeholders(&c.sql), c.binds.len());
    }

    #[test]
    fn update_targets() {
        let ids = vec![Uuid::new_v4(), Uuid::new_v4()];
        let c = compile(
            &schema(),
            &update(json!({"ids": ids}), json!({"title": "n"})),
            &Scope::default(),
            &vars(),
        )
        .unwrap();
        assert!(c.sql.contains("\"id\" = ANY($2)"));
        assert_eq!(c.binds[1], Bind::UuidArray(ids));
        let c = compile(
            &schema(),
            &update(
                json!({"filter": {"views": {"_lt": 5}}}),
                json!({"title": "n"}),
            ),
            &Scope::default(),
            &vars(),
        )
        .unwrap();
        assert!(c.sql.contains("WHERE \"c_post\".\"views\" < $2"));
    }

    #[test]
    fn update_validation() {
        let s = Scope::default();
        let id = Uuid::new_v4();
        let code = |t: Json, p: Json| {
            compile(&schema(), &update(t, p), &s, &vars())
                .unwrap_err()
                .code()
        };
        assert_eq!(code(json!({"id": id}), json!({})), "invalid_operation");
        assert_eq!(
            code(json!({"filter": {}}), json!({"title": "x"})),
            "invalid_operation"
        );
        assert_eq!(
            code(json!({"id": id}), json!({"title": null})),
            "invalid_value"
        );
        assert_eq!(
            code(json!({"id": id}), json!({"id": id})),
            "field_not_allowed"
        );
        assert_eq!(code(json!({"id": id}), json!({"nope": 1})), "unknown_field");
        let many: Vec<Uuid> = (0..=MAX_BATCH).map(|_| Uuid::nil()).collect();
        assert_eq!(
            code(json!({"ids": many}), json!({"title": "x"})),
            "limit_exceeded"
        );
        // nullable fields accept null
        compile(
            &schema(),
            &update(json!({"id": id}), json!({"body": null})),
            &s,
            &vars(),
        )
        .unwrap();
        // writable_fields apply to patches
        let ro = scope(json!({"writable_fields": ["body"]}));
        let e = compile(
            &schema(),
            &update(json!({"id": id}), json!({"title": "x"})),
            &ro,
            &vars(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "field_not_allowed");
        // filter targets may not probe hidden fields
        let hidden = scope(json!({"readable_fields": ["title"]}));
        let e = compile(
            &schema(),
            &update(json!({"filter": {"body": "x"}}), json!({"title": "x"})),
            &hidden,
            &vars(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "field_not_allowed");
    }

    #[test]
    fn update_with_only_presets_is_allowed() {
        let s = scope(json!({"presets": {"published": false}}));
        let c = compile(
            &schema(),
            &update(json!({"id": Uuid::nil()}), json!({})),
            &s,
            &vars(),
        )
        .unwrap();
        assert!(
            c.sql
                .contains("SET \"published\" = $1, \"updated_at\" = now()")
        );
    }

    #[test]
    fn delete_compiles_with_scope() {
        let s = scope(json!({"filter": {"author": "$CURRENT_USER"}}));
        let u = Uuid::new_v4();
        let id = Uuid::new_v4();
        let c = compile(
            &schema(),
            &delete(json!({"id": id})),
            &s,
            &VarContext::for_user(u, None),
        )
        .unwrap();
        assert!(c.sql.starts_with(
            "DELETE FROM \"c_post\" WHERE \"c_post\".\"id\" = $1 AND \"c_post\".\"author\" = $2 RETURNING"
        ));
        assert_eq!(c.binds, vec![Bind::Uuid(id), Bind::Uuid(u)]);
        let e = compile(
            &schema(),
            &delete(json!({"filter": {}})),
            &Scope::default(),
            &vars(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "invalid_operation");
        let c = compile(
            &schema(),
            &delete(json!({"filter": {"views": 0}})),
            &Scope::default(),
            &vars(),
        )
        .unwrap();
        assert!(c.sql.contains("WHERE \"c_post\".\"views\" = $1 RETURNING"));
    }

    #[test]
    fn returning_respects_readable_fields() {
        let s = scope(json!({"readable_fields": ["title"]}));
        let c = compile(&schema(), &delete(json!({"id": Uuid::nil()})), &s, &vars()).unwrap();
        assert!(!c.sql.contains("\"body\""));
        assert!(c.sql.contains("AS \"title\""));
    }
}
