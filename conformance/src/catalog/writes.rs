//! Writes: create, update, delete and their bulk forms, as the administrator.
//! (What other principals may write is in `perms`.)

use serde_json::json;

use super::fixtures::{articles, things};
use crate::scenario::*;

const W: &[&str] = &["id", "title", "views", "status", "body", "slug", "owner"];
const MISSING: &str = "00000000-0000-4000-8000-00000000ffff";

/// The whole table, to make a write's effect visible in the trace.
fn all_rows() -> Op {
    list("article", W).sort(&["views"]).count().op()
}

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario::new(
            "write.create.basic",
            "create one row (column default applies)",
            articles(),
        )
        .step(
            Step::op(
                "create",
                "admin",
                create("article", W, json!({"title": "new"})),
            )
            .expect(Expect::Rows(1)),
        )
        .step(Step::op("list", "admin", all_rows()).expect(Expect::Total(8))),
        Scenario::new(
            "write.create.nulls",
            "create with explicit nulls and set fields",
            articles(),
        )
        .step(Step::op(
            "create",
            "admin",
            create(
                "article",
                W,
                json!({"title": "n", "body": null, "status": "draft", "views": 7, "slug": "n"}),
            ),
        )),
        Scenario::new(
            "write.create.many",
            "create-many returns the rows in order",
            articles(),
        )
        .step(
            Step::op(
                "create 3",
                "admin",
                create_many(
                    "article",
                    W,
                    vec![
                        json!({"title": "m1", "views": 101}),
                        json!({"title": "m2", "views": 102, "slug": "m2"}),
                        json!({"title": "m3", "views": 103, "status": "draft"}),
                    ],
                ),
            )
            .expect(Expect::Rows(3)),
        )
        .step(Step::op("list", "admin", all_rows()).expect(Expect::Total(10))),
        Scenario::new(
            "write.create.many_atomic",
            "a failing item rolls the whole batch back",
            articles(),
        )
        .step(
            Step::op(
                "second item repeats a unique slug",
                "admin",
                create_many(
                    "article",
                    W,
                    vec![
                        json!({"title": "ok1", "slug": "fresh"}),
                        json!({"title": "ok2", "slug": "alpha"}),
                    ],
                ),
            )
            .fails("conflict", 409),
        )
        .step(Step::op("nothing was written", "admin", all_rows()).expect(Expect::Total(7))),
        Scenario::new("write.create.conflict", "unique violation", articles())
            .step(
                Step::op(
                    "duplicate slug",
                    "admin",
                    create("article", W, json!({"title": "dup", "slug": "alpha"})),
                )
                .fails("conflict", 409),
            )
            .step(Step::op("list", "admin", all_rows()).expect(Expect::Total(7))),
        Scenario::new(
            "write.create.missing_required",
            "missing NOT NULL field without default",
            articles(),
        )
        .step(
            Step::op(
                "no title",
                "admin",
                create("article", W, json!({"views": 3})),
            )
            .fails("missing_field", 422),
        ),
        Scenario::new(
            "write.create.null_not_null",
            "explicit null in a NOT NULL field",
            articles(),
        )
        .step(
            Step::op(
                "title null",
                "admin",
                create("article", W, json!({"title": null})),
            )
            .fails("invalid_value", 400),
        ),
        Scenario::new("write.update.basic", "update one row", articles())
            .step(
                Step::op(
                    "update",
                    "admin",
                    update(
                        "article",
                        "$row:beta",
                        W,
                        json!({"title": "beta2", "status": "draft"}),
                    ),
                )
                .expect(Expect::Rows(1)),
            )
            .step(Step::op("list", "admin", all_rows()).expect(Expect::Total(7))),
        Scenario::new(
            "write.update.set_null",
            "update a field to null",
            articles(),
        )
        .step(
            Step::op(
                "clear body",
                "admin",
                update("article", "$row:alpha", W, json!({"body": null})),
            )
            .expect(Expect::Rows(1)),
        ),
        Scenario::new(
            "write.update.missing",
            "update of an unknown id",
            articles(),
        )
        .step(
            Step::op(
                "unknown id",
                "admin",
                update("article", MISSING, W, json!({"title": "x"})),
            )
            .fails("not_found", 404),
        ),
        Scenario::new(
            "write.update.empty_patch",
            "an empty patch is invalid",
            articles(),
        )
        .step(
            Step::op(
                "empty",
                "admin",
                update("article", "$row:alpha", W, json!({})),
            )
            .fails("invalid_operation", 400),
        ),
        Scenario::new(
            "write.update.conflict",
            "update into a unique violation",
            articles(),
        )
        .step(
            Step::op(
                "slug of another row",
                "admin",
                update("article", "$row:beta", W, json!({"slug": "alpha"})),
            )
            .fails("conflict", 409),
        )
        .step(Step::op("list", "admin", all_rows()).expect(Expect::Total(7))),
        Scenario::new(
            "write.update.many_keys",
            "update-many by keys skips unknown ids",
            articles(),
        )
        .step(
            Step::op(
                "keys",
                "admin",
                update_keys(
                    "article",
                    &["$row:alpha", "$row:beta", MISSING],
                    W,
                    json!({"status": "archived"}),
                ),
            )
            .expect(Expect::Rows(2)),
        ),
        Scenario::new(
            "write.update.many_filter",
            "update-many by filter",
            articles(),
        )
        .step(
            Step::op(
                "filter",
                "admin",
                update_where(
                    "article",
                    json!({"status": {"_eq": "draft"}}),
                    W,
                    json!({"status": "review"}),
                ),
            )
            .expect(Expect::Rows(2)),
        )
        .step(Step::op("list", "admin", all_rows()).expect(Expect::Total(7))),
        Scenario::new(
            "write.update.many_no_match",
            "update-many that matches nothing",
            articles(),
        )
        .step(
            Step::op(
                "no row",
                "admin",
                update_where(
                    "article",
                    json!({"title": {"_eq": "nope"}}),
                    W,
                    json!({"status": "x"}),
                ),
            )
            .expect(Expect::Rows(0)),
        ),
        Scenario::new(
            "write.update.many_empty_keys",
            "an empty key list is a no-op",
            articles(),
        )
        .step(
            Step::op(
                "empty keys",
                "admin",
                update_keys("article", &[], W, json!({"status": "x"})),
            )
            .expect(Expect::Rows(0)),
        ),
        Scenario::new(
            "write.update.many_empty_filter",
            "a filter that matches every row is refused",
            articles(),
        )
        .step(
            Step::op(
                "{}",
                "admin",
                update_where("article", json!({}), W, json!({"status": "x"})),
            )
            .fails("invalid_operation", 400),
        )
        .step(
            Step::op(
                "_and []",
                "admin",
                update_where("article", json!({"_and": []}), W, json!({"status": "x"})),
            )
            .fails("invalid_operation", 400),
        )
        .step(
            Step::op(
                "_or [{}]",
                "admin",
                update_where("article", json!({"_or": [{}]}), W, json!({"status": "x"})),
            )
            .fails("invalid_operation", 400),
        )
        .step(
            Step::op(
                "nothing changed",
                "admin",
                list("article", &["id", "status"]).sort(&["views"]).op(),
            )
            .expect(Expect::Rows(7)),
        ),
        Scenario::new(
            "write.update.many_conflict",
            "update-many hitting a unique violation changes nothing",
            articles(),
        )
        .step(
            Step::op(
                "same slug for two rows",
                "admin",
                update_keys(
                    "article",
                    &["$row:alpha", "$row:beta"],
                    W,
                    json!({"slug": "same"}),
                ),
            )
            .fails("conflict", 409),
        ),
        Scenario::new("write.delete.one", "delete one row", articles())
            .step(Step::op("delete", "admin", delete("article", "$row:gamma")))
            .step(
                Step::op(
                    "get is now null",
                    "admin",
                    get("article", "$row:gamma", &["id", "title"]),
                )
                .expect(Expect::Null),
            )
            .step(Step::op("list", "admin", all_rows()).expect(Expect::Total(6))),
        Scenario::new(
            "write.delete.missing",
            "delete of an unknown id",
            articles(),
        )
        .step(Step::op("unknown id", "admin", delete("article", MISSING)).fails("not_found", 404)),
        Scenario::new(
            "write.delete.twice",
            "the second delete is not_found",
            articles(),
        )
        .step(Step::op("first", "admin", delete("article", "$row:alpha")))
        .step(Step::op("second", "admin", delete("article", "$row:alpha")).fails("not_found", 404)),
        Scenario::new(
            "write.delete.many_keys",
            "delete-many by keys skips unknown ids",
            articles(),
        )
        .step(Step::op(
            "keys",
            "admin",
            delete_keys("article", &["$row:alpha", "$row:beta", MISSING]),
        ))
        .step(Step::op("list", "admin", all_rows()).expect(Expect::Total(5))),
        Scenario::new(
            "write.delete.many_filter",
            "delete-many by filter",
            articles(),
        )
        .step(Step::op(
            "filter",
            "admin",
            delete_where("article", json!({"views": {"_gte": 30}})),
        ))
        .step(Step::op("list", "admin", all_rows()).expect(Expect::Total(4))),
        Scenario::new(
            "write.delete.many_empty_keys",
            "delete-many with no keys deletes nothing",
            articles(),
        )
        .step(Step::op("empty keys", "admin", delete_keys("article", &[])))
        .step(Step::op("list", "admin", all_rows()).expect(Expect::Total(7))),
        Scenario::new(
            "write.delete.many_empty_filter",
            "delete-many refuses a match-everything filter",
            articles(),
        )
        .step(
            Step::op("{}", "admin", delete_where("article", json!({})))
                .fails("invalid_operation", 400),
        )
        .step(
            Step::op(
                "_and []",
                "admin",
                delete_where("article", json!({"_and": []})),
            )
            .fails("invalid_operation", 400),
        )
        .step(Step::op("list", "admin", all_rows()).expect(Expect::Total(7))),
        Scenario::new(
            "write.types.roundtrip",
            "every field type survives create, update and get",
            things(),
        )
        .step(Step::op(
            "create",
            "admin",
            create(
                "thing",
                ALL,
                json!({
                    "label": "rt", "note": "long text", "qty": -7, "big": 9007199254740993_i64,
                    "ok": false, "price": "1234.5600", "at": "2026-12-07T10:00:00Z",
                    "ref": "00000000-0000-4000-8000-0000000000bb",
                    "meta": {"a": [1, {"b": null}], "s": "x"}, "code": "rt"
                }),
            ),
        ))
        .step(Step::op(
            "update every type",
            "admin",
            update(
                "thing",
                "$row:t1",
                ALL,
                json!({
                    "note": null, "qty": 2147483647, "big": -9223372036854775807_i64, "ok": false,
                    "price": "0.01", "at": "2030-01-02T03:04:05Z", "ref": null, "meta": [1, 2, 3]
                }),
            ),
        ))
        .step(
            Step::op(
                "read back",
                "admin",
                list("thing", ALL).sort(&["label"]).count().op(),
            )
            .expect(Expect::Total(4)),
        ),
        Scenario::new(
            "write.edge.create_many_empty",
            "create-many with no items",
            articles(),
        )
        .step(
            Step::op("empty batch", "admin", create_many("article", W, vec![]))
                .fails("invalid_operation", 400),
        ),
        Scenario::new(
            "write.edge.create_many_limit",
            "create-many above the batch limit",
            articles(),
        )
        .step(
            Step::op(
                "1001 items",
                "admin",
                create_many(
                    "article",
                    W,
                    (0..1001)
                        .map(|i| json!({"title": format!("bulk {i}")}))
                        .collect(),
                ),
            )
            .fails("limit_exceeded", 400),
        )
        .step(Step::op("nothing was written", "admin", all_rows()).expect(Expect::Total(7))),
        Scenario::new(
            "write.edge.update_same_value",
            "updating a unique field to its own value is not a conflict",
            articles(),
        )
        .step(
            Step::op(
                "same slug",
                "admin",
                update(
                    "article",
                    "$row:alpha",
                    W,
                    json!({"slug": "alpha", "title": "alpha"}),
                ),
            )
            .expect(Expect::Rows(1)),
        ),
        Scenario::new(
            "write.edge.update_keys_duplicates",
            "a key listed twice changes the row once",
            articles(),
        )
        .step(
            Step::op(
                "duplicate keys",
                "admin",
                update_keys(
                    "article",
                    &["$row:alpha", "$row:alpha", "$row:beta"],
                    W,
                    json!({"status": "review"}),
                ),
            )
            .expect(Expect::Rows(2)),
        )
        .step(Step::op("after", "admin", all_rows()).expect(Expect::Total(7))),
        Scenario::new(
            "write.edge.delete_keys_duplicates",
            "a key listed twice deletes the row once",
            articles(),
        )
        .step(Step::op(
            "duplicate keys",
            "admin",
            delete_keys("article", &["$row:alpha", "$row:alpha", "$row:beta"]),
        ))
        .step(Step::op("after", "admin", all_rows()).expect(Expect::Total(5))),
        Scenario::new(
            "write.edge.update_to_unique_swap",
            "update-many that gives two rows one unique value changes nothing",
            articles(),
        )
        .step(
            Step::op(
                "both get slug x",
                "admin",
                update_keys(
                    "article",
                    &["$row:alpha", "$row:beta"],
                    W,
                    json!({"slug": "x"}),
                ),
            )
            .fails("conflict", 409),
        )
        .step(Step::op("after", "admin", all_rows()).expect(Expect::Total(7))),
        Scenario::new(
            "write.edge.update_defaults_untouched",
            "a patch changes only the fields it names",
            articles(),
        )
        .step(Step::op(
            "patch one field",
            "admin",
            update("article", "$row:beta", ALL, json!({"views": 21})),
        ))
        .step(Step::op(
            "patch with explicit nulls",
            "admin",
            update(
                "article",
                "$row:beta",
                ALL,
                json!({"body": null, "status": null}),
            ),
        )),
        Scenario::new(
            "write.edge.bulk_over_limit",
            "bulk by more keys than the limit",
            articles(),
        )
        .step(
            Step::op(
                "update 1001 keys",
                "admin",
                update_keys(
                    "article",
                    &(0..1001).map(|_| "$row:alpha").collect::<Vec<_>>(),
                    W,
                    json!({"status": "review"}),
                ),
            )
            .fails("limit_exceeded", 400),
        )
        .step(
            Step::op(
                "delete 1001 keys",
                "admin",
                delete_keys(
                    "article",
                    &(0..1001).map(|_| "$row:alpha").collect::<Vec<_>>(),
                ),
            )
            .fails("limit_exceeded", 400),
        )
        .step(Step::op("after", "admin", all_rows()).expect(Expect::Total(7))),
        Scenario::new(
            "write.types.json_shapes",
            "every JSON shape in a json field (SOAP carries it as text)",
            things(),
        )
        .step(Step::op(
            "object",
            "admin",
            update(
                "thing",
                "$row:t3",
                &["id", "meta"],
                json!({"meta": {"a": [1, 2.5, "x", true, null], "n": {"deep": {}}}}),
            ),
        ))
        .step(Step::op(
            "array",
            "admin",
            update(
                "thing",
                "$row:t3",
                &["id", "meta"],
                json!({"meta": [1, "two", [3]]}),
            ),
        ))
        .step(Step::op(
            "string",
            "admin",
            update(
                "thing",
                "$row:t3",
                &["id", "meta"],
                json!({"meta": "plain text"}),
            ),
        ))
        .step(Step::op(
            "string that looks like json",
            "admin",
            update(
                "thing",
                "$row:t3",
                &["id", "meta"],
                json!({"meta": "{\"a\":1}"}),
            ),
        ))
        .step(Step::op(
            "number",
            "admin",
            update("thing", "$row:t3", &["id", "meta"], json!({"meta": 42})),
        ))
        .step(Step::op(
            "boolean",
            "admin",
            update("thing", "$row:t3", &["id", "meta"], json!({"meta": false})),
        ))
        .step(Step::op(
            "null",
            "admin",
            update("thing", "$row:t3", &["id", "meta"], json!({"meta": null})),
        ))
        .step(
            Step::op(
                "read all",
                "admin",
                list("thing", &["id", "meta"]).count().op(),
            )
            .expect(Expect::Total(3)),
        ),
        Scenario::new(
            "write.types.string_edges",
            "strings XML and JSON treat differently: markup, whitespace, empty, unicode",
            things(),
        )
        .step(Step::op(
            "markup",
            "admin",
            update(
                "thing",
                "$row:t1",
                &["id", "label", "note"],
                json!({"label": "<b>&amp; \"q\" 'a'</b>", "note": "x]]>y"}),
            ),
        ))
        .step(Step::op(
            "empty string is not null",
            "admin",
            update(
                "thing",
                "$row:t2",
                &["id", "label", "note"],
                json!({"note": ""}),
            ),
        ))
        .step(Step::op(
            "leading and trailing whitespace",
            "admin",
            update(
                "thing",
                "$row:t3",
                &["id", "label", "note"],
                json!({"label": "  padded  ", "note": "\n line1\n\tline2 \n"}),
            ),
        ))
        .step(Step::op(
            "unicode",
            "admin",
            create(
                "thing",
                &["id", "label", "note"],
                json!({"label": "日本語 émoji 🎉", "note": "ünï"}),
            ),
        ))
        .step(
            Step::op(
                "filter on the empty string",
                "admin",
                list("thing", &["id", "label"])
                    .filter(json!({"note": {"_eq": ""}}))
                    .op(),
            )
            .expect(Expect::Rows(1)),
        )
        .step(Step::op(
            "read all",
            "admin",
            list("thing", ALL).sort(&["code"]).op(),
        )),
        Scenario::new(
            "write.types.invalid_values",
            "values that do not fit the type",
            things(),
        )
        .step(
            Step::op(
                "integer out of range",
                "admin",
                create("thing", ALL, json!({"label": "x", "qty": 2147483648_i64})),
            )
            .fails("invalid_value", 400),
        )
        .step(
            Step::op(
                "not a uuid",
                "admin",
                create("thing", ALL, json!({"label": "x", "ref": "not-a-uuid"})),
            )
            .fails("invalid_value", 400),
        )
        .step(
            Step::op(
                "not a timestamp",
                "admin",
                create("thing", ALL, json!({"label": "x", "at": "yesterday"})),
            )
            .fails("invalid_value", 400),
        ),
    ]
}
