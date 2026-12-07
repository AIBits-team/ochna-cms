//! Permissions and principals: the same rules must hold in every protocol.

use serde_json::json;

use super::fixtures::principals;
use crate::scenario::*;

/// Readable by everyone who may read at all.
const R: &[&str] = &["id", "title", "views", "status"];
/// Fields of the full row.
const FULL: &[&str] = &[
    "id", "title", "views", "status", "owner", "secret", "slug", "body",
];

fn everything() -> Op {
    list(
        "article",
        &["id", "title", "views", "status", "owner", "secret"],
    )
    .sort(&["views"])
    .count()
    .op()
}

pub fn scenarios() -> Vec<Scenario> {
    let mut v = Vec::new();

    // ---------------------------------------------------------- administrator
    v.push(
        Scenario::new(
            "perm.admin",
            "the administrator sees and writes everything",
            principals(),
        )
        .step(
            Step::op(
                "list",
                "admin",
                list("article", FULL).sort(&["views"]).count().op(),
            )
            .expect(Expect::Total(6)),
        )
        .step(Step::op(
            "create",
            "admin",
            create(
                "article",
                R,
                json!({"title": "adm", "owner": "$user:bob", "status": "published"}),
            ),
        ))
        .step(Step::op(
            "delete a published row of someone else",
            "admin",
            delete("article", "$row:a_pub"),
        )),
    );

    // ----------------------------------------------------- field restrictions
    v.push(
        Scenario::new(
            "perm.fields.read",
            "field allow-list on read: select, filter, sort",
            principals(),
        )
        .step(
            Step::op(
                "allowed fields",
                "rita",
                list("article", R).sort(&["views"]).count().op(),
            )
            .expect(Expect::Total(6)),
        )
        .step(
            Step::op(
                "hidden field selected",
                "rita",
                list("article", &["id", "secret"]).op(),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "hidden field in the filter",
                "rita",
                list("article", R)
                    .filter(json!({"secret": {"_eq": "s1"}}))
                    .op(),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "hidden field in the sort",
                "rita",
                list("article", R).sort(&["secret"]).op(),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "hidden field in a nested filter",
                "rita",
                list("article", R)
                    .filter(json!({"_or": [{"title": {"_eq": "x"}}, {"owner": {"_null": true}}]}))
                    .op(),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op("get allowed", "rita", get("article", "$row:pub", R)).expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "get hidden field",
                "rita",
                get("article", "$row:pub", &["id", "secret"]),
            )
            .fails("field_not_allowed", 403),
        ),
    );
    v.push(
        Scenario::new(
            "perm.fields.write",
            "field allow-list on create and update",
            principals(),
        )
        .step(
            Step::op(
                "create allowed fields",
                "rita",
                create(
                    "article",
                    R,
                    json!({"title": "r1", "views": 9, "status": "draft"}),
                ),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "create hidden field",
                "rita",
                create("article", R, json!({"title": "r2", "secret": "x"})),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "update the one writable field",
                "rita",
                update("article", "$row:pub", R, json!({"title": "renamed"})),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "update a field that is only readable",
                "rita",
                update("article", "$row:pub", R, json!({"views": 99})),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "bulk update hidden field",
                "rita",
                update_keys("article", &["$row:pub"], R, json!({"slug": "z"})),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "create-many with one bad item",
                "rita",
                create_many(
                    "article",
                    R,
                    vec![
                        json!({"title": "ok"}),
                        json!({"title": "bad", "owner": "$user:bob"}),
                    ],
                ),
            )
            .fails("field_not_allowed", 403),
        )
        .step(Step::op(
            "delete without a row filter",
            "rita",
            delete("article", "$row:draft"),
        )),
    );
    v.push(
        Scenario::new(
            "perm.fields.token",
            "an API token carries its owner's permissions",
            principals(),
        )
        .step(
            Step::op(
                "restricted token lists",
                "rita_pat",
                list("article", R).sort(&["views"]).count().op(),
            )
            .expect(Expect::Total(6)),
        )
        .step(
            Step::op(
                "restricted token hidden field",
                "rita_pat",
                list("article", &["secret"]).op(),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "author token sees its rows",
                "alice_pat",
                list("article", R).sort(&["views"]).count().op(),
            )
            .expect(Expect::Total(2)),
        )
        .step(
            Step::op(
                "author token creates with the preset",
                "alice_pat",
                create(
                    "article",
                    &["id", "title", "owner", "status"],
                    json!({"title": "by token", "status": "draft"}),
                ),
            )
            .expect(Expect::Rows(1)),
        ),
    );
    v.push(
        Scenario::new(
            "perm.fields.write_without_read",
            "may create but not read: only the system columns come back",
            principals(),
        )
        .step(
            Step::op(
                "create",
                "blind",
                create("article", &["id", "created_at"], json!({"title": "blind"})),
            )
            .expect(Expect::Rows(1)),
        )
        .step(Step::op("list is denied", "blind", list("article", R).op()).fails("forbidden", 403))
        .step(
            Step::op("get is denied", "blind", get("article", "$row:pub", R))
                .fails("forbidden", 403),
        ),
    );

    // ------------------------------------------------------------ row filters
    v.push(
        Scenario::new(
            "perm.rows.read",
            "a row filter hides rows, counts and gets",
            principals(),
        )
        .step(
            Step::op(
                "list",
                "vera",
                list("article", R).sort(&["views"]).count().op(),
            )
            .expect(Expect::Total(2)),
        )
        .step(
            Step::op(
                "count follows the permission",
                "vera",
                list("article", &["id"])
                    .limit(1)
                    .sort(&["views"])
                    .count()
                    .op(),
            )
            .expect(Expect::Total(2)),
        )
        .step(
            Step::op(
                "filter cannot widen the scope",
                "vera",
                list("article", R)
                    .filter(json!({"status": {"_eq": "draft"}}))
                    .count()
                    .op(),
            )
            .expect(Expect::Total(0)),
        )
        .step(
            Step::op("visible get", "vera", get("article", "$row:pub", R)).expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "hidden get is null",
                "vera",
                get("article", "$row:draft", R),
            )
            .expect(Expect::Null),
        ),
    );
    v.push(
        Scenario::new(
            "perm.rows.write",
            "hidden rows cannot be updated or deleted",
            principals(),
        )
        .step(
            Step::op(
                "update visible",
                "vera",
                update(
                    "article",
                    "$row:pub",
                    &["id", "title"],
                    json!({"title": "edited"}),
                ),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "update hidden",
                "vera",
                update(
                    "article",
                    "$row:draft",
                    &["id", "title"],
                    json!({"title": "edited"}),
                ),
            )
            .fails("not_found", 404),
        )
        .step(
            Step::op("delete hidden", "vera", delete("article", "$row:draft"))
                .fails("not_found", 404),
        )
        .step(
            Step::op(
                "bulk update skips hidden",
                "vera",
                update_keys(
                    "article",
                    &["$row:a_pub", "$row:draft", "$row:b_draft"],
                    &["id", "title"],
                    json!({"title": "bulk"}),
                ),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "bulk update by filter stays in scope",
                "vera",
                update_where(
                    "article",
                    json!({"views": {"_gte": 0}}),
                    &["id", "title"],
                    json!({"title": "all"}),
                ),
            )
            .expect(Expect::Rows(2)),
        )
        .step(Step::op(
            "bulk delete skips hidden",
            "vera",
            delete_keys("article", &["$row:draft", "$row:b_draft"]),
        ))
        .step(Step::op(
            "delete visible",
            "vera",
            delete("article", "$row:pub"),
        )),
    );

    // ---------------------------------------------------------------- presets
    v.push(
        Scenario::new(
            "perm.presets",
            "presets override client input on create and update",
            principals(),
        )
        .step(
            Step::op(
                "create ignores the client's values",
                "preston",
                create(
                    "article",
                    R,
                    json!({"title": "p", "status": "published", "views": 500}),
                ),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "create-many applies them to every item",
                "preston",
                create_many(
                    "article",
                    R,
                    vec![
                        json!({"title": "p1", "status": "x"}),
                        json!({"title": "p2", "views": 9}),
                    ],
                ),
            )
            .expect(Expect::Rows(2)),
        )
        .step(
            Step::op(
                "update forces status",
                "preston",
                update(
                    "article",
                    "$row:pub",
                    R,
                    json!({"title": "t", "status": "published"}),
                ),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "bulk update forces status",
                "preston",
                update_keys(
                    "article",
                    &["$row:draft", "$row:a_draft"],
                    R,
                    json!({"views": 77, "status": "published"}),
                ),
            )
            .expect(Expect::Rows(2)),
        )
        .step(
            Step::op(
                "no delete permission",
                "preston",
                delete("article", "$row:pub"),
            )
            .fails("forbidden", 403),
        ),
    );

    // ------------------------------------------------- author: filter + presets + validation
    v.push(
        Scenario::new(
            "perm.author.create",
            "preset owner, validation and write allow-list on create",
            principals(),
        )
        .step(
            Step::op(
                "create sets the owner",
                "alice",
                create(
                    "article",
                    &["id", "title", "status", "owner"],
                    json!({"title": "mine", "status": "draft"}),
                ),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "forged owner is not writable",
                "alice",
                create(
                    "article",
                    &["id", "title", "owner"],
                    json!({"title": "forged", "status": "draft", "owner": "$user:bob"}),
                ),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "views is not writable",
                "alice",
                create("article", &["id"], json!({"title": "t", "views": 9})),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "validation: published is refused",
                "alice",
                create(
                    "article",
                    &["id"],
                    json!({"title": "x", "status": "published"}),
                ),
            )
            .fails("validation_failed", 400),
        )
        .step(
            Step::op(
                "validation: a missing status is refused",
                "alice",
                create("article", &["id"], json!({"title": "x"})),
            )
            .fails("validation_failed", 400),
        )
        .step(
            Step::op(
                "create-many all valid",
                "alice",
                create_many(
                    "article",
                    &["id", "title", "owner"],
                    vec![
                        json!({"title": "c1", "status": "draft"}),
                        json!({"title": "c2", "status": "review"}),
                    ],
                ),
            )
            .expect(Expect::Rows(2)),
        )
        .step(
            Step::op(
                "create-many with one invalid item writes nothing",
                "alice",
                create_many(
                    "article",
                    &["id"],
                    vec![
                        json!({"title": "c3", "status": "draft"}),
                        json!({"title": "c4", "status": "published"}),
                    ],
                ),
            )
            .fails("validation_failed", 400),
        )
        .step(
            Step::op(
                "list shows own rows only",
                "alice",
                list("article", &["id", "title", "owner"])
                    .sort(&["title"])
                    .count()
                    .op(),
            )
            .expect(Expect::Total(5)),
        ),
    );
    v.push(
        Scenario::new(
            "perm.author.update_delete",
            "row scope, validation and the delete filter",
            principals(),
        )
        .step(
            Step::op(
                "update own",
                "alice",
                update(
                    "article",
                    "$row:a_draft",
                    &["id", "title", "status"],
                    json!({"title": "mine v2", "status": "review"}),
                ),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "update to a refused status",
                "alice",
                update(
                    "article",
                    "$row:a_draft",
                    &["id"],
                    json!({"status": "published"}),
                ),
            )
            .fails("validation_failed", 400),
        )
        .step(
            Step::op(
                "update someone else's row",
                "alice",
                update("article", "$row:b_draft", &["id"], json!({"title": "x"})),
            )
            .fails("not_found", 404),
        )
        .step(
            Step::op(
                "owner is not writable",
                "alice",
                update(
                    "article",
                    "$row:a_draft",
                    &["id"],
                    json!({"owner": "$user:bob"}),
                ),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "get someone else's row",
                "alice",
                get("article", "$row:b_draft", R),
            )
            .expect(Expect::Null),
        )
        .step(
            Step::op(
                "delete own published row: outside the delete filter",
                "alice",
                delete("article", "$row:a_pub"),
            )
            .fails("not_found", 404),
        )
        .step(
            Step::op(
                "delete someone else's",
                "alice",
                delete("article", "$row:b_draft"),
            )
            .fails("not_found", 404),
        )
        .step(Step::op(
            "bulk delete only touches deletable rows (a_draft is in review now)",
            "alice",
            delete_keys("article", &["$row:a_pub", "$row:b_draft", "$row:a_draft"]),
        ))
        .step(
            Step::op(
                "nothing was deletable",
                "alice",
                list("article", R).sort(&["views"]).count().op(),
            )
            .expect(Expect::Total(2)),
        )
        .step(
            Step::op(
                "back to draft",
                "alice",
                update(
                    "article",
                    "$row:a_draft",
                    &["id", "status"],
                    json!({"status": "draft"}),
                ),
            )
            .expect(Expect::Rows(1)),
        )
        .step(Step::op(
            "now the bulk delete removes it",
            "alice",
            delete_keys("article", &["$row:a_pub", "$row:a_draft"]),
        ))
        .step(
            Step::op(
                "one row left",
                "alice",
                list("article", R).sort(&["views"]).count().op(),
            )
            .expect(Expect::Total(1)),
        ),
    );
    v.push(
        Scenario::new(
            "perm.author.isolation",
            "two users of one role never see each other's rows",
            principals(),
        )
        .step(
            Step::op(
                "bob lists",
                "bob",
                list("article", R).sort(&["views"]).count().op(),
            )
            .expect(Expect::Total(2)),
        )
        .step(
            Step::op(
                "alice lists",
                "alice",
                list("article", R).sort(&["views"]).count().op(),
            )
            .expect(Expect::Total(2)),
        )
        .step(
            Step::op(
                "bob filters for alice's rows",
                "bob",
                list("article", R)
                    .filter(json!({"owner": {"_eq": "$user:alice"}}))
                    .count()
                    .op(),
            )
            .expect(Expect::Total(0)),
        )
        .step(
            Step::op(
                "bob bulk-updates by an unrestricted filter",
                "bob",
                update_where(
                    "article",
                    json!({"views": {"_gte": 0}}),
                    &["id", "title"],
                    json!({"title": "bobs"}),
                ),
            )
            .expect(Expect::Rows(2)),
        ),
    );

    // --------------------------------------------- post-write scope rollback
    v.push(
        Scenario::new(
            "perm.rollback.update",
            "an update that leaves the row filter is refused and rolled back",
            principals(),
        )
        .step(
            Step::op(
                "draft to published leaves the scope",
                "sam",
                update(
                    "article",
                    "$row:draft",
                    &["id", "status"],
                    json!({"status": "published"}),
                ),
            )
            .fails("forbidden", 403),
        )
        .step(
            Step::op(
                "still a draft",
                "admin",
                get("article", "$row:draft", &["id", "status"]),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "staying in scope is fine",
                "sam",
                update(
                    "article",
                    "$row:draft",
                    &["id", "title"],
                    json!({"title": "kept"}),
                ),
            )
            .expect(Expect::Rows(1)),
        ),
    );
    v.push(
        Scenario::new(
            "perm.rollback.bulk_update",
            "one row leaving the scope rolls the whole bulk update back",
            principals(),
        )
        .step(
            Step::op(
                "two drafts, one would leave",
                "sam",
                update_keys(
                    "article",
                    &["$row:draft", "$row:a_draft"],
                    &["id", "status"],
                    json!({"status": "published"}),
                ),
            )
            .fails("forbidden", 403),
        )
        .step(
            Step::op(
                "both rows unchanged",
                "admin",
                list("article", &["id", "status"])
                    .filter(json!({"id": {"_in": ["$row:draft", "$row:a_draft"]}}))
                    .sort(&["views"])
                    .op(),
            )
            .expect(Expect::Rows(2)),
        ),
    );
    v.push(
        Scenario::new(
            "perm.rollback.create",
            "a created row outside the filter is refused and nothing stays",
            principals(),
        )
        .step(
            Step::op(
                "owner of somebody else",
                "sam",
                create(
                    "article",
                    &["id", "owner"],
                    json!({"title": "elsewhere", "owner": "$user:bob"}),
                ),
            )
            .fails("forbidden", 403),
        )
        .step(
            Step::op(
                "create-many with one row out of scope",
                "sam",
                create_many(
                    "article",
                    &["id"],
                    vec![
                        json!({"title": "in", "owner": "$user:sam"}),
                        json!({"title": "out", "owner": "$user:bob"}),
                    ],
                ),
            )
            .fails("forbidden", 403),
        )
        .step(
            Step::op(
                "own rows are fine",
                "sam",
                create(
                    "article",
                    &["id", "owner"],
                    json!({"title": "mine", "owner": "$user:sam"}),
                ),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "a row without owner is outside the scope",
                "sam",
                create("article", &["id"], json!({"title": "ownerless"})),
            )
            .fails("forbidden", 403),
        ),
    );

    // --------------------------------------------- public, anonymous, roleless
    v.push(
        Scenario::new(
            "perm.public.read",
            "anonymous callers get the Public role",
            principals(),
        )
        .step(
            Step::op(
                "list",
                "anon",
                list("article", &["id", "title", "status"])
                    .sort(&["title"])
                    .count()
                    .op(),
            )
            .expect(Expect::Total(2)),
        )
        .step(
            Step::op(
                "visible get",
                "anon",
                get("article", "$row:pub", &["id", "title"]),
            )
            .expect(Expect::Rows(1)),
        )
        .step(
            Step::op(
                "hidden get is null",
                "anon",
                get("article", "$row:draft", &["id", "title"]),
            )
            .expect(Expect::Null),
        )
        .step(
            Step::op(
                "hidden field",
                "anon",
                list("article", &["id", "secret"]).op(),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "hidden field in the filter",
                "anon",
                list("article", &["id"])
                    .filter(json!({"secret": {"_eq": "s5"}}))
                    .op(),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "field outside the allow-list",
                "anon",
                list("article", &["id", "views"]).op(),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "filter on a row filter field",
                "anon",
                list("article", &["id"])
                    .filter(json!({"status": {"_eq": "draft"}}))
                    .count()
                    .op(),
            )
            .expect(Expect::Total(0)),
        ),
    );
    v.push(
        Scenario::new(
            "perm.public.write",
            "anonymous writes: asked to log in",
            principals(),
        )
        .step(
            Step::op(
                "create",
                "anon",
                create("article", &["id"], json!({"title": "x"})),
            )
            .fails("unauthenticated", 401),
        )
        .step(
            Step::op(
                "update",
                "anon",
                update("article", "$row:pub", &["id"], json!({"title": "x"})),
            )
            .fails("unauthenticated", 401),
        )
        .step(
            Step::op("delete", "anon", delete("article", "$row:pub")).fails("unauthenticated", 401),
        )
        .step(
            Step::op(
                "bulk update",
                "anon",
                update_keys("article", &[], &["id"], json!({"title": "x"})),
            )
            .fails("unauthenticated", 401),
        )
        .step(
            Step::op("bulk delete", "anon", delete_keys("article", &[]))
                .fails("unauthenticated", 401),
        )
        .step(Step::op("nothing changed", "admin", everything()).expect(Expect::Total(6))),
    );
    v.push(
        Scenario::new(
            "perm.roleless",
            "a user without a role gets the Public permissions, and is told no for writes",
            principals(),
        )
        .step(
            Step::op(
                "list",
                "roleless",
                list("article", &["id", "title", "status"])
                    .sort(&["title"])
                    .count()
                    .op(),
            )
            .expect(Expect::Total(2)),
        )
        .step(
            Step::op(
                "hidden field",
                "roleless",
                list("article", &["id", "secret"]).op(),
            )
            .fails("field_not_allowed", 403),
        )
        .step(
            Step::op(
                "create",
                "roleless",
                create("article", &["id"], json!({"title": "x"})),
            )
            .fails("forbidden", 403),
        )
        .step(
            Step::op(
                "update",
                "roleless",
                update("article", "$row:pub", &["id"], json!({"title": "x"})),
            )
            .fails("forbidden", 403),
        )
        .step(Step::op("delete", "roleless", delete("article", "$row:pub")).fails("forbidden", 403))
        .step(
            Step::op(
                "bulk update",
                "roleless",
                update_keys("article", &[], &["id"], json!({"title": "x"})),
            )
            .fails("forbidden", 403),
        )
        .step(
            Step::op("bulk delete", "roleless", delete_keys("article", &[]))
                .fails("forbidden", 403),
        ),
    );
    v.push(
        Scenario::new(
            "perm.role_without_permissions",
            "a user whose role has no permission does not inherit Public",
            principals(),
        )
        .step(
            Step::op("list", "nobody", list("article", &["id", "title"]).op())
                .fails("forbidden", 403),
        )
        .step(
            Step::op("get", "nobody", get("article", "$row:pub", &["id"])).fails("forbidden", 403),
        )
        .step(
            Step::op(
                "create",
                "nobody",
                create("article", &["id"], json!({"title": "x"})),
            )
            .fails("forbidden", 403),
        )
        .step(Step::op("delete", "nobody", delete("article", "$row:pub")).fails("forbidden", 403)),
    );

    // ----------------------------------------------------- authentication
    v.push(
        Scenario::new(
            "perm.auth.invalid_token",
            "a credential that is present but invalid is never anonymous",
            principals(),
        )
        .step(
            Step::op("list", "bogus", list("article", &["id", "title"]).op())
                .fails("token_invalid", 401),
        )
        .step(
            Step::op("get", "bogus", get("article", "$row:pub", &["id"]))
                .fails("token_invalid", 401),
        )
        .step(
            Step::op(
                "create",
                "bogus",
                create("article", &["id"], json!({"title": "x"})),
            )
            .fails("token_invalid", 401),
        )
        .step(
            Step::op("delete", "bogus", delete("article", "$row:pub")).fails("token_invalid", 401),
        ),
    );
    v.push(
        Scenario::new("perm.auth.live_change", "a permission change applies to the next request", principals())
            .step(Step::op("public may read published", "anon", list("article", &["id", "title"]).count().op()).expect(Expect::Total(2)))
            .step(Step::admin(
                "public now reads drafts too",
                "PUT",
                "/roles/public/permissions",
                Some(json!([{"collection": "article", "action": "read", "fields": ["title", "status"], "filter": {"status": {"_in": ["published", "draft"]}}}])),
            ))
            .step(Step::op("anonymous sees more", "anon", list("article", &["id", "title"]).count().op()).expect(Expect::Total(5)))
            .step(Step::admin("public loses read", "PUT", "/roles/public/permissions", Some(json!([]))))
            .step(Step::op("anonymous is asked to log in", "anon", list("article", &["id", "title"]).op()).fails("unauthenticated", 401)),
    );
    v.push(
        Scenario::new("perm.unresolved_variable", "$CURRENT_ROLE for a user without role", principals())
            .step(Step::admin(
                "public filter on $CURRENT_ROLE",
                "PUT",
                "/roles/public/permissions",
                Some(json!([{"collection": "article", "action": "read", "filter": {"owner": "$CURRENT_ROLE"}}])),
            ))
            .step(Step::op("user without role", "roleless", list("article", &["id", "title"]).op()).fails("unresolved_variable", 403))
            .step(Step::op("anonymous", "anon", list("article", &["id", "title"]).op()).fails("unauthenticated", 401)),
    );
    v
}

