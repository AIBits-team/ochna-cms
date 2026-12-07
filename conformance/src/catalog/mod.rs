//! The scenarios. Each module is one area; [`all`] is the whole suite.

mod fixtures;
mod lists;

use crate::scenario::Scenario;

/// Every scenario, in report order. Ids are unique (`group.name`).
pub fn all() -> Vec<Scenario> {
    let mut v = Vec::new();
    v.extend(lists::scenarios());
    v
}
