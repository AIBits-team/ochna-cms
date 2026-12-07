//! A small, hardened XML reader and the output helpers.
//!
//! Requests are parsed into an owned tree ([`Element`]) with all limits
//! checked while reading. What is refused on purpose (this is the XXE and
//! entity-expansion defence, there is nothing to configure):
//!
//! * any `<!DOCTYPE ...>` (so no internal or external entities, no DTD),
//! * entity references other than the five predefined ones and character
//!   references,
//! * processing instructions (other than the leading XML declaration),
//! * encodings other than UTF-8, XML 1.1,
//! * bodies, nesting depth, element counts and attribute counts over the
//!   configured [`Limits`].
//!
//! Nothing is ever fetched or resolved: the parser has no way to read a file
//! or a URL.

use std::fmt;

use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};

use crate::config::Limits;

/// Why a document was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XmlError {
    /// Not well-formed XML (or not UTF-8).
    Malformed(String),
    /// A construct that is refused by policy (DTD, entity, processing instruction, ...).
    Forbidden(&'static str),
    /// A configured limit was exceeded.
    TooLarge(&'static str),
}

impl fmt::Display for XmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            XmlError::Malformed(m) => write!(f, "malformed XML: {m}"),
            XmlError::Forbidden(m) => write!(f, "{m}"),
            XmlError::TooLarge(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for XmlError {}

/// An attribute with its resolved namespace. Namespace declarations
/// (`xmlns`, `xmlns:p`) are consumed by the parser and not listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub ns: Option<String>,
    pub local: String,
    pub value: String,
}

/// An element with its resolved namespace, attributes, child elements and the
/// concatenated text directly inside it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Element {
    pub ns: Option<String>,
    pub local: String,
    pub attrs: Vec<Attr>,
    pub children: Vec<Element>,
    pub text: String,
}

impl Element {
    /// Is this element `{ns}local`?
    pub fn is(&self, ns: &str, local: &str) -> bool {
        self.ns.as_deref() == Some(ns) && self.local == local
    }

    /// The value of the attribute `{ns}local` (`ns = None`: no namespace).
    pub fn attr(&self, ns: Option<&str>, local: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.ns.as_deref() == ns && a.local == local)
            .map(|a| a.value.as_str())
    }

    /// The first child with this namespace and local name.
    pub fn child(&self, ns: &str, local: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.is(ns, local))
    }

    /// The text with leading and trailing whitespace removed.
    pub fn trimmed(&self) -> &str {
        self.text.trim()
    }

    /// Does the element carry text other than whitespace?
    pub fn has_text(&self) -> bool {
        !self.text.trim().is_empty()
    }
}

fn malformed(e: impl fmt::Display) -> XmlError {
    XmlError::Malformed(e.to_string())
}

/// Resolve the five predefined entities and character references. Anything
/// else is refused.
fn resolve_ref(name: &str) -> Result<char, XmlError> {
    match name {
        "amp" => return Ok('&'),
        "lt" => return Ok('<'),
        "gt" => return Ok('>'),
        "quot" => return Ok('"'),
        "apos" => return Ok('\''),
        _ => {}
    }
    if let Some(num) = name.strip_prefix('#') {
        let code = match num.strip_prefix('x') {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => num.parse::<u32>(),
        }
        .map_err(|_| malformed("invalid character reference"))?;
        return char::from_u32(code)
            .filter(|c| is_xml_char(*c))
            .ok_or_else(|| malformed("character reference to a character XML does not allow"));
    }
    Err(XmlError::Forbidden(
        "entity references are not allowed (only &amp; &lt; &gt; &quot; &apos; and character references)",
    ))
}

