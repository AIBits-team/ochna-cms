//! Awkward inputs to lists: pattern characters, empty operand lists, paging
//! past the end, sorting by every type, case and unicode.

use serde_json::json;

use super::fixtures::{articles, things};
use crate::scenario::*;

const T: &[&str] = &["id", "label"];

/// Rows whose labels contain the characters LIKE patterns treat specially.
fn quirks() -> Fixture {
    things()
        .row(
            "q1",
            "thing",
            json!({"label": "100%", "code": "q1", "qty": 4}),
        )
        .row(
            "q2",
            "thing",
            json!({"label": "a_b", "code": "q2", "qty": 6}),
        )
        .row("q3", "thing", json!({"label": "back\\slash", "code": "q3"}))
        .row(
            "q4",
            "thing",
            json!({"label": "axb", "code": "q4", "qty": 8}),
        )
        .row("q5", "thing", json!({"label": "ÉCOLE école", "code": "q5"}))
        .row(
            "q6",
            "thing",
            json!({"label": "it's \"quoted\"", "code": "q6"}),
        )
}

fn on_things(
    id: &'static str,
    title: &'static str,
    label: &'static str,
    filter: serde_json::Value,
    rows: usize,
) -> Scenario {
    Scenario::new(id, title, quirks()).step(
        Step::op(
            label,
            "admin",
            list("thing", T)
                .filter(filter)
                .sort(&["label"])
                .count()
                .op(),
        )
        .expect(Expect::Rows(rows)),
    )
}

