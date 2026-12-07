//! Annotations: optional plain-text `description` and `agent_hint` on
//! collections and fields.
//!
//! They are metadata for people and AI agents. They live only in the registry
//! (never in DDL), so changing them is always an `instant` plan without SQL.
//! Agents receive them as data (for example through the MCP server); nothing
//! ever interprets them as instructions on the server side.

use ochna_core::{Error, Result};

/// Longest accepted `description`, in characters.
pub const MAX_DESCRIPTION_CHARS: usize = 2000;
/// Longest accepted `agent_hint`, in characters.
pub const MAX_AGENT_HINT_CHARS: usize = 2000;

/// Trim surrounding whitespace; an empty annotation means "none".
pub fn normalize(v: &mut Option<String>) {
    if let Some(s) = v {
        let t = s.trim();
        if t.is_empty() {
            *v = None;
        } else if t.len() != s.len() {
            *v = Some(t.to_string());
        }
    }
}

/// Check one annotation: bounded length, no NUL or other control characters
/// except tab and newlines.
pub fn validate(owner: &str, key: &str, v: Option<&str>) -> Result<()> {
    let Some(s) = v else {
        return Ok(());
    };
    let max = if key == "agent_hint" {
        MAX_AGENT_HINT_CHARS
    } else {
        MAX_DESCRIPTION_CHARS
    };
    if s.chars().count() > max {
        return Err(Error::validation(format!(
            "{owner}: {key} is longer than {max} characters"
        )));
    }
    if s.chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(Error::validation(format!(
            "{owner}: {key} must not contain control characters"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_trims_and_drops_empty() {
        let mut v = Some("  hello \n".to_string());
        normalize(&mut v);
        assert_eq!(v.as_deref(), Some("hello"));
        let mut v = Some(" \t ".to_string());
        normalize(&mut v);
        assert_eq!(v, None);
        let mut v = None;
        normalize(&mut v);
        assert_eq!(v, None);
    }

    #[test]
    fn validate_limits() {
        assert!(validate("c", "description", None).is_ok());
        assert!(validate("c", "description", Some("line one\nline two\ttab")).is_ok());
        assert!(validate("c", "description", Some("nul\0")).is_err());
        assert!(validate("c", "agent_hint", Some("bell\u{7}")).is_err());
        let long = "x".repeat(MAX_DESCRIPTION_CHARS + 1);
        assert!(validate("c", "description", Some(&long)).is_err());
        let ok = "é".repeat(MAX_AGENT_HINT_CHARS);
        assert!(validate("c", "agent_hint", Some(&ok)).is_ok());
    }
}
