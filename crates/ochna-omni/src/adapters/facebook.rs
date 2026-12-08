//! Facebook Page adapter (Graph API).
//!
//! Contract implemented (Meta, "Pages API: Posts",
//! <https://developers.facebook.com/docs/pages-api/posts>, and "Graph API:
//! Error handling", <https://developers.facebook.com/docs/graph-api/guides/error-handling>;
//! examples in the docs use Graph API `v25.0`, which is the default here and
//! configurable with `OCHNA_OMNI_FACEBOOK_API_VERSION`):
//!
//! * `POST /{version}/{page-id}/feed` with `message` and optionally `link`
//!   publishes a text or link post; the answer is `{"id": "<page-id>_<post-id>"}`.
//! * `POST /{version}/{page-id}/photos` with `url` (a public image URL) and
//!   `caption` publishes a photo post; the answer is `{"id": "<photo-id>",
//!   "post_id": "<page-id>_<post-id>"}`.
//! * The token is a **Page access token** of a person who has a role on the
//!   Page, with the permissions `pages_manage_posts` and
//!   `pages_read_engagement` (the latter is also needed to read the Page's posts back,
//!   which this adapter does to resolve an unknown outcome).
//!   It is sent as the `access_token` form field (or query parameter for GET).
//! * `DELETE /{version}/{post-id}` answers `{"success": true}`.
//! * Errors: `{"error": {"message", "type", "code", "error_subcode",
//!   "fbtrace_id"}}`. Codes handled: 1, 2 (temporary or unknown failure, the
//!   post may exist), 4, 17, 32, 341, 613 and 80000-80099 (rate limits), 190 and 102
//!   (token invalid or expired), 10 and 200-299 (missing permission), 368
//!   (temporarily blocked), 506 (duplicate post), 100 (invalid parameter).
//! * There is NO idempotency key. Facebook rejects an identical post made
//!   shortly after another one with error 506 ("Duplicate status message")
//!   but that is a content filter, not a guarantee, so after an unknown
//!   outcome the engine first reads the Page's recent posts
//!   ([`Channel::find_existing`]) and only retries when the post is not there.
//!
//! The Meta pages need a login; this implementation follows the contract as
//! documented and as summarised in `docs/omni-runbook.md`. It has not been run
//! against Meta (no credentials): the mock server in `testing/` encodes the
//! same contract.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::{
    channel::*,
    http::{Http, Raw, redact},
};

pub const MAX_TEXT: usize = 63_206;

pub fn capabilities() -> Capabilities {
    Capabilities {
        max_text: MAX_TEXT,
        max_caption: MAX_TEXT,
        // Several photos need unpublished photo uploads + attached_media.
        max_media: 1,
        idempotency_window: None,
        can_lookup: true,
        can_delete: true,
        length: |s| s.chars().count(),
        default_rate_per_minute: 20,
        default_burst: 3,
    }
}

pub struct Facebook {
    http: Http,
    base: String,
    version: String,
    page_id: String,
    token: String,
}

/// Error codes that mean "slow down".
fn is_rate_limit_code(code: i64) -> bool {
    matches!(code, 4 | 17 | 32 | 341 | 613) || (80000..80100).contains(&code)
}

impl Facebook {
    pub fn new(http: Http, base: &str, version: &str, page_id: String, token: String) -> Self {
        Facebook {
            http,
            base: base.trim_end_matches('/').to_string(),
            version: version.trim_matches('/').to_string(),
            page_id,
            token,
        }
    }

    fn url(&self, path: &str) -> String {
        format!(
            "{}/{}/{}",
            self.base,
            self.version,
            path.trim_start_matches('/')
        )
    }

    fn text(request: &PublishRequest) -> String {
        match (&request.link, request.text.is_empty()) {
            (Some(l), true) => l.clone(),
            (Some(l), false) => format!("{}\n\n{}", request.text, l),
            (None, _) => request.text.clone(),
        }
    }

