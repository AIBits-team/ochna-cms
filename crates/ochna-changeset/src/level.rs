//! Autonomy levels: how much an author may apply without a person.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

/// How much a (non-human) author may apply on its own. Ordered:
/// `Suggest < Draft < Edit < Publish`.
///
/// The strings are the same as `ochna_auth::AutonomyLevel` (agent accounts,
/// built in parallel); once both exist, a `From<ochna_auth::AutonomyLevel>`
/// impl replaces the string round trip. Until then [`Level::parse`] /
/// [`FromStr`] is the seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Nothing auto-applies; every change set waits for a person.
    Suggest,
    /// Only operations explicitly marked `"draft": true` auto-apply (item
    /// creates and updates). Ochna has no draft storage yet, so a "draft" write
    /// is a normal write that the author promises is a draft.
    Draft,
    /// Item creates/updates and `instant` schema steps auto-apply.
    Edit,
    /// Like `Edit`, plus publish operations.
    Publish,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::Suggest, Level::Draft, Level::Edit, Level::Publish];

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Suggest => "suggest",
            Level::Draft => "draft",
            Level::Edit => "edit",
            Level::Publish => "publish",
        }
    }

    /// Parse `suggest | draft | edit | publish`.
    pub fn parse(s: &str) -> Option<Level> {
        match s {
            "suggest" => Some(Level::Suggest),
            "draft" => Some(Level::Draft),
            "edit" => Some(Level::Edit),
            "publish" => Some(Level::Publish),
            _ => None,
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Level {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Level::parse(s).ok_or_else(|| {
            format!("unknown autonomy level '{s}' (expected suggest, draft, edit or publish)")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_round_trip_and_order() {
        for l in Level::ALL {
            assert_eq!(Level::parse(l.as_str()), Some(l));
            assert_eq!(l.to_string().parse::<Level>().unwrap(), l);
            assert_eq!(
                serde_json::to_value(l).unwrap(),
                serde_json::json!(l.as_str())
            );
        }
        assert!(Level::Suggest < Level::Draft && Level::Edit < Level::Publish);
        assert!("admin".parse::<Level>().is_err());
        assert_eq!(Level::parse("Edit"), None);
    }
}
