//! Flex mode (ADR-008, ADR-018): the scenarios of the other groups replayed on
//! flex collections, and the scenarios that exist only for flex.
//!
//! A *variant* is the same scenario with the fixture's collections created as
//! `flex` (the node has a flex database), so REST, GraphQL and SOAP must agree
//! with each other **and** REST must still satisfy the scenario's own
//! expectations, which were written for a typed collection: that is the parity
//! of the two stores, checked through every protocol.

use serde_json::json;

use super::fixtures::articles;
use crate::scenario::*;

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// Groups whose scenarios are replayed on flex. The content workflow is left
/// out: its scheduler is not implemented for flex collections (docs/flex.md).
const GROUPS: [&str; 6] = ["list", "get", "write", "err", "perm", "schema"];

/// `scenario` on flex collections.
pub fn as_flex(scenario: &Scenario) -> Scenario {
    let mut s = scenario.clone();
    s.id = leak(format!("flex.{}", scenario.id));
    s.title = leak(format!("{} (flex)", scenario.title));
    s.fixture.flex = true;
    for step in &mut s.steps {
        if let Action::Admin(a) = &mut step.action
            && a.method == "POST"
            && a.path == "/schema/collections"
            && let Some(body) = a.body.as_mut()
        {
            body["mode"] = json!("flex");
        }
    }
    s
}

pub fn variants(all: &[Scenario]) -> Vec<Scenario> {
    all.iter()
        .filter(|s| GROUPS.contains(&s.group()))
        .map(as_flex)
        .collect()
}

fn flex_articles() -> Fixture {
    let mut f = articles();
    f.flex = true;
    f
}

const R: &[&str] = &["id", "title", "views", "status", "slug"];

/// Scenarios that only make sense for flex.
pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario::new(
            "flex.unique.added_later",
            "a field made unique later: refused while duplicates exist, enforced by every protocol after",
            flex_articles(),
        )
        .step(Step::admin("add a code field", "POST", "/schema/collections/article/fields", Some(json!({"name": "code", "type": "string"}))))
        .step(Step::op("first row", "admin", update("article", "$row:alpha", &["id", "code"], json!({"code": "x"}))))
        .step(Step::op("duplicate while not unique", "admin", update("article", "$row:beta", &["id", "code"], json!({"code": "x"}))))
        .step(Step::admin("make it unique with duplicates present", "PATCH", "/schema/collections/article/fields/code?confirm=true", Some(json!({"unique": true}))).fails("conflict", 409))
        .step(Step::op("still not unique", "admin", update("article", "$row:gamma", &["id", "code"], json!({"code": "x"}))))
        .step(Step::op("remove the duplicates", "admin", update_keys("article", &["$row:beta", "$row:gamma"], &["id", "code"], json!({"code": null}))))
        .step(Step::admin("make it unique", "PATCH", "/schema/collections/article/fields/code?confirm=true", Some(json!({"unique": true}))))
        .step(Step::op("create a duplicate", "admin", create("article", &["id", "code"], json!({"title": "dup", "code": "x"}))).fails("conflict", 409))
        .step(Step::op("update into a duplicate", "admin", update("article", "$row:delta", &["id", "code"], json!({"code": "x"}))).fails("conflict", 409))
        .step(Step::op("two new rows with one value", "admin", create_many("article", &["id", "code"], vec![json!({"title": "n1", "code": "y"}), json!({"title": "n2", "code": "y"})])).fails("conflict", 409))
        .step(Step::op("bulk update to one value", "admin", update_keys("article", &["$row:delta", "$row:epsilon"], &["id", "code"], json!({"code": "z"}))).fails("conflict", 409))
        .step(Step::op("a free value", "admin", update("article", "$row:delta", &["id", "code"], json!({"code": "z"}))))
        .step(Step::op("every row without a value is fine", "admin", create_many("article", &["id", "code"], vec![json!({"title": "n3"}), json!({"title": "n4"})])))
        .step(Step::admin("lift the constraint", "PATCH", "/schema/collections/article/fields/code", Some(json!({"unique": false}))))
        .step(Step::op("duplicates are allowed again", "admin", create("article", &["id", "code"], json!({"title": "dup again", "code": "x"})))),
        Scenario::new(
            "flex.promote.typed",
            "a flex collection promoted to typed in the middle of a scenario: same answers before and after",
            flex_articles(),
        )
        .step(Step::op("before: list", "admin", list("article", R).sort(&["views"]).count().op()).expect(Expect::Total(7)))
        .step(Step::op("before: filter", "admin", list("article", R).filter(json!({"status": {"_in": ["draft", "review"]}})).sort(&["-views"]).op()).expect(Expect::Rows(3)))
        .step(Step::op("before: update", "admin", update("article", "$row:alpha", &["id", "title", "views"], json!({"views": 11}))))
        .step(Step::admin("a dry run changes nothing", "PATCH", "/schema/collections/article?dry_run=true", Some(json!({"mode": "typed"}))))
        .step(Step::admin("without confirm", "PATCH", "/schema/collections/article", Some(json!({"mode": "typed"}))).fails("confirmation_required", 409))
        .step(Step::admin("promote", "PATCH", "/schema/collections/article?confirm=true", Some(json!({"mode": "typed"}))))
        .step(Step::op("after: list", "admin", list("article", R).sort(&["views"]).count().op()).expect(Expect::Total(7)))
        .step(Step::op("after: filter", "admin", list("article", R).filter(json!({"status": {"_in": ["draft", "review"]}})).sort(&["-views"]).op()).expect(Expect::Rows(3)))
        .step(Step::op("after: the update is there", "admin", get("article", "$row:alpha", &["id", "title", "views"])))
        .step(Step::op("after: unique is a typed index", "admin", create("article", &["id"], json!({"title": "dup", "slug": "alpha"}))).fails("conflict", 409))
        .step(Step::op("after: create", "admin", create("article", R, json!({"title": "new", "slug": "new", "views": 1}))))
        .step(Step::op("after: delete", "admin", delete("article", "$row:beta")))
        .step(Step::op("after: every field", "admin", list("article", ALL).sort(&["views"]).count().op()).expect(Expect::Total(7))),
    ]
}
