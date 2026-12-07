//! The filter language: a typed AST, its JSON form, and dynamic variables.
//!
//! The AST is *syntactic*: it knows operators and operand shapes (a list for
//! `_in`, exactly two values for `_between`, a boolean for `_null`) but not
//! field types. Validation and coercion against a schema happens in the
//! compiler, so a filter can be parsed, stored (for example in a permission
//! rule) and inspected without a snapshot.

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value as Json};
use uuid::Uuid;

use crate::error::{QueryError, Result};

/// Maximum nesting of `_and` / `_or` / `_not` (the top-level object is depth 1).
pub const MAX_FILTER_DEPTH: usize = 16;
/// Maximum number of nodes (operators plus logical groups) in one filter.
pub const MAX_FILTER_CONDITIONS: usize = 500;
/// Maximum number of values in an `_in` / `_nin` list.
pub const MAX_IN_VALUES: usize = 1000;

/// Reserved dynamic variables usable as a whole string value.
pub const VAR_CURRENT_USER: &str = "$CURRENT_USER";
pub const VAR_CURRENT_ROLE: &str = "$CURRENT_ROLE";
pub const VAR_NOW: &str = "$NOW";

/// Values for the dynamic variables.
#[derive(Debug, Clone)]
pub struct VarContext {
    pub user_id: Option<Uuid>,
    pub role_id: Option<Uuid>,
    pub now: DateTime<Utc>,
}

impl VarContext {
    /// No user, no role, `now` = the current time.
    pub fn anonymous() -> Self {
        VarContext {
            user_id: None,
            role_id: None,
            now: Utc::now(),
        }
    }

    pub fn for_user(user_id: Uuid, role_id: Option<Uuid>) -> Self {
        VarContext {
            user_id: Some(user_id),
            role_id,
            now: Utc::now(),
        }
    }

    /// Resolve `v` if it is exactly one of the reserved variable names;
    /// any other value is returned unchanged.
    pub fn resolve(&self, v: &Json) -> Result<Json> {
        let Json::String(s) = v else {
            return Ok(v.clone());
        };
        let missing = |name: &str| QueryError::UnresolvedVariable(name.to_string());
        Ok(match s.as_str() {
            VAR_CURRENT_USER => Json::String(
                self.user_id
                    .ok_or_else(|| missing(VAR_CURRENT_USER))?
                    .to_string(),
            ),
            VAR_CURRENT_ROLE => Json::String(
                self.role_id
                    .ok_or_else(|| missing(VAR_CURRENT_ROLE))?
                    .to_string(),
            ),
            VAR_NOW => Json::String(self.now.to_rfc3339_opts(SecondsFormat::Micros, true)),
            _ => v.clone(),
        })
    }
}

impl Default for VarContext {
    fn default() -> Self {
        Self::anonymous()
    }
}

/// A filter expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    /// All must match. An empty `And` matches everything.
    And(Vec<Filter>),
    /// At least one must match. An empty `Or` matches nothing.
    Or(Vec<Filter>),
    /// Rows for which the inner filter does not match (two-valued: rows where
    /// the inner condition is NULL/unknown count as "not matching" and are
    /// therefore returned).
    Not(Box<Filter>),
    Cond(Condition),
}

/// `field <op> operand`.
#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    pub field: String,
    pub op: Op,
}

/// Comparison operators. Operands are raw JSON until the compiler coerces them
/// to the field's type.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Eq(Json),
    Neq(Json),
    Lt(Json),
    Lte(Json),
    Gt(Json),
    Gte(Json),
    In(Vec<Json>),
    Nin(Vec<Json>),
    /// `_null: true` (and `_nnull: false`, `_eq: null`, shorthand `null`).
    IsNull,
    /// `_nnull: true` (and `_null: false`, `_neq: null`).
    NotNull,
    Contains(Json),
    IContains(Json),
    StartsWith(Json),
    IStartsWith(Json),
    EndsWith(Json),
    Between(Json, Json),
    /// `true`: NULL or empty string; `false`: neither.
    Empty(bool),
}

