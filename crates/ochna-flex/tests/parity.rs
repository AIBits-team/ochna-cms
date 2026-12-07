//! Parity with the typed-table path: the same dataset in a typed collection
//! (`ochna_query::execute` on `c_<name>` columns) and in a flex collection must
//! give identical results for every filter operator, sort, page and error.

mod common;

use std::sync::Arc;

use common::*;
use ochna_flex::CollectionOptions;
use ochna_query::{Operation, Scope, VarContext};
use ochna_schema::{
    ApplyOptions, Change, CollectionDef, FieldDef, FieldType, SchemaService, SchemaSnapshot,
};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

struct Typed {
    admin: PgPool,
    pool: PgPool,
    schema: Arc<SchemaSnapshot>,
    name: String,
}

impl Typed {
    async fn create() -> Typed {
        let base = base_options();
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(base.clone())
            .await
            .unwrap();
        let name = format!("ochna_t_{}", Uuid::new_v4().simple());
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
            .execute(&admin)
            .await
            .unwrap();
        let pool = PgPoolOptions::new()
            .max_connections(3)
            .connect_with(base.database(&name))
            .await
            .unwrap();
        ochna_db::run_migrations(&pool).await.unwrap();
        let service = SchemaService::start(pool.clone(), "parity").await.unwrap();
        let mut fields = vec![FieldDef::new("n", FieldType::Integer)];
        fields.extend(all_types().into_iter().map(|(n, t)| FieldDef::new(n, t)));
        service
            .apply(
                Change::CreateCollection(CollectionDef::new("thing", fields)),
                ApplyOptions::default(),
            )
            .await
            .unwrap();
        let schema = service.snapshot();
        Typed {
            admin,
            pool,
            schema,
            name,
        }
    }

    async fn run(&self, op: Value) -> Result<ochna_query::Output, ochna_query::QueryError> {
        let op: Operation = serde_json::from_value(op).unwrap();
        ochna_query::execute(
            &self.pool,
            &self.schema,
            op,
            Scope::default(),
            VarContext::anonymous(),
        )
        .await
    }

    async fn cleanup(self) {
        self.pool.close().await;
        let _ = sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)",
            self.name
        )))
        .execute(&self.admin)
        .await;
    }
}

fn dataset() -> Vec<Value> {
    let words = [
        "alpha", "Beta", "gamma", "50%_off", "", "alpine", "ALPHA!", "été",
    ];
    let uuids: Vec<String> = (0..4)
        .map(|i| Uuid::from_u128(0x1111 * (i + 1)).to_string())
        .collect();
    (0..40)
        .map(|n: i64| {
            let mut r = serde_json::Map::new();
            r.insert("n".into(), json!(n));
            // every attribute is NULL on some rows
            if n % 7 != 3 {
                r.insert("s".into(), json!(words[(n % 8) as usize]));
            }
            if n % 5 != 1 {
                r.insert(
                    "t".into(),
                    json!(format!("text {} {}", n % 6, words[(n % 3) as usize])),
                );
            }
            if n % 4 != 0 {
                r.insert("i".into(), json!(n * 3 - 20));
            }
            if n % 6 != 2 {
                r.insert("b".into(), json!(1_i64 << (n % 40)));
            }
            if n % 9 != 4 {
                r.insert("flag".into(), json!(n % 3 == 0));
            }
            if n % 8 != 5 {
                r.insert(
                    "d".into(),
                    json!(format!("{}.{:02}", n - 10, (n * 7) % 100)),
                );
            }
            if n % 10 != 6 {
                r.insert(
                    "ts".into(),
                    json!(format!("2026-01-{:02}T{:02}:00:00Z", 1 + n % 28, n % 24)),
                );
            }
            if n % 11 != 7 {
                r.insert("u".into(), json!(uuids[(n % 4) as usize]));
            }
            if n % 3 != 2 {
                r.insert(
                    "j".into(),
                    json!({"k": n % 4, "tags": ["a", format!("t{}", n % 3)]}),
                );
            }
            Value::Object(r)
        })
        .collect()
}

fn read(filter: Value) -> Value {
    json!({"op": "read", "collection": "thing", "filter": filter,
           "sort": [{"field": "n"}], "total_count": true, "limit": 1000,
           "fields": ["n", "s", "t", "i", "b", "flag", "d", "ts", "u", "j"]})
}

