//! The load generator's view of the server: the same five operations over
//! REST, GraphQL and SOAP, each answered as a [`Res`] that says exactly what
//! the caller may conclude about the write.

use std::{net::SocketAddr, time::Duration};

use serde_json::{Value, json};

use crate::{
    http::{self, NetError, Request, Response},
    model::Doc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proto {
    Rest,
    Graphql,
    Soap11,
    Soap12,
}

impl Proto {
    pub const ALL: [Proto; 4] = [Proto::Rest, Proto::Graphql, Proto::Soap11, Proto::Soap12];

    pub fn name(self) -> &'static str {
        match self {
            Proto::Rest => "rest",
            Proto::Graphql => "graphql",
            Proto::Soap11 => "soap11",
            Proto::Soap12 => "soap12",
        }
    }
}

/// What the harness may conclude from one request.
#[derive(Debug, Clone)]
pub enum Res<T> {
    Ok(T),
    /// The server refused it with a status the contract defines as "not
    /// applied" (4xx, or 503 `schema_busy`): the write did not happen.
    Rejected {
        status: u16,
        code: String,
    },
    /// No connection was made: the write cannot have happened.
    NotSent(String),
    /// The write may or may not have happened (connection lost, timeout, 5xx).
    Unknown(String),
}

impl<T> Res<T> {
    /// Counts against the availability budget (a request the server could
    /// not serve), as opposed to a business answer such as 404 or 409.
    pub fn is_availability_error(&self) -> bool {
        match self {
            Res::Ok(_) => false,
            Res::Rejected { status, .. } => *status >= 500,
            Res::NotSent(_) | Res::Unknown(_) => true,
        }
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Res<U> {
        match self {
            Res::Ok(v) => Res::Ok(f(v)),
            Res::Rejected { status, code } => Res::Rejected { status, code },
            Res::NotSent(m) => Res::NotSent(m),
            Res::Unknown(m) => Res::Unknown(m),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Res::Ok(_) => "ok".into(),
            Res::Rejected { status, code } => format!("rejected {status} {code}"),
            Res::NotSent(m) => format!("not sent ({m})"),
            Res::Unknown(m) => format!("unknown ({m})"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Api {
    pub addrs: Vec<SocketAddr>,
    pub token: String,
    pub timeout: Duration,
}

const SOAP_NS: &str = "urn:ochna:soap:v1";

impl Api {
    pub fn new(addrs: Vec<SocketAddr>, token: String, timeout: Duration) -> Self {
        Api {
            addrs,
            token,
            timeout,
        }
    }

    fn auth(&self) -> String {
        format!("Bearer {}", self.token)
    }

    /// A raw request (setup, schema operations, probes).
    pub async fn raw(
        &self,
        node: usize,
        method: &str,
        path: &str,
        body: Option<&Value>,
        authed: bool,
        timeout: Duration,
    ) -> Result<Response, NetError> {
        let auth = self.auth();
        let mut headers: Vec<(&str, &str)> = Vec::new();
        if authed {
            headers.push(("Authorization", &auth));
        }
        let bytes = body
            .map(|b| serde_json::to_vec(b).unwrap_or_default())
            .unwrap_or_default();
        if body.is_some() {
            headers.push(("Content-Type", "application/json"));
        }
        http::send(
            self.addrs[node],
            &Request {
                method,
                path,
                headers: &headers,
                body: &bytes,
            },
            timeout,
        )
        .await
    }

    /// A JSON request classified like a write: see [`Res`].
    pub async fn json(
        &self,
        node: usize,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Res<Value> {
        match self.raw(node, method, path, body, true, self.timeout).await {
            Err(NetError::NotSent(m)) => Res::NotSent(m),
            Err(NetError::Unknown(m)) => Res::Unknown(m),
            Ok(r) => classify_rest(&r),
        }
    }

    // ------------------------------------------------------------------
    // the five item operations
    // ------------------------------------------------------------------

    pub async fn create(&self, node: usize, proto: Proto, coll: &str, doc: &Doc) -> Res<String> {
        match proto {
            Proto::Rest => self
                .json(
                    node,
                    "POST",
                    &format!("/items/{coll}"),
                    Some(&doc.to_json()),
                )
                .await
                .map(|v| v["data"]["id"].as_str().unwrap_or_default().to_string())
                .and_then_nonempty("create answered without an id"),
            Proto::Graphql => {
                let q = format!(
                    "mutation {{ create_{coll}(data: {}) {{ id }} }}",
                    doc.graphql_input()
                );
                self.graphql(node, &q)
                    .await
                    .map(|d| {
                        d[format!("create_{coll}")]["id"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string()
                    })
                    .and_then_nonempty("create answered without an id")
            }
            Proto::Soap11 | Proto::Soap12 => {
                let inner = format!(
                    "<o:create_{coll}><o:item>{}</o:item></o:create_{coll}>",
                    doc.soap_fields()
                );
                self.soap(node, proto, &inner)
                    .await
                    .map(|x| xml::first_text(&x, "id").unwrap_or_default())
                    .and_then_nonempty("create answered without an id")
            }
        }
    }

    pub async fn update(
        &self,
        node: usize,
        proto: Proto,
        coll: &str,
        id: &str,
        doc: &Doc,
    ) -> Res<()> {
        match proto {
            Proto::Rest => self
                .json(
                    node,
                    "PATCH",
                    &format!("/items/{coll}/{id}"),
                    Some(&doc.to_patch_json()),
                )
                .await
                .map(|_| ()),
            Proto::Graphql => {
                let q = format!(
                    "mutation {{ update_{coll}(id: \"{id}\", data: {}) {{ id }} }}",
                    doc.graphql_patch()
                );
                self.graphql(node, &q).await.map(|_| ())
            }
            Proto::Soap11 | Proto::Soap12 => {
                let inner = format!(
                    "<o:update_{coll}><o:id>{id}</o:id><o:data>{}</o:data></o:update_{coll}>",
                    doc.soap_patch_fields()
                );
                self.soap(node, proto, &inner).await.map(|_| ())
            }
        }
    }

    pub async fn delete(&self, node: usize, proto: Proto, coll: &str, id: &str) -> Res<()> {
        match proto {
            Proto::Rest => self
                .json(node, "DELETE", &format!("/items/{coll}/{id}"), None)
                .await
                .map(|_| ()),
            Proto::Graphql => {
                let q = format!("mutation {{ delete_{coll}(id: \"{id}\") {{ id }} }}");
                self.graphql(node, &q).await.map(|_| ())
            }
            Proto::Soap11 | Proto::Soap12 => {
                let inner = format!("<o:delete_{coll}><o:id>{id}</o:id></o:delete_{coll}>");
                self.soap(node, proto, &inner).await.map(|_| ())
            }
        }
    }

    /// `Ok(None)`: the server says the item does not exist.
    pub async fn get(&self, node: usize, proto: Proto, coll: &str, id: &str) -> Res<Option<Row>> {
        let r = match proto {
            Proto::Rest => self
                .json(node, "GET", &format!("/items/{coll}/{id}"), None)
                .await
                .map(|v| Some(Row::from_json(&v["data"]))),
            Proto::Graphql => {
                let q = format!("{{ {coll}(id: \"{id}\") {{ id tok n body chk }} }}");
                self.graphql(node, &q).await.map(|d| {
                    let item = &d[coll];
                    if item.is_null() {
                        None
                    } else {
                        Some(Row::from_json(item))
                    }
                })
            }
            Proto::Soap11 | Proto::Soap12 => {
                let inner = format!("<o:get_{coll}><o:id>{id}</o:id></o:get_{coll}>");
                self.soap(node, proto, &inner)
                    .await
                    .map(|x| xml::items(&x).into_iter().next())
            }
        };
        match r {
            Res::Rejected { status: 404, code } if code == "not_found" => Res::Ok(None),
            other => other,
        }
    }

    pub async fn list(
        &self,
        node: usize,
        proto: Proto,
        coll: &str,
        limit: u32,
        offset: u32,
    ) -> Res<Vec<Row>> {
        match proto {
            Proto::Rest => self
                .json(
                    node,
                    "GET",
                    &format!("/items/{coll}?limit={limit}&offset={offset}&sort=id"),
                    None,
                )
                .await
                .map(|v| {
                    v["data"]
                        .as_array()
                        .map(|a| a.iter().map(Row::from_json).collect())
                        .unwrap_or_default()
                }),
            Proto::Graphql => {
                let q = format!(
                    "{{ {coll}_list(limit: {limit}, offset: {offset}) {{ items {{ id tok n body chk }} }} }}"
                );
                self.graphql(node, &q).await.map(|d| {
                    d[format!("{coll}_list")]["items"]
                        .as_array()
                        .map(|a| a.iter().map(Row::from_json).collect())
                        .unwrap_or_default()
                })
            }
            Proto::Soap11 | Proto::Soap12 => {
                let inner = format!(
                    "<o:list_{coll}><o:limit>{limit}</o:limit><o:offset>{offset}</o:offset></o:list_{coll}>"
                );
                self.soap(node, proto, &inner).await.map(|x| xml::items(&x))
            }
        }
    }

    // ------------------------------------------------------------------
    // transports
    // ------------------------------------------------------------------

    async fn graphql(&self, node: usize, query: &str) -> Res<Value> {
        let body = json!({ "query": query });
        let r = match self
            .raw(node, "POST", "/graphql", Some(&body), true, self.timeout)
            .await
        {
            Err(NetError::NotSent(m)) => return Res::NotSent(m),
            Err(NetError::Unknown(m)) => return Res::Unknown(m),
            Ok(r) => r,
        };
        let v = r.json();
        if let Some(errs) = v["errors"].as_array().filter(|e| !e.is_empty()) {
            let ext = &errs[0]["extensions"];
            let status = ext["status"]
                .as_u64()
                .map(|s| s as u16)
                .unwrap_or(if r.status >= 400 { r.status } else { 500 });
            let code = ext["code"].as_str().unwrap_or("graphql_error").to_string();
            return classify(status, &code, &r);
        }
        if r.status >= 400 {
            return classify(r.status, "graphql_http_error", &r);
        }
        Res::Ok(v["data"].clone())
    }

    async fn soap(&self, node: usize, proto: Proto, inner: &str) -> Res<String> {
        let (envelope_ns, content_type) = if proto == Proto::Soap12 {
            (
                "http://www.w3.org/2003/05/soap-envelope",
                "application/soap+xml; charset=utf-8",
            )
        } else {
            (
                "http://schemas.xmlsoap.org/soap/envelope/",
                "text/xml; charset=utf-8",
            )
        };
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <e:Envelope xmlns:e=\"{envelope_ns}\" xmlns:o=\"{SOAP_NS}\" \
             xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"><e:Body>{inner}</e:Body></e:Envelope>"
        );
        let auth = self.auth();
        let headers = [
            ("Authorization", auth.as_str()),
            ("Content-Type", content_type),
        ];
        let r = match http::send(
            self.addrs[node],
            &Request {
                method: "POST",
                path: "/soap",
                headers: &headers,
                body: xml.as_bytes(),
            },
            self.timeout,
        )
        .await
        {
            Err(NetError::NotSent(m)) => return Res::NotSent(m),
            Err(NetError::Unknown(m)) => return Res::Unknown(m),
            Ok(r) => r,
        };
        let text = r.text();
        if text.contains("Fault>") {
            let status = xml::first_text(&text, "status")
                .and_then(|s| s.parse().ok())
                .unwrap_or(r.status);
            let code = xml::first_text(&text, "code").unwrap_or_else(|| "soap_fault".into());
            return classify(status, &code, &r);
        }
        if r.status >= 400 {
            return classify(r.status, "soap_http_error", &r);
        }
        Res::Ok(text)
    }
}

trait NonEmpty {
    fn and_then_nonempty(self, what: &str) -> Res<String>;
}

impl NonEmpty for Res<String> {
    /// A 2xx without the id the contract promises is an anomaly: the write
    /// is acknowledged but unusable, so treat the outcome as unknown.
    fn and_then_nonempty(self, what: &str) -> Res<String> {
        match self {
            Res::Ok(s) if s.is_empty() => Res::Unknown(what.to_string()),
            other => other,
        }
    }
}

fn classify_rest(r: &Response) -> Res<Value> {
    let v = r.json();
    if (200..300).contains(&r.status) {
        return Res::Ok(v);
    }
    let code = v["error"]["code"].as_str().unwrap_or("").to_string();
    classify(r.status, &code, r)
}

fn classify<T>(status: u16, code: &str, r: &Response) -> Res<T> {
    if (400..500).contains(&status) || (status == 503 && code == "schema_busy") {
        Res::Rejected {
            status,
            code: code.to_string(),
        }
    } else {
        let snippet: String = r.text().chars().take(160).collect();
        Res::Unknown(format!("HTTP {status} {code} {snippet}"))
    }
}

/// An item as the server returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub doc: Doc,
}

pub type RowOpt = Option<Row>;

impl Row {
    pub fn from_json(v: &Value) -> Row {
        Row {
            id: v["id"].as_str().unwrap_or_default().to_string(),
            doc: Doc {
                tok: v["tok"].as_str().unwrap_or_default().to_string(),
                n: v["n"].as_i64().unwrap_or(-1),
                body: v["body"].as_str().unwrap_or_default().to_string(),
                chk: v["chk"].as_str().unwrap_or_default().to_string(),
            },
        }
    }
}

/// Just enough XML for the harness's own documents.
pub mod xml {
    use super::Row;
    use crate::model::Doc;

    pub fn unescape(s: &str) -> String {
        s.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    }

    /// Byte offset just after the opening tag `<tag>` / `<prefix:tag>`.
    fn open_tag_end(xml: &str, tag: &str, from: usize) -> Option<usize> {
        let needle = format!("{tag}>");
        let mut pos = from;
        while let Some(rel) = xml[pos..].find(&needle) {
            let p = pos + rel;
            let before = &xml[..p];
            let ok = if before.ends_with('<') {
                true
            } else if before.ends_with(':') {
                // `<prefix:tag>`: walk back over the prefix to a `<`.
                let head = before.trim_end_matches(':');
                let start = head
                    .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                    .map(|i| i + 1)
                    .unwrap_or(0);
                start > 0 && head[..start].ends_with('<')
            } else {
                false
            };
            if ok {
                return Some(p + needle.len());
            }
            pos = p + needle.len();
        }
        None
    }

    /// Text of the first element named `tag` (any prefix).
    pub fn first_text(xml: &str, tag: &str) -> Option<String> {
        let start = open_tag_end(xml, tag, 0)?;
        let end = xml[start..].find('<')? + start;
        Some(unescape(&xml[start..end]))
    }

    /// The `<item>` elements of a response, as rows.
    pub fn items(xml: &str) -> Vec<Row> {
        let mut out = Vec::new();
        let mut from = 0;
        while let Some(start) = open_tag_end(xml, "item", from) {
            let end = xml[start..]
                .find("item>")
                .map(|i| start + i)
                .unwrap_or(xml.len());
            let block = &xml[start..end];
            out.push(Row {
                id: first_text(block, "id").unwrap_or_default(),
                doc: Doc {
                    tok: first_text(block, "tok").unwrap_or_default(),
                    n: first_text(block, "n")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(-1),
                    body: first_text(block, "body").unwrap_or_default(),
                    chk: first_text(block, "chk").unwrap_or_default(),
                },
            });
            from = end;
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reads_items_with_and_without_prefixes() {
            let x = "<s:Body><list_aResponse xmlns=\"u\"><item><id>1</id><tok>t1</tok><n>3</n><body>bé</body><chk>c</chk></item>\
                     <o:item><o:id>2</o:id><o:tok>t2</o:tok><o:n>4</o:n><o:body>a&amp;b</o:body><o:chk>d</o:chk></o:item></list_aResponse></s:Body>";
            let rows = items(x);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].doc.body, "bé");
            assert_eq!(rows[1].id, "2");
            assert_eq!(rows[1].doc.body, "a&b");
            assert_eq!(rows[1].doc.n, 4);
            assert_eq!(
                first_text("<x><o:status>409</o:status></x>", "status").as_deref(),
                Some("409")
            );
        }

        #[test]
        fn a_closing_tag_is_not_an_opening_tag() {
            assert_eq!(
                first_text("<a>1</id><id>2</id>", "id").as_deref(),
                Some("2")
            );
            let _: Option<Doc> = None;
        }
    }
}
