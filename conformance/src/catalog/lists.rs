//! Lists and gets: every operator, sorting, paging, counts.

use serde_json::{Value, json};

use super::fixtures::{articles, things};
use crate::scenario::*;

/// The fields the list scenarios read.
const F: &[&str] = &["id", "title", "views", "status", "owner", "body", "slug"];

/// `title` of the 7 articles, for readability of the expectations:
/// alpha beta gamma Delta epsilon zeta eta (views 10 20 30 40 50 0 5).
fn filter_case(id: &'static str, title: &'static str, filter: Value, rows: usize) -> Scenario {
    Scenario::new(id, title, articles()).step(
        Step::op(
            "filtered list",
            "admin",
            list("article", F).filter(filter).count().op(),
        )
        .expect(Expect::Rows(rows)),
    )
}

pub fn scenarios() -> Vec<Scenario> {
    let mut v = vec![
        Scenario::new("list.plain", "list everything with total_count", articles()).step(
            Step::op("list", "admin", list("article", F).count().op()).expect(Expect::Total(7)),
        ),
        Scenario::new(
            "list.all_fields",
            "every field, system columns included",
            articles(),
        )
        .step(
            Step::op("list", "admin", list("article", ALL).sort(&["views"]).op())
                .expect(Expect::Rows(7)),
        ),
    ];

    // ---- every operator
    v.extend([
        filter_case("list.op.eq", "_eq", json!({"title": {"_eq": "alpha"}}), 1),
        filter_case(
            "list.op.eq_null",
            "_eq null is IS NULL",
            json!({"owner": {"_eq": null}}),
            6,
        ),
        filter_case(
            "list.op.neq",
            "_neq counts NULL as different",
            json!({"status": {"_neq": "published"}}),
            5,
        ),
        filter_case(
            "list.op.in",
            "_in",
            json!({"title": {"_in": ["alpha", "beta", "nope"]}}),
            2,
        ),
        filter_case(
            "list.op.nin",
            "_nin",
            json!({"views": {"_nin": [10, 20, 30, 40, 50]}}),
            2,
        ),
        filter_case("list.op.lt", "_lt", json!({"views": {"_lt": 10}}), 2),
        filter_case("list.op.lte", "_lte", json!({"views": {"_lte": 10}}), 3),
        filter_case("list.op.gt", "_gt", json!({"views": {"_gt": 30}}), 2),
        filter_case("list.op.gte", "_gte", json!({"views": {"_gte": 30}}), 3),
        filter_case(
            "list.op.between",
            "_between (inclusive)",
            json!({"views": {"_between": [20, 40]}}),
            3,
        ),
        filter_case(
            "list.op.range",
            "two operators on one field",
            json!({"views": {"_gte": 10, "_lt": 40}}),
            3,
        ),
        filter_case(
            "list.op.contains",
            "_contains is case sensitive",
            json!({"body": {"_contains": "ust"}}),
            2,
        ),
        filter_case(
            "list.op.contains_case",
            "_contains does not ignore case",
            json!({"body": {"_contains": "RUST"}}),
            0,
        ),
        filter_case(
            "list.op.icontains",
            "_icontains",
            json!({"body": {"_icontains": "RUST"}}),
            2,
        ),
        filter_case(
            "list.op.starts_with",
            "_starts_with",
            json!({"title": {"_starts_with": "al"}}),
            1,
        ),
        filter_case(
            "list.op.istarts_with",
            "_istarts_with",
            json!({"title": {"_istarts_with": "DEL"}}),
            1,
        ),
        filter_case(
            "list.op.ends_with",
            "_ends_with",
            json!({"title": {"_ends_with": "ta"}}),
            4,
        ),
        filter_case(
            "list.op.null",
            "_null true",
            json!({"owner": {"_null": true}}),
            6,
        ),
        filter_case(
            "list.op.null_false",
            "_null false",
            json!({"owner": {"_null": false}}),
            1,
        ),
        filter_case(
            "list.op.nnull",
            "_nnull true",
            json!({"owner": {"_nnull": true}}),
            1,
        ),
        filter_case(
            "list.op.empty",
            "_empty true matches NULL and ''",
            json!({"body": {"_empty": true}}),
            4,
        ),
        filter_case(
            "list.op.empty_false",
            "_empty false",
            json!({"body": {"_empty": false}}),
            3,
        ),
        filter_case(
            "list.op.uuid_eq",
            "uuid field _eq",
            json!({"owner": {"_eq": "00000000-0000-4000-8000-0000000000aa"}}),
            1,
        ),
        filter_case(
            "list.op.id_in",
            "id _in with row references",
            json!({"id": {"_in": ["$row:alpha", "$row:beta", "$row:eta"]}}),
            3,
        ),
        filter_case(
            "list.op.timestamp",
            "system timestamp _lte",
            json!({"created_at": {"_lte": "2026-01-01T00:00:02Z"}}),
            3,
        ),
        filter_case(
            "list.op.timestamp_offset",
            "timestamp with a UTC offset",
            json!({"created_at": {"_lt": "2026-01-01T01:00:03+01:00"}}),
            3,
        ),
        filter_case(
            "list.op.updated_at",
            "updated_at before 2000 matches nothing",
            json!({"updated_at": {"_lt": "2000-01-01T00:00:00Z"}}),
            0,
        ),
    ]);

    // ---- logic
    v.extend([
        filter_case(
            "list.logic.and_implicit",
            "several fields are ANDed",
            json!({"status": {"_eq": "draft"}, "views": {"_gt": 30}}),
            1,
        ),
        filter_case(
            "list.logic.or",
            "_or",
            json!({"_or": [{"title": {"_eq": "alpha"}}, {"title": {"_eq": "beta"}}]}),
            2,
        ),
        filter_case(
            "list.logic.and_not",
            "_and with _not",
            json!({"_and": [{"status": {"_eq": "draft"}}, {"_not": {"views": {"_gt": 30}}}]}),
            1,
        ),
        filter_case(
            "list.logic.not_or",
            "_not over _or keeps NULL rows (two-valued logic)",
            json!({"_not": {"_or": [{"status": {"_eq": "published"}}, {"status": {"_eq": "draft"}}]}}),
            3,
        ),
        filter_case(
            "list.logic.nested",
            "nested _or inside _and",
            json!({"_and": [
                {"_or": [{"status": {"_eq": "draft"}}, {"status": {"_eq": "review"}}]},
                {"views": {"_between": [30, 50]}},
                {"_not": {"title": {"_eq": "epsilon"}}}
            ]}),
            2,
        ),
        filter_case("list.logic.empty_filter", "an empty filter matches everything", json!({}), 7),
        filter_case("list.logic.empty_and", "an empty _and matches everything", json!({"_and": []}), 7),
        filter_case("list.logic.empty_or", "an empty _or matches nothing", json!({"_or": []}), 0),
    ]);

    // ---- sorting, paging and counts
    v.extend([
        Scenario::new(
            "list.sort.asc_desc",
            "sort ascending and descending",
            articles(),
        )
        .step(
            Step::op("asc", "admin", list("article", F).sort(&["views"]).op())
                .expect(Expect::Rows(7)),
        )
        .step(
            Step::op("desc", "admin", list("article", F).sort(&["-views"]).op())
                .expect(Expect::Rows(7)),
        )
        .step(
            Step::op(
                "by title",
                "admin",
                list("article", F).sort(&["title"]).op(),
            )
            .expect(Expect::Rows(7)),
        )
        .step(
            Step::op(
                "by created_at desc",
                "admin",
                list("article", F).sort(&["-created_at"]).op(),
            )
            .expect(Expect::Rows(7)),
        ),
        Scenario::new(
            "list.sort.multi",
            "several sort keys, NULLs included",
            articles(),
        )
        .step(
            Step::op(
                "status, then views desc",
                "admin",
                list("article", F).sort(&["status", "-views"]).op(),
            )
            .expect(Expect::Rows(7)),
        ),
        Scenario::new("list.page.limit_offset", "limit and offset", articles())
            .step(
                Step::op(
                    "first page",
                    "admin",
                    list("article", F).sort(&["views"]).limit(3).count().op(),
                )
                .expect(Expect::Total(7)),
            )
            .step(
                Step::op(
                    "second page",
                    "admin",
                    list("article", F)
                        .sort(&["views"])
                        .limit(3)
                        .offset(3)
                        .count()
                        .op(),
                )
                .expect(Expect::Rows(3)),
            )
            .step(
                Step::op(
                    "last page",
                    "admin",
                    list("article", F)
                        .sort(&["views"])
                        .limit(3)
                        .offset(6)
                        .count()
                        .op(),
                )
                .expect(Expect::Rows(1)),
            )
            .step(
                Step::op(
                    "past the end",
                    "admin",
                    list("article", F).sort(&["views"]).offset(100).count().op(),
                )
                .expect(Expect::Rows(0)),
            ),
        Scenario::new("list.page.limit_zero", "limit 0 still counts", articles()).step(
            Step::op(
                "count only",
                "admin",
                list("article", &["id"]).limit(0).count().op(),
            )
            .expect(Expect::Total(7)),
        ),
        Scenario::new(
            "list.count.filtered",
            "total_count follows the filter, not the page",
            articles(),
        )
        .step(
            Step::op(
                "filtered count",
                "admin",
                list("article", F)
                    .filter(json!({"views": {"_gte": 20}}))
                    .sort(&["views"])
                    .limit(1)
                    .count()
                    .op(),
            )
            .expect(Expect::Total(4)),
        ),
        Scenario::new(
            "list.count.absent",
            "no total_count unless asked",
            articles(),
        )
        .step(
            Step::op(
                "list",
                "admin",
                list("article", &["id", "title"])
                    .sort(&["title"])
                    .limit(2)
                    .op(),
            )
            .expect(Expect::Rows(2)),
        ),
        Scenario::new("list.limit_exceeded", "limit above 1000", articles()).step(
            Step::op(
                "limit 1001",
                "admin",
                list("article", &["id"]).limit(1001).op(),
            )
            .fails("limit_exceeded", 400),
        ),
        Scenario::new("list.limit_max", "limit 1000 is allowed", articles()).step(
            Step::op(
                "limit 1000",
                "admin",
                list("article", &["id"]).limit(1000).sort(&["views"]).op(),
            )
            .expect(Expect::Rows(7)),
        ),
    ]);

    // ---- get
    v.extend([
        Scenario::new(
            "get.existing",
            "get one row, with and without every field",
            articles(),
        )
        .step(
            Step::op(
                "some fields",
                "admin",
                get("article", "$row:beta", &["id", "title", "views"]),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op("all fields", "admin", get("article", "$row:alpha", ALL))
                .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "null columns",
                "admin",
                get("article", "$row:zeta", &["id", "status", "owner", "body"]),
            )
            .expect(Expect::Rows(1)),
        ),
        Scenario::new("get.missing", "get of an unknown id is null", articles()).step(
            Step::op(
                "unknown id",
                "admin",
                get(
                    "article",
                    "00000000-0000-4000-8000-00000000ffff",
                    &["id", "title"],
                ),
            )
            .expect(Expect::Null),
        ),
    ]);

    // ---- every field type round trip
    v.push(
        Scenario::new(
            "list.types",
            "typed fields: filters on boolean, bigint, decimal, timestamp, json",
            things(),
        )
        .step(
            Step::op(
                "all rows",
                "admin",
                list("thing", ALL).sort(&["label"]).count().op(),
            )
            .expect(Expect::Total(3)),
        )
        .step(
            Step::op(
                "boolean",
                "admin",
                list("thing", &["id", "label", "ok"])
                    .filter(json!({"ok": {"_eq": true}}))
                    .sort(&["label"])
                    .op(),
            )
            .expect(Expect::Rows(2)),
        )
        .step(
            Step::op(
                "bigint",
                "admin",
                list("thing", &["id", "label", "big"])
                    .filter(json!({"big": {"_gt": 9007199254740992_i64}}))
                    .sort(&["label"])
                    .op(),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "decimal",
                "admin",
                list("thing", &["id", "label", "price"])
                    .filter(json!({"price": {"_gte": "10.00"}}))
                    .sort(&["label"])
                    .op(),
            )
            .expect(Expect::Rows(2)),
        )
        .step(
            Step::op(
                "timestamp",
                "admin",
                list("thing", &["id", "label", "at"])
                    .filter(json!({"at": {"_gt": "2026-06-01T00:00:00Z"}}))
                    .sort(&["label"])
                    .op(),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "uuid",
                "admin",
                list("thing", &["id", "label", "ref"])
                    .filter(json!({"ref": {"_nnull": true}}))
                    .sort(&["label"])
                    .op(),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "json containment",
                "admin",
                list("thing", &["id", "label", "meta"])
                    .filter(json!({"meta": {"_contains": {"k": 1}}}))
                    .sort(&["label"])
                    .op(),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "integer null",
                "admin",
                list("thing", &["id", "label", "qty"])
                    .filter(json!({"qty": {"_null": true}}))
                    .sort(&["label"])
                    .op(),
            )
            .expect(Expect::Rows(1)),
        ),
    );
    v
}