impl Op {
    /// The JSON operator name, for example `_eq`.
    pub fn name(&self) -> &'static str {
        match self {
            Op::Eq(_) => "_eq",
            Op::Neq(_) => "_neq",
            Op::Lt(_) => "_lt",
            Op::Lte(_) => "_lte",
            Op::Gt(_) => "_gt",
            Op::Gte(_) => "_gte",
            Op::In(_) => "_in",
            Op::Nin(_) => "_nin",
            Op::IsNull => "_null",
            Op::NotNull => "_nnull",
            Op::Contains(_) => "_contains",
            Op::IContains(_) => "_icontains",
            Op::StartsWith(_) => "_starts_with",
            Op::IStartsWith(_) => "_istarts_with",
            Op::EndsWith(_) => "_ends_with",
            Op::Between(..) => "_between",
            Op::Empty(_) => "_empty",
        }
    }

    fn operand_json(&self) -> Json {
        match self {
            Op::Eq(v)
            | Op::Neq(v)
            | Op::Lt(v)
            | Op::Lte(v)
            | Op::Gt(v)
            | Op::Gte(v)
            | Op::Contains(v)
            | Op::IContains(v)
            | Op::StartsWith(v)
            | Op::IStartsWith(v)
            | Op::EndsWith(v) => v.clone(),
            Op::In(v) | Op::Nin(v) => Json::Array(v.clone()),
            Op::IsNull | Op::NotNull => Json::Bool(true),
            Op::Between(a, b) => Json::Array(vec![a.clone(), b.clone()]),
            Op::Empty(b) => Json::Bool(*b),
        }
    }

    fn try_map(&self, f: &mut impl FnMut(&Json) -> Result<Json>) -> Result<Op> {
        Ok(match self {
            Op::Eq(v) => Op::Eq(f(v)?),
            Op::Neq(v) => Op::Neq(f(v)?),
            Op::Lt(v) => Op::Lt(f(v)?),
            Op::Lte(v) => Op::Lte(f(v)?),
            Op::Gt(v) => Op::Gt(f(v)?),
            Op::Gte(v) => Op::Gte(f(v)?),
            Op::In(l) => Op::In(l.iter().map(&mut *f).collect::<Result<_>>()?),
            Op::Nin(l) => Op::Nin(l.iter().map(&mut *f).collect::<Result<_>>()?),
            Op::Contains(v) => Op::Contains(f(v)?),
            Op::IContains(v) => Op::IContains(f(v)?),
            Op::StartsWith(v) => Op::StartsWith(f(v)?),
            Op::IStartsWith(v) => Op::IStartsWith(f(v)?),
            Op::EndsWith(v) => Op::EndsWith(f(v)?),
            Op::Between(a, b) => Op::Between(f(a)?, f(b)?),
            Op::IsNull => Op::IsNull,
            Op::NotNull => Op::NotNull,
            Op::Empty(b) => Op::Empty(*b),
        })
    }
}

// ---------------------------------------------------------------------------
// parsing
// ---------------------------------------------------------------------------

struct Parser {
    nodes: usize,
}

impl Parser {
    fn bump(&mut self) -> Result<()> {
        self.nodes += 1;
        if self.nodes > MAX_FILTER_CONDITIONS {
            return Err(QueryError::TooManyConditions {
                max: MAX_FILTER_CONDITIONS,
            });
        }
        Ok(())
    }

