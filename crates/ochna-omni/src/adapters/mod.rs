//! The platform adapters and the factory that builds one for a channel.

use serde_json::{Map, Value, json};

use crate::{
    channel::{Capabilities, Channel, Kind},
    config::OmniConfig,
    error::{OmniError, Result},
    http::Http,
    urlcheck::parse_public_url,
};

pub mod facebook;
pub mod mastodon;
pub mod telegram;

/// Builds adapter instances. Cheap to clone (shares one HTTP client).
#[derive(Clone)]
pub struct Adapters {
    http: Http,
    cfg: OmniConfig,
}

fn text_field<'a>(obj: &'a Map<String, Value>, key: &str, what: &str) -> Result<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_whitespace) && s.len() <= 512)
        .ok_or_else(|| {
            OmniError::invalid(format!(
                "{what} is required (a non-empty string without spaces)"
            ))
        })
}

fn only_keys(obj: &Map<String, Value>, allowed: &[&str], what: &str) -> Result<()> {
    match obj.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(OmniError::invalid(format!(
            "unknown key '{k}' in {what} (allowed: {})",
            allowed.join(", ")
        ))),
        None => Ok(()),
    }
}

/// Copy the optional `retry_unknown_outcome` flag (default false).
fn with_flags(mut out: Value, config: &Map<String, Value>) -> Result<Value> {
    match config.get("retry_unknown_outcome") {
        None => {}
        Some(Value::Bool(b)) => out["retry_unknown_outcome"] = json!(b),
        Some(_) => {
            return Err(OmniError::invalid(
                "config.retry_unknown_outcome must be true or false",
            ));
        }
    }
    Ok(out)
}

impl Adapters {
    pub fn new(cfg: &OmniConfig) -> Result<Self> {
        Ok(Adapters {
            http: Http::new(cfg.request_timeout).map_err(OmniError::Internal)?,
            cfg: cfg.clone(),
        })
    }

