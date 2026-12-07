//! Query limits, enforced before anything executes: depth, complexity and
//! who may use introspection.
//!
//! The engine's own depth/complexity limits are not used: its depth limit
//! also counts introspection (a stock introspection query is about 14 deep),
//! and its complexity counts each field once, ignoring that a list field
//! returns up to `limit` items. This module computes both on the parsed
//! document (fragments expanded once each, so a fragment bomb costs nothing):
//!
//! * **depth** is the longest chain of fields. `__schema` / `__type` subtrees
//!   are not counted; the engine bounds those with its recursion limit.
//! * **complexity** is one point per field, plus for a field that has a
//!   `limit` argument (every list field) the cost of its `items` multiplied by
//!   that limit (the default 100 when absent, the variable's value when it is
//!   a variable). Nested lists multiply, which is the point: `limit: 1000`
//!   inside `limit: 1000` is a million rows.
//!
//! Violations are errors with code `query_too_deep` / `query_too_complex`.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use async_graphql::{
    Name, Positioned, ServerResult, Variables,
    extensions::{Extension, ExtensionContext, ExtensionFactory, NextParseQuery},
    parser::types::{
        DocumentOperations, ExecutableDocument, Field, FragmentDefinition, Selection, SelectionSet,
    },
};
use ochna_query::DEFAULT_LIMIT;

use crate::{
    backend::GqlError,
    error::server_error,
    options::{GraphqlOptions, Introspection},
    service::RequestCtx,
};

/// Cost of a query: `(depth, complexity)`.
pub fn measure(doc: &ExecutableDocument, variables: &Variables) -> (usize, u64) {
    let mut m = Measure {
        fragments: &doc.fragments,
        variables,
        memo: HashMap::new(),
        active: HashSet::new(),
    };
    let ops: Vec<&Positioned<_>> = match &doc.operations {
        DocumentOperations::Single(op) => vec![op],
        DocumentOperations::Multiple(map) => map.values().collect(),
    };
    let mut depth = 0;
    let mut cost = 0u64;
    for op in ops {
        let (d, c) = m.set(&op.node.selection_set.node);
        depth = depth.max(d);
        cost = cost.max(c);
    }
    (depth, cost)
}

struct Measure<'a> {
    fragments: &'a HashMap<Name, Positioned<FragmentDefinition>>,
    variables: &'a Variables,
    /// Fragment name -> (depth, complexity); a fragment costs the same wherever it is spread.
    memo: HashMap<&'a Name, (usize, u64)>,
    /// Fragments being measured (a cycle is a validation error later, not a loop here).
    active: HashSet<&'a Name>,
}

impl<'a> Measure<'a> {
    fn set(&mut self, set: &'a SelectionSet) -> (usize, u64) {
        let (mut depth, mut cost) = (0, 0u64);
        for sel in &set.items {
            let (d, c) = match &sel.node {
                Selection::Field(f) => self.field(&f.node),
                Selection::InlineFragment(i) => self.set(&i.node.selection_set.node),
                Selection::FragmentSpread(s) => self.fragment(&s.node.fragment_name.node),
            };
            depth = depth.max(d);
            cost = cost.saturating_add(c);
        }
        (depth, cost)
    }

    fn fragment(&mut self, name: &'a Name) -> (usize, u64) {
        if let Some(r) = self.memo.get(name) {
            return *r;
        }
        let Some(def) = self.fragments.get(name) else {
            return (0, 0);
        };
        if !self.active.insert(name) {
            return (0, 0);
        }
        let r = self.set(&def.node.selection_set.node);
        self.active.remove(name);
        self.memo.insert(name, r);
        r
    }

