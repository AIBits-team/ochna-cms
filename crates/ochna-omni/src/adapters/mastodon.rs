//! Mastodon adapter.
//!
//! Contract implemented (Mastodon documentation, <https://docs.joinmastodon.org/methods/statuses/>,
//! <https://docs.joinmastodon.org/methods/media/>, <https://docs.joinmastodon.org/api/rate-limits/>,
//! <https://docs.joinmastodon.org/methods/instance/>, <https://docs.joinmastodon.org/methods/accounts/>;
//! the API has no version in the URL, `GET /api/v2/instance` reports the server version):
//!
//! * `POST /api/v1/statuses` (scope `write:statuses`) with `status`, `visibility`
//!   (`public` | `unlisted` | `private` | `direct`) and `media_ids[]`; answer: the
//!   Status (`id`, `url`, `uri`, ...). Errors: 401 (invalid token), 403
//!   (outside the authorised scopes, or a limited account), 422 (validation,
//!   for example text too long), 429.
//! * `Idempotency-Key` header: "an arbitrary string that prevents duplicate
//!   submissions"; keys are kept for up to 1 hour, which is the window this
//!   adapter reports. A repeated key returns the first status. (Mastodon
//!   answers 409 while a request with the same key is still being processed;
//!   that comes from the server implementation, not from the documentation
//!   page, and is treated as "retry".)
//! * `POST /api/v2/media` (scope `write:media`, multipart `file`, `description`):
//!   200 with the attachment, or 202 while the server still processes it;
//!   then `GET /api/v1/media/:id` answers 206 until it is done (200).
//! * `DELETE /api/v1/statuses/:id` (scope `write:statuses`).
//! * Rate limits: 300 calls / 5 minutes per account and per IP, 30 media
//!   uploads / 30 minutes; headers `X-RateLimit-Limit`, `-Remaining`, `-Reset`
//!   (ISO 8601); 429 answers carry `Retry-After`.
//! * Credentials are checked with `GET /api/v1/accounts/verify_credentials`
//!   (scope `profile` or `read:accounts`) and the character limit is read from
//!   `GET /api/v2/instance` (`configuration.statuses.max_characters`, default
//!   500); URLs count as 23 characters.
//!
//! Not run against a real instance (no account available here): the mock in
//! `testing/` encodes this contract.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::{
    channel::*,
    http::{Http, Raw, redact, truncate},
};

pub const DEFAULT_MAX_CHARACTERS: usize = 500;
/// Mastodon remembers idempotency keys for one hour; stay a little inside it.
pub const IDEMPOTENCY_WINDOW: Duration = Duration::from_secs(55 * 60);
const URL_LENGTH: usize = 23;
const MEDIA_POLLS: usize = 15;

/// Mastodon's text length: every URL counts as 23 characters.
pub fn text_length(s: &str) -> usize {
    let mut total = 0;
    let mut first = true;
    for token in s.split(' ') {
        if !first {
            total += 1;
        }
        first = false;
        // Newlines inside a token may separate a URL from the next word.
        let mut inner_first = true;
        for part in token.split('\n') {
            if !inner_first {
                total += 1;
            }
            inner_first = false;
            if part.starts_with("http://") || part.starts_with("https://") {
                total += URL_LENGTH;
            } else {
                total += part.chars().count();
            }
        }
    }
    total
}

pub fn capabilities(max_characters: usize) -> Capabilities {
    Capabilities {
        max_text: max_characters,
        max_caption: max_characters,
        max_media: 4,
        idempotency_window: Some(IDEMPOTENCY_WINDOW),
        can_lookup: false,
        can_delete: true,
        length: text_length,
        default_rate_per_minute: 30,
        default_burst: 5,
    }
}

pub struct Mastodon {
    http: Http,
    /// Instance base URL without a trailing slash.
    base: String,
    token: String,
    visibility: String,
    max_characters: usize,
    media_poll_interval: Duration,
    max_media_bytes: usize,
    /// Allow `http://` and local addresses for media URLs.
    allow_insecure: bool,
}

