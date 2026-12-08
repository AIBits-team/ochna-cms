//! Test environment: a throw-away database, the three mock platforms and an
//! engine connected to them.

#![allow(dead_code)]

use std::time::Duration;

use ochna_audit::Actor;
use ochna_omni::{
    Caller, Media, NewChannel, NewPost, Omni, OmniConfig, Vault,
    testing::{MockFacebook, MockMastodon, MockTelegram},
};
use serde_json::json;
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

pub const KEY: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
pub const TG_TOKEN: &str = "123456:SECRET-telegram-bot-token";
pub const FB_TOKEN: &str = "EAAB-SECRET-facebook-page-token";
pub const MS_TOKEN: &str = "SECRET-mastodon-access-token";

const DEFAULT_TEST_URL: &str = "postgres://postgres@127.0.0.1:5433/ochna_test";

pub struct Db {
    admin: PgPool,
    pub name: String,
    pub url: String,
    pub pool: PgPool,
}

impl Db {
    pub async fn new() -> Db {
        let url = std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| DEFAULT_TEST_URL.into());
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap_or_else(|e| panic!("cannot connect to {url}: {e}"));
        let name = format!("ochna_omni_t_{}", Uuid::new_v4().simple());
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
            .execute(&admin)
            .await
            .unwrap();
        let base = url.rsplit_once('/').map(|(b, _)| b).unwrap_or(&url);
        let url = format!("{base}/{name}");
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect(&url)
            .await
            .unwrap();
        ochna_audit::migrate(&pool).await.unwrap();
        Db {
            admin,
            name,
            url,
            pool,
        }
    }

    /// Another pool, as another node would have.
    pub async fn pool(&self) -> PgPool {
        PgPoolOptions::new()
            .max_connections(8)
            .connect(&self.url)
            .await
            .unwrap()
    }

    pub async fn cleanup(self) {
        self.pool.close().await;
        let _ = sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)",
            self.name
        )))
        .execute(&self.admin)
        .await;
    }
}

pub fn admin() -> Caller {
    Caller {
        actor: Actor::user(Uuid::new_v4()),
        ip: None,
        can_approve: true,
    }
}

pub fn editor() -> Caller {
    Caller {
        actor: Actor::user(Uuid::new_v4()),
        ip: None,
        can_approve: false,
    }
}

pub struct Env {
    pub db: Db,
    pub omni: Omni,
    pub tg: MockTelegram,
    pub fb: MockFacebook,
    pub ms: MockMastodon,
    pub tg_ch: Uuid,
    pub fb_ch: Uuid,
    pub ms_ch: Uuid,
}

pub fn test_config(tg: &MockTelegram, fb: &MockFacebook) -> OmniConfig {
    OmniConfig {
        allow_insecure_urls: true,
        request_timeout: Duration::from_millis(800),
        media_poll_interval: Duration::from_millis(10),
        telegram_api_base: tg.base_url(),
        facebook_graph_base: fb.base_url(),
        facebook_api_version: "v25.0".into(),
        poll_interval: Duration::from_millis(100),
        ..Default::default()
    }
}

impl Env {
    pub async fn new() -> Env {
        Env::with(|_| {}).await
    }

    pub async fn with(adjust: impl FnOnce(&mut OmniConfig)) -> Env {
        let db = Db::new().await;
        let tg = MockTelegram::start(TG_TOKEN, "-1001234").await;
        let fb = MockFacebook::start("1122334455", FB_TOKEN, "v25.0").await;
        let ms = MockMastodon::start(MS_TOKEN).await;
        let mut cfg = test_config(&tg, &fb);
        adjust(&mut cfg);
        let omni = Omni::start(db.pool.clone(), Vault::new(KEY, []).unwrap(), cfg)
            .await
            .unwrap();
        // High rates: tests that exercise the limiter set their own.
        let tg_ch = omni
            .create_channel(
                &admin(),
                NewChannel {
                    kind: "telegram".into(),
                    name: "News on Telegram".into(),
                    config: json!({"chat_id": "-1001234"}),
                    credentials: json!({"bot_token": TG_TOKEN}),
                    rate_per_minute: Some(6000),
                    burst: Some(100),
                },
            )
            .await
            .unwrap()
            .id;
        let fb_ch = omni
            .create_channel(
                &admin(),
                NewChannel {
                    kind: "facebook".into(),
                    name: "Our Facebook Page".into(),
                    config: json!({"page_id": "1122334455"}),
                    credentials: json!({"page_access_token": FB_TOKEN}),
                    rate_per_minute: Some(6000),
                    burst: Some(100),
                },
            )
            .await
            .unwrap()
            .id;
        let ms_ch = omni
            .create_channel(
                &admin(),
                NewChannel {
                    kind: "mastodon".into(),
                    name: "Mastodon".into(),
                    config: json!({"instance_url": ms.base_url()}),
                    credentials: json!({"access_token": MS_TOKEN}),
                    rate_per_minute: Some(6000),
                    burst: Some(100),
                },
            )
            .await
            .unwrap()
            .id;
        Env {
            db,
            omni,
            tg,
            fb,
            ms,
            tg_ch,
            fb_ch,
            ms_ch,
        }
    }

    pub fn all(&self) -> Vec<Uuid> {
        vec![self.tg_ch, self.fb_ch, self.ms_ch]
    }

    /// Create (as an editor) and approve (as an approver) a post.
    pub async fn published_post(&self, channels: Vec<Uuid>, body: &str) -> Uuid {
        let id = self.pending_post(channels, body).await;
        self.omni.approve_post(&admin(), id, None).await.unwrap();
        id
    }

    pub async fn pending_post(&self, channels: Vec<Uuid>, body: &str) -> Uuid {
        self.omni
            .create_post(
                &editor(),
                NewPost {
                    body: body.into(),
                    channel_ids: channels,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .id
    }

    pub async fn post_with_image(&self, channels: Vec<Uuid>, body: &str) -> Uuid {
        let id = self
            .omni
            .create_post(
                &editor(),
                NewPost {
                    body: body.into(),
                    channel_ids: channels,
                    media: vec![Media {
                        url: self.ms.image_url(),
                        alt: Some("alt".into()),
                    }],
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .id;
        self.omni.approve_post(&admin(), id, None).await.unwrap();
        id
    }

    /// Make every waiting delivery due now and clear channel back-offs.
    pub async fn make_due(&self) {
        sqlx::query(
            "UPDATE ochna_omni_deliveries SET next_attempt_at = now() WHERE state = 'queued'",
        )
        .execute(&self.db.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE ochna_omni_channels SET backoff_until = NULL")
            .execute(&self.db.pool)
            .await
            .unwrap();
    }

    pub async fn delivery(&self, post: Uuid, channel: Uuid) -> ochna_omni::DeliveryDetail {
        let id: (Uuid,) = sqlx::query_as(
            "SELECT id FROM ochna_omni_deliveries WHERE post_id = $1 AND channel_id = $2",
        )
        .bind(post)
        .bind(channel)
        .fetch_one(&self.db.pool)
        .await
        .unwrap();
        self.omni.get_delivery(id.0).await.unwrap()
    }

    pub async fn cleanup(self) {
        let Env { db, omni, .. } = self;
        drop(omni);
        db.cleanup().await;
    }
}