pub fn scenarios() -> Vec<Scenario> {
    vec![
        on_things(
            "list.edge.percent",
            "% in an operand is a literal",
            "contains %",
            json!({"label": {"_contains": "%"}}),
            1,
        ),
        on_things(
            "list.edge.underscore",
            "_ in an operand is a literal",
            "contains _",
            json!({"label": {"_contains": "_"}}),
            1,
        ),
        on_things(
            "list.edge.backslash",
            "a backslash in an operand is a literal",
            "contains \\",
            json!({"label": {"_contains": "\\"}}),
            1,
        ),
        on_things(
            "list.edge.starts_with_wildcard",
            "_starts_with a%",
            "starts with 'a_'",
            json!({"label": {"_starts_with": "a_"}}),
            1,
        ),
        on_things(
            "list.edge.ends_with_wildcard",
            "_ends_with %",
            "ends with %",
            json!({"label": {"_ends_with": "%"}}),
            1,
        ),
        on_things(
            "list.edge.quotes",
            "quotes in an operand",
            "eq",
            json!({"label": {"_eq": "it's \"quoted\""}}),
            1,
        ),
        on_things(
            "list.edge.unicode_icontains",
            "_icontains folds non-ASCII case",
            "icontains école",
            json!({"label": {"_icontains": "école"}}),
            1,
        ),
        on_things(
            "list.edge.unicode_contains",
            "_contains is exact for non-ASCII",
            "contains École",
            json!({"label": {"_contains": "école"}}),
            1,
        ),
        on_things(
            "list.edge.in_empty",
            "_in with no values matches nothing",
            "_in []",
            json!({"label": {"_in": []}}),
            0,
        ),
        on_things(
            "list.edge.nin_empty",
            "_nin with no values matches everything",
            "_nin []",
            json!({"label": {"_nin": []}}),
            9,
        ),
        Scenario::new(
            "list.edge.null_operands",
            "null inside _in, _nin and _between is refused",
            quirks(),
        )
        .step(
            Step::op(
                "_in [null, 'one']",
                "admin",
                list("thing", T)
                    .filter(json!({"label": {"_in": [null, "one"]}}))
                    .op(),
            )
            .fails("invalid_value", 400)
            .gql_validation(),
        )
        .step(
            Step::op(
                "_nin ['one', null]",
                "admin",
                list("thing", T)
                    .filter(json!({"label": {"_nin": ["one", null]}}))
                    .op(),
            )
            .fails("invalid_value", 400)
            .gql_validation(),
        )
        .step(
            Step::op(
                "_between [null, 5]",
                "admin",
                list("thing", T)
                    .filter(json!({"qty": {"_between": [null, 5]}}))
                    .op(),
            )
            .fails("invalid_value", 400)
            .gql_validation(),
        ),
        on_things(
            "list.edge.between_reversed",
            "_between with the bounds the wrong way round",
            "between 8 and 4",
            json!({"qty": {"_between": [8, 4]}}),
            0,
        ),
        on_things(
            "list.edge.between_text",
            "_between on a string field",
            "between",
            json!({"label": {"_between": ["a", "b"]}}),
            2,
        ),
        on_things(
            "list.edge.bool_neq",
            "_neq on a nullable boolean keeps NULL rows",
            "ok != true",
            json!({"ok": {"_neq": true}}),
            7,
        ),
        on_things(
            "list.edge.decimal_eq",
            "a decimal compares by value, not by text",
            "price = 12.5",
            json!({"price": {"_eq": "12.5"}}),
            1,
        ),
        on_things(
            "list.edge.bigint_precision",
            "a bigint above 2^53 keeps its digits",
            "big = 9007199254740993",
            json!({"big": {"_eq": 9007199254740993_i64}}),
            1,
        ),
        on_things(
            "list.edge.timestamp_between",
            "_between on timestamps",
            "2025..2026-06",
            json!({"at": {"_between": ["2025-06-01T00:00:00Z", "2026-06-01T00:00:00Z"]}}),
            1,
        ),
        on_things(
            "list.edge.uuid_in",
            "_in on a uuid field",
            "ref in",
            json!({"ref": {"_in": ["00000000-0000-4000-8000-0000000000aa"]}}),
            1,
        ),
        on_things(
            "list.edge.deep_not",
            "_not twice",
            "not not",
            json!({"_not": {"_not": {"label": {"_eq": "one"}}}}),
            1,
        ),
        Scenario::new(
            "list.edge.paging_past_the_end",
            "an offset past the last row",
            articles(),
        )
        .step(
            Step::op(
                "offset 100",
                "admin",
                list("article", &["id"])
                    .sort(&["views"])
                    .offset(100)
                    .count()
                    .op(),
            )
            .expect(Expect::Total(7)),
        )
        .step(
            Step::op(
                "offset = total",
                "admin",
                list("article", &["id"])
                    .sort(&["views"])
                    .offset(7)
                    .limit(5)
                    .op(),
            )
            .expect(Expect::Rows(0)),
        )
        .step(
            Step::op(
                "last row only",
                "admin",
                list("article", &["id"])
                    .sort(&["views"])
                    .offset(6)
                    .limit(5)
                    .op(),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "limit 1 offset 1",
                "admin",
                list("article", &["id", "views"])
                    .sort(&["-views"])
                    .offset(1)
                    .limit(1)
                    .op(),
            )
            .expect(Expect::Rows(1)),
        ),
        Scenario::new(
            "list.edge.default_limit",
            "a list without limit returns the first 100 rows and counts them all",
            articles(),
        )
        .step(
            Step::op(
                "120 more rows",
                "admin",
                create_many(
                    "article",
                    &["id"],
                    (0..120)
                        .map(|i| json!({"title": format!("row {i:03}"), "views": 1000 + i}))
                        .collect(),
                ),
            )
            .expect(Expect::Rows(120)),
        )
        .step(
            Step::op(
                "no limit",
                "admin",
                list("article", &["id", "views"])
                    .sort(&["views"])
                    .count()
                    .op(),
            )
            .expect(Expect::Rows(100)),
        )
        .step(
            Step::op(
                "second page",
                "admin",
                list("article", &["id", "views"])
                    .sort(&["views"])
                    .offset(100)
                    .count()
                    .op(),
            )
            .expect(Expect::Rows(27)),
        ),
        Scenario::new("list.edge.sort_types", "sorting by every type", quirks())
            .step(
                Step::op(
                    "timestamp desc",
                    "admin",
                    list("thing", &["id", "label", "at"])
                        .filter(json!({"at": {"_nnull": true}}))
                        .sort(&["-at"])
                        .op(),
                )
                .expect(Expect::Rows(3)),
            )
            .step(
                Step::op(
                    "decimal asc",
                    "admin",
                    list("thing", &["id", "label", "price"])
                        .filter(json!({"price": {"_nnull": true}}))
                        .sort(&["price"])
                        .op(),
                )
                .expect(Expect::Rows(3)),
            )
            .step(
                Step::op(
                    "boolean then label",
                    "admin",
                    list("thing", &["id", "label", "ok"])
                        .filter(json!({"ok": {"_nnull": true}}))
                        .sort(&["ok", "label"])
                        .op(),
                )
                .expect(Expect::Rows(3)),
            )
            .step(
                Step::op(
                    "bigint desc with nulls",
                    "admin",
                    list("thing", &["id", "label", "big"])
                        .sort(&["-big", "label"])
                        .op(),
                )
                .expect(Expect::Rows(9)),
            )
            .step(
                Step::op(
                    "string with symbols and accents",
                    "admin",
                    list("thing", T).sort(&["label"]).op(),
                )
                .expect(Expect::Rows(9)),
            ),
        Scenario::new(
            "list.edge.sort_system_columns",
            "sorting by system columns; ids have no ordering operators",
            articles(),
        )
        .step(
            Step::op(
                "created_at desc",
                "admin",
                list("article", &["id", "created_at"])
                    .sort(&["-created_at"])
                    .op(),
            )
            .expect(Expect::Rows(7)),
        )
        .step(
            Step::op(
                "id asc",
                "admin",
                list("article", &["id"]).sort(&["id"]).op(),
            )
            .expect(Expect::Rows(7)),
        )
        .step(
            Step::op(
                "_gt on an id",
                "admin",
                list("article", &["id"])
                    .filter(json!({"id": {"_gt": "$row:gamma"}}))
                    .sort(&["id"])
                    .op(),
            )
            .fails("invalid_operator", 400)
            .gql_validation(),
        ),
        Scenario::new(
            "list.edge.json_sort_refused",
            "sorting by a json field is allowed",
            things(),
        )
        .step(Step::op(
            "sort",
            "admin",
            list("thing", T).sort(&["meta"]).op(),
        )),
        Scenario::new("list.edge.empty_fields", "an empty selection", articles()).step(
            Step::op("no fields", "admin", list("article", &[]).count().op())
                .fails("invalid_operation", 400)
                .gql_validation(),
        ),
    ]
}