    fn object(&mut self, v: &Json, depth: usize) -> Result<Filter> {
        if depth > MAX_FILTER_DEPTH {
            return Err(QueryError::FilterTooDeep {
                max: MAX_FILTER_DEPTH,
            });
        }
        let Json::Object(map) = v else {
            return Err(QueryError::InvalidFilter(format!(
                "expected an object, got {}",
                kind(v)
            )));
        };
        let mut parts = Vec::new();
        for (key, val) in map {
            if let Some(op) = key.strip_prefix('_') {
                self.bump()?;
                match op {
                    "and" | "or" => {
                        let Json::Array(items) = val else {
                            return Err(QueryError::InvalidFilter(format!(
                                "'{key}' expects an array of filters"
                            )));
                        };
                        let children = items
                            .iter()
                            .map(|c| self.object(c, depth + 1))
                            .collect::<Result<Vec<_>>>()?;
                        parts.push(if op == "and" {
                            Filter::And(children)
                        } else {
                            Filter::Or(children)
                        });
                    }
                    "not" => {
                        parts.push(Filter::Not(Box::new(self.object(val, depth + 1)?)));
                    }
                    _ => {
                        return Err(QueryError::InvalidOperator(format!(
                            "unknown logical operator '{key}' (expected _and, _or or _not; \
                             field names starting with '_' are not allowed)"
                        )));
                    }
                }
            } else {
                self.field(key, val, &mut parts)?;
            }
        }
        Ok(match parts.len() {
            1 => parts.pop().expect("one part"),
            _ => Filter::And(parts),
        })
    }

    fn field(&mut self, field: &str, val: &Json, out: &mut Vec<Filter>) -> Result<()> {
        let mut push = |this: &mut Self, op: Op| -> Result<()> {
            this.bump()?;
            out.push(Filter::Cond(Condition {
                field: field.to_string(),
                op,
            }));
            Ok(())
        };
        match val {
            Json::Object(ops) => {
                if ops.is_empty() {
                    return Err(QueryError::InvalidFilter(format!(
                        "field '{field}' has an empty operator object"
                    )));
                }
                for (name, operand) in ops {
                    let op = parse_op(field, name, operand)?;
                    push(self, op)?;
                }
                Ok(())
            }
            Json::Array(_) => Err(QueryError::InvalidFilter(format!(
                "field '{field}': shorthand value must not be an array (use _in)"
            ))),
            Json::Null => push(self, Op::IsNull),
            scalar => push(self, Op::Eq(scalar.clone())),
        }
    }
}

fn kind(v: &Json) -> &'static str {
    match v {
        Json::Null => "null",
        Json::Bool(_) => "a boolean",
        Json::Number(_) => "a number",
        Json::String(_) => "a string",
        Json::Array(_) => "an array",
        Json::Object(_) => "an object",
    }
}

fn parse_bool(field: &str, name: &str, v: &Json) -> Result<bool> {
    match v {
        Json::Bool(b) => Ok(*b),
        Json::String(s) if s == "true" => Ok(true),
        Json::String(s) if s == "false" => Ok(false),
        _ => Err(QueryError::InvalidFilter(format!(
            "field '{field}': {name} expects true or false"
        ))),
    }
}

fn parse_list(field: &str, name: &str, v: &Json) -> Result<Vec<Json>> {
    let Json::Array(items) = v else {
        return Err(QueryError::InvalidFilter(format!(
            "field '{field}': {name} expects an array"
        )));
    };
    if items.len() > MAX_IN_VALUES {
        return Err(QueryError::LimitExceeded(format!(
            "field '{field}': {name} accepts at most {MAX_IN_VALUES} values"
        )));
    }
    Ok(items.clone())
}

fn parse_op(field: &str, name: &str, v: &Json) -> Result<Op> {
    let scalar = || v.clone();
    Ok(match name {
        "_eq" if v.is_null() => Op::IsNull,
        "_neq" if v.is_null() => Op::NotNull,
        "_eq" => Op::Eq(scalar()),
        "_neq" => Op::Neq(scalar()),
        "_lt" => Op::Lt(scalar()),
        "_lte" => Op::Lte(scalar()),
        "_gt" => Op::Gt(scalar()),
        "_gte" => Op::Gte(scalar()),
        "_in" => Op::In(parse_list(field, name, v)?),
        "_nin" => Op::Nin(parse_list(field, name, v)?),
        "_null" => {
            if parse_bool(field, name, v)? {
                Op::IsNull
            } else {
                Op::NotNull
            }
        }
        "_nnull" => {
            if parse_bool(field, name, v)? {
                Op::NotNull
            } else {
                Op::IsNull
            }
        }
        "_contains" => Op::Contains(scalar()),
        "_icontains" => Op::IContains(scalar()),
        "_starts_with" => Op::StartsWith(scalar()),
        "_istarts_with" => Op::IStartsWith(scalar()),
        "_ends_with" => Op::EndsWith(scalar()),
        "_between" => match v {
            Json::Array(a) if a.len() == 2 => Op::Between(a[0].clone(), a[1].clone()),
            _ => {
                return Err(QueryError::InvalidFilter(format!(
                    "field '{field}': _between expects an array of exactly 2 values"
                )));
            }
        },
        "_empty" => Op::Empty(parse_bool(field, name, v)?),
        other => {
            return Err(QueryError::InvalidOperator(format!(
                "unknown operator '{}' on field '{field}'{}",
                other.escape_debug(),
                if other.starts_with('_') {
                    ""
                } else {
                    " (operators start with '_'; nested relation filters are not supported yet)"
                }
            )));
        }
    })
}

