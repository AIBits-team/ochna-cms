//! Faithful mock servers of the three platforms, for tests and local demos.
//!
//! Each mock implements the part of the platform's documented API that the
//! adapters use, checks authentication and the shape of requests like the
//! real service (wrong token, missing parameters, over-long text and unknown
//! ids are refused with the platform's own error format), records every
//! request, and can inject the failures a publisher has to survive:
//!
//! * [`Fault::RateLimit`] a 429 with the platform's retry hint,
//! * [`Fault::ServerError`] a 5xx,
//! * [`Fault::Reject`] a permanent client error (bad content),
//! * [`Fault::AuthExpired`] the platform's "token invalid" answer,
//! * [`Fault::Hang`] no answer (client timeout),
//! * [`Fault::DropWithoutProcessing`] the connection dies before the request is handled,
//! * [`Fault::AcceptThenDrop`] the request IS handled (the post is created) and
//!   then the connection dies without an answer: the unavoidable window of
//!   at-least-once delivery.
//!
//! Faults are queued with `inject` and consumed by write requests (publishing),
//! or applied to every request with `set_outage` until cleared.
//! Idempotency behaves like the platform: Mastodon honours `Idempotency-Key`
//! for an hour; Telegram and Facebook have none, so a repeated call creates a
//! second post (Facebook's duplicate-text filter can be switched on).

use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    net::SocketAddr,
    pin::Pin,
    sync::Mutex,
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    body::{Body, Bytes},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::Value;

pub mod facebook;
pub mod mastodon;
pub mod telegram;

pub use facebook::MockFacebook;
pub use mastodon::MockMastodon;
pub use telegram::MockTelegram;

/// A failure to inject.
#[derive(Debug, Clone)]
pub enum Fault {
    /// 429 with this retry hint in seconds.
    RateLimit(u64),
    /// 5xx with this status.
    ServerError(u16),
    /// A permanent client error about the content.
    Reject,
    /// The platform's "invalid token" answer.
    AuthExpired,
    /// Never answer.
    Hang,
    /// Close the connection before handling the request.
    DropWithoutProcessing,
    /// Handle the request (create the post), then close the connection.
    AcceptThenDrop,
}

/// What a mock received.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub query: String,
    /// Lower-case header names.
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl Recorded {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    /// `application/x-www-form-urlencoded` body or query string as a map.
    pub fn form(&self) -> HashMap<String, String> {
        url::form_urlencoded::parse(&self.body)
            .into_owned()
            .collect()
    }

    pub fn query_map(&self) -> HashMap<String, String> {
        url::form_urlencoded::parse(self.query.as_bytes())
            .into_owned()
            .collect()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

#[derive(Default)]
pub(crate) struct Core {
    requests: Mutex<Vec<Recorded>>,
    faults: Mutex<VecDeque<Fault>>,
    outage: Mutex<Option<Fault>>,
}

impl Core {
    pub(crate) fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
    pub(crate) fn inject(&self, f: Fault) {
        self.faults.lock().unwrap().push_back(f);
    }
    pub(crate) fn set_outage(&self, f: Option<Fault>) {
        *self.outage.lock().unwrap() = f;
    }
    pub(crate) fn clear_faults(&self) {
        self.faults.lock().unwrap().clear();
        self.set_outage(None);
    }

    fn next_fault(&self, write: bool) -> Option<Fault> {
        if let Some(f) = self.outage.lock().unwrap().clone() {
            return Some(f);
        }
        if write {
            return self.faults.lock().unwrap().pop_front();
        }
        None
    }
}

/// A body that fails after the headers: the client sees a dropped connection.
struct Aborted;

impl http_body::Body for Aborted {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        Poll::Ready(Some(Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "mock: connection dropped",
        ))))
    }
}

fn dropped() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_LENGTH, "1000")
        .body(Body::new(Aborted))
        .unwrap()
}

/// Record the request, apply faults, otherwise run the platform handler.
pub(crate) async fn respond(
    core: &Core,
    rec: Recorded,
    write: bool,
    handle: impl FnOnce(&Recorded) -> Response,
    fault_response: impl FnOnce(&Fault) -> Response,
) -> Response {
    core.requests.lock().unwrap().push(rec.clone());
    match core.next_fault(write) {
        None => handle(&rec),
        Some(Fault::Hang) => {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            StatusCode::GATEWAY_TIMEOUT.into_response()
        }
        Some(Fault::DropWithoutProcessing) => dropped(),
        Some(Fault::AcceptThenDrop) => {
            let _ = handle(&rec);
            dropped()
        }
        Some(f) => fault_response(&f),
    }
}

pub(crate) async fn record(req: axum::extract::Request) -> Recorded {
    let (parts, body) = req.into_parts();
    let body = axum::body::to_bytes(body, 32 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let mut headers = HashMap::new();
    for (k, v) in &parts.headers {
        if let Ok(v) = v.to_str() {
            headers.insert(k.as_str().to_ascii_lowercase(), v.to_string());
        }
    }
    Recorded {
        method: parts.method.as_str().to_string(),
        path: parts.uri.path().to_string(),
        query: parts.uri.query().unwrap_or_default().to_string(),
        headers,
        body: body.to_vec(),
    }
}

pub(crate) fn json_response(status: u16, body: Value) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        body.to_string(),
    )
        .into_response()
}

/// A running mock; dropping it stops the server (connections are refused).
pub struct Server {
    pub addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    pub(crate) async fn start<H, Fut>(handler: H) -> Server
    where
        H: Fn(axum::extract::Request) -> Fut + Clone + Send + Sync + 'static,
        Fut: std::future::Future<Output = Response> + Send + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a mock server");
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let h = handler.clone();
            async move { Ok::<_, Infallible>(h(req).await) }
        });
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Server { addr, task }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Stop now: later connections are refused.
    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) fn is_post(rec: &Recorded) -> bool {
    rec.method == Method::POST.as_str()
}

/// Tiny 1x1 PNG served as the test image.
pub const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];
