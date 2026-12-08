//! Telegram Bot API adapter.
//!
//! Contract implemented (Telegram Bot API reference, <https://core.telegram.org/bots/api>,
//! "Making requests", `sendMessage`, `sendPhoto`, `deleteMessage`, `getMe`,
//! `getChat`; checked against the Bot API 9.x/10.x pages of December 2026):
//!
//! * `POST https://api.telegram.org/bot<token>/<METHOD>` with a JSON body.
//!   The token is part of the URL path, so URLs must never be logged.
//! * Success: `{"ok": true, "result": ...}`; failure: `{"ok": false,
//!   "error_code": N, "description": "...", "parameters": {"retry_after": S,
//!   "migrate_to_chat_id": ID}}`. `error_code` mirrors the HTTP status.
//! * `sendMessage`: `chat_id`, `text` (1-4096 characters after entity
//!   parsing); `sendPhoto`: `chat_id`, `photo` (a file id, an HTTP URL that
//!   Telegram fetches, or an upload), `caption` (0-1024 characters).
//!   No `parse_mode` is sent: the text is plain, so user content can never
//!   break the markup.
//! * `429 Too Many Requests` carries `parameters.retry_after` (seconds):
//!   bots may send about 1 message/second to one chat and at most 20
//!   messages/minute to one group.
//! * The Bot API has NO idempotency key and no way for a bot to list the
//!   messages it sent, so a call whose answer was lost cannot be repeated or
//!   looked up safely: see ADR-014 ("unknown outcome").

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::{
    channel::*,
    http::{Http, Raw, redact, truncate},
};

pub const MAX_TEXT: usize = 4096;
pub const MAX_CAPTION: usize = 1024;

pub fn capabilities() -> Capabilities {
    Capabilities {
        max_text: MAX_TEXT,
        max_caption: MAX_CAPTION,
        // sendMediaGroup (albums) is not implemented yet.
        max_media: 1,
        idempotency_window: None,
        can_lookup: false,
        can_delete: true,
        length: |s| s.chars().count(),
        // 20 messages a minute to one group is Telegram's documented limit.
        default_rate_per_minute: 20,
        default_burst: 1,
    }
}

pub struct Telegram {
    http: Http,
    base: String,
    token: String,
    chat_id: String,
}

impl Telegram {
    pub fn new(http: Http, base: &str, token: String, chat_id: String) -> Self {
        Telegram {
            http,
            base: base.trim_end_matches('/').to_string(),
            token,
            chat_id,
        }
    }

    fn url(&self, method: &str) -> String {
        format!("{}/bot{}/{}", self.base, self.token, method)
    }

    fn chat(&self) -> Value {
        // Numeric ids are sent as numbers (the API takes both).
        match self.chat_id.parse::<i64>() {
            Ok(n) => json!(n),
            Err(_) => json!(self.chat_id),
        }
    }

    async fn call(&self, method: &str, body: Value) -> Result<Value, ChannelError> {
        let raw = self
            .http
            .send(
                self.http.post(&self.url(method)).json(&body),
                &[&self.token],
            )
            .await?;
        self.parse(raw)
    }

    fn parse(&self, raw: Raw) -> Result<Value, ChannelError> {
        let json = raw.json();
        if raw.is_success() {
            if let Some(v) = json.as_ref().filter(|v| v["ok"] == json!(true)) {
                return Ok(v["result"].clone());
            }
            return Err(ChannelError {
                status: Some(raw.status),
                outcome_unknown: true,
                ..ChannelError::new("unexpected answer from Telegram")
            });
        }
        let code = json
            .as_ref()
            .and_then(|v| v["error_code"].as_u64())
            .map(|c| c as u16)
            .unwrap_or(raw.status);
        let description = json
            .as_ref()
            .and_then(|v| v["description"].as_str())
            .map(str::to_string)
            .unwrap_or_else(|| raw.snippet());
        let retry_after = json
            .as_ref()
            .and_then(|v| v["parameters"]["retry_after"].as_u64())
            .map(std::time::Duration::from_secs)
            .or_else(|| raw.retry_after());
        Err(ChannelError {
            status: Some(code),
            code: Some(code.to_string()),
            message: redact(&truncate(&description, 300), &[&self.token]),
            retry_after,
            transport: None,
            credentials_invalid: code == 401,
            // A 5xx may have happened after the message was created (500, 502,
            // 504: a gateway or the server failed while handling it). 503 means
            // the service refused to handle the request at all.
            outcome_unknown: code >= 500 && code != 503,
        })
    }