impl Filter {
    /// Parse the JSON form. Enforces the depth and size limits.
    pub fn from_json(v: &Json) -> Result<Filter> {
        Parser { nodes: 0 }.object(v, 1)
    }

    /// The canonical JSON form (`from_json(to_json(f)) == f`).
    pub fn to_json(&self) -> Json {
        match self {
            Filter::And(v) => single("_and", Json::Array(v.iter().map(Filter::to_json).collect())),
            Filter::Or(v) => single("_or", Json::Array(v.iter().map(Filter::to_json).collect())),
            Filter::Not(f) => single("_not", f.to_json()),
            Filter::Cond(c) => {
                let mut inner = Map::new();
                inner.insert(c.op.name().to_string(), c.op.operand_json());
                single(&c.field, Json::Object(inner))
            }
        }
    }

    /// `a AND b`, flattening nested `And`s and dropping trivially-true parts.
    pub fn and(a: Option<Filter>, b: Option<Filter>) -> Option<Filter> {
        match (a, b) {
            (None, x) | (x, None) => x,
            (Some(a), Some(b)) => {
                let mut parts = Vec::new();
                for f in [a, b] {
                    match f {
                        Filter::And(v) => parts.extend(v),
                        other => parts.push(other),
                    }
                }
                Some(Filter::And(parts))
            }
        }
    }

    /// True if the filter trivially matches every row (`{}`, `{"_and": []}`,
    /// and an `_or` with such a branch, for example `{"_or": [{}]}`, which is
    /// what `{"_or": [{"title": undefined}]}` becomes once a JSON encoder drops
    /// the undefined value).
    pub fn is_empty(&self) -> bool {
        match self {
            Filter::And(v) => v.iter().all(Filter::is_empty),
            Filter::Or(v) => v.iter().any(Filter::is_empty),
            _ => false,
        }
    }

    /// Replace `$CURRENT_USER`, `$CURRENT_ROLE` and `$NOW` operands.
    /// Fails with `unresolved_variable` if the context has no value for a
    /// variable that is used.
    pub fn substitute(&self, ctx: &VarContext) -> Result<Filter> {
        Ok(match self {
            Filter::And(v) => {
                Filter::And(v.iter().map(|f| f.substitute(ctx)).collect::<Result<_>>()?)
            }
            Filter::Or(v) => {
                Filter::Or(v.iter().map(|f| f.substitute(ctx)).collect::<Result<_>>()?)
            }
            Filter::Not(f) => Filter::Not(Box::new(f.substitute(ctx)?)),
            Filter::Cond(c) => Filter::Cond(Condition {
                field: c.field.clone(),
                op: c.op.try_map(&mut |v| ctx.resolve(v))?,
            }),
        })
    }

    /// Names of all fields referenced by the filter (with repeats).
    pub fn fields(&self) -> Vec<&str> {
        fn walk<'a>(f: &'a Filter, out: &mut Vec<&'a str>) {
            match f {
                Filter::And(v) | Filter::Or(v) => v.iter().for_each(|c| walk(c, out)),
                Filter::Not(c) => walk(c, out),
                Filter::Cond(c) => out.push(&c.field),
            }
        }
        let mut out = Vec::new();
        walk(self, &mut out);
        out
    }
}

fn single(key: &str, v: Json) -> Json {
    let mut m = Map::new();
    m.insert(key.to_string(), v);
    Json::Object(m)
}