impl Mastodon {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        http: Http,
        base: &str,
        token: String,
        visibility: String,
        max_characters: usize,
        media_poll_interval: Duration,
        max_media_bytes: usize,
        allow_insecure: bool,
    ) -> Self {
        Mastodon {
            http,
            base: base.trim_end_matches('/').to_string(),
            token,
            visibility,
            max_characters,
            media_poll_interval,
            max_media_bytes,
            allow_insecure,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        rb.bearer_auth(&self.token)
    }

    fn text(request: &PublishRequest) -> String {
        match (&request.link, request.text.is_empty()) {
            (Some(l), true) => l.clone(),
            (Some(l), false) => format!("{}\n\n{}", request.text, l),
            (None, _) => request.text.clone(),
        }
    }

    fn error(&self, raw: &Raw) -> ChannelError {
        let json = raw.json();
        let message = json
            .as_ref()
            .and_then(|v| v["error"].as_str())
            .map(str::to_string)
            .unwrap_or_else(|| raw.snippet());
        let reset = raw
            .headers
            .get("x-ratelimit-reset")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
            .map(|t| {
                (t.with_timezone(&Utc) - Utc::now())
                    .to_std()
                    .unwrap_or_default()
            });
        ChannelError {
            status: Some(raw.status),
            code: Some(raw.status.to_string()),
            message: redact(&truncate(&message, 300), &[&self.token]),
            retry_after: raw.retry_after().or(reset),
            transport: None,
            credentials_invalid: matches!(raw.status, 401 | 403),
            // The idempotency key makes a retry safe, but the call may
            // have been executed.
            outcome_unknown: raw.status >= 500 || raw.status == 409,
        }
    }

    async fn json_call(&self, rb: reqwest::RequestBuilder) -> Result<(Raw, Value), ChannelError> {
        let raw = self.http.send(self.auth(rb), &[&self.token]).await?;
        if !(raw.is_success() || raw.status == 202 || raw.status == 206) {
            return Err(self.error(&raw));
        }
        let v = raw.json().ok_or_else(|| ChannelError {
            status: Some(raw.status),
            outcome_unknown: true,
            ..ChannelError::new("the instance answered with something that is not JSON")
        })?;
        Ok((raw, v))
    }

    /// Download an image and upload it to the instance, wait until processed.
    async fn upload(&self, media: &Media) -> Result<String, ChannelError> {
        crate::urlcheck::parse_public_url(&media.url, self.allow_insecure)
            .map_err(|e| ChannelError::new(format!("media url {e}")))?;
        let download = self
            .http
            .send(self.http.get(&media.url), &[&self.token])
            .await?;
        if !download.is_success() {
            return Err(ChannelError {
                status: Some(download.status),
                ..ChannelError::new(format!(
                    "the media could not be downloaded (HTTP {})",
                    download.status
                ))
            });
        }
        if download.body.len() > self.max_media_bytes {
            return Err(ChannelError {
                // Not a platform answer: a status that classifies as permanent.
                status: Some(413),
                ..ChannelError::new("the media file is too large")
            });
        }
        let content_type = download
            .headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if !content_type.starts_with("image/") {
            return Err(ChannelError {
                status: Some(415),
                ..ChannelError::new("the media URL does not serve an image")
            });
        }
        let part = reqwest::multipart::Part::bytes(download.body)
            .file_name("image")
            .mime_str(&content_type)
            .map_err(|_| ChannelError::new("bad media content type"))?;
        let mut form = reqwest::multipart::Form::new().part("file", part);
        if let Some(alt) = &media.alt {
            form = form.text("description", alt.clone());
        }
        let (raw, v) = self
            .json_call(self.http.post(&self.url("/api/v2/media")).multipart(form))
            .await?;
        let id = v["id"]
            .as_str()
            .ok_or_else(|| ChannelError::new("the instance answered without a media id"))?
            .to_string();
        if raw.status == 202 {
            for _ in 0..MEDIA_POLLS {
                tokio::time::sleep(self.media_poll_interval).await;
                let rb = self.http.get(&self.url(&format!("/api/v1/media/{id}")));
                let polled = self.http.send(self.auth(rb), &[&self.token]).await?;
                match polled.status {
                    200 => return Ok(id),
                    206 => continue,
                    _ => return Err(self.error(&polled)),
                }
            }
            return Err(ChannelError {
                status: Some(504),
                ..ChannelError::new("the instance did not finish processing the media in time")
            });
        }
        Ok(id)
    }
}