    /// Check the shape of `config` and `credentials` for `kind` and return
    /// the normalised config. Unknown keys are refused so that a secret
    /// cannot end up in the plain-text `config` by mistake.
    pub fn normalize(&self, kind: Kind, config: &Value, credentials: &Value) -> Result<Value> {
        let config = config
            .as_object()
            .ok_or_else(|| OmniError::invalid("config must be an object"))?;
        let creds = credentials
            .as_object()
            .ok_or_else(|| OmniError::invalid("credentials must be an object"))?;
        match kind {
            Kind::Telegram => {
                only_keys(creds, &["bot_token"], "credentials")?;
                only_keys(config, &["chat_id", "retry_unknown_outcome"], "config")?;
                text_field(creds, "bot_token", "credentials.bot_token")?;
                let chat = match config.get("chat_id") {
                    Some(Value::Number(n)) if n.is_i64() => n.to_string(),
                    Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                    _ => {
                        return Err(OmniError::invalid(
                            "config.chat_id is required (a numeric chat id or @channelusername)",
                        ));
                    }
                };
                Ok(with_flags(json!({ "chat_id": chat }), config)?)
            }
            Kind::Facebook => {
                only_keys(creds, &["page_access_token"], "credentials")?;
                only_keys(config, &["page_id", "retry_unknown_outcome"], "config")?;
                text_field(creds, "page_access_token", "credentials.page_access_token")?;
                let page = text_field(config, "page_id", "config.page_id")?;
                if !page.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(OmniError::invalid(
                        "config.page_id must be the numeric Page id",
                    ));
                }
                Ok(with_flags(json!({ "page_id": page }), config)?)
            }
            Kind::Mastodon => {
                only_keys(creds, &["access_token"], "credentials")?;
                only_keys(
                    config,
                    &[
                        "instance_url",
                        "visibility",
                        "max_characters",
                        "retry_unknown_outcome",
                    ],
                    "config",
                )?;
                text_field(creds, "access_token", "credentials.access_token")?;
                let raw = text_field(config, "instance_url", "config.instance_url")?;
                let url = parse_public_url(raw, self.cfg.allow_insecure_urls)
                    .map_err(|e| OmniError::invalid(format!("config.instance_url {e}")))?;
                let mut origin =
                    format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default());
                if let Some(p) = url.port() {
                    origin.push_str(&format!(":{p}"));
                }
                let visibility = match config.get("visibility") {
                    None => "public",
                    Some(Value::String(v))
                        if ["public", "unlisted", "private"].contains(&v.as_str()) =>
                    {
                        v
                    }
                    Some(_) => {
                        return Err(OmniError::invalid(
                            "config.visibility must be public, unlisted or private",
                        ));
                    }
                };
                let mut out = json!({ "instance_url": origin, "visibility": visibility });
                if let Some(n) = config.get("max_characters") {
                    let n = n
                        .as_u64()
                        .filter(|n| (1..=100_000).contains(n))
                        .ok_or_else(|| {
                            OmniError::invalid("config.max_characters must be a positive number")
                        })?;
                    out["max_characters"] = json!(n);
                }
                Ok(with_flags(out, config)?)
            }
        }
    }

    /// What `kind` can do with this (normalised) config.
    pub fn capabilities(kind: Kind, config: &Value) -> Capabilities {
        match kind {
            Kind::Telegram => telegram::capabilities(),
            Kind::Facebook => facebook::capabilities(),
            Kind::Mastodon => mastodon::capabilities(
                config["max_characters"]
                    .as_u64()
                    .map(|n| n as usize)
                    .unwrap_or(mastodon::DEFAULT_MAX_CHARACTERS),
            ),
        }
    }

    /// An adapter for one channel. Both documents must have passed
    /// [`Adapters::normalize`] (they did when the channel was stored).
    pub fn build(
        &self,
        kind: Kind,
        config: &Value,
        credentials: &Value,
    ) -> Result<Box<dyn Channel>> {
        let s = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
        Ok(match kind {
            Kind::Telegram => Box::new(telegram::Telegram::new(
                self.http.clone(),
                &self.cfg.telegram_api_base,
                s(credentials, "bot_token"),
                s(config, "chat_id"),
            )),
            Kind::Facebook => Box::new(facebook::Facebook::new(
                self.http.clone(),
                &self.cfg.facebook_graph_base,
                &self.cfg.facebook_api_version,
                s(config, "page_id"),
                s(credentials, "page_access_token"),
            )),
            Kind::Mastodon => Box::new(mastodon::Mastodon::new(
                self.http.clone(),
                &s(config, "instance_url"),
                s(credentials, "access_token"),
                config["visibility"]
                    .as_str()
                    .unwrap_or("public")
                    .to_string(),
                Self::capabilities(kind, config).max_text,
                self.cfg.media_poll_interval,
                self.cfg.max_media_bytes,
                self.cfg.allow_insecure_urls,
            )),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapters() -> Adapters {
        Adapters::new(&OmniConfig::default()).unwrap()
    }

    #[test]
    fn secrets_in_config_are_refused() {
        let a = adapters();
        let err = a
            .normalize(
                Kind::Telegram,
                &json!({"chat_id": "1", "bot_token": "123:abc"}),
                &json!({"bot_token": "123:abc"}),
            )
            .unwrap_err();
        assert!(err.to_string().contains("unknown key 'bot_token'"));
        assert!(!err.to_string().contains("123:abc"));
    }

    #[test]
    fn normalises_each_kind() {
        let a = adapters();
        assert_eq!(
            a.normalize(
                Kind::Telegram,
                &json!({"chat_id": -100123}),
                &json!({"bot_token": "1:x"})
            )
            .unwrap(),
            json!({"chat_id": "-100123"})
        );
        assert!(
            a.normalize(
                Kind::Facebook,
                &json!({"page_id": "abc"}),
                &json!({"page_access_token": "t"})
            )
            .is_err()
        );
        assert_eq!(
            a.normalize(
                Kind::Mastodon,
                &json!({"instance_url": "https://mastodon.example/@me"}),
                &json!({"access_token": "t"})
            )
            .unwrap(),
            json!({"instance_url": "https://mastodon.example", "visibility": "public"})
        );
        assert!(
            a.normalize(
                Kind::Mastodon,
                &json!({"instance_url": "http://127.0.0.1"}),
                &json!({"access_token": "t"})
            )
            .is_err()
        );
    }
}