/// Unescape the value of an attribute (same rules as text).
fn unescape(raw: &str) -> Result<String, XmlError> {
    if !raw.contains('&') {
        return Ok(raw.to_string());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let end = after
            .find(';')
            .ok_or_else(|| malformed("unterminated reference"))?;
        out.push(resolve_ref(&after[..end])?);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// XML 1.0 `Char`.
pub fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

struct Scopes {
    /// `(prefix, uri)`; an empty `uri` unbinds the prefix.
    bindings: Vec<(String, String)>,
    marks: Vec<usize>,
}

impl Scopes {
    fn lookup(&self, prefix: &str) -> Option<&str> {
        if prefix == "xml" {
            return Some("http://www.w3.org/XML/1998/namespace");
        }
        self.bindings
            .iter()
            .rev()
            .find(|(p, _)| p == prefix)
            .map(|(_, u)| u.as_str())
            .filter(|u| !u.is_empty())
    }
}

fn split_qname(q: &str) -> (Option<&str>, &str) {
    match q.split_once(':') {
        Some((p, l)) => (Some(p), l),
        None => (None, q),
    }
}

/// Parse one XML document. `input` must be UTF-8.
pub fn parse(input: &[u8], limits: &Limits) -> Result<Element, XmlError> {
    if input.len() > limits.max_body_bytes {
        return Err(XmlError::TooLarge("the request body is too large"));
    }
    let input = input.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(input);
    let text = std::str::from_utf8(input).map_err(|_| malformed("the document is not UTF-8"))?;
    let mut reader = Reader::from_str(text);
    {
        let cfg = reader.config_mut();
        cfg.trim_text(false);
        cfg.check_end_names = true;
        cfg.allow_unmatched_ends = false;
    }

    let mut scopes = Scopes {
        bindings: Vec::new(),
        marks: Vec::new(),
    };
    let mut stack: Vec<Element> = Vec::new();
    let mut root: Option<Element> = None;
    let mut elements = 0usize;
    let mut first = true;

    loop {
        let ev = reader.read_event().map_err(malformed)?;
        let was_first = std::mem::replace(&mut first, false);
        match ev {
            Event::Decl(d) => {
                if !was_first {
                    return Err(malformed("misplaced XML declaration"));
                }
                match d.version() {
                    Ok(v) if v == "1.0" => {}
                    _ => return Err(XmlError::Forbidden("only XML 1.0 is supported")),
                }
                if let Some(enc) = d.encoding() {
                    let enc = enc.map_err(malformed)?;
                    if !enc.eq_ignore_ascii_case("utf-8") {
                        return Err(XmlError::Forbidden("only UTF-8 is supported"));
                    }
                }
            }
            Event::DocType(_) => {
                return Err(XmlError::Forbidden(
                    "DTDs and entity declarations are not allowed",
                ));
            }
            Event::PI(_) => {
                return Err(XmlError::Forbidden(
                    "processing instructions are not allowed",
                ));
            }
            Event::Comment(_) => {}
            Event::Start(e) => {
                open(
                    &e,
                    &mut scopes,
                    &mut stack,
                    limits,
                    &mut elements,
                    root.is_some(),
                )?;
            }
            Event::Empty(e) => {
                open(
                    &e,
                    &mut scopes,
                    &mut stack,
                    limits,
                    &mut elements,
                    root.is_some(),
                )?;
                close(&mut scopes, &mut stack, &mut root);
            }
            Event::End(_) => close(&mut scopes, &mut stack, &mut root),
            Event::Text(t) => append(&mut stack, &t.xml10_content())?,
            Event::CData(t) => append(&mut stack, &t.xml10_content())?,
            Event::GeneralRef(r) => {
                let c = resolve_ref(&r)?;
                let mut buf = [0u8; 4];
                append(&mut stack, c.encode_utf8(&mut buf))?;
            }
            Event::Eof => break,
        }
    }
    if !stack.is_empty() {
        return Err(malformed("unexpected end of document"));
    }
    root.ok_or_else(|| malformed("the document has no root element"))
}

fn append(stack: &mut [Element], s: &str) -> Result<(), XmlError> {
    match stack.last_mut() {
        Some(top) => {
            if let Some(c) = s.chars().find(|c| !is_xml_char(*c)) {
                return Err(malformed(format!(
                    "character U+{:04X} is not allowed in XML",
                    c as u32
                )));
            }
            top.text.push_str(s);
            Ok(())
        }
        None if s.trim().is_empty() => Ok(()),
        None => Err(malformed("text outside the root element")),
    }
}

fn open(
    e: &BytesStart<'_>,
    scopes: &mut Scopes,
    stack: &mut Vec<Element>,
    limits: &Limits,
    elements: &mut usize,
    root_done: bool,
) -> Result<(), XmlError> {
    if stack.is_empty() && root_done {
        return Err(malformed("more than one root element"));
    }
    if stack.len() + 1 > limits.max_depth {
        return Err(XmlError::TooLarge("the document is nested too deeply"));
    }
    *elements += 1;
    if *elements > limits.max_elements {
        return Err(XmlError::TooLarge("the document has too many elements"));
    }
    scopes.marks.push(scopes.bindings.len());

    let mut raw_attrs: Vec<(String, String)> = Vec::new();
    for (n, a) in e.attributes().enumerate() {
        if n >= limits.max_attributes {
            return Err(XmlError::TooLarge("an element has too many attributes"));
        }
        let a = a.map_err(malformed)?;
        let key = a.key.as_ref().to_string();
        let value = unescape(&a.value)?;
        if let Some(c) = value.chars().find(|c| !is_xml_char(*c)) {
            return Err(malformed(format!(
                "character U+{:04X} is not allowed in XML",
                c as u32
            )));
        }
        if key == "xmlns" {
            scopes.bindings.push((String::new(), value));
        } else if let Some(p) = key.strip_prefix("xmlns:") {
            if p.is_empty() || value.is_empty() {
                return Err(malformed("invalid namespace declaration"));
            }
            scopes.bindings.push((p.to_string(), value));
        } else {
            raw_attrs.push((key, value));
        }
    }

    let qname = e.name().as_ref().to_string();
    let (prefix, local) = split_qname(&qname);
    let ns = match prefix {
        Some(p) => Some(
            scopes
                .lookup(p)
                .ok_or_else(|| malformed(format!("undeclared namespace prefix '{p}'")))?
                .to_string(),
        ),
        None => scopes.lookup("").map(str::to_string),
    };
    let mut attrs = Vec::with_capacity(raw_attrs.len());
    for (key, value) in raw_attrs {
        let (p, l) = split_qname(&key);
        let ans = match p {
            Some(p) => Some(
                scopes
                    .lookup(p)
                    .ok_or_else(|| malformed(format!("undeclared namespace prefix '{p}'")))?
                    .to_string(),
            ),
            None => None,
        };
        attrs.push(Attr {
            ns: ans,
            local: l.to_string(),
            value,
        });
    }
    stack.push(Element {
        ns,
        local: local.to_string(),
        attrs,
        children: Vec::new(),
        text: String::new(),
    });
    Ok(())
}

fn close(scopes: &mut Scopes, stack: &mut Vec<Element>, root: &mut Option<Element>) {
    if let Some(mark) = scopes.marks.pop() {
        scopes.bindings.truncate(mark);
    }
    if let Some(done) = stack.pop() {
        match stack.last_mut() {
            Some(parent) => parent.children.push(done),
            None => *root = Some(done),
        }
    }
}

// ------------------------------------------------------------------ output

/// Escape character data. Characters XML 1.0 cannot carry (control characters
/// other than tab, line feed and carriage return) are replaced by U+FFFD.
pub fn escape_text(s: &str) -> String {
    escape(s, false)
}

/// Escape an attribute value (double-quoted).
pub fn escape_attr(s: &str) -> String {
    escape(s, true)
}

fn escape(s: &str, attr: bool) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            '\n' if attr => out.push_str("&#10;"),
            '\t' if attr => out.push_str("&#9;"),
            c if is_xml_char(c) => out.push(c),
            _ => out.push('\u{FFFD}'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Element, XmlError> {
        parse(s.as_bytes(), &Limits::default())
    }

    #[test]
    fn namespaces_attributes_text_and_entities() {
        let e = p(r#"<?xml version="1.0" encoding="UTF-8"?>
<a:root xmlns:a="urn:a" xmlns="urn:d" x="1&amp;2" a:y="z">
  <child>t&lt;&#x41;&#66;<![CDATA[<raw>]]></child><a:other/>
</a:root>"#)
        .unwrap();
        assert!(e.is("urn:a", "root"));
        assert_eq!(e.attr(None, "x"), Some("1&2"));
        assert_eq!(e.attr(Some("urn:a"), "y"), Some("z"));
        assert_eq!(e.children.len(), 2);
        assert!(e.children[0].is("urn:d", "child"));
        assert_eq!(e.children[0].text, "t<AB<raw>");
        assert!(e.children[1].is("urn:a", "other"));
    }

    #[test]
    fn default_namespace_can_be_unbound_and_scopes_end() {
        let e = p(r#"<r xmlns="urn:x"><a xmlns=""><b/></a><c/></r>"#).unwrap();
        assert!(e.is("urn:x", "r"));
        assert_eq!(e.children[0].ns, None);
        assert_eq!(e.children[0].children[0].ns, None);
        assert!(e.children[1].is("urn:x", "c"));
    }

    #[test]
    fn refuses_dtds_entities_and_pis() {
        let xxe = r#"<?xml version="1.0"?><!DOCTYPE r [<!ENTITY x SYSTEM "file:///etc/passwd">]><r>&x;</r>"#;
        assert!(matches!(p(xxe), Err(XmlError::Forbidden(_))));
        let bomb = r#"<!DOCTYPE r [<!ENTITY a "aaaa"><!ENTITY b "&a;&a;&a;&a;">]><r>&b;</r>"#;
        assert!(matches!(p(bomb), Err(XmlError::Forbidden(_))));
        // an entity reference with no DOCTYPE at all is refused as well
        assert!(matches!(p("<r>&x;</r>"), Err(XmlError::Forbidden(_))));
        assert!(matches!(p(r#"<r a="&x;"/>"#), Err(XmlError::Forbidden(_))));
        assert!(matches!(
            p(r#"<?xml version="1.0"?><?pi data?><r/>"#),
            Err(XmlError::Forbidden(_))
        ));
        assert!(matches!(
            p(r#"<r><?pi data?></r>"#),
            Err(XmlError::Forbidden(_))
        ));
    }

    #[test]
    fn refuses_other_encodings_and_versions() {
        assert!(p(r#"<?xml version="1.0" encoding="ISO-8859-1"?><r/>"#).is_err());
        assert!(p(r#"<?xml version="1.1"?><r/>"#).is_err());
        assert!(p(r#"<?xml version="1.0" encoding="utf-8"?><r/>"#).is_ok());
        assert!(parse(b"<r>\xFF</r>", &Limits::default()).is_err());
        // UTF-8 byte order mark is fine
        assert!(parse(b"\xEF\xBB\xBF<r/>", &Limits::default()).is_ok());
    }

    #[test]
    fn malformed_documents() {
        for bad in [
            "",
            "   ",
            "<a>",
            "<a></b>",
            "<a/><b/>",
            "text",
            "<a>&#0;</a>",
            "<a>&#1;</a>",
            "<p:a/>",
            "<a b=1/>",
            "<a b='1' b='2'/>",
            "<a>&unterminated</a>",
            "<a/>trailing",
        ] {
            assert!(
                matches!(p(bad), Err(XmlError::Malformed(_))),
                "{bad:?} -> {:?}",
                p(bad)
            );
        }
    }

    #[test]
    fn limits_are_enforced() {
        let l = Limits {
            max_body_bytes: 64,
            max_depth: 3,
            max_elements: 4,
            max_attributes: 2,
        };
        let go = |s: &str| parse(s.as_bytes(), &l);
        assert!(go("<a><b><c/></b></a>").is_ok());
        assert!(matches!(
            go("<a><b><c><d/></c></b></a>"),
            Err(XmlError::TooLarge(_))
        ));
        assert!(matches!(
            go("<a><b/><b/><b/><b/></a>"),
            Err(XmlError::TooLarge(_))
        ));
        assert!(matches!(
            go(r#"<a x="1" y="2" z="3"/>"#),
            Err(XmlError::TooLarge(_))
        ));
        assert!(matches!(
            go(r#"<a xmlns:p="urn:p" xmlns:q="urn:q" xmlns:r="urn:r"/>"#),
            Err(XmlError::TooLarge(_))
        ));
        let big = format!("<a>{}</a>", "x".repeat(100));
        assert!(matches!(go(&big), Err(XmlError::TooLarge(_))));
    }

    #[test]
    fn escaping() {
        assert_eq!(
            escape_text("a<b>&c\u{1}d\r"),
            "a&lt;b&gt;&amp;c\u{FFFD}d&#13;"
        );
        assert_eq!(escape_attr("\"x\"\n"), "&quot;x&quot;&#10;");
        // round trip through the parser
        let s = "5 < 6 && \"q\" \u{e9}\u{1F600}";
        let e = p(&format!(
            "<a v=\"{}\">{}</a>",
            escape_attr(s),
            escape_text(s)
        ))
        .unwrap();
        assert_eq!(e.text, s);
        assert_eq!(e.attr(None, "v"), Some(s));
    }
}
