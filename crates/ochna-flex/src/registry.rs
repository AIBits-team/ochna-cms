//! The attribute registry: what a flex collection's attributes are, plus the
//! per-node cache of it.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use ochna_query::QueryError;
use ochna_schema::FieldType;
use serde::Serialize;
use serde_json::Value as Json;
use sqlx::{PgConnection, Row};

use crate::error::Result;

/// A live attribute definition.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AttributeDef {
    /// Stable id; the value tables reference this, never the name.
    pub id: i32,
    pub name: String,
    #[serde(rename = "type")]
    pub value_type: FieldType,
    pub required: bool,
    /// Values are distinct within the collection (a partial unique index on
    /// the value table, `flex_u_<id>`, enforces it).
    pub unique: bool,
    /// Constant default applied on create when the attribute is absent.
    pub default: Option<Json>,
    /// Incremented by every change of this attribute (see [`AttributeVersion`]).
    pub version: i32,
    /// Defined automatically from a written value rather than declared.
    pub inferred: bool,
}

/// One entry of an attribute's change history.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AttributeVersion {
    pub version: i32,
    pub name: String,
    #[serde(rename = "type")]
    pub value_type: FieldType,
    pub required: bool,
    pub unique: bool,
    pub default: Option<Json>,
    /// `defined`, `inferred`, `type`, `rename`, `required`, `default` or `retired`
    /// (several, comma separated, when one change touched more).
    pub change: String,
}

/// A flex collection and its live attributes, as of `schema_version`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CollectionMeta {
    pub name: String,
    pub schema_version: i64,
    pub infer_attributes: bool,
    /// Most live attributes the collection may have (declared + inferred).
    pub max_attributes: u32,
    pub projection: bool,
    pub attributes: BTreeMap<String, AttributeDef>,
}

impl CollectionMeta {
    pub fn attribute(&self, name: &str) -> Option<&AttributeDef> {
        self.attributes.get(name)
    }
}

pub(crate) fn parse_type(s: &str) -> Result<FieldType> {
    FieldType::parse(s).map_err(|e| QueryError::Internal(format!("registry holds bad type: {e}")))
}

/// Load a collection and its live attributes in one statement (one snapshot).
pub(crate) async fn load(conn: &mut PgConnection, name: &str) -> Result<Option<CollectionMeta>> {
    let rows = sqlx::query(
        "SELECT c.schema_version, c.infer_attributes, c.max_attributes, c.projection, \
                a.id, a.name, a.value_type, a.required, a.is_unique, a.default_value, a.version, a.inferred \
         FROM flex_collections c \
         LEFT JOIN flex_attributes a ON a.collection = c.name AND a.retired_at IS NULL \
         WHERE c.name = $1 ORDER BY a.id",
    )
    .bind(name)
    .fetch_all(conn)
    .await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let mut meta = CollectionMeta {
        name: name.to_string(),
        schema_version: first.try_get("schema_version")?,
        infer_attributes: first.try_get("infer_attributes")?,
        max_attributes: u32::try_from(first.try_get::<i32, _>("max_attributes")?)
            .map_err(|_| QueryError::Internal("registry holds a negative max_attributes".into()))?,
        projection: first.try_get("projection")?,
        attributes: BTreeMap::new(),
    };
    for r in &rows {
        let Some(id) = r.try_get::<Option<i32>, _>("id")? else {
            continue; // the collection has no attributes (LEFT JOIN null row)
        };
        let def = AttributeDef {
            id,
            name: r.try_get("name")?,
            value_type: parse_type(&r.try_get::<String, _>("value_type")?)?,
            required: r.try_get("required")?,
            unique: r.try_get("is_unique")?,
            default: r.try_get("default_value")?,
            version: r.try_get("version")?,
            inferred: r.try_get("inferred")?,
        };
        meta.attributes.insert(def.name.clone(), def);
    }
    Ok(Some(meta))
}

/// Per-node cache of collection metadata.
///
/// Reads trust an entry until it is invalidated (locally, or by a
/// `LISTEN/NOTIFY` message from another node) or older than `ttl`. Writes never
/// trust it blindly: they lock the collection row and compare `schema_version`.
pub(crate) struct Cache {
    ttl: Duration,
    map: RwLock<HashMap<String, (Arc<CollectionMeta>, Instant)>>,
}

impl Cache {
    pub fn new(ttl: Duration) -> Self {
        Cache {
            ttl,
            map: RwLock::new(HashMap::new()),
        }
    }

    /// `ignore_ttl`: for callers that validate the entry's `schema_version`
    /// themselves.
    pub fn get(&self, name: &str, ignore_ttl: bool) -> Option<Arc<CollectionMeta>> {
        let map = self.map.read().unwrap_or_else(|e| e.into_inner());
        map.get(name)
            .filter(|(_, at)| ignore_ttl || at.elapsed() < self.ttl)
            .map(|(m, _)| Arc::clone(m))
    }

    pub fn put(&self, meta: Arc<CollectionMeta>) {
        let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
        map.insert(meta.name.clone(), (meta, Instant::now()));
    }

    pub fn invalidate(&self, name: &str) {
        let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
        map.remove(name);
    }

    pub fn clear(&self) {
        self.map.write().unwrap_or_else(|e| e.into_inner()).clear();
    }
}
