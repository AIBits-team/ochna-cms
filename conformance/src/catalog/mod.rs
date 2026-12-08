//! The scenarios. Each module is one area; [`all`] is the whole suite.

mod edges;
mod errors;
mod fixtures;
mod flex;
mod lists;
mod perms;
mod schema;
mod versions;
mod workflow;
mod writes;

use crate::scenario::Scenario;

/// Every scenario, in report order. Ids are unique (`group.name`).
pub fn all() -> Vec<Scenario> {
    let mut v = Vec::new();
    v.extend(lists::scenarios());
    v.extend(edges::scenarios());
    v.extend(writes::scenarios());
    v.extend(errors::scenarios());
    v.extend(perms::scenarios());
    v.extend(perms::matrix_scenarios());
    v.extend(schema::scenarios());
    v.extend(workflow::scenarios());
    v.extend(versions::scenarios());
    // The same scenarios on flex collections (ADR-008), plus the ones that only
    // exist for flex (unique attributes, promotion), see `flex.rs`.
    let flex = flex::variants(&v);
    v.extend(flex);
    v.extend(flex::scenarios());
    // Report order: a group's scenarios stay together whichever module wrote them.
    const ORDER: [&str; 9] = [
        "list", "get", "write", "err", "perm", "schema", "workflow", "versions", "flex",
    ];
    v.sort_by_key(|s| {
        ORDER
            .iter()
            .position(|g| *g == s.group())
            .unwrap_or(ORDER.len())
    });
    let mut ids: Vec<&str> = v.iter().map(|s| s.id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), v.len(), "scenario ids must be unique");
    v
}