/// Every verb as one principal; REST's answer is not pinned (it is what the
/// permission matrix says), the other protocols must give the same one and
/// leave the same rows.
fn matrix(who: &'static str, id: &'static str) -> Scenario {
    let any = |label: &'static str, op: Op| Step::op(label, who, op).expect(Expect::Any);
    Scenario::new(
        id,
        "every verb as this principal: the same answer in every protocol",
        principals(),
    )
    .step(any(
        "list",
        list("article", R).sort(&["views"]).count().op(),
    ))
    .step(any("get", get("article", "$row:pub", R)))
    .step(any(
        "create",
        create(
            "article",
            &["id", "title", "status"],
            json!({"title": "m", "status": "draft"}),
        ),
    ))
    .step(any(
        "create-many",
        create_many(
            "article",
            &["id", "title"],
            vec![
                json!({"title": "m1", "status": "draft"}),
                json!({"title": "m2", "status": "review"}),
            ],
        ),
    ))
    .step(any(
        "update",
        update(
            "article",
            "$row:a_draft",
            &["id", "title"],
            json!({"title": "u"}),
        ),
    ))
    .step(any(
        "update-many by keys",
        update_keys(
            "article",
            &["$row:a_draft", "$row:pub", "$row:b_review"],
            &["id", "title"],
            json!({"title": "uk"}),
        ),
    ))
    .step(any(
        "update-many by filter",
        update_where(
            "article",
            json!({"views": {"_lt": 4}}),
            &["id", "title"],
            json!({"title": "uf"}),
        ),
    ))
    .step(any("delete", delete("article", "$row:draft")))
    .step(any(
        "delete-many by keys",
        delete_keys("article", &["$row:a_draft", "$row:pub"]),
    ))
    .step(any(
        "delete-many by filter",
        delete_where("article", json!({"views": {"_gt": 3}})),
    ))
}