impl Serialize for Filter {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.to_json().serialize(s)
    }
}

impl<'de> Deserialize<'de> for Filter {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let v = Json::deserialize(d)?;
        Filter::from_json(&v).map_err(|e| serde::de::Error::custom(format!("{}: {e}", e.code())))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(v: Json) -> Result<Filter> {
        Filter::from_json(&v)
    }

    fn cond(field: &str, op: Op) -> Filter {
        Filter::Cond(Condition {
            field: field.into(),
            op,
        })
    }

    #[test]
    fn shorthand_is_eq() {
        assert_eq!(
            parse(json!({"title": "x"})).unwrap(),
            cond("title", Op::Eq(json!("x")))
        );
        assert_eq!(parse(json!({"n": 5})).unwrap(), cond("n", Op::Eq(json!(5))));
        assert_eq!(parse(json!({"n": null})).unwrap(), cond("n", Op::IsNull));
    }

    #[test]
    fn multiple_keys_are_anded() {
        let f = parse(json!({"a": 1, "b": {"_gt": 2, "_lt": 9}})).unwrap();
        let Filter::And(parts) = f else {
            panic!("expected And")
        };
        assert_eq!(parts.len(), 3);
    }

    #[test]
    fn logical_nesting() {
        let f = parse(json!({
            "_or": [
                {"a": {"_eq": 1}},
                {"_and": [{"b": {"_in": [1, 2]}}, {"_not": {"c": {"_null": true}}}]}
            ]
        }))
        .unwrap();
        assert_eq!(f.fields(), vec!["a", "b", "c"]);
    }

    #[test]
    fn null_operators_normalise() {
        assert_eq!(
            parse(json!({"a": {"_null": false}})).unwrap(),
            cond("a", Op::NotNull)
        );
        assert_eq!(
            parse(json!({"a": {"_nnull": true}})).unwrap(),
            cond("a", Op::NotNull)
        );
        assert_eq!(
            parse(json!({"a": {"_neq": null}})).unwrap(),
            cond("a", Op::NotNull)
        );
        assert!(parse(json!({"a": {"_null": "maybe"}})).is_err());
    }

    #[test]
    fn rejects_malformed() {
        for bad in [
            json!("x"),
            json!([1]),
            json!({"a": {}}),
            json!({"a": [1, 2]}),
            json!({"_and": {"a": 1}}),
            json!({"_not": [{"a": 1}]}),
            json!({"a": {"_in": 1}}),
            json!({"a": {"_between": [1]}}),
            json!({"a": {"_between": [1, 2, 3]}}),
        ] {
            let e = parse(bad.clone()).unwrap_err();
            assert_eq!(e.code(), "invalid_filter", "{bad}");
        }
        for bad in [
            json!({"a": {"_wat": 1}}),
            json!({"a": {"eq": 1}}),
            json!({"_xor": []}),
            json!({"a": {"b": {"_eq": 1}}}),
        ] {
            let e = parse(bad.clone()).unwrap_err();
            assert_eq!(e.code(), "invalid_operator", "{bad}");
        }
    }

    #[test]
    fn depth_is_capped() {
        let mut v = json!({"a": 1});
        for _ in 0..(MAX_FILTER_DEPTH - 1) {
            v = json!({"_not": v});
        }
        parse(v.clone()).unwrap();
        let too_deep = json!({"_not": v});
        assert_eq!(parse(too_deep).unwrap_err().code(), "filter_too_deep");
    }

    #[test]
    fn condition_count_is_capped() {
        let ok: Vec<Json> = (0..MAX_FILTER_CONDITIONS - 1)
            .map(|i| json!({"a": i}))
            .collect();
        parse(json!({"_or": ok})).unwrap();
        let many: Vec<Json> = (0..MAX_FILTER_CONDITIONS + 1)
            .map(|i| json!({"a": i}))
            .collect();
        assert_eq!(
            parse(json!({"_or": many})).unwrap_err().code(),
            "too_many_conditions"
        );
    }

