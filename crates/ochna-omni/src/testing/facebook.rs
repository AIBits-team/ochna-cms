//! Mock of the Facebook Graph API for one Page: `GET /{v}/{page}`,
//! `POST /{v}/{page}/feed`, `POST /{v}/{page}/photos`, `GET /{v}/{page}/posts`,
//! `DELETE /{v}/{post}`. No idempotency; an optional duplicate-text filter
//! like Facebook's error 506.

use std::sync::{Arc, Mutex};

use axum::response::Response;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::*;

#[derive(Debug, Clone)]
pub struct FbPost {
    pub id: String,
    pub message: Option<String>,
    pub link: Option<String>,
    pub photo_url: Option<String>,
    pub created: DateTime<Utc>,
    pub deleted: bool,
}

struct State {
    page_id: String,
    token: Mutex<String>,
    version: String,
    scopes: Mutex<Vec<String>>,
    dup_filter: Mutex<bool>,
    posts: Mutex<Vec<FbPost>>,
    seq: Mutex<u64>,
    core: Core,
}

#[derive(Clone)]
pub struct MockFacebook {
    state: Arc<State>,
    server: Arc<Server>,
}

fn fb_err(status: u16, code: i64, typ: &str, message: &str) -> Response {
    json_response(
        status,
        json!({ "error": { "message": message, "type": typ, "code": code, "fbtrace_id": "MOCKTRACE" } }),
    )
}

impl State {
    fn handle(&self, rec: &Recorded) -> Response {
        let segs: Vec<&str> = rec.path.trim_matches('/').split('/').collect();
        // The version segment is mandatory here, like in the documented URLs.
        if segs.len() < 2 || !segs[0].starts_with('v') || segs[0] != self.version {
            return fb_err(400, 2500, "GraphMethodException", "Unknown path components");
        }
        let form = rec.form();
        let query = rec.query_map();
        let token = form
            .get("access_token")
            .or_else(|| query.get("access_token"))
            .cloned()
            .or_else(|| {
                rec.header("authorization")
                    .and_then(|a| {
                        a.strip_prefix("OAuth ")
                            .or_else(|| a.strip_prefix("Bearer "))
                    })
                    .map(str::to_string)
            });
        match token {
            Some(t) if t == *self.token.lock().unwrap() => {}
            Some(_) => {
                return fb_err(
                    400,
                    190,
                    "OAuthException",
                    "Invalid OAuth access token - Cannot parse access token",
                );
            }
            None => {
                return fb_err(
                    400,
                    104,
                    "OAuthException",
                    "An access token is required to request this resource.",
                );
            }
        }
        let has = |s: &str| self.scopes.lock().unwrap().iter().any(|x| x == s);
        match (rec.method.as_str(), &segs[1..]) {
            ("GET", [page]) if *page == self.page_id => {
                json_response(200, json!({ "id": self.page_id, "name": "Mock Page" }))
            }
            ("GET", [page, "posts"]) if *page == self.page_id => {
                if !has("pages_read_engagement") {
                    return fb_err(
                        403,
                        10,
                        "OAuthException",
                        "(#10) This endpoint requires the 'pages_read_engagement' permission",
                    );
                }
                let mut posts: Vec<FbPost> = self
                    .posts
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|p| !p.deleted)
                    .cloned()
                    .collect();
                posts.reverse();
                let data: Vec<Value> = posts
                    .iter()
                    .take(25)
                    .map(|p| {
                        json!({
                            "id": p.id,
                            "message": p.message,
                            "created_time": p.created.format("%Y-%m-%dT%H:%M:%S%z").to_string(),
                        })
                    })
                    .collect();
                json_response(200, json!({ "data": data }))
            }
            ("POST", [page, kind @ ("feed" | "photos")]) if *page == self.page_id => {
                if !has("pages_manage_posts") {
                    return fb_err(
                        403,
                        200,
                        "OAuthException",
                        "(#200) If posting to a page, requires both pages_read_engagement and pages_manage_posts as an admin with sufficient administrative permission",
                    );
                }
                let (message, link, photo) = if *kind == "feed" {
                    (
                        form.get("message").cloned(),
                        form.get("link").cloned(),
                        None,
                    )
                } else {
                    let Some(url) = form.get("url").filter(|u| u.starts_with("http")) else {
                        return fb_err(
                            400,
                            100,
                            "OAuthException",
                            "(#100) Invalid parameter: url is required",
                        );
                    };
                    (form.get("caption").cloned(), None, Some(url.clone()))
                };
                if kind == &"feed" && message.is_none() && link.is_none() {
                    return fb_err(
                        400,
                        100,
                        "OAuthException",
                        "(#100) The parameter message is required",
                    );
                }
                if message.as_ref().is_some_and(|m| m.chars().count() > 63_206) {
                    return fb_err(400, 100, "OAuthException", "(#100) The message is too long");
                }
                let now = Utc::now();
                if *self.dup_filter.lock().unwrap() {
                    if let Some(m) = &message {
                        let dup = self.posts.lock().unwrap().iter().any(|p| {
                            !p.deleted
                                && p.message.as_deref() == Some(m)
                                && (now - p.created).num_minutes() < 5
                        });
                        if dup {
                            return json_response(
                                400,
                                json!({ "error": { "message": "Duplicate status message", "type": "FacebookApiException",
                                                    "code": 506, "fbtrace_id": "MOCKTRACE" } }),
                            );
                        }
                    }
                }
                let mut seq = self.seq.lock().unwrap();
                *seq += 1;
                let post_id = format!("{}_{}", self.page_id, 9000 + *seq);
                self.posts.lock().unwrap().push(FbPost {
                    id: post_id.clone(),
                    message,
                    link,
                    photo_url: photo,
                    created: now,
                    deleted: false,
                });
                if *kind == "feed" {
                    json_response(200, json!({ "id": post_id }))
                } else {
                    json_response(
                        200,
                        json!({ "id": format!("{}", 5000 + *seq), "post_id": post_id }),
                    )
                }
            }
            ("DELETE", [post]) => {
                let mut posts = self.posts.lock().unwrap();
                match posts.iter_mut().find(|p| p.id == *post && !p.deleted) {
                    Some(p) => {
                        p.deleted = true;
                        json_response(200, json!({ "success": true }))
                    }
                    None => fb_err(
                        400,
                        100,
                        "GraphMethodException",
                        "Unsupported delete request. Object does not exist",
                    ),
                }
            }
            _ => fb_err(400, 2500, "GraphMethodException", "Unknown path components"),
        }
    }

    fn fault(&self, f: &Fault) -> Response {
        match f {
            // Application request limit reached.
            Fault::RateLimit(s) => {
                let mut r = fb_err(
                    400,
                    4,
                    "OAuthException",
                    "(#4) Application request limit reached",
                );
                // Meta reports the wait in the usage header, in minutes.
                let minutes = s.div_ceil(60).max(1);
                r.headers_mut().insert(
                    "x-business-use-case-usage",
                    format!(
                        "{{\"{}\":[{{\"type\":\"pages\",\"call_count\":100,\"estimated_time_to_regain_access\":{minutes}}}]}}",
                        self.page_id
                    )
                    .parse()
                    .unwrap(),
                );
                r
            }
            Fault::ServerError(code) => fb_err(
                *code,
                2,
                "OAuthException",
                "(#2) Service temporarily unavailable",
            ),
            Fault::Reject => fb_err(400, 100, "OAuthException", "(#100) Invalid parameter"),
            Fault::AuthExpired => fb_err(
                401,
                190,
                "OAuthException",
                "Error validating access token: Session has expired",
            ),
            _ => fb_err(500, 1, "OAuthException", "unreachable"),
        }
    }
}

