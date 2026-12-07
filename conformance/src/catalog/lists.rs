//! Lists: every operator, sorting, paging, counts, `get`.

use serde_json::json;

use super::fixtures::articles;
use crate::scenario::*;

const F: &[&str] = &["id", "title", "views", "status", "owner", "body", "slug"];

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario::new("list.plain", "plain list with total_count", articles()).step(
            Step::op("list", "admin", list("article", F).count().op()).expect(Expect::Total(7)),
        ),
        Scenario::new("write.create", "create one article", articles()).step(Step::op(
            "create",
            "admin",
            create(
                "article",
                &["id", "title", "views"],
                json!({"title": "new"}),
            ),
        )),
    ]
}