    #[test]
    fn in_list_is_capped() {
        let big: Vec<Json> = (0..=MAX_IN_VALUES).map(Json::from).collect();
        assert_eq!(
            parse(json!({"a": {"_in": big}})).unwrap_err().code(),
            "limit_exceeded"
        );
    }

    #[test]
    fn json_roundtrip() {
        let src = json!({
            "_or": [
                {"a": {"_between": [1, 5]}},
                {"_not": {"b": {"_icontains": "x"}}},
                {"c": {"_nin": ["a", "b"]}},
                {"d": {"_empty": true}},
                {"e": {"_null": true}}
            ]
        });
        let f = parse(src).unwrap();
        let again = parse(f.to_json()).unwrap();
        assert_eq!(f, again);
        let via_serde: Filter = serde_json::from_str(&serde_json::to_string(&f).unwrap()).unwrap();
        assert_eq!(f, via_serde);
    }

    #[test]
    fn serde_error_mentions_code() {
        let e = serde_json::from_value::<Filter>(json!({"a": {"_wat": 1}})).unwrap_err();
        assert!(e.to_string().contains("invalid_operator"), "{e}");
    }

    #[test]
    fn substitution() {
        let user = Uuid::new_v4();
        let role = Uuid::new_v4();
        let now = Utc::now();
        let ctx = VarContext {
            user_id: Some(user),
            role_id: Some(role),
            now,
        };
        let f = parse(json!({
            "author": "$CURRENT_USER",
            "role": {"_in": ["$CURRENT_ROLE", "literal"]},
            "at": {"_lt": "$NOW"}
        }))
        .unwrap()
        .substitute(&ctx)
        .unwrap();
        let s = f.to_json().to_string();
        assert!(s.contains(&user.to_string()));
        assert!(s.contains(&role.to_string()));
        assert!(!s.contains('$'));
        assert!(s.contains("literal"));
    }

    #[test]
    fn unresolved_variable_is_an_error() {
        let f = parse(json!({"author": "$CURRENT_USER"})).unwrap();
        let e = f.substitute(&VarContext::anonymous()).unwrap_err();
        assert_eq!(e.code(), "unresolved_variable");
        let f = parse(json!({"r": {"_eq": "$CURRENT_ROLE"}})).unwrap();
        assert!(f.substitute(&VarContext::anonymous()).is_err());
        // $NOW always resolves; similar strings are literals
        let f = parse(json!({"a": "$NOW", "b": "$NOWISH", "c": "x$NOW"})).unwrap();
        assert!(f.substitute(&VarContext::anonymous()).is_ok());
    }

    #[test]
    fn and_combinator_flattens() {
        let a = parse(json!({"a": 1})).unwrap();
        let b = parse(json!({"b": 1, "c": 2})).unwrap();
        let both = Filter::and(Some(a.clone()), Some(b)).unwrap();
        let Filter::And(parts) = both else { panic!() };
        assert_eq!(parts.len(), 3);
        assert_eq!(Filter::and(Some(a.clone()), None), Some(a));
        assert_eq!(Filter::and(None, None), None);
    }

    #[test]
    fn emptiness() {
        assert!(parse(json!({})).unwrap().is_empty());
        assert!(parse(json!({"_and": [{}]})).unwrap().is_empty());
        assert!(!parse(json!({"_or": []})).unwrap().is_empty());
        assert!(!parse(json!({"a": 1})).unwrap().is_empty());
        // an `_or` with a match-all branch matches everything (it is what a JSON encoder makes
        // of `{_or: [{title: undefined}]}`), so it must not pass for a real condition
        assert!(parse(json!({"_or": [{}]})).unwrap().is_empty());
        assert!(parse(json!({"_or": [{"a": 1}, {}]})).unwrap().is_empty());
        assert!(parse(json!({"_and": [{"_or": [{}]}]})).unwrap().is_empty());
        assert!(
            !parse(json!({"_or": [{"a": 1}, {"b": 2}]}))
                .unwrap()
                .is_empty()
        );
        assert!(
            !parse(json!({"_and": [{"a": 1}, {"_or": [{}]}]}))
                .unwrap()
                .is_empty()
        );
    }
}
