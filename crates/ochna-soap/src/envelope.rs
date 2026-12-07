//! Parsing of SOAP 1.1 and 1.2 envelopes: version detection, header
//! handling and extraction of the single body element (the operation).

use crate::{
    config::Limits,
    fault::{CODE_MUST_UNDERSTAND, CODE_VERSION_MISMATCH, Fault},
    names::{NS_WSSE, SoapVersion},
    xml::{self, Element, XmlError},
};

/// A parsed request envelope.
#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    pub version: SoapVersion,
    /// The only child of `Body`: the operation element.
    pub operation: Element,
}

/// Why an envelope was refused. `version` is known when the document got far
/// enough to tell, so the fault can be answered in the sender's dialect.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvelopeError {
    pub fault: Fault,
    pub version: Option<SoapVersion>,
}

fn refuse(fault: Fault, version: Option<SoapVersion>) -> EnvelopeError {
    EnvelopeError { fault, version }
}

impl From<XmlError> for Fault {
    fn from(e: XmlError) -> Self {
        match e {
            XmlError::TooLarge(m) => Fault::new(413, "payload_too_large", m),
            other => Fault::invalid_request(other.to_string()),
        }
    }
}

/// Parse `bytes` as a SOAP envelope and return its operation.
pub fn parse_envelope(bytes: &[u8], limits: &Limits) -> Result<Envelope, EnvelopeError> {
    let root = xml::parse(bytes, limits).map_err(|e| refuse(e.into(), None))?;
    if root.local != "Envelope" {
        return Err(refuse(
            Fault::invalid_request("the document is not a SOAP envelope"),
            None,
        ));
    }
    let Some(version) = root.ns.as_deref().and_then(SoapVersion::from_envelope_ns) else {
        return Err(refuse(
            Fault::new(
                400,
                CODE_VERSION_MISMATCH,
                "unsupported SOAP version: the envelope must be in the SOAP 1.1 \
                 (http://schemas.xmlsoap.org/soap/envelope/) or SOAP 1.2 \
                 (http://www.w3.org/2003/05/soap-envelope) namespace",
            ),
            None,
        ));
    };
    let v = Some(version);
    let ns = version.envelope_ns();
    if root.has_text() {
        return Err(refuse(
            Fault::invalid_request("text is not allowed directly inside the envelope"),
            v,
        ));
    }

    let mut header: Option<&Element> = None;
    let mut body: Option<&Element> = None;
    for (i, child) in root.children.iter().enumerate() {
        if child.is(ns, "Header") && i == 0 {
            header = Some(child);
        } else if child.is(ns, "Body") && body.is_none() {
            body = Some(child);
        } else {
            return Err(refuse(
                Fault::invalid_request(
                    "an envelope holds an optional Header followed by exactly one Body",
                ),
                v,
            ));
        }
    }
    if let Some(h) = header {
        check_header(h, version).map_err(|f| refuse(f, v))?;
    }
    let body = body.ok_or_else(|| refuse(Fault::invalid_request("the envelope has no Body"), v))?;
    if body.has_text() {
        return Err(refuse(
            Fault::invalid_request("text is not allowed directly inside the Body"),
            v,
        ));
    }
    match body.children.as_slice() {
        [op] => Ok(Envelope {
            version,
            operation: op.clone(),
        }),
        [] => Err(refuse(
            Fault::invalid_request("the Body is empty: it must hold one operation element"),
            v,
        )),
        _ => Err(refuse(
            Fault::invalid_request("the Body must hold exactly one operation element"),
            v,
        )),
    }
}

