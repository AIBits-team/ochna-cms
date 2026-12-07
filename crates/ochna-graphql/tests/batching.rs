//! Backend-free tests of the adapter: a counting mock `Backend` proves that
//! relations are batched (no N+1), that the schema is built once per schema
//! version, and that the generated SDL has the expected shape. The behaviour
//! against a real database and the permission matrix are tested in
//! `crates/ochna-server/tests/graphql.rs`.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use ochna_auth::{Accountability, Action};
use ochna_graphql::{Backend, GqlError, GraphqlOptions, GraphqlService, ReadParams, Request};
use ochna_query::{Output, Record, Target};
use ochna_schema::{CollectionDef, FieldDef, FieldType, SchemaSnapshot};
use serde_json::{Value, json};
use uuid::Uuid;

fn snapshot(version: i64, extra_field: bool) -> SchemaSnapshot {
    let mut author = vec![FieldDef::new("name", FieldType::String)];
    if extra_field {
        author.push(FieldDef::new("bio", FieldType::String));
    }
    SchemaSnapshot::new(
        version,
        [
            CollectionDef::new("author", author),
            CollectionDef::new(
                "article",
                vec![
                    FieldDef::new("title", FieldType::String),
                    FieldDef::new("author_id", FieldType::Uuid),
                ],
            ),
        ],
    )
}

fn row(v: Value) -> Record {
    v.as_object().unwrap().clone()
}

struct Mock {
    snapshot: Mutex<Arc<SchemaSnapshot>>,
    authors: Vec<Uuid>,
    articles: Vec<Uuid>,
    reads: AtomicUsize,
    log: Mutex<Vec<String>>,
}

impl Mock {
    fn new(n_articles: usize) -> Arc<Self> {
        let authors: Vec<Uuid> = (0..3).map(|_| Uuid::new_v4()).collect();
        Arc::new(Mock {
            snapshot: Mutex::new(Arc::new(snapshot(1, false))),
            authors,
            articles: (0..n_articles).map(|_| Uuid::new_v4()).collect(),
            reads: AtomicUsize::new(0),
            log: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl Backend for Mock {
    fn snapshot(&self) -> Arc<SchemaSnapshot> {
        self.snapshot.lock().unwrap().clone()
    }

    async fn read(
        &self,
        _who: &Accountability,
        collection: &str,
        _params: ReadParams,
    ) -> Result<Output, GqlError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.log.lock().unwrap().push(collection.to_string());
        let rows = match collection {
            "author" => self
                .authors
                .iter()
                .enumerate()
                .map(|(i, id)| row(json!({"id": id, "name": format!("author {i}")})))
                .collect(),
            "article" => self
                .articles
                .iter()
                .enumerate()
                .map(|(i, id)| {
                    row(json!({
                        "id": id,
                        "title": format!("article {i}"),
                        "author_id": self.authors[i % self.authors.len()],
                    }))
                })
                .collect(),
            other => panic!("unexpected collection {other}"),
        };
        Ok(Output {
            rows,
            total_count: None,
        })
    }

    async fn create(
        &self,
        _: &Accountability,
        _: &str,
        _: Vec<Record>,
    ) -> Result<Vec<Record>, GqlError> {
        unreachable!("not used")
    }

    async fn update(
        &self,
        _: &Accountability,
        _: &str,
        _: Target,
        _: Record,
    ) -> Result<Vec<Record>, GqlError> {
        unreachable!("not used")
    }

    async fn delete(
        &self,
        _: &Accountability,
        _: &str,
        _: Target,
    ) -> Result<Vec<Record>, GqlError> {
        unreachable!("not used")
    }

    async fn authorize(&self, _: &Accountability, _: &str, _: Action) -> Result<(), GqlError> {
        Ok(())
    }
}

async fn run(svc: &GraphqlService, q: &str) -> Value {
    let resp = svc
        .execute(Accountability::anonymous(), Request::new(q))
        .await;
    serde_json::to_value(&resp).unwrap()
}

#[tokio::test]
async fn many_to_one_is_one_extra_read_however_many_rows() {
    let mock = Mock::new(30);
    let svc = GraphqlService::new(mock.clone(), GraphqlOptions::default());
    let r = run(
        &svc,
        "{ article_list(limit: 100) { items { title author { name } } } }",
    )
    .await;
    assert!(r.get("errors").is_none(), "{r}");
    let items = r["data"]["article_list"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 30);
    assert_eq!(items[0]["author"]["name"], "author 0");
    assert_eq!(items[4]["author"]["name"], "author 1");
    // One read for the list and one batched read for all the authors, not 31.
    assert_eq!(mock.reads.load(Ordering::SeqCst), 2);
    assert_eq!(*mock.log.lock().unwrap(), ["article", "author"]);
}

#[tokio::test]
async fn one_to_many_is_one_extra_read_however_many_parents() {
    let mock = Mock::new(9);
    let svc = GraphqlService::new(mock.clone(), GraphqlOptions::default());
    let r = run(
        &svc,
        "{ author_list { items { name article_by_author_id { items { title } } } } }",
    )
    .await;
    assert!(r.get("errors").is_none(), "{r}");
    let authors = r["data"]["author_list"]["items"].as_array().unwrap();
    assert_eq!(authors.len(), 3);
    for a in authors {
        assert_eq!(
            a["article_by_author_id"]["items"].as_array().unwrap().len(),
            3
        );
    }
    assert_eq!(mock.reads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_relation_not_selected_is_not_read() {
    let mock = Mock::new(5);
    let svc = GraphqlService::new(mock.clone(), GraphqlOptions::default());
    let r = run(&svc, "{ article_list { items { title } } }").await;
    assert!(r.get("errors").is_none(), "{r}");
    assert_eq!(mock.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_schema_is_built_once_per_version_and_rebuilt_on_change() {
    let mock = Mock::new(1);
    let svc = GraphqlService::new(mock.clone(), GraphqlOptions::default());
    let a = svc.schema().unwrap();
    let b = svc.schema().unwrap();
    assert!(Arc::ptr_eq(&a, &b), "same version, same schema");
    assert!(!svc.sdl().unwrap().contains("bio"));

    *mock.snapshot.lock().unwrap() = Arc::new(snapshot(2, true));
    let c = svc.schema().unwrap();
    assert!(!Arc::ptr_eq(&a, &c), "new version, new schema");
    assert!(svc.sdl().unwrap().contains("bio"));
}

#[tokio::test]
async fn the_sdl_has_the_generated_surface() {
    let svc = GraphqlService::new(Mock::new(0), GraphqlOptions::default());
    let sdl = svc.sdl().unwrap();
    for needle in [
        "type Article",
        "input ArticleFilter",
        "input ArticleCreateInput",
        "input ArticleUpdateInput",
        "type ArticlePage",
        "enum ArticleSortField",
        "article_list(",
        "create_article(",
        "create_article_many(",
        "update_article_many(",
        "delete_article_many(",
        "_and:",
        "_or:",
        "_not:",
        "article_by_author_id",
        "author: Author",
    ] {
        assert!(sdl.contains(needle), "missing `{needle}` in:\n{sdl}");
    }
}

#[tokio::test]
async fn relation_inference_can_be_switched_off() {
    let opts = GraphqlOptions {
        infer_relations: false,
        ..GraphqlOptions::default()
    };
    let svc = GraphqlService::new(Mock::new(0), opts);
    let sdl = svc.sdl().unwrap();
    assert!(!sdl.contains("article_by_author_id"), "{sdl}");
    assert!(!sdl.contains("author: Author"), "{sdl}");
}
