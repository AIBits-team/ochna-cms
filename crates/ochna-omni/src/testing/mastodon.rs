//! Mock of a Mastodon instance: verify_credentials, instance, media upload
//! (asynchronous processing like v2 media), statuses with `Idempotency-Key`
//! (kept for one hour, concurrent duplicates get 409), delete.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{http::StatusCode, response::Response};
use serde_json::{Value, json};

use super::*;

#[derive(Debug, Clone)]
pub struct MastoStatus {
    pub id: String,
    pub text: String,
    pub visibility: String,
    pub media_ids: Vec<String>,
    pub idempotency_key: Option<String>,
    pub deleted: bool,
}

#[derive(Debug, Clone)]
pub struct MastoMedia {
    pub id: String,
    pub description: Option<String>,
    pub bytes: usize,
    pub polls_left: u32,
}

struct State {
    base: Mutex<String>,
    token: Mutex<String>,
    scopes: Vec<String>,
    max_characters: usize,
    statuses: Mutex<Vec<MastoStatus>>,
    media: Mutex<HashMap<String, MastoMedia>>,
    idempotency: Mutex<HashMap<String, (String, Instant)>>,
    seq: Mutex<u64>,
    async_media_polls: Mutex<u32>,
    core: Core,
}

#[derive(Clone)]
pub struct MockMastodon {
    state: Arc<State>,
    server: Arc<Server>,
}

fn m_err(status: u16, message: &str) -> Response {
    json_response(status, json!({ "error": message }))
}

