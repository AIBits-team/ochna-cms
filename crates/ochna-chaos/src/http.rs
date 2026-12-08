//! A minimal HTTP/1.1 client with exact failure semantics: the harness must
//! know whether a request could have reached the server.
//!
//! One connection per request (`Connection: close`), no pooling, no retries:
//! a pooled connection hides "the node died under this request" behind a
//! silent retry, which is precisely the outcome the ledger has to record.

use std::{net::SocketAddr, time::Duration};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Why no response arrived.
#[derive(Debug, Clone)]
pub enum NetError {
    /// The connection was never established: the request cannot have been
    /// executed.
    NotSent(String),
    /// The request may have been (partly or completely) executed: the
    /// connection broke or timed out after it was sent.
    Unknown(String),
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::NotSent(m) => write!(f, "not sent: {m}"),
            NetError::Unknown(m) => write!(f, "outcome unknown: {m}"),
        }
    }
}

pub struct Request<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub body: &'a [u8],
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

pub async fn send(
    addr: SocketAddr,
    req: &Request<'_>,
    total_timeout: Duration,
) -> Result<Response, NetError> {
    let stream = match timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
        Err(_) => return Err(NetError::NotSent("connect timeout".into())),
        Ok(Err(e)) => return Err(NetError::NotSent(format!("connect: {e}"))),
        Ok(Ok(s)) => s,
    };
    let _ = stream.set_nodelay(true);
    match timeout(total_timeout, exchange(stream, addr, req)).await {
        Err(_) => Err(NetError::Unknown(format!(
            "no answer within {} ms",
            total_timeout.as_millis()
        ))),
        Ok(r) => r,
    }
}

async fn exchange(
    mut stream: TcpStream,
    addr: SocketAddr,
    req: &Request<'_>,
) -> Result<Response, NetError> {
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAccept: */*\r\nContent-Length: {}\r\n",
        req.method,
        req.path,
        req.body.len()
    );
    for (k, v) in req.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let mut wire = head.into_bytes();
    wire.extend_from_slice(req.body);
    stream
        .write_all(&wire)
        .await
        .map_err(|e| NetError::Unknown(format!("write: {e}")))?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .await
        .map_err(|e| NetError::Unknown(format!("read: {e}")))?;
    parse(&raw)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn parse(raw: &[u8]) -> Result<Response, NetError> {
    let unknown = |m: &str| NetError::Unknown(m.to_string());
    let Some(split) = find(raw, b"\r\n\r\n") else {
        return Err(unknown("connection closed before a complete response"));
    };
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| unknown("malformed status line"))?;
    let mut chunked = false;
    let mut length: Option<usize> = None;
    for l in lines {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        } else if k == "content-length" {
            length = v.parse().ok();
        }
    }
    let rest = &raw[split + 4..];
    let body = if chunked {
        dechunk(rest).ok_or_else(|| unknown("truncated chunked body"))?
    } else if let Some(n) = length {
        if rest.len() < n {
            return Err(unknown("truncated body"));
        }
        rest[..n].to_vec()
    } else {
        rest.to_vec()
    };
    Ok(Response { status, body })
}

fn dechunk(mut rest: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = find(rest, b"\r\n")?;
        let size_text = String::from_utf8_lossy(&rest[..eol]).into_owned();
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        rest = &rest[eol + 2..];
        if size == 0 {
            return Some(out);
        }
        if rest.len() < size + 2 {
            return None;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_length_and_chunked_and_rejects_truncation() {
        let ok = parse(b"HTTP/1.1 201 Created\r\ncontent-length: 5\r\n\r\nhello").unwrap();
        assert_eq!((ok.status, ok.body.as_slice()), (201, &b"hello"[..]));
        let ch = parse(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n")
            .unwrap();
        assert_eq!(ch.body, b"abcde");
        assert!(parse(b"HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\nshort").is_err());
        assert!(parse(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n3\r\nab").is_err());
        assert!(parse(b"").is_err());
    }
}
