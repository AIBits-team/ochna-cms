//! Omnichannel publishing through the server (ADR-014): the Phase 3 exit
//! gate over REST, permissions and approvals, secrecy, two nodes.
//!
//! Real PostgreSQL, the in-process router and the mock platforms of
//! `ochna_omni::testing`.

mod common;

use std::{
    io::Write,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use axum::http::StatusCode;
use common::{Client, Env, test_options, wait_until};
use ochna_omni::{
    OmniConfig, OmniSettings, Vault,
    testing::{Fault, MockFacebook, MockMastodon, MockTelegram},
};
use ochna_schema::sync::SyncConfig;
use ochna_server::ServerOptions;
use serde_json::{Value, json};

const KEY: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
const TG_TOKEN: &str = "123456:SECRET-telegram-bot-token";
const FB_TOKEN: &str = "EAAB-SECRET-facebook-page-token";
const MS_TOKEN: &str = "SECRET-mastodon-access-token";

struct Platforms {
    tg: MockTelegram,
    fb: MockFacebook,
    ms: MockMastodon,
}

impl Platforms {
    async fn start() -> Platforms {
        Platforms {
            tg: MockTelegram::start(TG_TOKEN, "-1001234").await,
            fb: MockFacebook::start("1122334455", FB_TOKEN, "v25.0").await,
            ms: MockMastodon::start(MS_TOKEN).await,
        }
    }

    fn options(&self, worker: bool) -> ServerOptions {
        self.options_with(worker, |_| {})
    }

    fn options_with(&self, worker: bool, tweak: impl FnOnce(&mut OmniConfig)) -> ServerOptions {
        let mut cfg = OmniConfig {
            allow_insecure_urls: true,
            request_timeout: Duration::from_millis(800),
            media_poll_interval: Duration::from_millis(10),
            telegram_api_base: self.tg.base_url(),
            facebook_graph_base: self.fb.base_url(),
            poll_interval: Duration::from_millis(100),
            ..Default::default()
        };
        tweak(&mut cfg);
        let mut opts = test_options();
        opts.omni = Some(OmniSettings {
            vault: Vault::new(KEY, []).unwrap(),
            config: cfg,
            worker,
        });
        opts
    }

    fn channel_bodies(&self) -> [Value; 3] {
        [
            json!({"kind": "telegram", "name": "Telegram news", "config": {"chat_id": "-1001234"},
                   "credentials": {"bot_token": TG_TOKEN}, "rate_per_minute": 6000, "burst": 100}),
            json!({"kind": "facebook", "name": "Facebook Page", "config": {"page_id": "1122334455"},
                   "credentials": {"page_access_token": FB_TOKEN}, "rate_per_minute": 6000, "burst": 100}),
            json!({"kind": "mastodon", "name": "Mastodon", "config": {"instance_url": self.ms.base_url()},
                   "credentials": {"access_token": MS_TOKEN}, "rate_per_minute": 6000, "burst": 100}),
        ]
    }
}

/// Connect the three channels as the administrator; returns their ids.
async fn connect_all(env: &Env, p: &Platforms) -> Vec<String> {
    let mut ids = Vec::new();
    for body in p.channel_bodies() {
        let (s, b) = env.admin.post("/omni/channels", body).await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        ids.push(b["data"]["id"].as_str().unwrap().to_string());
    }
    ids
}

async fn role_with(env: &Env, name: &str, perms: Value) -> String {
    let role = env.role(name).await;
    env.permissions(&role, perms).await;
    role
}

fn code(b: &Value) -> &str {
    b["error"]["code"].as_str().unwrap_or("<none>")
}

// ---------------------------------------------------------------- the gate

#[tokio::test(flavor = "multi_thread")]
async fn exit_gate_a_scheduled_post_approved_by_a_person_reaches_three_platforms_once() {
    let p = Platforms::start().await;
    let env = Env::with_options(p.options(true)).await;
    let channels = connect_all(&env, &p).await;

    // An editor may write posts, an approver may publish them.
    let editor_role = role_with(
        &env,
        "social-editor",
        json!([
            {"collection": "ochna_omni_posts", "action": "create"},
            {"collection": "ochna_omni_posts", "action": "read"},
            {"collection": "ochna_omni_posts", "action": "update"},
        ]),
    )
    .await;
    let approver_role = role_with(
        &env,
        "social-approver",
        json!([
            {"collection": "ochna_omni_publish", "action": "update"},
            {"collection": "ochna_omni_posts", "action": "read"},
        ]),
    )
    .await;
    let (_, editor) = env.user("editor", Some(&editor_role)).await;
    let (approver_id, approver) = env.user("approver", Some(&approver_role)).await;

    let publish_at = (chrono::Utc::now() + chrono::Duration::seconds(2)).to_rfc3339();
    let (s, b) = editor
        .post(
            "/omni/posts",
            json!({
                "title": "Launch", "body": "Ochna 1.0 is out", "link": "https://example.com/launch",
                "channel_ids": channels, "publish_at": publish_at,
                "source_collection": "article", "source_item": "6f1d2c1e-0000-4000-8000-000000000001",
            }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let post = b["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(b["data"]["status"], "pending_approval");

    // The editor cannot approve their own post; nothing goes out meanwhile.
    let (s, b) = editor
        .post(&format!("/omni/posts/{post}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{b}");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(p.tg.messages().is_empty() && p.fb.posts().is_empty() && p.ms.statuses().is_empty());

    let (s, b) = approver
        .post(
            &format!("/omni/posts/{post}/approve"),
            json!({"note": "ok to go"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "approved");
    assert_eq!(b["data"]["deliveries"].as_array().unwrap().len(), 3);
    assert_eq!(b["data"]["approved_by"]["id"], json!(approver_id));

    // The background worker delivers when the time comes.
    let ok = wait_until(Duration::from_secs(10), || async {
        let (_, b) = approver.get(&format!("/omni/posts/{post}")).await;
        b["data"]["deliveries"]
            .as_array()
            .is_some_and(|d| d.iter().all(|x| x["state"] == "sent"))
    })
    .await;
    assert!(ok.is_some(), "all three deliveries should be sent");
    tokio::time::sleep(Duration::from_millis(500)).await; // would a duplicate show up?

    assert_eq!(p.tg.messages().len(), 1);
    assert_eq!(p.fb.posts().len(), 1);
    assert_eq!(p.ms.statuses().len(), 1);
    assert_eq!(p.tg.requests_to("sendMessage").len(), 1);
    assert_eq!(p.fb.publish_requests().len(), 1);
    assert_eq!(p.ms.status_requests().len(), 1);
    assert_eq!(
        p.tg.messages()[0].text.as_deref(),
        Some("Ochna 1.0 is out\n\nhttps://example.com/launch")
    );

    // The result is recorded, with the external ids and links.
    let (_, b) = approver.get(&format!("/omni/posts/{post}")).await;
    for d in b["data"]["deliveries"].as_array().unwrap() {
        assert_eq!(d["attempt"], 1);
        assert!(
            d["external_id"].is_string()
                && d["external_url"].is_string()
                && d["sent_at"].is_string()
        );
    }
    let (_, list) = approver
        .get(&format!("/omni/deliveries?post_id={post}&state=sent"))
        .await;
    assert_eq!(list["data"].as_array().unwrap().len(), 3);

    // Post found by the CMS item it announces.
    let (_, found) = approver
        .get("/omni/posts?source_collection=article&source_item=6f1d2c1e-0000-4000-8000-000000000001")
        .await;
    assert_eq!(found["data"].as_array().unwrap().len(), 1);

    // Activity log: who created, who approved, what was delivered.
    let (s, log) = env.admin.get("/activity?limit=100").await;
    assert_eq!(s, StatusCode::OK, "{log}");
    let actions: Vec<(&str, &Value)> = log["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["action"].as_str().unwrap(), a))
        .collect();
    let approve = actions
        .iter()
        .find(|(a, _)| *a == "omni.post_approve")
        .unwrap()
        .1;
    assert_eq!(approve["actor"]["id"], json!(approver_id));
    assert_eq!(approve["collection"], "ochna_omni_posts");
    assert_eq!(approve["item"], json!(post));
    assert_eq!(
        actions
            .iter()
            .filter(|(a, _)| *a == "omni.delivery_sent")
            .count(),
        3
    );
    assert_eq!(
        actions
            .iter()
            .filter(|(a, _)| *a == "omni.channel_create")
            .count(),
        3
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn exit_gate_with_faults_delivers_once_to_each_platform() {
    let p = Platforms::start().await;
    let env = Env::with_options(p.options_with(true, |c| {
        c.backoff_base = Duration::from_millis(60);
        c.backoff_cap = Duration::from_millis(300);
    }))
    .await;
    let channels = connect_all(&env, &p).await;
    let approver_role = role_with(
        &env,
        "social-approver",
        json!([
            {"collection": "ochna_omni_publish", "action": "update"},
            {"collection": "ochna_omni_posts", "action": "create"},
            {"collection": "ochna_omni_posts", "action": "read"},
        ]),
    )
    .await;
    let (_, approver) = env.user("approver", Some(&approver_role)).await;

    // Telegram: answered 429 once; Facebook and Mastodon: the post is created
    // and the answer is lost (the crash-between-send-and-ack window).
    p.tg.inject(Fault::RateLimit(1));
    p.fb.inject(Fault::AcceptThenDrop);
    p.ms.inject(Fault::AcceptThenDrop);

    let publish_at = (chrono::Utc::now() + chrono::Duration::seconds(1)).to_rfc3339();
    let (s, b) = approver
        .post(
            "/omni/posts",
            json!({"body": "faulty launch", "channel_ids": channels,
                   "publish_at": publish_at, "approve": true}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let post = b["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(b["data"]["status"], "approved");

    let ok = wait_until(Duration::from_secs(20), || async {
        let (_, b) = approver.get(&format!("/omni/posts/{post}")).await;
        b["data"]["deliveries"]
            .as_array()
            .is_some_and(|d| d.len() == 3 && d.iter().all(|x| x["state"] == "sent"))
    })
    .await;
    assert!(ok.is_some(), "all three deliveries should end up sent");
    tokio::time::sleep(Duration::from_millis(700)).await; // would a duplicate show up?

    assert_eq!(p.tg.messages().len(), 1, "Telegram: delivered once");
    assert_eq!(p.fb.posts().len(), 1, "Facebook: delivered once");
    assert_eq!(p.ms.statuses().len(), 1, "Mastodon: delivered once");
    // Telegram's 429 is a definite "not processed": a second call is fine.
    assert_eq!(p.tg.requests_to("sendMessage").len(), 2);
    // Facebook's retry only looked the post up; it never published twice.
    assert_eq!(p.fb.publish_requests().len(), 1);
    // Mastodon's retry reused the idempotency key.
    let keys: Vec<_> =
        p.ms.status_requests()
            .iter()
            .map(|r| r.header("idempotency-key").map(str::to_string))
            .collect();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], keys[1]);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_server_nodes_deliver_each_delivery_once() {
    let p = Platforms::start().await;
    let env = Env::with_options(p.options(true)).await;
    let channels = connect_all(&env, &p).await;
    // A second node on the same database, with its own worker.
    let node2 = env
        .db
        .node_opts("n2", SyncConfig::default(), p.options(true))
        .await;
    let admin2 = Client::login(&node2, common::ADMIN_EMAIL, common::ADMIN_PASSWORD).await;
    for i in 0..10 {
        let (s, b) = env
            .admin
            .post(
                "/omni/posts",
                json!({"body": format!("post {i}"), "channel_ids": channels, "approve": true}),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        assert_eq!(b["data"]["status"], "approved");
    }
    let ok = wait_until(Duration::from_secs(15), || async {
        let (_, b) = admin2.get("/omni/deliveries?state=sent&limit=100").await;
        b["data"].as_array().is_some_and(|d| d.len() == 30)
    })
    .await;
    assert!(ok.is_some(), "30 deliveries should be sent");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(p.tg.requests_to("sendMessage").len(), 10);
    assert_eq!(p.fb.publish_requests().len(), 10);
    assert_eq!(p.ms.status_requests().len(), 10);
    assert_eq!(p.ms.statuses().len(), 10);
    drop(node2);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_platform_outage_over_rest_delays_only_that_platform_and_a_person_can_retry() {
    let p = Platforms::start().await;
    let env = Env::with_options(p.options(true)).await;
    let channels = connect_all(&env, &p).await;
    p.fb.set_outage(Some(Fault::ServerError(503)));
    p.tg.inject(Fault::Reject);
    let (s, b) = env
        .admin
        .post(
            "/omni/posts",
            json!({"body": "mixed weather", "channel_ids": channels, "approve": true}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let post = b["data"]["id"].as_str().unwrap().to_string();
    let ok = wait_until(Duration::from_secs(10), || async {
        let (_, b) = env.admin.get(&format!("/omni/posts/{post}")).await;
        let states: Vec<String> = b["data"]["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                format!(
                    "{}:{}",
                    d["channel_id"].as_str().unwrap(),
                    d["state"].as_str().unwrap()
                )
            })
            .collect();
        states.contains(&format!("{}:sent", channels[2]))
            && states.contains(&format!("{}:failed", channels[0]))
            && states.contains(&format!("{}:queued", channels[1]))
    })
    .await;
    assert!(
        ok.is_some(),
        "Mastodon sent, Telegram failed for good, Facebook waits"
    );
    assert_eq!(p.ms.statuses().len(), 1);
    assert!(p.tg.messages().is_empty() && p.fb.posts().is_empty());

    // Telegram's permanent failure: retry by a person once the cause is fixed.
    let (_, tg_delivery) = env
        .admin
        .get(&format!(
            "/omni/deliveries?post_id={post}&channel_id={}",
            channels[0]
        ))
        .await;
    let did = tg_delivery["data"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(tg_delivery["data"][0]["last_error_class"], "permanent");
    let (s, b) = env
        .admin
        .post(&format!("/omni/deliveries/{did}/retry"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    // Facebook recovers; its channel back-off is cleared by waiting it out via the API: disable+enable.
    p.fb.set_outage(None);
    let (s, _) = env
        .admin
        .post(&format!("/omni/deliveries/{did}/retry"), json!({}))
        .await;
    assert_eq!(
        s,
        StatusCode::CONFLICT,
        "a queued delivery cannot be retried"
    );
    let ok = wait_until(Duration::from_secs(10), || async {
        p.tg.messages().len() == 1
    })
    .await;
    assert!(ok.is_some());
    env.cleanup().await;
}

// ------------------------------------------------------------ permissions

#[tokio::test(flavor = "multi_thread")]
async fn permissions_and_agents() {
    let p = Platforms::start().await;
    let env = Env::with_options(p.options(false)).await;
    let channels = connect_all(&env, &p).await;

    // Anonymous: 401 everywhere. A role without omni permissions: 403.
    for path in [
        "/omni/status",
        "/omni/channels",
        "/omni/posts",
        "/omni/deliveries",
    ] {
        let (s, _) = env.anon.get(path).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{path}");
    }
    let plain_role = env.role("plain").await;
    let (_, plain) = env.user("plain", Some(&plain_role)).await;
    for path in [
        "/omni/status",
        "/omni/channels",
        "/omni/posts",
        "/omni/deliveries",
    ] {
        let (s, b) = plain.get(path).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{path}: {b}");
    }
    let (s, _) = plain
        .post("/omni/posts", json!({"body": "x", "channel_ids": channels}))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // A publisher may approve but not manage channels; channel permissions are separate.
    let publisher_role = role_with(
        &env,
        "publisher",
        json!([
            {"collection": "ochna_omni_publish", "action": "update"},
            {"collection": "ochna_omni_posts", "action": "create"},
            {"collection": "ochna_omni_posts", "action": "read"},
            {"collection": "ochna_omni_posts", "action": "update"},
            {"collection": "ochna_omni_channels", "action": "read"},
        ]),
    )
    .await;
    let (publisher_id, publisher) = env.user("pub", Some(&publisher_role)).await;
    let (s, b) = publisher.get("/omni/channels").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, _) = publisher
        .post("/omni/channels", p.channel_bodies()[0].clone())
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = publisher
        .delete(&format!("/omni/channels/{}", channels[0]))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // `approve: true` at creation needs the ability: refused outright for an editor.
    let editor_role = role_with(
        &env,
        "ed",
        json!([{"collection": "ochna_omni_posts", "action": "create"}]),
    )
    .await;
    let (_, editor) = env.user("ed", Some(&editor_role)).await;
    let (s, _) = editor
        .post(
            "/omni/posts",
            json!({"body": "x", "channel_ids": channels, "approve": true}),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (_, all) = env.admin.get("/omni/posts").await;
    assert!(
        all["data"].as_array().unwrap().is_empty(),
        "nothing was created by the refused request"
    );
    // An editor with no read permission still sees the id of what they created, nothing else.
    let (s, b) = editor
        .post(
            "/omni/posts",
            json!({"body": "proposal", "channel_ids": channels}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let proposal = b["data"]["id"].as_str().unwrap().to_string();
    let (s, _) = editor.get(&format!("/omni/posts/{proposal}")).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = editor
        .post(&format!("/omni/posts/{proposal}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Agents: below publish autonomy they only propose, whatever their owner may do.
    let (s, b) = env
        .admin
        .post(
            "/agents",
            json!({"name": "Social bot", "owner_user_id": publisher_id, "autonomy_level": "edit"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let agent_id = b["data"]["id"].as_str().unwrap().to_string();
    let (_, t) = env
        .admin
        .post(&format!("/agents/{agent_id}/tokens"), json!({"name": "t"}))
        .await;
    let agent = Client::bearer(&env.node, t["data"]["token"].as_str().unwrap());
    let (s, b) = agent
        .post(
            "/omni/posts",
            json!({"body": "from the agent", "channel_ids": channels}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "an agent may propose: {b}");
    let agent_post = b["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(b["data"]["created_by"]["kind"], "agent");
    assert_eq!(b["data"]["created_by"]["on_behalf_of"], json!(publisher_id));
    let (s, b) = agent
        .post(&format!("/omni/posts/{agent_post}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{b}");
    let (s, _) = agent
        .post(
            "/omni/posts",
            json!({"body": "x", "channel_ids": channels, "approve": true}),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // the owner can approve what their agent proposed
    let (s, b) = publisher
        .post(&format!("/omni/posts/{agent_post}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    // an agent never manages channels
    let (s, _) = agent
        .post("/omni/channels", p.channel_bodies()[0].clone())
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // At publish autonomy the agent may approve (within its owner's rights).
    let (_, b) = env
        .admin
        .patch(
            &format!("/agents/{agent_id}"),
            json!({"autonomy_level": "publish"}),
        )
        .await;
    assert_eq!(b["data"]["autonomy_level"], "publish");
    let (s, b) = agent
        .post(
            "/omni/posts",
            json!({"body": "autonomous", "channel_ids": channels, "approve": true}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["status"], "approved");
    assert_eq!(b["data"]["approved_by"]["kind"], "agent");
    // ... but still never channels, even for an admin-owned agent with an admin cap role
    let admin_role = {
        let (s, b) = env
            .admin
            .post("/roles", json!({"name": "cap-admin", "admin_access": true}))
            .await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        b["data"]["id"].as_str().unwrap().to_string()
    };
    let (_, me) = env.admin.get("/users/me").await;
    let (_, b) = env
        .admin
        .post("/agents", json!({"name": "Admin bot", "owner_user_id": me["data"]["id"], "autonomy_level": "publish", "cap_role_id": admin_role}))
        .await;
    let admin_agent = b["data"]["id"].as_str().unwrap().to_string();
    let (_, t) = env
        .admin
        .post(
            &format!("/agents/{admin_agent}/tokens"),
            json!({"name": "t"}),
        )
        .await;
    let admin_bot = Client::bearer(&env.node, t["data"]["token"].as_str().unwrap());
    let (s, _) = admin_bot
        .post("/omni/channels", p.channel_bodies()[0].clone())
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = admin_bot.get("/omni/channels").await;
    assert_eq!(s, StatusCode::OK);

    // A paused agent can do nothing.
    env.admin
        .post(&format!("/agents/{agent_id}/pause"), json!({}))
        .await;
    let (s, _) = agent.get("/omni/posts").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_secret_key_omni_is_off() {
    let env = Env::new().await;
    let (s, b) = env.admin.get("/omni/status").await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{b}");
    assert_eq!(code(&b), "omni_disabled");
    let (s, _) = env.anon.get("/omni/status").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    env.cleanup().await;
}

// ------------------------------------------------------------ the channel API

#[tokio::test(flavor = "multi_thread")]
async fn channel_routes_validate_and_never_return_credentials() {
    let p = Platforms::start().await;
    let env = Env::with_options(p.options(false)).await;
    let [tg, ..] = p.channel_bodies();

    // wrong token: refused, nothing stored
    let mut bad = tg.clone();
    bad["credentials"]["bot_token"] = json!("999:WRONG-secret-token");
    let (s, b) = env.admin.post("/omni/channels", bad).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    assert_eq!(code(&b), "credentials_rejected");
    assert!(!b.to_string().contains("WRONG-secret-token"));
    // a secret placed in config is refused (config is stored in clear)
    let mut leaky = tg.clone();
    leaky["config"]["bot_token"] = json!(TG_TOKEN);
    let (s, b) = env.admin.post("/omni/channels", leaky).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!b.to_string().contains(TG_TOKEN));
    // unknown kind and unknown field
    let (s, _) = env
        .admin
        .post(
            "/omni/channels",
            json!({"kind": "myspace", "name": "x", "credentials": {}}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let mut extra = tg.clone();
    extra["surprise"] = json!(1);
    let (s, _) = env.admin.post("/omni/channels", extra).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    let (s, b) = env.admin.post("/omni/channels", tg.clone()).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let id = b["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(b["data"]["status"], "active");
    assert_eq!(b["data"]["account_label"], "@mock_bot -> Mock channel");
    let (s, _) = env.admin.post("/omni/channels", tg.clone()).await;
    assert_eq!(s, StatusCode::CONFLICT);

    // nothing secret in any representation
    let mut seen = vec![b.to_string()];
    seen.push(
        env.admin
            .get(&format!("/omni/channels/{id}"))
            .await
            .1
            .to_string(),
    );
    seen.push(env.admin.get("/omni/channels").await.1.to_string());
    seen.push(env.admin.get("/omni/status").await.1.to_string());
    let (s, patched) = env
        .admin
        .patch(
            &format!("/omni/channels/{id}"),
            json!({"name": "Renamed", "rate_per_minute": 10, "burst": 2}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{patched}");
    assert_eq!(patched["data"]["name"], "Renamed");
    assert_eq!(patched["data"]["rate_per_minute"], 10);
    seen.push(patched.to_string());
    let (s, v) = env
        .admin
        .post(&format!("/omni/channels/{id}/validate"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    seen.push(v.to_string());
    for text in seen {
        for secret in [TG_TOKEN, "SECRET", "ov1."] {
            assert!(!text.contains(secret), "{secret} leaked in {text}");
        }
    }
    let (s, _) = env
        .admin
        .patch(&format!("/omni/channels/{id}"), json!({}))
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "nothing to update");

    // the platform revokes the token: validate says so and flags the channel
    p.tg.set_outage(Some(Fault::AuthExpired));
    let (s, b) = env
        .admin
        .post(&format!("/omni/channels/{id}/validate"), json!({}))
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    let (_, ch) = env.admin.get(&format!("/omni/channels/{id}")).await;
    assert_eq!(ch["data"]["status"], "credentials_invalid");
    p.tg.set_outage(None);
    let (_, v) = env
        .admin
        .post(&format!("/omni/channels/{id}/validate"), json!({}))
        .await;
    assert_eq!(v["data"]["status"], "active");

    // unknown ids and malformed ids
    let (s, _) = env
        .admin
        .get(&format!("/omni/channels/{}", uuid::Uuid::new_v4()))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = env.admin.get("/omni/channels/not-a-uuid").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = env.admin.delete(&format!("/omni/channels/{id}")).await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // in the OpenAPI document
    let (_, doc) = env.admin.get("/openapi.json").await;
    for path in [
        "/omni/channels",
        "/omni/posts/{id}/approve",
        "/omni/deliveries/{id}/retry",
    ] {
        assert!(doc["paths"][path].is_object(), "{path}");
    }
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn post_routes_validate_and_manage_the_lifecycle() {
    let p = Platforms::start().await;
    let env = Env::with_options(p.options(false)).await;
    let channels = connect_all(&env, &p).await;
    let (s, b) = env
        .admin
        .post(
            "/omni/posts",
            json!({"body": "x".repeat(501), "channel_ids": [channels[2]]}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    assert!(b["error"]["message"].as_str().unwrap().contains("500"));
    let (s, _) = env
        .admin
        .post(
            "/omni/posts",
            json!({"body": "x", "channel_ids": channels, "approve": "yes"}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = env
        .admin
        .post(
            "/omni/posts",
            json!({"body": "x", "channel_ids": channels, "unknown": 1}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    let (_, b) = env
        .admin
        .post(
            "/omni/posts",
            json!({"body": "draft", "channel_ids": channels}),
        )
        .await;
    let id = b["data"]["id"].as_str().unwrap().to_string();
    let (s, b) = env
        .admin
        .patch(
            &format!("/omni/posts/{id}"),
            json!({"body": "edited", "title": "T"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["body"], "edited");
    let (s, b) = env
        .admin
        .post(&format!("/omni/posts/{id}/reject"), json!({"note": "no"}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "rejected");
    let (s, _) = env
        .admin
        .post(&format!("/omni/posts/{id}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::CONFLICT);

    let future = (chrono::Utc::now() + chrono::Duration::hours(3)).to_rfc3339();
    let (_, b) = env
        .admin
        .post(
            "/omni/posts",
            json!({"body": "later", "channel_ids": channels, "publish_at": future}),
        )
        .await;
    let id = b["data"]["id"].as_str().unwrap().to_string();
    let (s, b) = env
        .admin
        .post(&format!("/omni/posts/{id}/approve"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = env
        .admin
        .post(
            &format!("/omni/posts/{id}/schedule"),
            json!({"publish_at": null}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = env
        .admin
        .post(&format!("/omni/posts/{id}/cancel"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "cancelled");
    assert!(
        b["data"]["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["state"] == "cancelled")
    );
    let (s, b) = env.admin.get("/omni/status").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"]["worker"], false);
    assert_eq!(b["data"]["deliveries"]["cancelled"], 3);
    env.cleanup().await;
}

// ------------------------------------------------------------------ secrecy

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
    type Writer = LogBuffer;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn captured_logs() -> &'static LogBuffer {
    static LOGS: OnceLock<LogBuffer> = OnceLock::new();
    LOGS.get_or_init(|| {
        let buf = LogBuffer::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(buf.clone())
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        buf
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn credentials_never_reach_responses_logs_activity_or_errors() {
    let logs = captured_logs();
    let p = Platforms::start().await;
    let env = Env::with_options(p.options(true)).await;
    let channels = connect_all(&env, &p).await;

    // Drive every path that touches credentials, including failures that
    // echo a lot of detail: refused tokens, 5xx, dropped connections.
    p.tg.inject(Fault::ServerError(502));
    p.fb.inject(Fault::AcceptThenDrop);
    p.ms.inject(Fault::AuthExpired);
    let (_, b) = env
        .admin
        .post(
            "/omni/posts",
            json!({"body": "secrecy", "channel_ids": channels, "approve": true}),
        )
        .await;
    let post = b["data"]["id"].as_str().unwrap().to_string();
    wait_until(Duration::from_secs(5), || async {
        let (_, b) = env.admin.get(&format!("/omni/posts/{post}")).await;
        b["data"]["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["attempt"].as_i64() >= Some(1))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut bodies = vec![
        env.admin
            .get(&format!("/omni/posts/{post}"))
            .await
            .1
            .to_string(),
        env.admin.get("/omni/channels").await.1.to_string(),
        env.admin.get("/omni/deliveries").await.1.to_string(),
        env.admin.get("/omni/status").await.1.to_string(),
        env.admin.get("/activity?limit=200").await.1.to_string(),
    ];
    let (_, d) = env.admin.get("/omni/deliveries").await;
    for delivery in d["data"].as_array().unwrap() {
        let id = delivery["id"].as_str().unwrap();
        bodies.push(
            env.admin
                .get(&format!("/omni/deliveries/{id}"))
                .await
                .1
                .to_string(),
        );
    }
    for body in &bodies {
        for secret in [TG_TOKEN, FB_TOKEN, MS_TOKEN, "SECRET-"] {
            assert!(
                !body.contains(secret),
                "{secret} leaked into a response: {body}"
            );
        }
    }
    // Database: only the sealed envelope holds them, in no other column or table.
    let dump: Vec<(String,)> = sqlx::query_as(
        "SELECT t::text FROM (\
           SELECT c.id, c.name, c.config, c.account_label, c.last_error FROM ochna_omni_channels c) t \
         UNION ALL SELECT d::text FROM ochna_omni_deliveries d \
         UNION ALL SELECT a::text FROM ochna_omni_attempts a \
         UNION ALL SELECT p::text FROM ochna_omni_posts p \
         UNION ALL SELECT x::text FROM ochna_activity x",
    )
    .fetch_all(&env.db.pool(2).await)
    .await
    .unwrap();
    for (row,) in dump {
        for secret in [TG_TOKEN, FB_TOKEN, MS_TOKEN, "SECRET-"] {
            assert!(!row.contains(secret), "{secret} stored in clear: {row}");
        }
    }
    // Logs (at TRACE level, the harshest setting).
    let text = String::from_utf8_lossy(&logs.0.lock().unwrap()).to_string();
    assert!(text.len() > 1000, "the capture should have seen something");
    for secret in [
        TG_TOKEN,
        FB_TOKEN,
        MS_TOKEN,
        "SECRET-telegram",
        "SECRET-facebook",
        "SECRET-mastodon",
    ] {
        assert!(!text.contains(secret), "{secret} leaked into the logs");
    }
    env.cleanup().await;
}
