//! Configuration of the MCP adapter. The server fills it from the environment
//! (`OCHNA_MCP_*`, see `docs/configuration.md` and `docs/mcp.md`).

/// Default cap on the serialised size of one tool result (64 KiB).
pub const DEFAULT_MAX_RESULT_BYTES: usize = 64 * 1024;
/// Default cap on the length of one string value inside a result.
pub const DEFAULT_MAX_VALUE_CHARS: usize = 4000;
/// Largest page `search_items` returns.
pub const MAX_PAGE_SIZE: u32 = 100;
/// Page size of `search_items` when the agent gives none.
pub const DEFAULT_PAGE_SIZE: u32 = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpOptions {
    /// Mount `/mcp` at all (`OCHNA_MCP_ENABLED`, default true).
    pub enabled: bool,
    /// Serve callers without a credential with the Public role's permissions
    /// (`OCHNA_MCP_ALLOW_ANONYMOUS`, default false: no credential = 401).
    pub allow_anonymous: bool,
    /// If non-empty, only these `Host` values (`host` or `host:port`) are
    /// accepted, as protection against DNS rebinding
    /// (`OCHNA_MCP_ALLOWED_HOSTS`, comma separated). Empty = no `Host` check,
    /// like the REST API: every request needs a bearer credential anyway.
    pub allowed_hosts: Vec<String>,
    /// Most bytes of one serialised tool result; larger results are cut and
    /// say so (`OCHNA_MCP_MAX_RESULT_BYTES`).
    pub max_result_bytes: usize,
    /// Longest string value inside a result before it is cut
    /// (`OCHNA_MCP_MAX_VALUE_CHARS`).
    pub max_value_chars: usize,
    /// Largest accepted JSON-RPC request body.
    pub max_request_bytes: usize,
}

impl Default for McpOptions {
    fn default() -> Self {
        McpOptions {
            enabled: true,
            allow_anonymous: false,
            allowed_hosts: Vec::new(),
            max_result_bytes: DEFAULT_MAX_RESULT_BYTES,
            max_value_chars: DEFAULT_MAX_VALUE_CHARS,
            max_request_bytes: 1024 * 1024,
        }
    }
}

fn parse_bool(key: &str, raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(format!("{key} must be true or false, got '{other}'")),
    }
}

impl McpOptions {
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Read the options from an arbitrary key lookup. A value that does not
    /// parse is an error naming the variable.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let mut o = McpOptions::default();
        let val = |k: &str| get(k).filter(|s| !s.trim().is_empty());
        if let Some(v) = val("OCHNA_MCP_ENABLED") {
            o.enabled = parse_bool("OCHNA_MCP_ENABLED", &v)?;
        }
        if let Some(v) = val("OCHNA_MCP_ALLOW_ANONYMOUS") {
            o.allow_anonymous = parse_bool("OCHNA_MCP_ALLOW_ANONYMOUS", &v)?;
        }
        if let Some(v) = val("OCHNA_MCP_ALLOWED_HOSTS") {
            o.allowed_hosts = v
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        let number = |key: &str, min: usize, default: usize| -> Result<usize, String> {
            match val(key) {
                None => Ok(default),
                Some(raw) => raw
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n >= min)
                    .ok_or_else(|| format!("{key} must be a number >= {min}, got '{raw}'")),
            }
        };
        o.max_result_bytes = number("OCHNA_MCP_MAX_RESULT_BYTES", 1024, o.max_result_bytes)?;
        o.max_value_chars = number("OCHNA_MCP_MAX_VALUE_CHARS", 64, o.max_value_chars)?;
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
    fn defaults_refuse_anonymous() {
        let o = McpOptions::from_lookup(lookup(&[])).unwrap();
        assert_eq!(o, McpOptions::default());
        assert!(o.enabled && !o.allow_anonymous && o.allowed_hosts.is_empty());
    }

    #[test]
    fn overrides_and_errors() {
        let o = McpOptions::from_lookup(lookup(&[
            ("OCHNA_MCP_ENABLED", "false"),
            ("OCHNA_MCP_ALLOW_ANONYMOUS", "yes"),
            (
                "OCHNA_MCP_ALLOWED_HOSTS",
                "cms.example.com, localhost:8080 ,",
            ),
            ("OCHNA_MCP_MAX_RESULT_BYTES", "4096"),
            ("OCHNA_MCP_MAX_VALUE_CHARS", "100"),
        ]))
        .unwrap();
        assert!(!o.enabled && o.allow_anonymous);
        assert_eq!(o.allowed_hosts, vec!["cms.example.com", "localhost:8080"]);
        assert_eq!((o.max_result_bytes, o.max_value_chars), (4096, 100));
        assert!(McpOptions::from_lookup(lookup(&[("OCHNA_MCP_ENABLED", "maybe")])).is_err());
        assert!(McpOptions::from_lookup(lookup(&[("OCHNA_MCP_MAX_RESULT_BYTES", "10")])).is_err());
    }
}