pub fn matrix_scenarios() -> Vec<Scenario> {
    let mut v: Vec<Scenario> = vec![
        matrix("rita", "perm.matrix.restricted"),
        matrix("vera", "perm.matrix.rowfilter"),
        matrix("preston", "perm.matrix.preset"),
        matrix("sam", "perm.matrix.scoped"),
        matrix("blind", "perm.matrix.blind"),
        matrix("nobody", "perm.matrix.empty_role"),
        matrix("roleless", "perm.matrix.roleless"),
        matrix("anon", "perm.matrix.public"),
        matrix("alice_pat", "perm.matrix.token"),
        matrix("alice", "perm.matrix.author"),
        matrix("bogus", "perm.matrix.invalid_token"),
    ];
    v.push(
        Scenario::new(
            "perm.public.create",
            "the Public role may be allowed to write: presets and field list apply to anonymous callers",
            super::fixtures::article_collection(Fixture::new())
                .role(
                    "public",
                    json!([
                        {"collection": "article", "action": "read", "fields": ["id", "title", "status", "views"]},
                        {"collection": "article", "action": "create", "fields": ["title"], "presets": {"status": "draft", "views": 7}},
                    ]),
                )
                .row("seed", "article", json!({"title": "seeded", "status": "published", "secret": "s"})),
        )
        .step(Step::op("anonymous create", "anon", create("article", &["id", "title", "status", "views"], json!({"title": "from outside"}))).expect(Expect::Rows(1)))
        .step(Step::op("outside the field list", "anon", create("article", &["id"], json!({"title": "x", "secret": "y"}))).fails("field_not_allowed", 403))
        .step(Step::op("preset cannot be overridden", "anon", create("article", &["id", "status", "views"], json!({"title": "x", "status": "published"}))).fails("field_not_allowed", 403))
        .step(Step::op("update is not granted", "anon", update("article", "$row:seed", &["id"], json!({"title": "x"}))).fails("unauthenticated", 401))
        .step(Step::op("list shows both rows", "anon", list("article", &["id", "title", "status", "views"]).sort(&["title"]).count().op()).expect(Expect::Total(2))),
    );
    v
}