#[tokio::test]
async fn filters_sorts_and_pages_match_the_typed_path() {
    let typed = Typed::create().await;
    let flex = TestDb::create().await;
    flex.collection(
        "thing",
        CollectionOptions {
            infer_attributes: false,
            projection: true,
        },
    )
    .await;
    flex.attrs("thing", &[("n", FieldType::Integer)]).await;
    flex.attrs("thing", &all_types()).await;
    let items = dataset();
    let create = json!({"op": "create", "collection": "thing", "items": items});
    typed.run(create.clone()).await.unwrap();
    flex.ok(create).await;

    // the same data again without projection, to cover both read paths
    flex.collection(
        "thing_np",
        CollectionOptions {
            infer_attributes: false,
            projection: false,
        },
    )
    .await;
    flex.attrs("thing_np", &[("n", FieldType::Integer)]).await;
    flex.attrs("thing_np", &all_types()).await;
    flex.ok(json!({"op": "create", "collection": "thing_np", "items": dataset()}))
        .await;

    let u1 = Uuid::from_u128(0x1111).to_string();
    let u2 = Uuid::from_u128(0x2222).to_string();
    let mut filters: Vec<Value> = vec![
        json!({}),
        json!({"_and": []}),
        json!({"_or": []}),
        json!({"_or": [{}]}),
        // strings
        json!({"s": "alpha"}),
        json!({"s": {"_eq": "alpha"}}),
        json!({"s": {"_neq": "alpha"}}),
        json!({"s": {"_in": ["alpha", "Beta", "nope"]}}),
        json!({"s": {"_in": []}}),
        json!({"s": {"_nin": ["alpha", "Beta"]}}),
        json!({"s": {"_nin": []}}),
        json!({"s": {"_null": true}}),
        json!({"s": {"_null": false}}),
        json!({"s": {"_nnull": true}}),
        json!({"s": null}),
        json!({"s": {"_eq": null}}),
        json!({"s": {"_neq": null}}),
        json!({"s": {"_contains": "lph"}}),
        json!({"s": {"_contains": "%"}}),
        json!({"s": {"_contains": "_"}}),
        json!({"s": {"_icontains": "ALPH"}}),
        json!({"s": {"_starts_with": "al"}}),
        json!({"s": {"_istarts_with": "AL"}}),
        json!({"s": {"_ends_with": "a"}}),
        json!({"s": {"_lt": "b"}}),
        json!({"s": {"_lte": "alpha"}}),
        json!({"s": {"_gt": "b"}}),
        json!({"s": {"_gte": "alpha"}}),
        json!({"s": {"_between": ["a", "c"]}}),
        json!({"s": {"_empty": true}}),
        json!({"s": {"_empty": false}}),
        // text
        json!({"t": {"_icontains": "TEXT 3"}}),
        json!({"t": {"_starts_with": "text 1"}}),
        json!({"t": {"_eq": "text 1 alpha"}}),
        json!({"t": {"_neq": "text 1 alpha"}}),
        json!({"t": {"_in": ["text 1 alpha", "text 2 Beta"]}}),
        json!({"t": {"_nin": ["text 1 alpha", "text 2 Beta"]}}),
        json!({"t": {"_empty": true}}),
        json!({"t": {"_between": ["text 1", "text 3"]}}),
        // integers
        json!({"i": 4}),
        json!({"i": {"_neq": 4}}),
        json!({"i": {"_lt": 10}}),
        json!({"i": {"_lte": 10}}),
        json!({"i": {"_gt": 10}}),
        json!({"i": {"_gte": 10}}),
        json!({"i": {"_between": [0, 50]}}),
        json!({"i": {"_in": [4, 7, 10, 999]}}),
        json!({"i": {"_nin": [4, 7, 10]}}),
        json!({"i": {"_null": true}}),
        json!({"i": "4"}),
        json!({"b": {"_gt": 100000}}),
        json!({"b": {"_between": [1, 64]}}),
        json!({"b": 1099511627776_i64}),
        json!({"b": {"_nin": [1, 2]}}),
        // decimals
        json!({"d": "5.35"}),
        json!({"d": {"_gt": "5.5"}}),
        json!({"d": {"_lte": 0}}),
        json!({"d": {"_between": ["-5", "5.99"]}}),
        json!({"d": {"_in": ["5.35", 10]}}),
        json!({"d": {"_neq": "5.35"}}),
        json!({"d": {"_null": true}}),
        // booleans
        json!({"flag": true}),
        json!({"flag": false}),
        json!({"flag": "true"}),
        json!({"flag": {"_neq": true}}),
        json!({"flag": {"_null": true}}),
        json!({"flag": {"_in": [true]}}),
        // timestamps
        json!({"ts": "2026-01-05T05:00:00Z"}),
        json!({"ts": {"_lt": "2026-01-10T00:00:00Z"}}),
        json!({"ts": {"_gte": "2026-01-10T00:00:00+02:00"}}),
        json!({"ts": {"_between": ["2026-01-05T00:00:00Z", "2026-01-15T00:00:00Z"]}}),
        json!({"ts": {"_in": ["2026-01-05T05:00:00Z", "2026-01-06T06:00:00Z"]}}),
        json!({"ts": {"_null": true}}),
        // uuids
        json!({"u": u1}),
        json!({"u": {"_neq": u1}}),
        json!({"u": {"_in": [u1, u2]}}),
        json!({"u": {"_nin": [u1, u2]}}),
        json!({"u": {"_null": true}}),
        // json
        json!({"j": {"_contains": {"k": 1}}}),
        json!({"j": {"_contains": {"tags": ["t0"]}}}),
        json!({"j": {"_eq": {"k": 0, "tags": ["a", "t0"]}}}),
        json!({"j": {"_null": true}}),
        json!({"j": {"_nnull": true}}),
        // logic
        json!({"s": "alpha", "i": {"_gt": 0}}),
        json!({"_or": [{"s": "alpha"}, {"i": {"_lt": 0}}]}),
        json!({"_not": {"s": "alpha"}}),
        json!({"_not": {"s": {"_null": true}}}),
        json!({"_not": {"_or": [{"flag": true}, {"i": {"_gt": 20}}]}}),
        json!({"_and": [{"_or": [{"s": "alpha"}, {"s": "Beta"}]}, {"_not": {"i": {"_null": true}}}]}),
        json!({"_or": [{"s": {"_in": ["alpha"]}}, {"_and": [{"flag": true}, {"d": {"_gt": 0}}]}]}),
        json!({"n": {"_between": [5, 12]}}),
        json!({"n": {"_nin": [1, 2, 3]}}),
    ];
    // every combination the type rule must refuse, with the same error
    let refused = vec![
        json!({"i": {"_contains": "1"}}),
        json!({"flag": {"_gt": true}}),
        json!({"u": {"_starts_with": "1"}}),
        json!({"j": {"_in": [1]}}),
        json!({"j": {"_gt": 1}}),
        json!({"d": {"_empty": true}}),
        json!({"i": "abc"}),
        json!({"i": {"_in": [1, "x"]}}),
        json!({"d": "1e5"}),
        json!({"ts": "yesterday"}),
        json!({"u": "nope"}),
        json!({"flag": 1}),
        json!({"nope": 1}),
        json!({"s": {"_bogus": 1}}),
        json!({"s": {"_eq": []}}),
        json!({"s": {"_between": [1]}}),
        json!({"_xor": []}),
        json!({"s": {"_neq": "a"}, "t": {"_gt": null}}),
    ];
    filters.extend(refused.clone());

    let mut compared = 0;
    let mut rejected_by_parser = 0;
    for f in &filters {
        // filters that are malformed as such never reach a store (same parser)
        if serde_json::from_value::<Operation>(read(f.clone())).is_err() {
            rejected_by_parser += 1;
            continue;
        }
        let expect = typed.run(read(f.clone())).await;
        let got = flex.run(read(f.clone())).await;
        match (&expect, &got) {
            (Ok(a), Ok(b)) => {
                assert_eq!(a.rows, b.rows, "rows differ for filter {f}");
                assert_eq!(a.total_count, b.total_count, "count differs for filter {f}");
            }
            (Err(a), Err(b)) => assert_eq!(a.code(), b.code(), "error differs for {f}: {a} / {b}"),
            _ => panic!("filter {f}: typed {expect:?} vs flex {got:?}"),
        }
        // and the collection without a projection
        let mut np = read(f.clone());
        np["collection"] = json!("thing_np");
        match (&expect, flex.run(np).await) {
            (Ok(a), Ok(b)) => {
                assert_eq!(a.rows, b.rows, "no-projection rows differ for filter {f}");
                assert_eq!(a.total_count, b.total_count);
            }
            (Err(a), Err(b)) => assert_eq!(a.code(), b.code()),
            (a, b) => panic!("filter {f}: typed {a:?} vs flex(no projection) {b:?}"),
        }
        compared += 1;
    }
    assert!(compared > 100, "{compared}");
    assert!(rejected_by_parser >= 3, "{rejected_by_parser}");
    // sanity: the interesting filters really select something (and not everything)
    for f in [
        json!({"s": "alpha"}),
        json!({"i": {"_between": [0, 50]}}),
        json!({"j": {"_contains": {"k": 1}}}),
        json!({"_not": {"s": {"_null": true}}}),
        json!({"d": {"_gt": "5.5"}}),
        json!({"ts": {"_lt": "2026-01-10T00:00:00Z"}}),
    ] {
        let n = flex.ok(read(f.clone())).await.total_count.unwrap();
        assert!(n > 0 && n < 40, "{f} selects {n}");
    }

    // sorting on every type, ascending and descending (NULL placement included),
    // with a tie-break on n, multi-key sorts and pages
    let mut sorts: Vec<Value> = Vec::new();
    for f in [
        "s",
        "t",
        "i",
        "b",
        "flag",
        "d",
        "ts",
        "u",
        "j",
        "n",
        "created_at",
    ] {
        for desc in [false, true] {
            sorts.push(json!([{"field": f, "desc": desc}, {"field": "n"}]));
        }
    }
    sorts.push(json!([{"field": "flag"}, {"field": "s", "desc": true}, {"field": "n"}]));
    sorts.push(json!([{"field": "i", "desc": true}, {"field": "i"}, {"field": "n"}]));
    for s in &sorts {
        for (limit, offset) in [(1000, 0), (7, 0), (7, 7), (5, 36), (5, 100)] {
            let mut op = json!({"op": "read", "collection": "thing", "sort": s, "limit": limit,
                "offset": offset, "total_count": true, "filter": {"n": {"_lt": 38}},
                "fields": ["n"]});
            let expect = typed.run(op.clone()).await.unwrap();
            let got = flex.ok(op.clone()).await;
            assert_eq!(
                expect.rows, got.rows,
                "sort {s} limit {limit} offset {offset}"
            );
            assert_eq!(expect.total_count, got.total_count);
            op["collection"] = json!("thing_np");
            assert_eq!(expect.rows, flex.ok(op).await.rows);
        }
    }
    // A sort by exactly one attribute takes a different (index-ordered) plan.
    // Ties are ordered by id, which differs between the two stores, so compare
    // the sequence of sort values, and check the flex pages against themselves.
    for f in ["s", "t", "i", "b", "flag", "d", "ts", "u", "j", "n"] {
        for desc in [false, true] {
            let sort = json!([{"field": f, "desc": desc}]);
            let op = |coll: &str, limit: u32, offset: u32| {
                json!({"op": "read", "collection": coll, "sort": sort, "limit": limit,
                       "offset": offset, "total_count": true, "fields": ["id", f]})
            };
            let expect = typed.run(op("thing", 1000, 0)).await.unwrap();
            for coll in ["thing", "thing_np"] {
                let full = flex.ok(op(coll, 1000, 0)).await;
                let values = |o: &ochna_query::Output| -> Vec<Value> {
                    o.rows.iter().map(|r| r[f].clone()).collect()
                };
                assert_eq!(
                    values(&expect),
                    values(&full),
                    "single-key sort {f} desc={desc} {coll}"
                );
                // ties are broken by ascending id
                for w in full.rows.windows(2) {
                    if w[0][f] == w[1][f] {
                        assert!(w[0]["id"].as_str() < w[1]["id"].as_str(), "{f} {desc}");
                    }
                }
                // pages of every size reassemble the full ordering
                for page in [1u32, 7, 13] {
                    let mut got: Vec<Value> = Vec::new();
                    let mut offset = 0;
                    loop {
                        let o = flex.ok(op(coll, page, offset)).await;
                        assert_eq!(o.total_count, Some(40));
                        if o.rows.is_empty() {
                            break;
                        }
                        got.extend(o.rows.iter().map(|r| r["id"].clone()));
                        offset += page;
                    }
                    let want: Vec<Value> = full.rows.iter().map(|r| r["id"].clone()).collect();
                    assert_eq!(got, want, "pages of {page} for {f} desc={desc} {coll}");
                }
            }
        }
    }
    // single-key sort combined with a filter and the scope's own filter
    let o = flex
        .ok(
            json!({"op": "read", "collection": "thing", "sort": [{"field": "i", "desc": true}],
                   "filter": {"flag": true}, "limit": 3, "offset": 1, "fields": ["n", "i"]}),
        )
        .await;
    let t = typed
        .run(json!({"op": "read", "collection": "thing", "sort": [{"field": "i", "desc": true}, {"field": "n"}],
                   "filter": {"flag": true}, "limit": 3, "offset": 1, "fields": ["n", "i"]}))
        .await
        .unwrap();
    assert_eq!(
        o.rows.iter().map(|r| r["i"].clone()).collect::<Vec<_>>(),
        t.rows.iter().map(|r| r["i"].clone()).collect::<Vec<_>>()
    );
    // errors of sort and limits
    for op in [
        json!({"op": "read", "collection": "thing", "sort": [{"field": "nope"}]}),
        json!({"op": "read", "collection": "thing", "limit": 1001}),
        json!({"op": "read", "collection": "thing", "fields": []}),
        json!({"op": "read", "collection": "thing", "fields": ["nope"]}),
        json!({"op": "read", "collection": "thing", "offset": u64::MAX}),
    ] {
        let a = typed.run(op.clone()).await.unwrap_err();
        let b = flex.run(op.clone()).await.unwrap_err();
        assert_eq!(a.code(), b.code(), "{op}");
    }

    typed.cleanup().await;
    flex.cleanup().await;
}