    fn parse(&self, raw: Raw) -> Result<Value, ChannelError> {
        let json = raw.json();
        if raw.is_success() && json.as_ref().is_some_and(|v| v.get("error").is_none()) {
            return Ok(json.unwrap_or(Value::Null));
        }
        let err = json.as_ref().map(|v| &v["error"]).filter(|e| e.is_object());
        let code = err.and_then(|e| e["code"].as_i64());
        let subcode = err.and_then(|e| e["error_subcode"].as_i64());
        let message = err
            .and_then(|e| e["message"].as_str())
            .map(str::to_string)
            .unwrap_or_else(|| raw.snippet());
        let token_error = matches!(code, Some(190)) || matches!(code, Some(102));
        // Meta: "the request may have succeeded" for these.
        let unknown = raw.status >= 500 || matches!(code, Some(1 | 2));
        let retry_after = if code.is_some_and(is_rate_limit_code) {
            raw.retry_after().or_else(|| usage_wait(&raw))
        } else {
            None
        };
        Err(ChannelError {
            status: Some(raw.status),
            code: code.map(|c| match subcode {
                Some(s) => format!("{c}/{s}"),
                None => c.to_string(),
            }),
            message: redact(&message, &[&self.token]),
            retry_after,
            transport: None,
            credentials_invalid: token_error,
            outcome_unknown: unknown,
        })
    }
}

/// Meta reports the wait in minutes inside the usage headers.
fn usage_wait(raw: &Raw) -> Option<Duration> {
    let h = raw
        .headers
        .get("x-business-use-case-usage")?
        .to_str()
        .ok()?;
    let v: Value = serde_json::from_str(h).ok()?;
    let mins = v
        .as_object()?
        .values()
        .filter_map(|list| list.as_array())
        .flatten()
        .filter_map(|e| e["estimated_time_to_regain_access"].as_u64())
        .max()?;
    (mins > 0).then(|| Duration::from_secs(mins * 60))
}

fn post_url(id: &str) -> String {
    format!("https://www.facebook.com/{id}")
}

#[async_trait]
impl Channel for Facebook {
    fn kind(&self) -> Kind {
        Kind::Facebook
    }

    fn capabilities(&self) -> Capabilities {
        capabilities()
    }

    async fn validate_credentials(&self) -> Result<AccountInfo, ChannelError> {
        let raw = self
            .http
            .send(
                self.http
                    .get(&self.url(&self.page_id))
                    .query(&[("fields", "id,name"), ("access_token", self.token.as_str())]),
                &[&self.token],
            )
            .await?;
        let v = self.parse(raw)?;
        if v["id"].as_str() != Some(self.page_id.as_str()) {
            return Err(ChannelError::new(
                "the token belongs to another Page than the configured page_id (use a Page access token)",
            ));
        }
        Ok(AccountInfo {
            display_name: v["name"].as_str().unwrap_or("Page").to_string(),
            config: Default::default(),
        })
    }

    async fn publish(&self, request: &PublishRequest) -> Result<Published, ChannelError> {
        let text = Self::text(request);
        let (path, form): (String, Vec<(&str, String)>) = match request.media.first() {
            Some(photo) => (
                format!("{}/photos", self.page_id),
                vec![
                    ("url", photo.url.clone()),
                    ("caption", text),
                    ("published", "true".into()),
                ],
            ),
            None => {
                let mut f = vec![("message", request.text.clone())];
                if let Some(l) = &request.link {
                    f.push(("link", l.clone()));
                }
                if request.text.is_empty() {
                    f.remove(0);
                }
                (format!("{}/feed", self.page_id), f)
            }
        };
        let mut form = form;
        form.push(("access_token", self.token.clone()));
        let raw = self
            .http
            .send(self.http.post(&self.url(&path)).form(&form), &[&self.token])
            .await?;
        let v = self.parse(raw)?;
        let id = v["post_id"]
            .as_str()
            .or_else(|| v["id"].as_str())
            .ok_or_else(|| ChannelError {
                outcome_unknown: true,
                ..ChannelError::new("Facebook answered without a post id")
            })?;
        Ok(Published {
            external_id: id.to_string(),
            url: Some(post_url(id)),
        })
    }

