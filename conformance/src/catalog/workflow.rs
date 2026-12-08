//! The content workflow (ADR-013): the same behaviour through REST, GraphQL
//! and SOAP. Visibility per principal, the `publish` permission, transitions,
//! scheduling with a controlled clock and the unchanged behaviour of
//! collections that did not opt in.
//!
//! Scheduled times are far in the future and the scheduler is run with
//! `Step::tick`, so the wall clock never decides a scenario.

use serde_json::json;

use crate::scenario::*;

const F: &[&str] = &[
    "id",
    "title",
    "status",
    "published_at",
    "publish_at",
    "unpublish_at",
];
const S: &[&str] = &["id", "status"];

const FAR: &str = "2099-01-01T00:00:00Z";
const FARTHER: &str = "2099-02-01T00:00:00Z";
const AFTER_FAR: &str = "2099-01-15T00:00:00Z";
const AFTER_FARTHER: &str = "2099-03-01T00:00:00Z";
const BEFORE_FAR: &str = "2098-12-01T00:00:00Z";

fn post_fields() -> serde_json::Value {
    json!([
        {"name": "title", "type": "string", "nullable": false},
        {"name": "body", "type": "text"},
        {"name": "owner", "type": "uuid"},
    ])
}

/// A `post` collection with the workflow and one principal per capability.
///
/// Roles: `reader` (read), `writer` (read, create, update), `editor` (read,
/// create, update, publish), `desk` (read and publish limited to its own
/// items) and Public (read). Users `rex`, `wanda`, `edith` and `dana`; tokens
/// `edith_pat`. Rows: a draft, a published one, an archived one, a draft owned
/// by `dana`, a draft with `publish_at` and a published one with `unpublish_at`.
pub(super) fn posts() -> Fixture {
    Fixture::new()
        .workflow_collection("post", post_fields())
        .role("reader", json!([{"collection": "post", "action": "read"}]))
        .role(
            "writer",
            json!([
                {"collection": "post", "action": "read"},
                {"collection": "post", "action": "create"},
                {"collection": "post", "action": "update"},
            ]),
        )
        .role(
            "editor",
            json!([
                {"collection": "post", "action": "read"},
                {"collection": "post", "action": "create"},
                {"collection": "post", "action": "update"},
                {"collection": "post", "action": "publish"},
            ]),
        )
        .role(
            "desk",
            json!([
                {"collection": "post", "action": "read"},
                {"collection": "post", "action": "publish", "filter": {"owner": "$CURRENT_USER"}},
            ]),
        )
        .role("public", json!([{"collection": "post", "action": "read"}]))
        .user("rex", Some("reader"))
        .user("wanda", Some("writer"))
        .user("edith", Some("editor"))
        .user("dana", Some("desk"))
        .token("edith_pat", "edith")
        .row("draft", "post", json!({"title": "a draft", "status": "draft"}))
        .row("live", "post", json!({"title": "live", "status": "published", "published_at": "2026-01-01T00:00:00Z"}))
        .row("old", "post", json!({"title": "old", "status": "archived", "published_at": "2025-01-01T00:00:00Z"}))
        .row("dana_draft", "post", json!({"title": "dana draft", "status": "draft", "owner": "$user:dana"}))
        .row("queued", "post", json!({"title": "queued", "status": "draft", "publish_at": FAR}))
        .row("expiring", "post", json!({"title": "expiring", "status": "published", "published_at": "2026-01-01T00:00:00Z", "unpublish_at": FARTHER}))
}

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario::new("workflow.visibility", "who sees which items by default: published for readers and the public, everything for those who write or publish", posts())
            .step(Step::op("administrator", "admin", list("post", S).count().op()).expect(Expect::Total(6)))
            .step(Step::op("reader", "rex", list("post", S).count().op()).expect(Expect::Total(2)))
            .step(Step::op("public", "anon", list("post", S).count().op()).expect(Expect::Total(2)))
            .step(Step::op("writer", "wanda", list("post", S).count().op()).expect(Expect::Total(6)))
            .step(Step::op("editor", "edith", list("post", S).count().op()).expect(Expect::Total(6)))
            .step(Step::op("editor by token", "edith_pat", list("post", S).count().op()).expect(Expect::Total(6)))
            .step(Step::op("publisher of its own items sees all of them", "dana", list("post", S).count().op()).expect(Expect::Total(2 + 1)))
            .step(Step::op("a reader filtering for drafts finds none", "rex", list("post", S).filter(json!({"status": "draft"})).count().op()).expect(Expect::Total(0)))
            .step(Step::op("a reader asking for archived finds none", "rex", list("post", S).filter(json!({"status": {"_in": ["archived", "draft"]}})).count().op()).expect(Expect::Total(0)))
            .step(Step::op("a writer filtering for drafts", "wanda", list("post", S).filter(json!({"status": "draft"})).count().op()).expect(Expect::Total(3)))
            .step(Step::op("get a draft as a reader", "rex", get("post", "$row:draft", S)).expect(Expect::Null))
            .step(Step::op("get an archived item as the public", "anon", get("post", "$row:old", S)).expect(Expect::Null))
            .step(Step::op("get a published item as the public", "anon", get("post", "$row:live", S)).expect(Expect::Rows(1)))
            .step(Step::op("get a draft as a writer", "wanda", get("post", "$row:draft", S)).expect(Expect::Rows(1)))
            .step(Step::op("a reader has no update permission", "rex", update("post", "$row:draft", S, json!({"title": "x"}))).fails("forbidden", 403))
            .step(Step::op("a writer updates a draft", "wanda", update("post", "$row:draft", S, json!({"title": "edited"})))),
        Scenario::new("workflow.publish_permission", "publishing needs the publish permission, with its row filter", posts())
            .step(Step::op("reader", "rex", publish("post", "$row:draft", S)).fails("forbidden", 403))
            .step(Step::op("writer cannot publish what it may edit", "wanda", publish("post", "$row:draft", S)).fails("forbidden", 403))
            .step(Step::op("public", "anon", publish("post", "$row:draft", S)).fails("unauthenticated", 401))
            .step(Step::op("unpublish needs it too", "wanda", unpublish("post", "$row:live", false, S)).fails("forbidden", 403))
            .step(Step::op("schedule needs it too", "wanda", schedule("post", "$row:draft", Some(Some(FAR)), None, S)).fails("forbidden", 403))
            .step(Step::op("nothing changed", "admin", list("post", S).filter(json!({"status": "published"})).count().op()).expect(Expect::Total(2)))
            .step(Step::op("the editor publishes", "edith", publish("post", "$row:draft", F)).expect(Expect::Rows(1)))
            .step(Step::op("the item is now public", "anon", get("post", "$row:draft", S)).expect(Expect::Rows(1)))
            .step(Step::op("the desk publishes its own item", "dana", publish("post", "$row:dana_draft", S)).expect(Expect::Rows(1)))
            .step(Step::op("not an item outside its filter", "dana", publish("post", "$row:queued", S)).fails("not_found", 404))
            .step(Step::op("publishing a published item is not an error", "edith", publish("post", "$row:live", S)).expect(Expect::Rows(1)))
            .step(Step::op("by token", "edith_pat", unpublish("post", "$row:draft", false, S)).expect(Expect::Rows(1))),
        Scenario::new("workflow.transitions", "publish, unpublish, archive: idempotent single-item transitions", posts())
            .step(Step::op("publish a draft", "edith", publish("post", "$row:draft", F)).expect(Expect::Rows(1)))
            .step(Step::op("publishing again changes nothing", "edith", publish("post", "$row:draft", F)).expect(Expect::Rows(1)))
            .step(Step::op("unpublish to draft", "edith", unpublish("post", "$row:draft", false, F)).expect(Expect::Rows(1)))
            .step(Step::op("unpublishing a draft changes nothing", "edith", unpublish("post", "$row:draft", false, F)).expect(Expect::Rows(1)))
            .step(Step::op("publish again", "edith", publish("post", "$row:draft", S)))
            .step(Step::op("archive", "edith", unpublish("post", "$row:draft", true, S)).expect(Expect::Rows(1)))
            .step(Step::op("an archived item can be published again", "edith", publish("post", "$row:old", S)).expect(Expect::Rows(1)))
            .step(Step::op("a reader sees what is published", "rex", list("post", S).count().op()).expect(Expect::Total(3)))
            .step(Step::op("an unknown item", "edith", publish("post", "00000000-0000-4000-8000-00000000ffff", S)).fails("not_found", 404)),
        Scenario::new("workflow.managed_fields", "status and the date columns are managed: ordinary writes cannot set them", posts())
            .step(Step::op("create with a status", "edith", create("post", S, json!({"title": "x", "status": "published"}))).fails("invalid_value", 400).gql_validation())
            .step(Step::op("update the status", "edith", update("post", "$row:draft", S, json!({"status": "published"}))).fails("invalid_value", 400).gql_validation())
            .step(Step::op("update a schedule date", "edith", update("post", "$row:draft", S, json!({"publish_at": FAR}))).fails("invalid_value", 400).gql_validation())
            .step(Step::op("a new item is a draft", "edith", create("post", F, json!({"title": "fresh"}))).expect(Expect::Rows(1)))
            .step(Step::op("and invisible to readers", "rex", list("post", S).count().op()).expect(Expect::Total(2)))
            .step(Step::op("the status is filterable and sortable", "edith", list("post", S).filter(json!({"status": {"_in": ["draft", "archived"]}})).sort(&["status", "title"]).count().op()).expect(Expect::Total(5))),
        Scenario::new("workflow.schedule", "scheduled publication and unpublication, run by the scheduler with a controlled clock", posts())
            .step(Step::op("a past date is refused", "edith", schedule("post", "$row:draft", Some(Some("2001-01-01T00:00:00Z")), None, F)).fails("invalid_value", 400))
            .step(Step::op("unpublish_at must follow publish_at", "edith", schedule("post", "$row:draft", Some(Some(FARTHER)), Some(Some(FAR)), F)).fails("invalid_value", 400))
            .step(Step::op("a published item cannot be scheduled for publication", "edith", schedule("post", "$row:live", Some(Some(FAR)), None, F)).fails("invalid_state", 409))
            .step(Step::op("schedule a draft", "edith", schedule("post", "$row:draft", Some(Some(FAR)), None, F)).expect(Expect::Rows(1)))
            .step(Step::tick("before the date nothing is due", BEFORE_FAR))
            .step(Step::op("still a draft", "rex", list("post", S).count().op()).expect(Expect::Total(2)))
            .step(Step::tick("after the date", AFTER_FAR))
            .step(Step::op("both queued items were published", "rex", list("post", S).count().op()).expect(Expect::Total(4)))
            .step(Step::op("the item carries the publication time", "rex", get("post", "$row:draft", F)).expect(Expect::Rows(1)))
            .step(Step::tick("running again changes nothing", AFTER_FAR))
            .step(Step::op("schedule an unpublication", "edith", schedule("post", "$row:live", None, Some(Some(FARTHER)), F)).expect(Expect::Rows(1)))
            .step(Step::tick("after the unpublish date", AFTER_FARTHER))
            .step(Step::op("both expiring items went back to draft", "rex", list("post", S).count().op()).expect(Expect::Total(2)))
            .step(Step::op("they are drafts", "edith", list("post", S).filter(json!({"status": "draft"})).count().op()).expect(Expect::Total(3)))
            .step(Step::op("a writer cannot schedule", "wanda", schedule("post", "$row:old", Some(Some(FAR)), None, F)).fails("forbidden", 403)),
        Scenario::new("workflow.schedule_clear", "a schedule can be cleared; a manual publish consumes it", posts())
            .step(Step::op("clear the queued publication", "edith", schedule("post", "$row:queued", Some(None), None, F)).expect(Expect::Rows(1)))
            .step(Step::tick("nothing is due", AFTER_FAR))
            .step(Step::op("still a draft", "rex", list("post", S).count().op()).expect(Expect::Total(2)))
            .step(Step::op("schedule it again", "edith", schedule("post", "$row:queued", Some(Some(FAR)), None, F)).expect(Expect::Rows(1)))
            .step(Step::op("publish it by hand", "edith", publish("post", "$row:queued", F)).expect(Expect::Rows(1)))
            .step(Step::tick("the consumed schedule does not fire", AFTER_FAR))
            .step(Step::op("published once", "rex", list("post", S).count().op()).expect(Expect::Total(3))),
        Scenario::new("workflow.not_opted_in", "a collection without the workflow has no status, no verbs and unchanged visibility", super::fixtures::principals())
            .step(Step::op("publish", "admin", publish("article", "$row:a_draft", S)).fails("workflow_not_enabled", 422).gql_validation())
            .step(Step::op("reads are unchanged", "alice", list("article", &["id", "status"]).count().op()).expect(Expect::Total(2)))
            .step(Step::op("the status is an ordinary field", "alice", create("article", &["id", "status"], json!({"title": "x", "status": "review"}))).expect(Expect::Rows(1))),
        Scenario::new("workflow.enable_later", "enabling the workflow on a collection that has items keeps them published", Fixture::new()
            .collection("note", json!([{"name": "text", "type": "string", "nullable": false}]))
            .role("reader", json!([{"collection": "note", "action": "read"}]))
            .user("rex", Some("reader"))
            .row("one", "note", json!({"text": "one"}))
            .row("two", "note", json!({"text": "two"})))
            .step(Step::op("no status yet", "rex", list("note", S).op()).fails("unknown_field", 422).gql_validation())
            .step(Step::admin("enable", "PATCH", "/schema/collections/note", Some(json!({"workflow": "draft_publish", "confirm": true}))))
            .step(Step::op("the existing items stay visible", "rex", list("note", S).count().op()).expect(Expect::Total(2)))
            .step(Step::op("and are published", "admin", list("note", S).filter(json!({"status": "published"})).count().op()).expect(Expect::Total(2)))
            .step(Step::op("a new item is a draft", "admin", create("note", S, json!({"text": "three"}))).expect(Expect::Rows(1)))
            .step(Step::op("the reader does not see it", "rex", list("note", S).count().op()).expect(Expect::Total(2)))
            .step(Step::op("the administrator publishes it", "admin", publish("note", "$row:one", S)).expect(Expect::Rows(1))),
    ]
}