    fn field(&mut self, f: &'a Field) -> (usize, u64) {
        if f.name.node.starts_with("__") {
            // `__typename` is free, introspection roots cost one.
            return (0, u64::from(f.name.node != "__typename"));
        }
        let limit = f
            .arguments
            .iter()
            .find(|(name, _)| name.node == "limit")
            .map(|(_, v)| {
                let resolved = v
                    .node
                    .clone()
                    .into_const_with(|name| self.variables.get(&name).cloned().ok_or(()));
                match resolved {
                    Ok(async_graphql::Value::Number(n)) => n.as_u64(),
                    _ => None,
                }
                .unwrap_or(u64::from(DEFAULT_LIMIT))
            });
        // Children of a list field: `items` is paid per row, the rest once.
        let mut depth = 0;
        let mut cost = 0u64;
        for sel in &f.selection_set.node.items {
            let (d, c) = self.child(sel, limit);
            depth = depth.max(d);
            cost = cost.saturating_add(c);
        }
        (depth + 1, cost.saturating_add(1))
    }

    fn child(&mut self, sel: &'a Positioned<Selection>, limit: Option<u64>) -> (usize, u64) {
        match &sel.node {
            Selection::Field(f) => {
                let (d, c) = self.field(&f.node);
                match (limit, f.node.name.node.as_str()) {
                    (Some(l), "items") => (d, c.saturating_mul(l.max(1))),
                    _ => (d, c),
                }
            }
            Selection::InlineFragment(i) => self.child_set(&i.node.selection_set.node, limit),
            Selection::FragmentSpread(s) => {
                // A spread directly under a list field: measure it with the same multiplier.
                let name = &s.node.fragment_name.node;
                match self.fragments.get(name) {
                    Some(def) if self.active.insert(name) => {
                        let r = self.child_set(&def.node.selection_set.node, limit);
                        self.active.remove(name);
                        r
                    }
                    _ => (0, 0),
                }
            }
        }
    }

    fn child_set(&mut self, set: &'a SelectionSet, limit: Option<u64>) -> (usize, u64) {
        let (mut depth, mut cost) = (0, 0u64);
        for sel in &set.items {
            let (d, c) = self.child(sel, limit);
            depth = depth.max(d);
            cost = cost.saturating_add(c);
        }
        (depth, cost)
    }
}