    async fn delete(&self, external_id: &str) -> Result<(), ChannelError> {
        let raw = self
            .http
            .send(
                self.http
                    .delete(&self.url(external_id))
                    .query(&[("access_token", self.token.as_str())]),
                &[&self.token],
            )
            .await?;
        let v = self.parse(raw)?;
        if v["success"] == json!(true) {
            Ok(())
        } else {
            Err(ChannelError::new("Facebook did not confirm the deletion"))
        }
    }

    async fn find_existing(
        &self,
        request: &PublishRequest,
        since: DateTime<Utc>,
    ) -> Result<Option<Published>, ChannelError> {
        let raw = self
            .http
            .send(
                self.http
                    .get(&self.url(&format!("{}/posts", self.page_id)))
                    .query(&[
                        ("fields", "id,message,created_time"),
                        ("limit", "25"),
                        ("access_token", self.token.as_str()),
                    ]),
                &[&self.token],
            )
            .await?;
        let v = self.parse(raw)?;
        let wanted = Self::text(request);
        // Allow for clock differences between this node and Facebook.
        let earliest = since - chrono::Duration::minutes(2);
        Ok(v["data"].as_array().and_then(|posts| {
            posts.iter().find_map(|p| {
                let same = p["message"]
                    .as_str()
                    .is_some_and(|m| m.trim() == wanted.trim());
                let recent = p["created_time"]
                    .as_str()
                    .and_then(|t| DateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S%z").ok())
                    .is_some_and(|t| t.with_timezone(&Utc) >= earliest);
                let id = p["id"].as_str()?;
                (same && recent).then(|| Published {
                    external_id: id.to_string(),
                    url: Some(post_url(id)),
                })
            })
        }))
    }

    fn classify_error(&self, e: &ChannelError) -> ErrorClass {
        if e.transport.is_some() {
            return ErrorClass::Retryable;
        }
        let code: Option<i64> = e
            .code
            .as_deref()
            .and_then(|c| c.split('/').next())
            .and_then(|c| c.parse().ok());
        if let Some(c) = code {
            if is_rate_limit_code(c) {
                return ErrorClass::RateLimited {
                    retry_after: e.retry_after,
                };
            }
            // 1 and 2: temporary; 368: temporarily blocked, wait.
            if matches!(c, 1 | 2 | 368) {
                return ErrorClass::Retryable;
            }
            // 190/102 token, 10/200-299 permission, 100 parameter, 506 duplicate.
            return ErrorClass::Permanent;
        }
        match e.status {
            Some(429) => ErrorClass::RateLimited {
                retry_after: e.retry_after,
            },
            Some(s) if s >= 500 => ErrorClass::Retryable,
            Some(_) => ErrorClass::Permanent,
            None => ErrorClass::Retryable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fb() -> Facebook {
        Facebook::new(
            Http::new(Duration::from_secs(1)).unwrap(),
            "https://graph.example",
            "v25.0",
            "123".into(),
            "TOKEN-xyz".into(),
        )
    }

    fn err(code: i64) -> ChannelError {
        ChannelError {
            status: Some(400),
            code: Some(code.to_string()),
            ..ChannelError::new("x")
        }
    }

    #[test]
    fn classification_follows_metas_tables() {
        let f = fb();
        for c in [4, 17, 32, 341, 613, 80001] {
            assert!(
                matches!(f.classify_error(&err(c)), ErrorClass::RateLimited { .. }),
                "{c}"
            );
        }
        for c in [1, 2, 368] {
            assert_eq!(f.classify_error(&err(c)), ErrorClass::Retryable, "{c}");
        }
        for c in [190, 102, 10, 200, 299, 100, 506] {
            assert_eq!(f.classify_error(&err(c)), ErrorClass::Permanent, "{c}");
        }
        let subcoded = ChannelError {
            code: Some("190/463".into()),
            ..err(190)
        };
        assert_eq!(f.classify_error(&subcoded), ErrorClass::Permanent);
        assert_eq!(
            f.classify_error(&ChannelError {
                status: Some(503),
                code: None,
                ..ChannelError::new("x")
            }),
            ErrorClass::Retryable
        );
    }

    #[test]
    fn urls_are_versioned() {
        assert_eq!(fb().url("123/feed"), "https://graph.example/v25.0/123/feed");
        assert_eq!(post_url("1_2"), "https://www.facebook.com/1_2");
    }
}
