//! Settings of the SOAP adapter: whether it is mounted and the limits applied
//! to incoming envelopes. Read from the environment by `ochna-server`
//! ([`SoapConfig::from_lookup`]); see `docs/configuration.md`.

/// Default maximum size of a SOAP request body (1 MiB).
pub const DEFAULT_MAX_BODY_BYTES: usize = 1024 * 1024;
/// Default maximum element nesting of a request.
pub const DEFAULT_MAX_DEPTH: usize = 64;
/// Largest accepted `OCHNA_SOAP_MAX_DEPTH`: parsed documents are trees that are
/// walked and dropped recursively, so the nesting stays modest.
pub const MAX_ALLOWED_DEPTH: usize = 256;
/// Default maximum number of elements in a request.
pub const DEFAULT_MAX_ELEMENTS: usize = 50_000;

/// Hard limits applied while parsing an envelope. Everything is checked while
/// reading, so an oversized or deeply nested document is rejected before it is
/// held in memory in full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Largest accepted request body in bytes.
    pub max_body_bytes: usize,
    /// Deepest element nesting (the envelope itself counts).
    pub max_depth: usize,
    /// Most elements in one document.
    pub max_elements: usize,
    /// Most attributes (including namespace declarations) on one element.
    pub max_attributes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            max_depth: DEFAULT_MAX_DEPTH,
            max_elements: DEFAULT_MAX_ELEMENTS,
            max_attributes: 32,
        }
    }
}

/// Configuration of the SOAP adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoapConfig {
    /// `false` makes `/soap` answer `404 not_found` (the routes stay mounted).
    pub enabled: bool,
    /// Absolute URL clients should post to, written into the WSDL's
    /// `soap:address`. `None`: derived from the `Host` header of the request
    /// (`http://<host>/soap`), which is wrong behind a TLS-terminating proxy.
    pub endpoint_url: Option<String>,
    pub limits: Limits,
}

impl Default for SoapConfig {
    fn default() -> Self {
        SoapConfig {
            enabled: true,
            endpoint_url: None,
            limits: Limits::default(),
        }
    }
}

impl SoapConfig {
    /// Read `OCHNA_SOAP_*` variables through `get`. Returns a message naming
    /// the variable when a value cannot be used.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let mut cfg = SoapConfig::default();
        let non_empty = |k: &str| get(k).filter(|s| !s.trim().is_empty());
        if let Some(raw) = non_empty("OCHNA_SOAP_ENABLED") {
            cfg.enabled = match raw.trim() {
                "1" | "true" | "TRUE" | "yes" => true,
                "0" | "false" | "FALSE" | "no" => false,
                other => {
                    return Err(format!(
                        "OCHNA_SOAP_ENABLED must be true or false, got '{other}'"
                    ));
                }
            };
        }
        if let Some(raw) = non_empty("OCHNA_SOAP_ENDPOINT_URL") {
            let url = raw.trim().to_string();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err(format!(
                    "OCHNA_SOAP_ENDPOINT_URL must be an http(s) URL, got '{url}'"
                ));
            }
            cfg.endpoint_url = Some(url);
        }
        let positive = |key: &str, into: &mut usize| -> Result<(), String> {
            if let Some(raw) = non_empty(key) {
                *into = raw
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| format!("{key} must be a positive number, got '{raw}'"))?;
            }
            Ok(())
        };
        positive("OCHNA_SOAP_MAX_BODY_BYTES", &mut cfg.limits.max_body_bytes)?;
        positive("OCHNA_SOAP_MAX_DEPTH", &mut cfg.limits.max_depth)?;
        positive("OCHNA_SOAP_MAX_ELEMENTS", &mut cfg.limits.max_elements)?;
        if cfg.limits.max_depth > MAX_ALLOWED_DEPTH {
            return Err(format!(
                "OCHNA_SOAP_MAX_DEPTH must be at most {MAX_ALLOWED_DEPTH}, got '{}'",
                cfg.limits.max_depth
            ));
        }
        Ok(cfg)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn defaults_and_overrides() {
        let d = SoapConfig::from_lookup(lookup(&[])).unwrap();
        assert_eq!(d, SoapConfig::default());
        assert!(d.enabled && d.endpoint_url.is_none());
        let c = SoapConfig::from_lookup(lookup(&[
            ("OCHNA_SOAP_ENABLED", "false"),
            ("OCHNA_SOAP_ENDPOINT_URL", " https://cms.example.com/soap "),
            ("OCHNA_SOAP_MAX_BODY_BYTES", "2048"),
            ("OCHNA_SOAP_MAX_DEPTH", "10"),
            ("OCHNA_SOAP_MAX_ELEMENTS", "100"),
        ]))
        .unwrap();
        assert!(!c.enabled);
        assert_eq!(
            c.endpoint_url.as_deref(),
            Some("https://cms.example.com/soap")
        );
        assert_eq!(c.limits.max_body_bytes, 2048);
        assert_eq!(c.limits.max_depth, 10);
        assert_eq!(c.limits.max_elements, 100);
    }

    #[test]
    fn bad_values_name_the_variable() {
        for (k, v) in [
            ("OCHNA_SOAP_ENABLED", "maybe"),
            ("OCHNA_SOAP_ENDPOINT_URL", "ftp://x"),
            ("OCHNA_SOAP_MAX_BODY_BYTES", "0"),
            ("OCHNA_SOAP_MAX_DEPTH", "abc"),
            ("OCHNA_SOAP_MAX_DEPTH", "100000"),
            ("OCHNA_SOAP_MAX_ELEMENTS", "-1"),
        ] {
            let e = SoapConfig::from_lookup(lookup(&[(k, v)])).unwrap_err();
            assert!(e.contains(k), "{e}");
        }
    }
}
