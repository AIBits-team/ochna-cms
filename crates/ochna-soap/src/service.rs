//! Per-node runtime state of the adapter: the configuration and the WSDL
//! cache. The WSDL is rebuilt lazily when the schema version changes, like
//! the OpenAPI document of `ochna-server`.

use std::sync::{Arc, Mutex};

use ochna_schema::SchemaSnapshot;

use crate::{
    config::SoapConfig,
    wsdl::{ENDPOINT_PLACEHOLDER, generate_wsdl, render_endpoint},
};

#[derive(Default)]
pub struct SoapService {
    pub config: SoapConfig,
    slot: Mutex<Option<(i64, Arc<str>)>>,
}

impl SoapService {
    pub fn new(config: SoapConfig) -> Self {
        SoapService {
            config,
            slot: Mutex::new(None),
        }
    }

    /// The WSDL for `snapshot` with `endpoint` as service address. The
    /// document is generated at most once per schema version; only the
    /// address is substituted per request.
    pub fn wsdl(&self, snapshot: &SchemaSnapshot, endpoint: &str) -> String {
        let template = {
            let mut slot = self.slot.lock().unwrap_or_else(|p| p.into_inner());
            match slot.as_ref() {
                Some((version, t)) if *version == snapshot.version => t.clone(),
                _ => {
                    let t: Arc<str> = generate_wsdl(snapshot, ENDPOINT_PLACEHOLDER).into();
                    *slot = Some((snapshot.version, t.clone()));
                    t
                }
            }
        };
        render_endpoint(&template, endpoint)
    }
}

#[cfg(test)]
mod tests {
    use ochna_schema::{CollectionDef, FieldDef, FieldType};

    use super::*;

    #[test]
    fn wsdl_is_cached_per_version_and_rebuilt_on_change() {
        let svc = SoapService::default();
        let a = |v, fields: Vec<FieldDef>| {
            SchemaSnapshot::new(v, [CollectionDef::new("article", fields)])
        };
        let v1 = a(1, vec![FieldDef::new("title", FieldType::String)]);
        let first = svc.wsdl(&v1, "http://a/soap");
        assert!(first.contains("http://a/soap") && first.contains("\"title\""));
        // same version, other address: same document, new address
        let again = svc.wsdl(&v1, "http://b/soap");
        assert_eq!(first.replace("http://a/soap", "http://b/soap"), again);
        // a new version regenerates
        let v2 = a(
            2,
            vec![
                FieldDef::new("title", FieldType::String),
                FieldDef::new("rating", FieldType::Integer),
            ],
        );
        let next = svc.wsdl(&v2, "http://a/soap");
        assert!(next.contains("\"rating\"") && !first.contains("\"rating\""));
    }
}
