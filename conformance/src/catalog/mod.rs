//! The scenarios. Each module is one area; [`all`] is the whole suite.

mod errors;
mod fixtures;
mod lists;
mod perms;
mod schema;
mod writes;

use crate::scenario::Scenario;

/// Every scenario, in report order. Ids are unique (`group.name`).
pub fn all() -> Vec<Scenario> {
    let mut v = Vec::new();
    v.extend(lists::scenarios());
    v.extend(writes::scenarios());
    v.extend(errors::scenarios());
    v.extend(perms::scenarios());
    v.extend(schema::scenarios());
    v
}
