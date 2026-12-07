//! Configuration of the GraphQL adapter. The server fills it from the
//! environment (`OCHNA_GRAPHQL_*`, see `docs/configuration.md`).

/// Default maximum selection depth of a query (introspection excluded).
pub const DEFAULT_MAX_DEPTH: usize = 10;
/// Default maximum query complexity (see [`crate::limits`]).
pub const DEFAULT_MAX_COMPLEXITY: usize = 100_000;
/// Default cap on the rows one batched one-to-many relation load may read.
pub const DEFAULT_MAX_RELATION_ROWS: usize = 10_000;

/// Who may use `__schema` / `__type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Introspection {
    /// Nobody: the schema can only be learned from the documentation.
    Off,
    /// Callers who may also read `GET /schema` and `GET /openapi.json`: an
    /// authenticated principal whose role has app access (or is admin). This
    /// keeps GraphQL from disclosing more about the data model than REST.
    #[default]
    AppAccess,
    /// Everybody, anonymous callers included.
    On,
}

impl Introspection {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "false" | "0" | "no" => Some(Introspection::Off),
            "app_access" | "app" | "auth" => Some(Introspection::AppAccess),
            "on" | "true" | "1" | "yes" | "all" => Some(Introspection::On),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphqlOptions {
    /// Maximum depth of a query's selection set. Introspection fields are not
    /// counted (the engine bounds them separately).
    pub max_depth: usize,
    /// Maximum complexity: one point per selected field, multiplied by the
    /// `limit` of every list field it is nested in.
    pub max_complexity: usize,
    /// Who may serve `__schema` / `__type`.
    pub introspection: Introspection,
    /// Serve the GraphiQL page on `GET /graphql`. Off by default.
    pub playground: bool,
    /// Most rows one batched relation load may read before the request fails
    /// with `limit_exceeded` (it protects against unbounded fan-out).
    pub max_relation_rows: usize,
    /// Derive relations from `<collection>_id` uuid fields (see
    /// `docs/graphql.md`). On by default.
    pub infer_relations: bool,
}

impl Default for GraphqlOptions {
    fn default() -> Self {
        GraphqlOptions {
            max_depth: DEFAULT_MAX_DEPTH,
            max_complexity: DEFAULT_MAX_COMPLEXITY,
            introspection: Introspection::default(),
            playground: false,
            max_relation_rows: DEFAULT_MAX_RELATION_ROWS,
            infer_relations: true,
        }
    }
}

impl GraphqlOptions {
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Read the options from an arbitrary key lookup (testable without
    /// touching the process environment). A value that does not parse is an
    /// error naming the variable.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let mut o = GraphqlOptions::default();
        let number = |key: &str, default: usize| -> Result<usize, String> {
            match get(key).filter(|s| !s.trim().is_empty()) {
                None => Ok(default),
                Some(raw) => raw
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| format!("{key} must be a positive number, got '{raw}'")),
            }
        };
        let flag = |key: &str, default: bool| -> Result<bool, String> {
            match get(key).filter(|s| !s.trim().is_empty()) {
                None => Ok(default),
                Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => Ok(true),
                    "0" | "false" | "no" | "off" => Ok(false),
                    _ => Err(format!("{key} must be true or false, got '{raw}'")),
                },
            }
        };
        o.max_depth = number("OCHNA_GRAPHQL_MAX_DEPTH", o.max_depth)?;
        o.max_complexity = number("OCHNA_GRAPHQL_MAX_COMPLEXITY", o.max_complexity)?;
        o.max_relation_rows = number("OCHNA_GRAPHQL_MAX_RELATION_ROWS", o.max_relation_rows)?;
        if let Some(raw) = get("OCHNA_GRAPHQL_INTROSPECTION").filter(|s| !s.trim().is_empty()) {
            o.introspection = Introspection::parse(&raw).ok_or_else(|| {
                format!(
                    "OCHNA_GRAPHQL_INTROSPECTION must be one of on, app_access, off, got '{raw}'"
                )
            })?;
        }
        o.playground = flag("OCHNA_GRAPHQL_PLAYGROUND", o.playground)?;
        o.infer_relations = flag("OCHNA_GRAPHQL_INFER_RELATIONS", o.infer_relations)?;
        Ok(o)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn defaults() {
        let o = GraphqlOptions::from_lookup(lookup(&[])).unwrap();
        assert_eq!(o, GraphqlOptions::default());
        assert_eq!(o.introspection, Introspection::AppAccess);
        assert!(!o.playground && o.infer_relations);
    }

    #[test]
    fn overrides() {
        let o = GraphqlOptions::from_lookup(lookup(&[
            ("OCHNA_GRAPHQL_MAX_DEPTH", "5"),
            ("OCHNA_GRAPHQL_MAX_COMPLEXITY", " 77 "),
            ("OCHNA_GRAPHQL_MAX_RELATION_ROWS", "9"),
            ("OCHNA_GRAPHQL_INTROSPECTION", "off"),
            ("OCHNA_GRAPHQL_PLAYGROUND", "TRUE"),
            ("OCHNA_GRAPHQL_INFER_RELATIONS", "0"),
        ]))
        .unwrap();
        assert_eq!(o.max_depth, 5);
        assert_eq!(o.max_complexity, 77);
        assert_eq!(o.max_relation_rows, 9);
        assert_eq!(o.introspection, Introspection::Off);
        assert!(o.playground && !o.infer_relations);
        let on =
            GraphqlOptions::from_lookup(lookup(&[("OCHNA_GRAPHQL_INTROSPECTION", "on")])).unwrap();
        assert_eq!(on.introspection, Introspection::On);
    }

    #[test]
    fn bad_values_name_the_variable() {
        for (k, v) in [
            ("OCHNA_GRAPHQL_MAX_DEPTH", "0"),
            ("OCHNA_GRAPHQL_MAX_DEPTH", "deep"),
            ("OCHNA_GRAPHQL_PLAYGROUND", "maybe"),
            ("OCHNA_GRAPHQL_INTROSPECTION", "sometimes"),
        ] {
            let e = GraphqlOptions::from_lookup(lookup(&[(k, v)])).unwrap_err();
            assert!(e.contains(k), "{e}");
        }
    }
}