impl MockFacebook {
    pub async fn start(page_id: &str, token: &str, version: &str) -> MockFacebook {
        let state = Arc::new(State {
            page_id: page_id.into(),
            token: Mutex::new(token.into()),
            version: version.into(),
            scopes: Mutex::new(vec![
                "pages_manage_posts".into(),
                "pages_read_engagement".into(),
            ]),
            dup_filter: Mutex::new(true),
            posts: Mutex::default(),
            seq: Mutex::new(0),
            core: Core::default(),
        });
        let st = state.clone();
        let server = Server::start(move |req| {
            let st = st.clone();
            async move {
                let rec = record(req).await;
                let write =
                    is_post(&rec) && (rec.path.ends_with("/feed") || rec.path.ends_with("/photos"));
                respond(&st.core, rec, write, |r| st.handle(r), |f| st.fault(f)).await
            }
        })
        .await;
        MockFacebook {
            state,
            server: Arc::new(server),
        }
    }

    pub fn base_url(&self) -> String {
        self.server.url()
    }
    pub fn page_id(&self) -> &str {
        &self.state.page_id
    }
    pub fn token(&self) -> String {
        self.state.token.lock().unwrap().clone()
    }
    /// Make the current token invalid (as if it expired or was revoked).
    pub fn expire_token(&self) {
        *self.state.token.lock().unwrap() = "expired-token-xyz".into();
    }
    pub fn set_token(&self, t: &str) {
        *self.state.token.lock().unwrap() = t.into();
    }
    /// Facebook rejects an identical text posted again within minutes (error 506).
    pub fn set_duplicate_filter(&self, on: bool) {
        *self.state.dup_filter.lock().unwrap() = on;
    }
    pub fn set_scopes(&self, scopes: &[&str]) {
        *self.state.scopes.lock().unwrap() = scopes.iter().map(|s| s.to_string()).collect();
    }
    pub fn posts(&self) -> Vec<FbPost> {
        self.state
            .posts
            .lock()
            .unwrap()
            .iter()
            .filter(|p| !p.deleted)
            .cloned()
            .collect()
    }
    pub fn requests(&self) -> Vec<Recorded> {
        self.state.core.requests()
    }
    /// Publishing requests (`/feed` and `/photos` POSTs), accepted or not.
    pub fn publish_requests(&self) -> Vec<Recorded> {
        self.requests()
            .into_iter()
            .filter(|r| is_post(r) && (r.path.ends_with("/feed") || r.path.ends_with("/photos")))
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
