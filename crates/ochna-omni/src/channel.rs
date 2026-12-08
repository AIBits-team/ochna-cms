//! The adapter contract: what the scheduler needs from a platform.
//!
//! An adapter instance is built for one channel from its decrypted
//! credentials and non-secret config ([`crate::adapters::Adapters::build`]),
//! used for one call and dropped. Adapters never log credentials and never put
//! them into a [`ChannelError`] message.

use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The platforms this build can publish to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Telegram,
    Facebook,
    Mastodon,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Telegram, Kind::Facebook, Kind::Mastodon];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Telegram => "telegram",
            Kind::Facebook => "facebook",
            Kind::Mastodon => "mastodon",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "telegram" => Kind::Telegram,
            "facebook" => Kind::Facebook,
            "mastodon" => Kind::Mastodon,
            _ => return None,
        })
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One media file of a post. Only images for now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Media {
    /// Public `http(s)` URL of the image.
    pub url: String,
    /// Alternative text (Mastodon `description`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
}

/// What a platform is asked to publish.
#[derive(Debug, Clone, PartialEq)]
pub struct PublishRequest {
    /// Stable per delivery (changes only on a deliberate duplicate retry).
    pub idempotency_key: String,
    pub text: String,
    pub link: Option<String>,
    pub media: Vec<Media>,
}

/// What a platform answered for a published post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    pub external_id: String,
    pub url: Option<String>,
}

/// Static facts about a platform used to validate posts and plan retries.
#[derive(Debug, Clone, Copy)]
pub struct Capabilities {
    /// Longest text (characters) without media.
    pub max_text: usize,
    /// Longest text with an image (Telegram captions are shorter).
    pub max_caption: usize,
    pub max_media: usize,
    /// How long the platform remembers an idempotency key; `None` = it has none.
    pub idempotency_window: Option<Duration>,
    /// [`Channel::find_existing`] works.
    pub can_lookup: bool,
    pub can_delete: bool,
    /// How the platform counts the length of a text (characters; Mastodon
    /// counts every URL as 23).
    pub length: fn(&str) -> usize,
    /// Sensible default rate (messages per minute) and burst.
    pub default_rate_per_minute: u32,
    pub default_burst: u32,
}

/// Where a call failed, which decides whether the post may exist anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    /// Could not connect (nothing was sent).
    Connect,
    /// The request may have been (partly) sent; no answer came: timeout,
    /// connection reset, truncated answer.
    NoAnswer,
}

/// A failed call, described raw; [`Channel::classify_error`] decides what to do.
#[derive(Debug, Clone)]
pub struct ChannelError {
    pub status: Option<u16>,
    /// The platform's error code, as text.
    pub code: Option<String>,
    /// Safe message (credentials removed).
    pub message: String,
    /// `Retry-After` (or the platform's equivalent), if any.
    pub retry_after: Option<Duration>,
    pub transport: Option<Transport>,
    /// The platform rejected the credentials: expired, revoked, missing scope.
    pub credentials_invalid: bool,
    /// The platform may have created the post although this call failed
    /// (no answer, 5xx, ambiguous error codes).
    pub outcome_unknown: bool,
}

impl ChannelError {
    pub fn new(message: impl Into<String>) -> Self {
        ChannelError {
            status: None,
            code: None,
            message: message.into(),
            retry_after: None,
            transport: None,
            credentials_invalid: false,
            outcome_unknown: false,
        }
    }
}

impl std::fmt::Display for ChannelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.status, &self.code) {
            (Some(s), Some(c)) => write!(f, "HTTP {s} ({c}): {}", self.message),
            (Some(s), None) => write!(f, "HTTP {s}: {}", self.message),
            _ => f.write_str(&self.message),
        }
    }
}

/// What to do after a failed call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// Try again later with exponential backoff.
    Retryable,
    /// Retrying cannot help (bad content, missing permission, no such chat).
    Permanent,
    /// The platform asks us to slow down; retry after the hint.
    RateLimited { retry_after: Option<Duration> },
}

impl ErrorClass {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorClass::Retryable => "retryable",
            ErrorClass::Permanent => "permanent",
            ErrorClass::RateLimited { .. } => "rate_limited",
        }
    }
}

/// What a successful credential check learned.
#[derive(Debug, Clone, Default)]
pub struct AccountInfo {
    /// Shown to the person who connects the channel ("@bot", page name, ...).
    pub display_name: String,
    /// Non-secret settings to store with the channel (for example the
    /// instance's character limit).
    pub config: serde_json::Map<String, Value>,
}

#[async_trait]
pub trait Channel: Send + Sync {
    fn kind(&self) -> Kind;
    fn capabilities(&self) -> Capabilities;

    /// Check the credentials and the target (chat, page, instance) with a
    /// harmless read call.
    async fn validate_credentials(&self) -> Result<AccountInfo, ChannelError>;

    /// Publish. On platforms with an idempotency key the same key returns the
    /// same post; elsewhere the call is not repeatable.
    async fn publish(&self, request: &PublishRequest) -> Result<Published, ChannelError>;

    /// Delete a published post (`unpublish`).
    async fn delete(&self, _external_id: &str) -> Result<(), ChannelError> {
        Err(ChannelError::new(
            "this platform adapter cannot delete posts",
        ))
    }

    /// Look for a post that an attempt with unknown outcome may have created
    /// (published at or after `since`, matching the request). `Ok(None)` =
    /// not found. Only when `capabilities().can_lookup`.
    async fn find_existing(
        &self,
        _request: &PublishRequest,
        _since: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<Published>, ChannelError> {
        Ok(None)
    }

    /// Decide what to do after `error`.
    fn classify_error(&self, error: &ChannelError) -> ErrorClass;
}