    fn text(request: &PublishRequest) -> String {
        match (&request.link, request.text.is_empty()) {
            (Some(l), true) => l.clone(),
            (Some(l), false) => format!("{}\n\n{}", request.text, l),
            (None, _) => request.text.clone(),
        }
    }
}

fn message_url(result: &Value) -> Option<String> {
    let id = result["message_id"].as_i64()?;
    let chat = &result["chat"];
    if let Some(user) = chat["username"].as_str() {
        return Some(format!("https://t.me/{user}/{id}"));
    }
    // Private supergroups and channels: -100<internal id>.
    let chat_id = chat["id"].as_i64()?.to_string();
    chat_id
        .strip_prefix("-100")
        .map(|internal| format!("https://t.me/c/{internal}/{id}"))
}

#[async_trait]
impl Channel for Telegram {
    fn kind(&self) -> Kind {
        Kind::Telegram
    }

    fn capabilities(&self) -> Capabilities {
        capabilities()
    }

    async fn validate_credentials(&self) -> Result<AccountInfo, ChannelError> {
        let me = self.call("getMe", json!({})).await?;
        let chat = self
            .call("getChat", json!({ "chat_id": self.chat() }))
            .await?;
        let bot = me["username"].as_str().unwrap_or("bot");
        let target = chat["title"]
            .as_str()
            .or_else(|| chat["username"].as_str())
            .unwrap_or("chat");
        Ok(AccountInfo {
            display_name: format!("@{bot} -> {target}"),
            config: Default::default(),
        })
    }

    async fn publish(&self, request: &PublishRequest) -> Result<Published, ChannelError> {
        let text = Self::text(request);
        let result = match request.media.first() {
            Some(photo) => {
                self.call(
                    "sendPhoto",
                    json!({ "chat_id": self.chat(), "photo": photo.url, "caption": text }),
                )
                .await?
            }
            None => {
                self.call(
                    "sendMessage",
                    json!({ "chat_id": self.chat(), "text": text }),
                )
                .await?
            }
        };
        let id = result["message_id"].as_i64().ok_or_else(|| ChannelError {
            outcome_unknown: true,
            ..ChannelError::new("Telegram answered without a message_id")
        })?;
        Ok(Published {
            external_id: id.to_string(),
            url: message_url(&result),
        })
    }

    async fn delete(&self, external_id: &str) -> Result<(), ChannelError> {
        let id: i64 = external_id
            .parse()
            .map_err(|_| ChannelError::new("not a Telegram message id"))?;
        self.call(
            "deleteMessage",
            json!({ "chat_id": self.chat(), "message_id": id }),
        )
        .await?;
        Ok(())
    }

    fn classify_error(&self, e: &ChannelError) -> ErrorClass {
        if e.transport.is_some() {
            return ErrorClass::Retryable;
        }
        match e.status {
            Some(429) => ErrorClass::RateLimited {
                retry_after: e.retry_after,
            },
            Some(s) if s >= 500 => ErrorClass::Retryable,
            // 400 (bad request: chat not found, message too long, wrong photo
            // URL, chat migrated), 401, 403 (bot blocked or removed), 404, 409.
            Some(_) => ErrorClass::Permanent,
            None => ErrorClass::Retryable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_urls() {
        assert_eq!(
            message_url(&json!({"message_id": 7, "chat": {"id": -1001, "username": "news"}})),
            Some("https://t.me/news/7".into())
        );
        assert_eq!(
            message_url(&json!({"message_id": 7, "chat": {"id": -1001234567890i64}})),
            Some("https://t.me/c/1234567890/7".into())
        );
        assert_eq!(
            message_url(&json!({"message_id": 7, "chat": {"id": 42}})),
            None
        );
    }

    #[test]
    fn text_appends_the_link() {
        let mut r = PublishRequest {
            idempotency_key: "k".into(),
            text: "hello".into(),
            link: Some("https://x.example".into()),
            media: vec![],
        };
        assert_eq!(Telegram::text(&r), "hello\n\nhttps://x.example");
        r.text.clear();
        assert_eq!(Telegram::text(&r), "https://x.example");
    }
}