#[async_trait]
impl Channel for Mastodon {
    fn kind(&self) -> Kind {
        Kind::Mastodon
    }

    fn capabilities(&self) -> Capabilities {
        capabilities(self.max_characters)
    }

    async fn validate_credentials(&self) -> Result<AccountInfo, ChannelError> {
        let (_, account) = self
            .json_call(
                self.http
                    .get(&self.url("/api/v1/accounts/verify_credentials")),
            )
            .await?;
        let mut config = serde_json::Map::new();
        // Best effort: a failing instance document must not block the channel.
        if let Ok((_, inst)) = self
            .json_call(self.http.get(&self.url("/api/v2/instance")))
            .await
        {
            if let Some(n) = inst["configuration"]["statuses"]["max_characters"].as_u64() {
                config.insert("max_characters".into(), json!(n));
            }
        }
        Ok(AccountInfo {
            display_name: format!(
                "@{}",
                account["acct"]
                    .as_str()
                    .or(account["username"].as_str())
                    .unwrap_or("account")
            ),
            config,
        })
    }

    async fn publish(&self, request: &PublishRequest) -> Result<Published, ChannelError> {
        let mut media_ids = Vec::new();
        for m in &request.media {
            media_ids.push(self.upload(m).await?);
        }
        let mut body = json!({
            "status": Self::text(request),
            "visibility": self.visibility,
        });
        if !media_ids.is_empty() {
            body["media_ids"] = json!(media_ids);
        }
        let rb = self
            .http
            .post(&self.url("/api/v1/statuses"))
            .header("Idempotency-Key", &request.idempotency_key)
            .json(&body);
        let (_, v) = self.json_call(rb).await?;
        let id = v["id"].as_str().ok_or_else(|| ChannelError {
            outcome_unknown: true,
            ..ChannelError::new("the instance answered without a status id")
        })?;
        Ok(Published {
            external_id: id.to_string(),
            url: v["url"].as_str().or(v["uri"].as_str()).map(str::to_string),
        })
    }

    async fn delete(&self, external_id: &str) -> Result<(), ChannelError> {
        let id: String = external_id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        self.json_call(
            self.http
                .delete(&self.url(&format!("/api/v1/statuses/{id}"))),
        )
        .await
        .map(|_| ())
    }

    fn classify_error(&self, e: &ChannelError) -> ErrorClass {
        if e.transport.is_some() {
            return ErrorClass::Retryable;
        }
        match e.status {
            Some(429) => ErrorClass::RateLimited {
                retry_after: e.retry_after,
            },
            // 409: the same Idempotency-Key is still being processed.
            Some(409 | 408 | 425) => ErrorClass::Retryable,
            Some(s) if s >= 500 => ErrorClass::Retryable,
            // 401, 403, 404, 410, 413, 415, 422 and the other 4xx.
            Some(_) => ErrorClass::Permanent,
            None => ErrorClass::Retryable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_count_as_23_characters() {
        assert_eq!(text_length("hello"), 5);
        assert_eq!(
            text_length("hi https://example.com/a/very/long/path?x=1 ok"),
            3 + 23 + 3
        );
        assert_eq!(text_length("a\n\nhttps://example.com/x"), 1 + 2 + 23);
        assert_eq!(text_length("héllo"), 5);
        assert_eq!(text_length(""), 0);
    }

    fn m() -> Mastodon {
        Mastodon::new(
            Http::new(Duration::from_secs(1)).unwrap(),
            "https://m.example/",
            "TOK".into(),
            "public".into(),
            500,
            Duration::from_millis(1),
            1024,
            false,
        )
    }

    #[test]
    fn classification() {
        let m = m();
        let e = |s: u16| ChannelError {
            status: Some(s),
            ..ChannelError::new("x")
        };
        assert_eq!(m.classify_error(&e(422)), ErrorClass::Permanent);
        assert_eq!(m.classify_error(&e(401)), ErrorClass::Permanent);
        assert_eq!(m.classify_error(&e(500)), ErrorClass::Retryable);
        assert_eq!(m.classify_error(&e(409)), ErrorClass::Retryable);
        assert!(matches!(
            m.classify_error(&e(429)),
            ErrorClass::RateLimited { .. }
        ));
        assert_eq!(m.url("/x"), "https://m.example/x");
    }
}