impl State {
    fn handle(&self, rec: &Recorded) -> Response {
        // Public test image for media downloads (no auth).
        if rec.path == "/_test/image.png" {
            return (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "image/png")],
                PNG_1X1.to_vec(),
            )
                .into_response();
        }
        if rec.path == "/_test/not-an-image" {
            return (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/html")],
                "<html>",
            )
                .into_response();
        }
        let token = rec
            .header("authorization")
            .and_then(|a| a.strip_prefix("Bearer "))
            .map(str::to_string);
        if token.as_deref() != Some(self.token.lock().unwrap().as_str()) {
            return m_err(401, "The access token is invalid");
        }
        let token = token.unwrap_or_default();
        let scope = |s: &str| -> bool {
            self.scopes
                .iter()
                .any(|x| x == s || (s.starts_with("write:") && x == "write"))
        };
        let base = self.base.lock().unwrap().clone();
        let segs: Vec<&str> = rec.path.trim_matches('/').split('/').collect();
        match (rec.method.as_str(), segs.as_slice()) {
            ("GET", ["api", "v1", "accounts", "verify_credentials"]) => {
                if !(scope("read:accounts") || scope("profile") || scope("read")) {
                    return m_err(403, "This action is outside the authorized scopes");
                }
                json_response(
                    200,
                    json!({ "id": "1", "username": "mockuser", "acct": "mockuser" }),
                )
            }
            ("GET", ["api", "v2", "instance"]) => json_response(
                200,
                json!({ "domain": "mock.example", "version": "4.3.0",
                        "configuration": { "statuses": { "max_characters": self.max_characters, "max_media_attachments": 4 } } }),
            ),
            ("POST", ["api", "v2", "media"]) => {
                if !scope("write:media") {
                    return m_err(403, "This action is outside the authorized scopes");
                }
                let ct = rec.header("content-type").unwrap_or_default();
                if !ct.starts_with("multipart/form-data")
                    || !windows_contains(&rec.body, b"name=\"file\"")
                {
                    return m_err(422, "Validation failed: File can't be blank");
                }
                let description = multipart_field(&rec.body, "description");
                let mut seq = self.seq.lock().unwrap();
                *seq += 1;
                let id = format!("{}", 7000 + *seq);
                let polls = *self.async_media_polls.lock().unwrap();
                self.media.lock().unwrap().insert(
                    id.clone(),
                    MastoMedia {
                        id: id.clone(),
                        description,
                        bytes: rec.body.len(),
                        polls_left: polls,
                    },
                );
                let status = if polls > 0 { 202 } else { 200 };
                json_response(
                    status,
                    json!({ "id": id, "type": "image", "url": if polls > 0 { Value::Null } else { json!(format!("{base}/media/{id}")) } }),
                )
            }
            ("GET", ["api", "v1", "media", id]) => {
                let mut media = self.media.lock().unwrap();
                match media.get_mut(*id) {
                    None => m_err(404, "Record not found"),
                    Some(m) if m.polls_left > 0 => {
                        m.polls_left -= 1;
                        json_response(
                            206,
                            json!({ "id": m.id, "type": "image", "url": Value::Null }),
                        )
                    }
                    Some(m) => json_response(
                        200,
                        json!({ "id": m.id, "type": "image", "url": format!("{base}/media/{}", m.id) }),
                    ),
                }
            }
            ("POST", ["api", "v1", "statuses"]) => {
                if !scope("write:statuses") {
                    return m_err(403, "This action is outside the authorized scopes");
                }
                let body = rec.json();
                let text = body["status"].as_str().unwrap_or_default().to_string();
                let media_ids: Vec<String> = body["media_ids"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if text.trim().is_empty() && media_ids.is_empty() {
                    return m_err(422, "Validation failed: Text can't be blank");
                }
                if crate::adapters::mastodon::text_length(&text) > self.max_characters {
                    return m_err(
                        422,
                        &format!(
                            "Validation failed: Text character limit of {} exceeded",
                            self.max_characters
                        ),
                    );
                }
                let visibility = body["visibility"].as_str().unwrap_or("public").to_string();
                if !["public", "unlisted", "private", "direct"].contains(&visibility.as_str()) {
                    return m_err(
                        422,
                        "Validation failed: Visibility is not included in the list",
                    );
                }
                {
                    let media = self.media.lock().unwrap();
                    for id in &media_ids {
                        match media.get(id) {
                            None => {
                                return m_err(
                                    422,
                                    "Validation failed: Media attachments not found",
                                );
                            }
                            Some(m) if m.polls_left > 0 => {
                                return m_err(
                                    422,
                                    "Cannot attach files that have not finished processing. Try again in a moment!",
                                );
                            }
                            _ => {}
                        }
                    }
                }
                let key = rec.header("idempotency-key").map(str::to_string);
                if let Some(k) = &key {
                    let mut idem = self.idempotency.lock().unwrap();
                    idem.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(3600));
                    if let Some((id, _)) = idem.get(&format!("{token}:{k}")) {
                        let statuses = self.statuses.lock().unwrap();
                        if let Some(s) = statuses.iter().find(|s| s.id == *id) {
                            return json_response(200, status_json(s, &base));
                        }
                    }
                }
                let mut seq = self.seq.lock().unwrap();
                *seq += 1;
                let id = format!("1090000{}", *seq);
                let status = MastoStatus {
                    id: id.clone(),
                    text,
                    visibility,
                    media_ids,
                    idempotency_key: key.clone(),
                    deleted: false,
                };
                let out = status_json(&status, &base);
                self.statuses.lock().unwrap().push(status);
                if let Some(k) = key {
                    self.idempotency
                        .lock()
                        .unwrap()
                        .insert(format!("{token}:{k}"), (id, Instant::now()));
                }
                json_response(200, out)
            }
            ("DELETE", ["api", "v1", "statuses", id]) => {
                if !scope("write:statuses") {
                    return m_err(403, "This action is outside the authorized scopes");
                }
                let mut statuses = self.statuses.lock().unwrap();
                match statuses.iter_mut().find(|s| s.id == *id && !s.deleted) {
                    Some(s) => {
                        s.deleted = true;
                        json_response(200, status_json(s, &base))
                    }
                    None => m_err(404, "Record not found"),
                }
            }
            _ => m_err(404, "Record not found"),
        }
    }

    fn fault(&self, f: &Fault) -> Response {
        match f {
            Fault::RateLimit(s) => {
                let mut r = m_err(429, "Too many requests");
                let h = r.headers_mut();
                h.insert("retry-after", s.to_string().parse().unwrap());
                h.insert("x-ratelimit-limit", "300".parse().unwrap());
                h.insert("x-ratelimit-remaining", "0".parse().unwrap());
                h.insert(
                    "x-ratelimit-reset",
                    (chrono::Utc::now() + chrono::Duration::seconds(*s as i64))
                        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                        .parse()
                        .unwrap(),
                );
                r
            }
            Fault::ServerError(code) => m_err(*code, "Internal server error"),
            Fault::Reject => m_err(422, "Validation failed: Text can't be blank"),
            Fault::AuthExpired => m_err(401, "The access token is invalid"),
            _ => m_err(500, "unreachable"),
        }
    }
}

