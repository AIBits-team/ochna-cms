//! SOAP faults. A [`Fault`] carries the machine readable error of the REST
//! API (`code`, `message`, `details`, and the HTTP `status` REST would answer
//! with) and is rendered as a SOAP 1.1 or 1.2 fault:
//!
//! * the SOAP fault code is `Client` / `Server` (1.1) or `Sender` /
//!   `Receiver` (1.2) depending on `status` (below 500: the caller's fault);
//! * 1.2 faults also carry the REST code as a *subcode* (`ochna:not_found`);
//! * both versions carry an `OchnaFault` element in the fault detail with
//!   `code`, `message`, `status`, optionally `field` and `details` (the REST
//!   `error.details` as JSON text). That element is what clients should read.

use serde_json::Value;

use crate::{
    names::{NS_ENV11, NS_ENV12, NS_XSI, SoapVersion, TNS},
    writer::Writer,
    xml::Element,
};

/// Code of the fault answering an envelope in a namespace that is neither
/// SOAP 1.1 nor 1.2.
pub const CODE_VERSION_MISMATCH: &str = "version_mismatch";
/// Code of the fault answering a header block marked `mustUnderstand` that
/// this server does not process.
pub const CODE_MUST_UNDERSTAND: &str = "must_understand";

/// An error answered as a SOAP fault.
#[derive(Debug, Clone, PartialEq)]
pub struct Fault {
    /// The status the REST adapter answers with for the same error.
    pub status: u16,
    /// The REST error code (`forbidden`, `not_found`, `invalid_value`, ...).
    pub code: String,
    pub message: String,
    /// The REST `error.details`, if any.
    pub details: Option<Value>,
}

/// SOAP's four standard fault classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultClass {
    /// `Client` (1.1) / `Sender` (1.2).
    Sender,
    /// `Server` (1.1) / `Receiver` (1.2).
    Receiver,
    VersionMismatch,
    MustUnderstand,
}

impl Fault {
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Fault {
            status,
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    /// `400 invalid_request`: the envelope or its content is malformed.
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Fault::new(400, "invalid_request", message)
    }

    /// `400 invalid_value` naming the field.
    pub fn invalid_value(field: &str, message: impl Into<String>) -> Self {
        Fault::new(400, "invalid_value", message)
            .with_details(serde_json::json!({ "field": field }))
    }

    pub fn class(&self) -> FaultClass {
        match self.code.as_str() {
            CODE_VERSION_MISMATCH => FaultClass::VersionMismatch,
            CODE_MUST_UNDERSTAND => FaultClass::MustUnderstand,
            _ if self.status >= 500 => FaultClass::Receiver,
            _ => FaultClass::Sender,
        }
    }

    /// The offending field, when the REST error names one.
    pub fn field(&self) -> Option<&str> {
        self.details.as_ref()?.get("field")?.as_str()
    }

    /// The HTTP status of the response carrying this fault. SOAP 1.1 over
    /// HTTP answers every fault with 500 and SOAP 1.2 with 400 (sender) or
    /// 500 (receiver); authentication problems (401), oversized requests
    /// (413) and throttling (429) keep their own status so that HTTP level
    /// tooling can see them.
    pub fn http_status(&self, version: SoapVersion) -> u16 {
        match self.status {
            401 | 413 | 429 => self.status,
            _ => match (version, self.class()) {
                (SoapVersion::V12, FaultClass::Sender | FaultClass::MustUnderstand) => 400,
                _ => 500,
            },
        }
    }

