//! Errors a client can cause: unknown collections and fields, malformed
//! filters, bad paging, as the administrator and as restricted principals.

use serde_json::json;

use super::fixtures::{articles, principals};
use crate::scenario::*;

const SOAP_ID: &str =
    "the SOAP `Uuid` type is an XSD pattern: an id that is not a UUID cannot be written";
const R: &[&str] = &["id", "title", "views", "status"];

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario::new(
            "err.unknown_collection",
            "an unknown collection, every verb",
            articles(),
        )
        .step(
            Step::op("list", "admin", list("nope", &["id"]).op())
                .fails("unknown_collection", 404)
                .gql_validation(),
        )
        .step(
            Step::op("get", "admin", get("nope", "$row:alpha", &["id"]))
                .fails("unknown_collection", 404)
                .gql_validation(),
        )
        .step(
            Step::op(
                "create",
                "admin",
                create("nope", &["id"], json!({"title": "x"})),
            )
            .fails("unknown_collection", 404)
            .gql_validation(),
        )
        .step(
            Step::op(
                "update",
                "admin",
                update("nope", "$row:alpha", &["id"], json!({"title": "x"})),
            )
            .fails("unknown_collection", 404)
            .gql_validation(),
        )
        .step(
            Step::op("delete", "admin", delete("nope", "$row:alpha"))
                .fails("unknown_collection", 404)
                .gql_validation(),
        )
        .step(
            Step::op(
                "update-many",
                "admin",
                update_keys("nope", &["$row:alpha"], &["id"], json!({"title": "x"})),
            )
            .fails("unknown_collection", 404)
            .gql_validation(),
        )
        .step(
            Step::op("delete-many", "admin", delete_keys("nope", &["$row:alpha"]))
                .fails("unknown_collection", 404)
                .gql_validation(),
        ),
        Scenario::new(
            "err.unknown_field.select",
            "an unknown field in the selection",
            articles(),
        )
        .step(
            Step::op("list", "admin", list("article", &["id", "nope"]).op())
                .fails("unknown_field", 422)
                .gql_validation(),
        )
        .step(
            Step::op(
                "get",
                "admin",
                get("article", "$row:alpha", &["id", "nope"]),
            )
            .fails("unknown_field", 422)
            .gql_validation(),
        ),
        Scenario::new(
            "err.unknown_field.filter",
            "an unknown field in a filter",
            articles(),
        )
        .step(
            Step::op(
                "list",
                "admin",
                list("article", R).filter(json!({"nope": {"_eq": 1}})).op(),
            )
            .fails("unknown_field", 422)
            .gql_validation(),
        )
        .step(
            Step::op(
                "nested",
                "admin",
                list("article", R)
                    .filter(json!({"_or": [{"title": "a"}, {"nope": 1}]}))
                    .op(),
            )
            .fails("unknown_field", 422)
            .gql_validation(),
        )
        .step(
            Step::op(
                "update-many",
                "admin",
                update_where(
                    "article",
                    json!({"nope": 1}),
                    &["id"],
                    json!({"title": "x"}),
                ),
            )
            .fails("unknown_field", 422)
            .gql_validation(),
        )
        .step(
            Step::op(
                "delete-many",
                "admin",
                delete_where("article", json!({"nope": 1})),
            )
            .fails("unknown_field", 422)
            .gql_validation(),
        ),
        Scenario::new(
            "err.unknown_field.sort",
            "an unknown field in the sort",
            articles(),
        )
        .step(
            Step::op("list", "admin", list("article", R).sort(&["nope"]).op())
                .fails("unknown_field", 422)
                .gql_validation(),
        ),
        Scenario::new(
            "err.unknown_field.write",
            "an unknown field in a written row",
            articles(),
        )
        .step(
            Step::op(
                "create",
                "admin",
                create("article", R, json!({"title": "x", "nope": 1})),
            )
            .fails("unknown_field", 422)
            .gql_validation(),
        )
        .step(
            Step::op(
                "create-many",
                "admin",
                create_many(
                    "article",
                    R,
                    vec![json!({"title": "x"}), json!({"title": "y", "nope": 1})],
                ),
            )
            .fails("unknown_field", 422)
            .gql_validation(),
        )
        .step(
            Step::op(
                "update",
                "admin",
                update("article", "$row:alpha", R, json!({"nope": 1})),
            )
            .fails("unknown_field", 422)
            .gql_validation(),
        )
        .step(
            Step::op(
                "update-many",
                "admin",
                update_keys("article", &["$row:alpha"], R, json!({"nope": 1})),
            )
            .fails("unknown_field", 422)
            .gql_validation(),
        )
        .step(
            Step::op(
                "nothing was written",
                "admin",
                list("article", R).count().op(),
            )
            .expect(Expect::Total(7)),
        ),
        Scenario::new(
            "err.system_columns_are_not_writable",
            "id and timestamps cannot be set by a client",
            articles(),
        )
        .step(
            Step::op(
                "create with id",
                "admin",
                create(
                    "article",
                    R,
                    json!({"title": "x", "id": "00000000-0000-4000-8000-0000000000bb"}),
                ),
            )
            .fails("invalid_value", 400)
            .gql_validation(),
        )
        .step(
            Step::op(
                "update created_at",
                "admin",
                update(
                    "article",
                    "$row:alpha",
                    R,
                    json!({"created_at": "2020-01-01T00:00:00Z"}),
                ),
            )
            .fails("invalid_value", 400)
            .gql_validation(),
        ),
        Scenario::new(
            "err.filter.unknown_operator",
            "an unknown filter operator",
            articles(),
        )
        .step(
            Step::op(
                "list",
                "admin",
                list("article", R)
                    .filter(json!({"title": {"_like": "a%"}}))
                    .op(),
            )
            .fails("invalid_operator", 400)
            .gql_validation()
            .soap_typed(SOAP_TYPED_FILTER),
        ),
        Scenario::new(
            "err.filter.operand_type",
            "operands of the wrong shape",
            articles(),
        )
        .step(
            Step::op(
                "_in needs a list",
                "admin",
                list("article", R).filter(json!({"views": {"_in": 5}})).op(),
            )
            .fails("invalid_filter", 400)
            .soap_typed(SOAP_TYPED_FILTER),
        )
        .step(
            Step::op(
                "_between needs two values",
                "admin",
                list("article", R)
                    .filter(json!({"views": {"_between": [1]}}))
                    .op(),
            )
            .fails("invalid_filter", 400)
            .soap_typed(SOAP_TYPED_FILTER),
        )
        .step(
            Step::op(
                "_contains on a number",
                "admin",
                list("article", R)
                    .filter(json!({"views": {"_contains": "1"}}))
                    .op(),
            )
            .fails("invalid_operator", 400)
            .gql_validation(),
        )
        .step(
            Step::op(
                "_gt with a string for an integer",
                "admin",
                list("article", R)
                    .filter(json!({"views": {"_gt": "many"}}))
                    .op(),
            )
            .fails("invalid_value", 400)
            .gql_validation(),
        )
        .step(
            Step::op(
                "_and needs a list",
                "admin",
                list("article", R)
                    .filter(json!({"_and": {"title": "a"}}))
                    .op(),
            )
            .fails("invalid_filter", 400)
            .soap_typed(SOAP_TYPED_FILTER),
        ),
        Scenario::new(
            "err.filter.too_many_values",
            "_in above the value limit",
            articles(),
        )
        .step(
            Step::op(
                "1001 values",
                "admin",
                list("article", R)
                    .filter(json!({"views": {"_in": (0..1001).collect::<Vec<i64>>()}}))
                    .op(),
            )
            .fails("limit_exceeded", 400)
            .soap_typed(SOAP_TYPED_FILTER),
        ),
        Scenario::new("err.paging.limit", "a limit above the maximum", articles()).step(
            Step::op(
                "limit above the maximum",
                "admin",
                list("article", R).limit(1001).op(),
            )
            .fails("limit_exceeded", 400),
        ),
        Scenario::new("err.invalid_ids", "an id that is not a UUID", articles())
            .step(
                Step::op("get", "admin", get("article", "not-a-uuid", R))
                    .fails("invalid_value", 400)
                    .soap_typed(SOAP_ID),
            )
            .step(
                Step::op(
                    "update",
                    "admin",
                    update("article", "not-a-uuid", R, json!({"title": "x"})),
                )
                .fails("invalid_value", 400)
                .soap_typed(SOAP_ID),
            )
            .step(
                Step::op("delete", "admin", delete("article", "not-a-uuid"))
                    .fails("invalid_value", 400)
                    .soap_typed(SOAP_ID),
            ),
        // A caller who may not read anything still hears about unknown things in a way that
        // does not depend on the protocol.
        Scenario::new(
            "err.restricted.unknown_collection",
            "an unknown collection does not leak to callers without access",
            principals(),
        )
        .step(
            Step::op("restricted", "rita", list("nope", &["id"]).op())
                .fails("forbidden", 403)
                .gql_validation(),
        )
        .step(
            Step::op("public", "anon", list("nope", &["id"]).op())
                .fails("unauthenticated", 401)
                .gql_validation(),
        )
        .step(
            Step::op("empty role", "nobody", list("nope", &["id"]).op())
                .fails("forbidden", 403)
                .gql_validation(),
        ),
        Scenario::new(
            "err.restricted.unknown_field",
            "unknown field as restricted principals",
            principals(),
        )
        .step(
            Step::op("select", "rita", list("article", &["id", "nope"]).op())
                .fails("unknown_field", 422)
                .gql_validation(),
        )
        .step(
            Step::op(
                "filter",
                "rita",
                list("article", R).filter(json!({"nope": 1})).op(),
            )
            .fails("unknown_field", 422)
            .gql_validation(),
        )
        .step(
            Step::op("sort", "rita", list("article", R).sort(&["nope"]).op())
                .fails("unknown_field", 422)
                .gql_validation(),
        )
        .step(
            Step::op(
                "write",
                "rita",
                create("article", R, json!({"title": "x", "nope": 1})),
            )
            .fails("unknown_field", 422)
            .gql_validation(),
        )
        .step(
            Step::op(
                "anonymous select",
                "anon",
                list("article", &["id", "nope"]).op(),
            )
            .fails("unknown_field", 422)
            .gql_validation(),
        ),
    ]
}
