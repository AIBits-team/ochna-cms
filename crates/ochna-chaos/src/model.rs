//! What the load writes and how a row proves it is intact.
//!
//! A [`Doc`] is derived entirely from `(tok, n)`: the body and the checksum
//! can be recomputed from the two, so a row that was torn (new `n`, old body),
//! truncated or mixed up with another is detected from the row alone.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The collections the load writes to, with their roles.
pub const TYPED: [&str; 3] = ["alpha", "beta", "gamma"];
/// A typed collection that also receives schema changes (new fields) while it
/// is being written to.
pub const EVOLVING: &str = "evolving";
/// The flex collection (stored in the second PostgreSQL).
pub const FLEX: &str = "flexi";
pub const ALL_DATA: [&str; 5] = ["alpha", "beta", "gamma", EVOLVING, FLEX];

/// Collections whose requests count against the availability budget of
/// faults (c) and (e): typed, no schema changes, no flex.
pub fn is_unaffected(coll: &str) -> bool {
    TYPED.contains(&coll)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha(s: &str) -> String {
    hex(&Sha256::digest(s.as_bytes()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Doc {
    pub tok: String,
    pub n: i64,
    pub body: String,
    pub chk: String,
}

impl Doc {
    pub fn make(tok: &str, n: i64) -> Doc {
        let body = Self::body_for(tok, n);
        let chk = sha(&format!("{tok}|{n}|{body}"));
        Doc {
            tok: tok.to_string(),
            n,
            body,
            chk,
        }
    }

    fn body_for(tok: &str, n: i64) -> String {
        let reps = 1 + (n.unsigned_abs() as usize % 4);
        format!("é{}", sha(&format!("{tok}:{n}")).repeat(reps))
    }

    /// The row is exactly what `make(tok, n)` produces.
    pub fn is_intact(&self) -> bool {
        *self == Doc::make(&self.tok, self.n)
    }

    pub fn to_json(&self) -> Value {
        json!({ "tok": self.tok, "n": self.n, "body": self.body, "chk": self.chk })
    }

    pub fn to_patch_json(&self) -> Value {
        json!({ "n": self.n, "body": self.body, "chk": self.chk })
    }

    fn lit(s: &str) -> String {
        serde_json::to_string(s).unwrap_or_default()
    }

    pub fn graphql_input(&self) -> String {
        format!(
            "{{tok: {}, n: {}, body: {}, chk: {}}}",
            Self::lit(&self.tok),
            self.n,
            Self::lit(&self.body),
            Self::lit(&self.chk)
        )
    }

    pub fn graphql_patch(&self) -> String {
        format!(
            "{{n: {}, body: {}, chk: {}}}",
            self.n,
            Self::lit(&self.body),
            Self::lit(&self.chk)
        )
    }

    pub fn soap_fields(&self) -> String {
        format!(
            "<o:tok>{}</o:tok>{}",
            self.tok,
            self.soap_patch_fields()
        )
    }

    pub fn soap_patch_fields(&self) -> String {
        format!(
            "<o:n>{}</o:n><o:body>{}</o:body><o:chk>{}</o:chk>",
            self.n, self.body, self.chk
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_doc_detects_tearing() {
        let d = Doc::make("t-1", 3);
        assert!(d.is_intact());
        let mut torn = Doc::make("t-1", 4);
        torn.body = d.body.clone();
        assert!(!torn.is_intact());
        let mut other = d.clone();
        other.tok = "t-2".into();
        assert!(!other.is_intact());
        assert_ne!(Doc::make("t-1", 3).body, Doc::make("t-1", 4).body);
    }
}