    /// The complete envelope of the fault.
    pub fn to_envelope(&self, version: SoapVersion) -> String {
        let mut w = Writer::compact();
        w.raw("<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
        match version {
            SoapVersion::V11 => {
                w.open(
                    "soap:Envelope",
                    &[("xmlns:soap", NS_ENV11), ("xmlns:o", TNS)],
                );
                w.open("soap:Body", &[]);
                w.open("soap:Fault", &[]);
                let code = match self.class() {
                    FaultClass::Sender => "soap:Client",
                    FaultClass::Receiver => "soap:Server",
                    FaultClass::VersionMismatch => "soap:VersionMismatch",
                    FaultClass::MustUnderstand => "soap:MustUnderstand",
                };
                w.leaf("faultcode", &[], code);
                w.leaf("faultstring", &[], &self.message);
                w.open("detail", &[]);
                self.write_detail(&mut w);
            }
            SoapVersion::V12 => {
                w.open("env:Envelope", &[("xmlns:env", NS_ENV12), ("xmlns:o", TNS)]);
                w.open("env:Body", &[]);
                w.open("env:Fault", &[]);
                w.open("env:Code", &[]);
                let code = match self.class() {
                    FaultClass::Sender => "env:Sender",
                    FaultClass::Receiver => "env:Receiver",
                    FaultClass::VersionMismatch => "env:VersionMismatch",
                    FaultClass::MustUnderstand => "env:MustUnderstand",
                };
                w.leaf("env:Value", &[], code);
                if is_ncname(&self.code) {
                    w.open("env:Subcode", &[]);
                    w.leaf("env:Value", &[], &format!("o:{}", self.code));
                    w.close();
                }
                w.close();
                w.open("env:Reason", &[]);
                w.leaf("env:Text", &[("xml:lang", "en")], &self.message);
                w.close();
                w.open("env:Detail", &[]);
                self.write_detail(&mut w);
            }
        }
        w.finish()
    }

    fn write_detail(&self, w: &mut Writer) {
        w.open("o:OchnaFault", &[]);
        w.leaf("o:code", &[], &self.code);
        w.leaf("o:message", &[], &self.message);
        w.leaf("o:status", &[], &self.status.to_string());
        if let Some(f) = self.field() {
            w.leaf("o:field", &[], f);
        }
        if let Some(d) = &self.details {
            w.leaf("o:details", &[], &d.to_string());
        }
        w.close();
    }

    /// Read a fault out of the `Fault` element of a response body (the
    /// client side: used by tests and the parity helper). Falls back to the
    /// SOAP fault string when there is no `OchnaFault` detail.
    pub fn from_element(fault: &Element) -> Fault {
        let find = |name: &str| fault.children.iter().find(|c| c.local == name);
        let detail = find("detail")
            .or_else(|| find("Detail"))
            .and_then(|d| d.child(TNS, "OchnaFault"));
        if let Some(d) = detail {
            let text = |n: &str| d.child(TNS, n).map(|e| e.text.clone());
            return Fault {
                status: text("status")
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(500),
                code: text("code").unwrap_or_else(|| "internal_error".into()),
                message: text("message").unwrap_or_default(),
                details: text("details").and_then(|s| serde_json::from_str(&s).ok()),
            };
        }
        let message = find("faultstring")
            .map(|e| e.text.clone())
            .or_else(|| {
                find("Reason")
                    .and_then(|r| r.children.first())
                    .map(|t| t.text.clone())
            })
            .unwrap_or_default();
        Fault::new(500, "internal_error", message)
    }
}

/// Is `s` usable as the local part of a QName?
fn is_ncname(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// `xsi:nil` is set to a true value on this element.
pub fn is_nil(e: &Element) -> bool {
    matches!(e.attr(Some(NS_XSI), "nil"), Some("true" | "1"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{config::Limits, xml};

    fn fault() -> Fault {
        Fault::new(422, "unknown_field", "unknown field 'x' <&>")
            .with_details(json!({"field": "x"}))
    }

    #[test]
    fn faults_render_in_both_versions_and_read_back() {
        for v in [SoapVersion::V11, SoapVersion::V12] {
            let xml = fault().to_envelope(v);
            let env = xml::parse(xml.as_bytes(), &Limits::default()).unwrap();
            assert!(env.is(v.envelope_ns(), "Envelope"));
            let body = &env.children[0];
            let f = &body.children[0];
            assert_eq!(f.local, "Fault");
            assert_eq!(Fault::from_element(f), fault());
        }
        let v12 = fault().to_envelope(SoapVersion::V12);
        assert!(v12.contains("<env:Value>env:Sender</env:Value>"));
        assert!(v12.contains("<env:Value>o:unknown_field</env:Value>"));
        let v11 = fault().to_envelope(SoapVersion::V11);
        assert!(v11.contains("<faultcode>soap:Client</faultcode>"));
        let server =
            Fault::new(500, "internal_error", "internal error").to_envelope(SoapVersion::V11);
        assert!(server.contains("soap:Server"));
    }

    #[test]
    fn classes_and_http_statuses() {
        assert_eq!(fault().class(), FaultClass::Sender);
        assert_eq!(
            Fault::new(500, "internal_error", "x").class(),
            FaultClass::Receiver
        );
        assert_eq!(
            Fault::new(400, CODE_MUST_UNDERSTAND, "x").class(),
            FaultClass::MustUnderstand
        );
        assert_eq!(fault().http_status(SoapVersion::V11), 500);
        assert_eq!(fault().http_status(SoapVersion::V12), 400);
        assert_eq!(
            Fault::new(500, "internal_error", "x").http_status(SoapVersion::V12),
            500
        );
        for st in [401, 413, 429] {
            assert_eq!(Fault::new(st, "x", "x").http_status(SoapVersion::V11), st);
        }
    }

    #[test]
    fn nil_attribute() {
        let e = xml::parse(
            format!(r#"<a xmlns:i="{NS_XSI}" i:nil="true"/>"#).as_bytes(),
            &Limits::default(),
        )
        .unwrap();
        assert!(is_nil(&e));
        let e = xml::parse(b"<a nil='true'/>", &Limits::default()).unwrap();
        assert!(!is_nil(&e), "only the xsi namespace counts");
    }
}
