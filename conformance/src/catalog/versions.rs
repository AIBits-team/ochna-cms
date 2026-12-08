//! Content versions (ADR-017): editing a published item saves a pending draft
//! version. REST, GraphQL and SOAP agree on who sees it, on saving, publishing
//! and discarding it, on the optimistic version check and on scheduling.
//!
//! Version tokens come from a database sequence, so scenarios never write one
//! down: they use `0` ("no draft yet") and a token that cannot exist.

use serde_json::json;

use super::workflow::posts;
use crate::scenario::*;

const F: &[&str] = &["id", "title", "status", "publish_at"];
const S: &[&str] = &["id", "status"];
const T: &[&str] = &["id", "title"];

const FAR: &str = "2099-01-01T00:00:00Z";
const AFTER_FAR: &str = "2099-01-15T00:00:00Z";
/// No sequence reaches it in a test.
const NEVER: i64 = 9_000_000_000_000;

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario::new("versions.visibility", "an edit of a published item is a pending version: readers keep seeing the published one, writers and publishers can ask for the draft", posts())
            .step(Step::op("a writer edits a published item", "wanda", update("post", "$row:live", T, json!({"title": "v2"}))).expect(Expect::Rows(1)))
            .step(Step::op("readers still get the published item", "rex", get("post", "$row:live", T)).expect(Expect::Rows(1)))
            .step(Step::op("and the public", "anon", get("post", "$row:live", T)).expect(Expect::Rows(1)))
            .step(Step::op("a filter sees the published title only", "rex", list("post", T).filter(json!({"title": "v2"})).count().op()).expect(Expect::Total(0)))
            .step(Step::op("the published item is still found by its title", "rex", list("post", T).filter(json!({"title": "live"})).count().op()).expect(Expect::Total(1)))
            .step(Step::op("the administrator reads the published item too", "admin", get("post", "$row:live", T)).expect(Expect::Rows(1)))
            .step(Step::op("the writer asks for the draft", "wanda", get_draft("post", "$row:live", T)).expect(Expect::Rows(1)))
            .step(Step::op("the editor asks for the draft", "edith", get_draft("post", "$row:live", T)).expect(Expect::Rows(1)))
            .step(Step::op("the draft of an item without one is the item", "edith", get_draft("post", "$row:old", T)).expect(Expect::Rows(1)))
            .step(Step::op("a list of drafts for the writer", "wanda", list_draft(list("post", T).count())).expect(Expect::Total(6)))
            .step(Step::op("a reader cannot ask for drafts", "rex", get_draft("post", "$row:live", T)).fails("forbidden", 403))
            .step(Step::op("nor list them", "rex", list_draft(list("post", T).count())).fails("forbidden", 403))
            .step(Step::op("the public must sign in first", "anon", get_draft("post", "$row:live", T)).fails("unauthenticated", 401))
            .step(Step::op("what is pending, for a writer", "wanda", draft_info("post", "$row:live")).expect(Expect::Rows(1)))
            .step(Step::op("for a reader", "rex", draft_info("post", "$row:live")).fails("forbidden", 403))
            .step(Step::op("nothing is pending on another item", "wanda", draft_info("post", "$row:old")).fails("not_found", 404)),
        Scenario::new("versions.publish", "publishing applies the pending version; the publish permission is separate from update", posts())
            .step(Step::op("a writer edits a published item", "wanda", update("post", "$row:live", T, json!({"title": "v2"}))))
            .step(Step::op("a second edit merges into the draft", "wanda", update("post", "$row:live", T, json!({"body": "more"}))).expect(Expect::Rows(1)))
            .step(Step::op("a writer cannot publish", "wanda", publish("post", "$row:live", S)).fails("forbidden", 403))
            .step(Step::op("a reader cannot", "rex", publish("post", "$row:live", S)).fails("forbidden", 403))
            .step(Step::op("readers still see the old title", "rex", list("post", T).filter(json!({"title": "live"})).count().op()).expect(Expect::Total(1)))
            .step(Step::op("the editor publishes the draft", "edith", publish("post", "$row:live", F)).expect(Expect::Rows(1)))
            .step(Step::op("readers now see the new title", "rex", list("post", T).filter(json!({"title": "v2"})).count().op()).expect(Expect::Total(1)))
            .step(Step::op("no draft is pending any more", "edith", draft_info("post", "$row:live")).fails("not_found", 404))
            .step(Step::op("publishing again changes nothing", "edith", publish("post", "$row:live", F)).expect(Expect::Rows(1)))
            .step(Step::op("the desk publishes only its own items' drafts", "dana", publish("post", "$row:live", S)).fails("not_found", 404)),
        Scenario::new("versions.conflict", "the optimistic check: the draft version a caller expects must be the current one", posts())
            .step(Step::op("the first save expects no draft", "wanda", update_expect("post", "$row:live", T, json!({"title": "v2"}), Some(0))).expect(Expect::Rows(1)))
            .step(Step::op("a second caller expecting none conflicts", "wanda", update_expect("post", "$row:live", T, json!({"title": "v3"}), Some(0))).fails("version_conflict", 409))
            .step(Step::op("a version that cannot exist conflicts", "wanda", update_expect("post", "$row:live", T, json!({"title": "v3"}), Some(NEVER))).fails("version_conflict", 409))
            .step(Step::op("publish checks it", "edith", publish_expect("post", "$row:live", NEVER, T)).fails("version_conflict", 409))
            .step(Step::op("publish expecting no draft conflicts while one is pending", "edith", publish_expect("post", "$row:live", 0, T)).fails("version_conflict", 409))
            .step(Step::op("discard checks it", "wanda", discard_draft("post", "$row:live", Some(NEVER), T)).fails("version_conflict", 409))
            .step(Step::op("nothing was lost", "wanda", get_draft("post", "$row:live", T)).expect(Expect::Rows(1)))
            .step(Step::op("an update without a check always saves", "wanda", update("post", "$row:live", T, json!({"title": "v4"}))).expect(Expect::Rows(1)))
            .step(Step::op("an item that is not published has no draft to expect", "wanda", update_expect("post", "$row:draft", T, json!({"title": "edited"}), Some(0))).expect(Expect::Rows(1))),
        Scenario::new("versions.discard", "discarding drops the pending version and keeps the published item", posts())
            .step(Step::op("a writer edits a published item", "wanda", update("post", "$row:live", T, json!({"title": "v2"}))))
            .step(Step::op("a reader cannot discard", "rex", discard_draft("post", "$row:live", None, T)).fails("forbidden", 403))
            .step(Step::op("the public cannot", "anon", discard_draft("post", "$row:live", None, T)).fails("unauthenticated", 401))
            .step(Step::op("the writer discards it", "wanda", discard_draft("post", "$row:live", None, T)).expect(Expect::Rows(1)))
            .step(Step::op("nothing is pending", "wanda", draft_info("post", "$row:live")).fails("not_found", 404))
            .step(Step::op("discarding again is not an error", "wanda", discard_draft("post", "$row:live", None, T)).expect(Expect::Rows(1)))
            .step(Step::op("an unknown item", "wanda", discard_draft("post", "00000000-0000-4000-8000-00000000ffff", None, T)).fails("not_found", 404))
            .step(Step::op("the published item is unchanged", "rex", list("post", T).filter(json!({"title": "live"})).count().op()).expect(Expect::Total(1))),
        Scenario::new("versions.unpublish", "unpublishing keeps the latest edits: the pending version is folded into the item", posts())
            .step(Step::op("a writer edits a published item", "wanda", update("post", "$row:live", T, json!({"title": "v2"}))))
            .step(Step::op("the editor unpublishes it", "edith", unpublish("post", "$row:live", false, F)).expect(Expect::Rows(1)))
            .step(Step::op("readers lose the item", "rex", list("post", T).count().op()).expect(Expect::Total(1)))
            .step(Step::op("it is a draft with the new title", "edith", list("post", T).filter(json!({"title": "v2", "status": "draft"})).count().op()).expect(Expect::Total(1)))
            .step(Step::op("no version is pending", "edith", draft_info("post", "$row:live")).fails("not_found", 404)),
        Scenario::new("versions.schedule", "a scheduled publication of a published item publishes its pending version, once", posts())
            .step(Step::op("nothing pending: nothing to schedule", "edith", schedule("post", "$row:live", Some(Some(FAR)), None, F)).fails("invalid_state", 409))
            .step(Step::op("a writer edits a published item", "wanda", update("post", "$row:live", T, json!({"title": "v2"}))))
            .step(Step::op("a writer cannot schedule it", "wanda", schedule("post", "$row:live", Some(Some(FAR)), None, F)).fails("forbidden", 403))
            .step(Step::op("the editor schedules the pending version", "edith", schedule("post", "$row:live", Some(Some(FAR)), None, F)).expect(Expect::Rows(1)))
            .step(Step::op("readers still see the old title", "rex", list("post", T).filter(json!({"title": "live"})).count().op()).expect(Expect::Total(1)))
            .step(Step::tick("after the date", AFTER_FAR))
            .step(Step::op("the new title is live", "rex", list("post", T).filter(json!({"title": "v2"})).count().op()).expect(Expect::Total(1)))
            .step(Step::op("the schedule is consumed", "edith", get("post", "$row:live", F)).expect(Expect::Rows(1)))
            .step(Step::tick("running again changes nothing", AFTER_FAR))
            .step(Step::op("no version is pending", "edith", draft_info("post", "$row:live")).fails("not_found", 404))
            .step(Step::op("an archived item has no pending version", "edith", draft_info("post", "$row:old")).fails("not_found", 404)),
        Scenario::new("versions.not_opted_in", "a collection without the workflow has no pending versions", super::fixtures::principals())
            .step(Step::op("ask for a draft", "admin", get_draft("article", "$row:a_draft", &["id"])).fails("workflow_not_enabled", 422).gql_validation())
            .step(Step::op("describe a draft", "admin", draft_info("article", "$row:a_draft")).fails("workflow_not_enabled", 422).gql_validation())
            .step(Step::op("updates are unchanged", "admin", update("article", "$row:a_draft", &["id", "title"], json!({"title": "edited"}))).expect(Expect::Rows(1))),
    ]
}
