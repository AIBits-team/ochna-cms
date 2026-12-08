//! The HTTP client shared by the adapters: no redirects (a redirect would
//! carry credentials to another host), timeouts, and error mapping that
//! distinguishes "nothing was sent" from "no answer came".

use std::time::Duration;

use reqwest::{RequestBuilder, header::HeaderMap};
use serde_json::Value;

use crate::channel::{ChannelError, Transport};

/// Answers are never larger than this for the APIs we call; anything bigger
/// is cut when it is turned into an error message.
const MAX_MESSAGE_CHARS: usize = 300;

#[derive(Clone)]
pub struct Http {
    client: reqwest::Client,
}

/// A complete answer.
#[derive(Debug)]
pub struct Raw {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Raw {
    pub fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// `Retry-After` in seconds (the HTTP-date form is not used by the three
    /// platforms and is ignored).
    pub fn retry_after(&self) -> Option<Duration> {
        self.headers
            .get(reqwest::header::RETRY_AFTER)?
            .to_str()
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()
            .map(Duration::from_secs)
    }

    /// A short piece of the body for error messages.
    pub fn snippet(&self) -> String {
        let text = String::from_utf8_lossy(&self.body);
        truncate(text.trim(), MAX_MESSAGE_CHARS)
    }
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// Remove every secret from `s`.
pub fn redact(s: &str, secrets: &[&str]) -> String {
    let mut out = s.to_string();
    for secret in secrets.iter().filter(|s| s.len() >= 4) {
        out = out.replace(secret, "[redacted]");
    }
    out
}

impl Http {
    pub fn new(timeout: Duration) -> Result<Http, String> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout.min(Duration::from_secs(10)))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("ochna-omni/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
        Ok(Http { client })
    }

    pub fn get(&self, url: &str) -> RequestBuilder {
        self.client.get(url)
    }
    pub fn post(&self, url: &str) -> RequestBuilder {
        self.client.post(url)
    }
    pub fn delete(&self, url: &str) -> RequestBuilder {
        self.client.delete(url)
    }

    /// Send and read the whole answer. A transport failure becomes a
    /// [`ChannelError`]: `Connect` when nothing can have been sent, `NoAnswer`
    /// (outcome unknown) otherwise. `secrets` are removed from any message.
    pub async fn send(&self, rb: RequestBuilder, secrets: &[&str]) -> Result<Raw, ChannelError> {
        let transport_error = |e: reqwest::Error| {
            let e = e.without_url();
            let connect = e.is_connect();
            ChannelError {
                status: None,
                code: None,
                message: redact(
                    &if e.is_timeout() {
                        "the platform did not answer in time".to_string()
                    } else if connect {
                        format!("cannot connect to the platform: {e}")
                    } else {
                        format!("the connection failed: {e}")
                    },
                    secrets,
                ),
                retry_after: None,
                transport: Some(if connect {
                    Transport::Connect
                } else {
                    Transport::NoAnswer
                }),
                credentials_invalid: false,
                outcome_unknown: !connect,
            }
        };
        let resp = rb.send().await.map_err(transport_error)?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let body = resp.bytes().await.map_err(transport_error)?.to_vec();
        Ok(Raw {
            status,
            headers,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_removes_secrets_and_ignores_trivial_ones() {
        assert_eq!(
            redact(
                "bot123:SECRET failed, SECRET",
                &["123:SECRET", "SECRET", "ab"]
            ),
            "bot[redacted] failed, [redacted]"
        );
        assert_eq!(redact("abab", &["ab"]), "abab");
    }

    #[test]
    fn truncate_counts_chars() {
        assert_eq!(truncate("héllo", 10), "héllo");
        assert_eq!(truncate("héllo", 2), "hé…");
    }
}