/// Header blocks are never processed. A block that must be understood, and
/// any WS-Security block (a client that signs or authenticates in the header
/// must not be treated as anonymous), is answered with a fault.
fn check_header(header: &Element, version: SoapVersion) -> Result<(), Fault> {
    for block in &header.children {
        let must = block
            .attr(Some(version.envelope_ns()), "mustUnderstand")
            .is_some_and(|v| match version {
                SoapVersion::V11 => matches!(v.trim(), "1" | "true"),
                SoapVersion::V12 => matches!(v.trim(), "true" | "1"),
            });
        let security = block.is(NS_WSSE, "Security");
        if must {
            return Err(Fault::new(
                400,
                CODE_MUST_UNDERSTAND,
                format!(
                    "the header block '{}' is marked mustUnderstand but is not supported{}",
                    block.local,
                    if security {
                        " (WS-Security is not supported: authenticate with an Authorization: Bearer header)"
                    } else {
                        ""
                    }
                ),
            ));
        }
        if security {
            return Err(Fault::new(
                400,
                "unsupported_ws_security",
                "WS-Security is not supported: authenticate with an Authorization: Bearer header",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::{NS_ENV11, NS_ENV12};

    fn go(s: &str) -> Result<Envelope, EnvelopeError> {
        parse_envelope(s.as_bytes(), &Limits::default())
    }

    fn env(ns: &str, header: &str, body: &str) -> String {
        format!(r#"<e:Envelope xmlns:e="{ns}">{header}<e:Body>{body}</e:Body></e:Envelope>"#)
    }

    #[test]
    fn both_versions_yield_the_operation() {
        for (ns, v) in [(NS_ENV11, SoapVersion::V11), (NS_ENV12, SoapVersion::V12)] {
            let e = go(&env(ns, "", "<op xmlns='urn:x'><a>1</a></op>")).unwrap();
            assert_eq!(e.version, v);
            assert!(e.operation.is("urn:x", "op"));
        }
    }

    #[test]
    fn structure_errors() {
        let ns = NS_ENV11;
        let faults = |s: String| go(&s).unwrap_err();
        assert_eq!(faults(env(ns, "", "")).fault.code, "invalid_request");
        assert_eq!(
            faults(env(ns, "", "<a/><b/>")).fault.code,
            "invalid_request"
        );
        assert_eq!(
            faults(format!(r#"<e:Envelope xmlns:e="{ns}"/>"#))
                .fault
                .code,
            "invalid_request"
        );
        assert_eq!(
            faults(format!(r#"<e:Envelope xmlns:e="{ns}"><e:Body><a/></e:Body><e:Body><a/></e:Body></e:Envelope>"#)).fault.code,
            "invalid_request"
        );
        // header after body
        assert_eq!(
            faults(format!(
                r#"<e:Envelope xmlns:e="{ns}"><e:Body><a/></e:Body><e:Header/></e:Envelope>"#
            ))
            .fault
            .code,
            "invalid_request"
        );
        let e = faults("<root/>".into());
        assert_eq!(
            (e.fault.code.as_str(), e.version),
            ("invalid_request", None)
        );
        let e =
            faults(r#"<e:Envelope xmlns:e="urn:other"><e:Body><a/></e:Body></e:Envelope>"#.into());
        assert_eq!(e.fault.code, CODE_VERSION_MISMATCH);
    }

    #[test]
    fn xml_problems_become_faults() {
        let e = go("<a>").unwrap_err();
        assert_eq!(e.fault.code, "invalid_request");
        let e = go(r#"<!DOCTYPE x [<!ENTITY y "z">]><e/>"#).unwrap_err();
        assert_eq!(e.fault.code, "invalid_request");
        let tiny = Limits {
            max_body_bytes: 10,
            ..Limits::default()
        };
        let e = parse_envelope(env(NS_ENV11, "", "<a/>").as_bytes(), &tiny).unwrap_err();
        assert_eq!(
            (e.fault.status, e.fault.code.as_str()),
            (413, "payload_too_large")
        );
    }

    #[test]
    fn headers_are_refused_when_they_matter() {
        let e11 = r#"<e:Header><x:h xmlns:x="urn:x" e:mustUnderstand="1"/></e:Header>"#;
        let r = go(&env(NS_ENV11, e11, "<a/>")).unwrap_err();
        assert_eq!(r.fault.code, CODE_MUST_UNDERSTAND);
        assert_eq!(r.version, Some(SoapVersion::V11));
        let e12 = r#"<e:Header><x:h xmlns:x="urn:x" e:mustUnderstand="true"/></e:Header>"#;
        assert_eq!(
            go(&env(NS_ENV12, e12, "<a/>")).unwrap_err().fault.code,
            CODE_MUST_UNDERSTAND
        );
        // a block nobody has to understand is ignored
        let ok = r#"<e:Header><x:h xmlns:x="urn:x"/><x:g xmlns:x="urn:x" e:mustUnderstand="0"/></e:Header>"#;
        assert!(go(&env(NS_ENV11, ok, "<a/>")).is_ok());
        // WS-Security is never silently ignored
        let sec = format!(r#"<e:Header><s:Security xmlns:s="{NS_WSSE}"/></e:Header>"#);
        assert_eq!(
            go(&env(NS_ENV11, &sec, "<a/>")).unwrap_err().fault.code,
            "unsupported_ws_security"
        );
        let sec = format!(
            r#"<e:Header><s:Security xmlns:s="{NS_WSSE}" e:mustUnderstand="1"/></e:Header>"#
        );
        let r = go(&env(NS_ENV11, &sec, "<a/>")).unwrap_err();
        assert_eq!(r.fault.code, CODE_MUST_UNDERSTAND);
        assert!(r.fault.message.contains("Bearer"));
    }
}
