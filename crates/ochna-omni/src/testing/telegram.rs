//! Mock of the Telegram Bot API (`/bot<token>/<method>`): getMe, getChat,
//! sendMessage, sendPhoto, deleteMessage. No idempotency, like the real one.

use std::sync::{Arc, Mutex};

use axum::response::Response;
use serde_json::{Value, json};

use super::*;

#[derive(Debug, Clone)]
pub struct TgMessage {
    pub message_id: i64,
    pub chat_id: String,
    pub text: Option<String>,
    pub photo: Option<String>,
    pub caption: Option<String>,
    pub deleted: bool,
}

struct State {
    token: String,
    chat_id: String,
    messages: Mutex<Vec<TgMessage>>,
    next_id: Mutex<i64>,
    core: Core,
}

#[derive(Clone)]
pub struct MockTelegram {
    state: Arc<State>,
    server: Arc<Server>,
}

fn err(code: u16, description: &str) -> Response {
    json_response(
        code,
        json!({ "ok": false, "error_code": code, "description": description }),
    )
}

impl State {
    fn handle(&self, rec: &Recorded) -> Response {
        // /bot<token>/<method>
        let mut segs = rec.path.trim_start_matches('/').split('/');
        let (Some(bot), Some(method), None) = (segs.next(), segs.next(), segs.next()) else {
            return err(404, "Not Found");
        };
        let Some(token) = bot.strip_prefix("bot") else {
            return err(404, "Not Found");
        };
        if token != self.token {
            return err(401, "Unauthorized");
        }
        let body = if rec.body.is_empty() {
            json!({})
        } else {
            rec.json()
        };
        if !body.is_object() {
            return err(400, "Bad Request: can't parse request body");
        }
        let chat = match &body["chat_id"] {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        };
        let check_chat = || -> Result<String, Response> {
            match &chat {
                None => Err(err(400, "Bad Request: chat_id is empty")),
                Some(c) if *c == self.chat_id => Ok(c.clone()),
                Some(_) => Err(err(400, "Bad Request: chat not found")),
            }
        };
        match method.to_ascii_lowercase().as_str() {
            "getme" => json_response(
                200,
                json!({ "ok": true, "result": { "id": 4242, "is_bot": true, "first_name": "Mock", "username": "mock_bot" } }),
            ),
            "getchat" => match check_chat() {
                Ok(c) => json_response(
                    200,
                    json!({ "ok": true, "result": { "id": c.parse::<i64>().unwrap_or(0), "type": "channel", "title": "Mock channel" } }),
                ),
                Err(r) => r,
            },
            "sendmessage" => {
                let chat = match check_chat() {
                    Ok(c) => c,
                    Err(r) => return r,
                };
                let Some(text) = body["text"].as_str().filter(|t| !t.is_empty()) else {
                    return err(400, "Bad Request: message text is empty");
                };
                if text.chars().count() > 4096 {
                    return err(400, "Bad Request: message is too long");
                }
                self.store(chat, Some(text.to_string()), None, None)
            }
            "sendphoto" => {
                let chat = match check_chat() {
                    Ok(c) => c,
                    Err(r) => return r,
                };
                let Some(photo) = body["photo"].as_str().filter(|p| p.starts_with("http")) else {
                    return err(400, "Bad Request: wrong file identifier/HTTP URL specified");
                };
                let caption = body["caption"].as_str().map(str::to_string);
                if caption.as_ref().is_some_and(|c| c.chars().count() > 1024) {
                    return err(400, "Bad Request: message caption is too long");
                }
                self.store(chat, None, Some(photo.to_string()), caption)
            }
            "deletemessage" => {
                if let Err(r) = check_chat() {
                    return r;
                }
                let id = body["message_id"].as_i64().unwrap_or(-1);
                let mut msgs = self.messages.lock().unwrap();
                match msgs.iter_mut().find(|m| m.message_id == id && !m.deleted) {
                    Some(m) => {
                        m.deleted = true;
                        json_response(200, json!({ "ok": true, "result": true }))
                    }
                    None => err(400, "Bad Request: message to delete not found"),
                }
            }
            _ => err(404, "Not Found"),
        }
    }

    fn store(
        &self,
        chat: String,
        text: Option<String>,
        photo: Option<String>,
        caption: Option<String>,
    ) -> Response {
        let mut next = self.next_id.lock().unwrap();
        *next += 1;
        let id = *next;
        self.messages.lock().unwrap().push(TgMessage {
            message_id: id,
            chat_id: chat.clone(),
            text,
            photo,
            caption,
            deleted: false,
        });
        json_response(
            200,
            json!({ "ok": true, "result": {
                "message_id": id,
                "chat": { "id": chat.parse::<i64>().unwrap_or(0), "type": "channel", "title": "Mock channel", "username": "mock_channel" },
                "date": chrono::Utc::now().timestamp(),
            } }),
        )
    }

    fn fault(&self, f: &Fault) -> Response {
        match f {
            Fault::RateLimit(s) => json_response(
                429,
                json!({ "ok": false, "error_code": 429, "description": format!("Too Many Requests: retry after {s}"),
                        "parameters": { "retry_after": s } }),
            ),
            Fault::ServerError(code) => err(*code, "Internal Server Error"),
            Fault::Reject => err(400, "Bad Request: can't parse entities"),
            Fault::AuthExpired => err(401, "Unauthorized"),
            _ => err(500, "unreachable"),
        }
    }
}

impl MockTelegram {
    /// A bot with `token` that may post to `chat_id`.
    pub async fn start(token: &str, chat_id: &str) -> MockTelegram {
        let state = Arc::new(State {
            token: token.into(),
            chat_id: chat_id.into(),
            messages: Mutex::default(),
            next_id: Mutex::new(100),
            core: Core::default(),
        });
        let st = state.clone();
        let server = Server::start(move |req| {
            let st = st.clone();
            async move {
                let rec = record(req).await;
                let write = rec.path.to_ascii_lowercase().ends_with("/sendmessage")
                    || rec.path.to_ascii_lowercase().ends_with("/sendphoto");
                respond(&st.core, rec, write, |r| st.handle(r), |f| st.fault(f)).await
            }
        })
        .await;
        MockTelegram {
            state,
            server: Arc::new(server),
        }
    }

    pub fn base_url(&self) -> String {
        self.server.url()
    }
    pub fn token(&self) -> &str {
        &self.state.token
    }
    pub fn chat_id(&self) -> &str {
        &self.state.chat_id
    }
    /// Messages that exist (not deleted).
    pub fn messages(&self) -> Vec<TgMessage> {
        self.state
            .messages
            .lock()
            .unwrap()
            .iter()
            .filter(|m| !m.deleted)
            .cloned()
            .collect()
    }
    pub fn requests(&self) -> Vec<Recorded> {
        self.state.core.requests()
    }
    /// Requests whose path ends with `/method` (case-insensitive).
    pub fn requests_to(&self, method: &str) -> Vec<Recorded> {
        let suffix = format!("/{}", method.to_ascii_lowercase());
        self.requests()
            .into_iter()
            .filter(|r| r.path.to_ascii_lowercase().ends_with(&suffix))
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
    /// Close the listener: connections are refused.
    pub fn stop(&self) {
        self.server.stop();
    }
}