/// Names of the root fields of every operation (fragments expanded).
fn root_fields(doc: &ExecutableDocument) -> Vec<&str> {
    fn walk<'a>(
        doc: &'a ExecutableDocument,
        set: &'a SelectionSet,
        seen: &mut HashSet<&'a Name>,
        out: &mut Vec<&'a str>,
    ) {
        for sel in &set.items {
            match &sel.node {
                Selection::Field(f) => out.push(f.node.name.node.as_str()),
                Selection::InlineFragment(i) => walk(doc, &i.node.selection_set.node, seen, out),
                Selection::FragmentSpread(s) => {
                    let name = &s.node.fragment_name.node;
                    if let Some(def) = doc.fragments.get(name)
                        && seen.insert(name)
                    {
                        walk(doc, &def.node.selection_set.node, seen, out);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    let ops: Vec<&Positioned<_>> = match &doc.operations {
        DocumentOperations::Single(op) => vec![op],
        DocumentOperations::Multiple(map) => map.values().collect(),
    };
    for op in ops {
        walk(doc, &op.node.selection_set.node, &mut HashSet::new(), &mut out);
    }
    out
}

/// The extension that enforces the limits (registered by the schema builder).
pub(crate) struct Limits {
    pub options: GraphqlOptions,
}

impl ExtensionFactory for Limits {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(LimitsExt {
            options: self.options.clone(),
        })
    }
}

struct LimitsExt {
    options: GraphqlOptions,
}

#[async_graphql::async_trait::async_trait]
impl Extension for LimitsExt {
    async fn parse_query(
        &self,
        ctx: &ExtensionContext<'_>,
        query: &str,
        variables: &Variables,
        next: NextParseQuery<'_>,
    ) -> ServerResult<ExecutableDocument> {
        let doc = next.run(ctx, query, variables).await?;

        // introspection
        if root_fields(&doc)
            .iter()
            .any(|f| *f == "__schema" || *f == "__type")
        {
            let who = ctx.data_opt::<RequestCtx>().map(|r| &r.who);
            let allowed = match self.options.introspection {
                Introspection::On => Ok(()),
                Introspection::Off => Err(GqlError::new(
                    403,
                    "forbidden",
                    "introspection is disabled on this server",
                )),
                Introspection::AppAccess => match who {
                    Some(w) if w.admin || w.app_access => Ok(()),
                    Some(w) if w.is_anonymous() => Err(GqlError::new(
                        401,
                        "unauthenticated",
                        "introspection requires authentication",
                    )),
                    _ => Err(GqlError::new(
                        403,
                        "forbidden",
                        "introspection requires a role with app access",
                    )),
                },
            };
            allowed.map_err(server_error)?;
        }

        let (depth, cost) = measure(&doc, variables);
        if depth > self.options.max_depth {
            return Err(server_error(
                GqlError::new(
                    400,
                    "query_too_deep",
                    format!(
                        "the query is nested {depth} levels deep, the limit is {}",
                        self.options.max_depth
                    ),
                )
                .with_details(serde_json::json!({ "depth": depth, "max_depth": self.options.max_depth })),
            ));
        }
        if cost > self.options.max_complexity as u64 {
            return Err(server_error(
                GqlError::new(
                    400,
                    "query_too_complex",
                    format!(
                        "the query has complexity {cost}, the limit is {}",
                        self.options.max_complexity
                    ),
                )
                .with_details(serde_json::json!({
                    "complexity": cost,
                    "max_complexity": self.options.max_complexity
                })),
            ));
        }
        Ok(doc)
    }
}

#[cfg(test)]
mod tests {
    use async_graphql::parser::parse_query;

    use super::*;

    fn m(q: &str, vars: serde_json::Value) -> (usize, u64) {
        let doc = parse_query(q).unwrap();
        let v = Variables::from_json(vars);
        measure(&doc, &v)
    }

    #[test]
    fn depth_counts_fields_not_introspection() {
        assert_eq!(m("{ a { b { c } } }", serde_json::json!({})).0, 3);
        assert_eq!(m("{ a { ...F } } fragment F on T { b { c } }", serde_json::json!({})).0, 3);
        assert_eq!(
            m("{ __schema { types { fields { type { ofType { name } } } } } }", serde_json::json!({})).0,
            0
        );
        assert_eq!(m("{ __typename a }", serde_json::json!({})).0, 1);
    }

    #[test]
    fn lists_multiply_by_their_limit() {
        // one list of 10 items, 2 fields each: 1 (list) + 10 * (1 + 2) = ... items(1) + id + title
        let (_, c) = m("{ x_list(limit: 10) { items { id title } total_count } }", serde_json::json!({}));
        // x_list 1 + items 10 * (1 + 2) + total_count 1
        assert_eq!(c, 1 + 10 * 3 + 1);
        // default limit 100
        let (_, c) = m("{ x_list { items { id } } }", serde_json::json!({}));
        assert_eq!(c, 1 + 100 * 2);
        // nested lists multiply
        let (_, c) = m(
            "{ x_list(limit: 10) { items { y_by_x(limit: 5) { items { id } } } } }",
            serde_json::json!({}),
        );
        assert_eq!(c, 1 + 10 * (1 + (1 + 5 * 2)));
    }

    #[test]
    fn variables_supply_the_limit() {
        let (_, c) = m(
            "query($n: Int) { x_list(limit: $n) { items { id } } }",
            serde_json::json!({"n": 7}),
        );
        assert_eq!(c, 1 + 7 * 2);
    }

    #[test]
    fn fragment_bombs_and_cycles_terminate() {
        let mut q = String::from("{ ...F0 }");
        for i in 0..40 {
            q.push_str(&format!(
                " fragment F{i} on T {{ a {{ ...F{n} ...F{n} }} }}",
                n = i + 1
            ));
        }
        q.push_str(" fragment F40 on T { z }");
        let (d, c) = m(&q, serde_json::json!({}));
        assert!(d >= 40);
        assert!(c > 1_000_000, "doubles at every level: {c}");
        // a cycle does not loop
        let (d, _) = m("{ ...A } fragment A on T { a { ...A } }", serde_json::json!({}));
        assert!(d <= 2);
    }
}
