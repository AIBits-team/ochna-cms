//! Schema changes made while the node runs: every protocol must serve the new
//! shape on the next request, without a restart (ADR-002).

use serde_json::json;

use super::fixtures::{articles, principals};
use crate::scenario::*;

const R: &[&str] = &["id", "title", "views", "status"];

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario::new("schema.add_field", "a new field is selectable, filterable, sortable and writable at once", articles())
            .step(Step::op("not yet there", "admin", list("article", &["id", "rating"]).op()).fails("unknown_field", 422).gql_validation())
            .step(Step::admin("add the field", "POST", "/schema/collections/article/fields", Some(json!({"name": "rating", "type": "decimal"}))))
            .step(Step::op("create with it", "admin", create("article", &["id", "title", "rating"], json!({"title": "rated", "rating": "4.5"}))).expect(Expect::Rows(1)))
            .step(Step::op("update with it", "admin", update("article", "$row:alpha", &["id", "rating"], json!({"rating": "1.25"}))))
            .step(Step::op("filter and sort by it", "admin", list("article", &["id", "title", "rating"]).filter(json!({"rating": {"_gt": "1"}})).sort(&["-rating"]).count().op()).expect(Expect::Total(2)))
            .step(Step::op("every field", "admin", list("article", ALL).sort(&["views"]).op()).expect(Expect::Rows(8))),
        Scenario::new("schema.rename_field", "a renamed field: the old name goes, the new one carries the data", articles())
            .step(Step::admin("rename", "PATCH", "/schema/collections/article/fields/secret", Some(json!({"name": "classified"}))))
            .step(Step::op("old name", "admin", list("article", &["id", "secret"]).op()).fails("unknown_field", 422).gql_validation())
            .step(Step::op("new name keeps the data", "admin", list("article", &["id", "classified"]).filter(json!({"classified": {"_eq": "s-beta"}})).op()).expect(Expect::Rows(1)))
            .step(Step::op("write under the new name", "admin", update("article", "$row:gamma", &["id", "classified"], json!({"classified": "new"})))),
        Scenario::new("schema.drop_field", "a dropped field disappears from reads and writes", articles())
            .step(Step::op("readable before", "admin", list("article", &["id", "body"]).filter(json!({"body": {"_nnull": true}})).op()).expect(Expect::Rows(4)))
            .step(Step::admin("drop", "DELETE", "/schema/collections/article/fields/body?confirm=true", None))
            .step(Step::op("select", "admin", list("article", &["id", "body"]).op()).fails("unknown_field", 422).gql_validation())
            .step(Step::op("write", "admin", create("article", &["id"], json!({"title": "x", "body": "y"}))).fails("unknown_field", 422).gql_validation())
            .step(Step::op("the rest still works", "admin", list("article", ALL).count().op()).expect(Expect::Total(7))),
        Scenario::new("schema.create_collection", "a new collection is served by every protocol", articles())
            .step(Step::op("not yet there", "admin", list("note", &["id"]).op()).fails("unknown_collection", 404).gql_validation())
            .step(Step::admin("create", "POST", "/schema/collections", Some(json!({"name": "note", "fields": [{"name": "text", "type": "string", "nullable": false}, {"name": "pinned", "type": "boolean"}]}))))
            .step(Step::op("empty", "admin", list("note", ALL).count().op()).expect(Expect::Total(0)))
            .step(Step::op("create", "admin", create("note", ALL, json!({"text": "hello", "pinned": true}))))
            .step(Step::op("list", "admin", list("note", &["id", "text", "pinned"]).filter(json!({"pinned": true})).count().op()).expect(Expect::Total(1))),
        Scenario::new("schema.drop_collection", "a dropped collection is gone everywhere", articles())
            .step(Step::op("there", "admin", list("article", R).count().op()).expect(Expect::Total(7)))
            .step(Step::admin("drop", "DELETE", "/schema/collections/article?confirm=true", None))
            .step(Step::op("list", "admin", list("article", R).op()).fails("unknown_collection", 404).gql_validation())
            .step(Step::op("create", "admin", create("article", R, json!({"title": "x"}))).fails("unknown_collection", 404).gql_validation()),
        Scenario::new("schema.drop_and_recreate", "a recreated collection starts empty", articles())
            .step(Step::admin("drop", "DELETE", "/schema/collections/article?confirm=true", None))
            .step(Step::admin("create again", "POST", "/schema/collections", Some(json!({"name": "article", "fields": [{"name": "title", "type": "string"}]}))))
            .step(Step::op("empty", "admin", list("article", &["id", "title"]).count().op()).expect(Expect::Total(0)))
            .step(Step::op("old field is gone", "admin", list("article", &["id", "views"]).op()).fails("unknown_field", 422).gql_validation())
            .step(Step::op("create", "admin", create("article", &["id", "title"], json!({"title": "fresh"})))),
        Scenario::new("schema.new_field_needs_permission", "a field added later is not readable by an allow-list that does not name it", principals())
            .step(Step::admin("add", "POST", "/schema/collections/article/fields", Some(json!({"name": "extra", "type": "string"}))))
            .step(Step::op("restricted reader", "rita", list("article", &["id", "extra"]).op()).fails("field_not_allowed", 403))
            .step(Step::op("restricted reader filters on it", "rita", list("article", R).filter(json!({"extra": {"_null": true}})).op()).fails("field_not_allowed", 403))
            .step(Step::op("restricted writer", "rita", create("article", R, json!({"title": "x", "extra": "y"}))).fails("field_not_allowed", 403))
            .step(Step::op("the administrator", "admin", create("article", &["id", "extra"], json!({"title": "x", "extra": "y"})))),
        Scenario::new("schema.new_field_nullable_default", "rows that existed before a new field read it as null", articles())
            .step(Step::admin("add", "POST", "/schema/collections/article/fields", Some(json!({"name": "note", "type": "string"}))))
            .step(Step::op("old rows", "admin", list("article", &["id", "note"]).filter(json!({"note": {"_null": true}})).count().op()).expect(Expect::Total(7))),
    ]
}
