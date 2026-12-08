//! Namespaces and the naming scheme of operations, types and elements.
//!
//! Collection names match `[a-z][a-z0-9_]*`, so everything derived from them
//! can be made collision free by construction:
//!
//! * operations are `<verb>_<collection>` where the verb is one of a fixed
//!   set without underscores (`list`, `get`, `create`, `update`, `delete`,
//!   `bulkUpdate`, `bulkDelete`); the verb is therefore everything before the
//!   first underscore;
//! * per collection types are `<collection><Suffix>` with a capitalised
//!   suffix (`articleRecord`, `articleInput`, ...); shared types start with a
//!   capital letter, so neither can clash with the other.

use crate::call::Access;

/// Target namespace of the generated WSDL and XSD, and of every element a
/// client sends or receives.
pub const TNS: &str = "urn:ochna:soap:v1";
pub const NS_XS: &str = "http://www.w3.org/2001/XMLSchema";
pub const NS_XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
pub const NS_WSDL: &str = "http://schemas.xmlsoap.org/wsdl/";
pub const NS_WSDL_SOAP11: &str = "http://schemas.xmlsoap.org/wsdl/soap/";
pub const NS_WSDL_SOAP12: &str = "http://schemas.xmlsoap.org/wsdl/soap12/";
pub const NS_SOAP_HTTP: &str = "http://schemas.xmlsoap.org/soap/http";
pub const NS_ENV11: &str = "http://schemas.xmlsoap.org/soap/envelope/";
pub const NS_ENV12: &str = "http://www.w3.org/2003/05/soap-envelope";
pub const NS_WSSE: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd";

/// The two SOAP versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoapVersion {
    V11,
    V12,
}

impl SoapVersion {
    pub fn envelope_ns(self) -> &'static str {
        match self {
            SoapVersion::V11 => NS_ENV11,
            SoapVersion::V12 => NS_ENV12,
        }
    }

    /// `Content-Type` of a message of this version.
    pub fn content_type(self) -> &'static str {
        match self {
            SoapVersion::V11 => "text/xml; charset=utf-8",
            SoapVersion::V12 => "application/soap+xml; charset=utf-8",
        }
    }

    pub fn from_envelope_ns(ns: &str) -> Option<Self> {
        match ns {
            NS_ENV11 => Some(SoapVersion::V11),
            NS_ENV12 => Some(SoapVersion::V12),
            _ => None,
        }
    }
}

/// An operation on a collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verb {
    List,
    Get,
    Create,
    Update,
    Delete,
    BulkUpdate,
    BulkDelete,
    /// Content workflow (ADR-013), only for collections that have one.
    Publish,
    Unpublish,
    Schedule,
    /// Content versions (ADR-017): what is pending on an item, and dropping it.
    Draft,
    Discard,
}

impl Verb {
    /// Every verb a request may name.
    pub const ALL: [Verb; 12] = [
        Verb::List,
        Verb::Get,
        Verb::Create,
        Verb::Update,
        Verb::Delete,
        Verb::BulkUpdate,
        Verb::BulkDelete,
        Verb::Publish,
        Verb::Unpublish,
        Verb::Schedule,
        Verb::Draft,
        Verb::Discard,
    ];

    /// The verbs every collection has.
    pub const CORE: [Verb; 7] = [
        Verb::List,
        Verb::Get,
        Verb::Create,
        Verb::Update,
        Verb::Delete,
        Verb::BulkUpdate,
        Verb::BulkDelete,
    ];

    /// The verbs of a collection with a content workflow.
    pub const WORKFLOW: [Verb; 5] = [
        Verb::Publish,
        Verb::Unpublish,
        Verb::Schedule,
        Verb::Draft,
        Verb::Discard,
    ];

    pub fn is_workflow(self) -> bool {
        Verb::WORKFLOW.contains(&self)
    }

    pub fn name(self) -> &'static str {
        match self {
            Verb::List => "list",
            Verb::Get => "get",
            Verb::Create => "create",
            Verb::Update => "update",
            Verb::Delete => "delete",
            Verb::BulkUpdate => "bulkUpdate",
            Verb::BulkDelete => "bulkDelete",
            Verb::Publish => "publish",
            Verb::Unpublish => "unpublish",
            Verb::Schedule => "schedule",
            Verb::Draft => "draft",
            Verb::Discard => "discard",
        }
    }

    /// The kind of permission the operation needs.
    pub fn access(self) -> Access {
        match self {
            Verb::List | Verb::Get => Access::Read,
            Verb::Create => Access::Create,
            Verb::Update | Verb::BulkUpdate => Access::Update,
            Verb::Delete | Verb::BulkDelete => Access::Delete,
            Verb::Publish | Verb::Unpublish | Verb::Schedule => Access::Publish,
            Verb::Draft | Verb::Discard => Access::Draft,
        }
    }
}

/// `list_article`.
pub fn operation_name(verb: Verb, collection: &str) -> String {
    format!("{}_{collection}", verb.name())
}

/// `list_articleResponse`.
pub fn response_name(verb: Verb, collection: &str) -> String {
    format!("{}_{collection}Response", verb.name())
}

/// Split `list_article` into the verb and the collection name. Does not
/// check that the collection exists.
pub fn parse_operation(local: &str) -> Option<(Verb, &str)> {
    let (v, collection) = local.split_once('_')?;
    let verb = Verb::ALL.into_iter().find(|x| x.name() == v)?;
    if collection.is_empty() {
        return None;
    }
    Some((verb, collection))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_names_round_trip_and_never_clash() {
        // a collection called "many_a" and one called "a" cannot be confused
        let a = operation_name(Verb::BulkUpdate, "a");
        let b = operation_name(Verb::Update, "many_a");
        assert_ne!(a, b);
        for v in Verb::ALL {
            for c in ["a", "many_a", "list_x", "bulkupdate"] {
                let n = operation_name(v, c);
                assert_eq!(parse_operation(&n), Some((v, c)), "{n}");
            }
        }
        assert_eq!(parse_operation("nothing"), None);
        assert_eq!(parse_operation("list_"), None);
        assert_eq!(parse_operation("search_article"), None);
        assert_eq!(
            parse_operation("list_articleResponse").unwrap().1,
            "articleResponse"
        );
    }
}