fn status_json(s: &MastoStatus, base: &str) -> Value {
    json!({
        "id": s.id,
        "created_at": chrono::Utc::now().to_rfc3339(),
        "url": format!("{base}/@mockuser/{}", s.id),
        "uri": format!("{base}/users/mockuser/statuses/{}", s.id),
        "content": format!("<p>{}</p>", s.text),
        "text": s.text,
        "visibility": s.visibility,
        "media_attachments": s.media_ids.iter().map(|m| json!({"id": m})).collect::<Vec<_>>(),
    })
}

fn windows_contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// The text value of a simple multipart field (enough for the mock).
fn multipart_field(body: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let marker = format!("name=\"{name}\"");
    let at = text.find(&marker)?;
    let rest = &text[at + marker.len()..];
    let start = rest.find("\r\n\r\n")? + 4;
    let end = rest[start..].find("\r\n--")?;
    Some(rest[start..start + end].to_string())
}

impl MockMastodon {
    pub async fn start(token: &str) -> MockMastodon {
        let state = Arc::new(State {
            base: Mutex::default(),
            token: Mutex::new(token.into()),
            scopes: vec![
                "write:statuses".into(),
                "write:media".into(),
                "read:accounts".into(),
            ],
            max_characters: 500,
            statuses: Mutex::default(),
            media: Mutex::default(),
            idempotency: Mutex::default(),
            seq: Mutex::new(0),
            async_media_polls: Mutex::new(1),
            core: Core::default(),
        });
        let st = state.clone();
        let server = Server::start(move |req| {
            let st = st.clone();
            async move {
                let rec = record(req).await;
                let write = is_post(&rec) && rec.path == "/api/v1/statuses";
                respond(&st.core, rec, write, |r| st.handle(r), |f| st.fault(f)).await
            }
        })
        .await;
        *state.base.lock().unwrap() = server.url();
        MockMastodon {
            state,
            server: Arc::new(server),
        }
    }

    pub fn base_url(&self) -> String {
        self.server.url()
    }
    pub fn token(&self) -> String {
        self.state.token.lock().unwrap().clone()
    }
    pub fn set_token(&self, t: &str) {
        *self.state.token.lock().unwrap() = t.into();
    }
    pub fn image_url(&self) -> String {
        format!("{}/_test/image.png", self.server.url())
    }
    /// How many times `GET /api/v1/media/:id` answers 206 before 200.
    pub fn set_media_processing_polls(&self, n: u32) {
        *self.state.async_media_polls.lock().unwrap() = n;
    }
    /// Statuses that exist (not deleted).
    pub fn statuses(&self) -> Vec<MastoStatus> {
        self.state
            .statuses
            .lock()
            .unwrap()
            .iter()
            .filter(|s| !s.deleted)
            .cloned()
            .collect()
    }
    pub fn media(&self) -> Vec<MastoMedia> {
        self.state.media.lock().unwrap().values().cloned().collect()
    }
    /// Forget every idempotency key, as if more than an hour had passed.
    pub fn expire_idempotency_keys(&self) {
        self.state.idempotency.lock().unwrap().clear();
    }
    pub fn requests(&self) -> Vec<Recorded> {
        self.state.core.requests()
    }
    /// `POST /api/v1/statuses` requests, accepted or not.
    pub fn status_requests(&self) -> Vec<Recorded> {
        self.requests()
            .into_iter()
            .filter(|r| is_post(r) && r.path == "/api/v1/statuses")
            .collect()
    }
    pub fn inject(&self, f: Fault) {
        self.state.core.inject(f);
    }
    pub fn set_outage(&self, f: Option<Fault>) {
        self.state.core.set_outage(f);
    }
    pub fn clear_faults(&self) {
        self.state.core.clear_faults();
    }
    pub fn stop(&self) {
        self.server.stop();
    }
}
