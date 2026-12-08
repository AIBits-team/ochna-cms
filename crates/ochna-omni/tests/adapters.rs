//! The three adapters against the mock platforms (no database).

use std::time::Duration;

use ochna_omni::{
    ChannelError, ErrorClass, Kind, Media, OmniConfig, PublishRequest, Transport,
    adapters::Adapters,
    testing::{Fault, MockFacebook, MockMastodon, MockTelegram},
};
use serde_json::json;

fn cfg(tg: Option<&MockTelegram>, fb: Option<&MockFacebook>) -> OmniConfig {
    let mut c = OmniConfig {
        allow_insecure_urls: true,
        request_timeout: Duration::from_millis(800),
        media_poll_interval: Duration::from_millis(10),
        ..Default::default()
    };
    if let Some(t) = tg {
        c.telegram_api_base = t.base_url();
    }
    if let Some(f) = fb {
        c.facebook_graph_base = f.base_url();
        c.facebook_api_version = "v25.0".into();
    }
    c
}

fn req(key: &str, text: &str) -> PublishRequest {
    PublishRequest {
        idempotency_key: key.into(),
        text: text.into(),
        link: None,
        media: vec![],
    }
}

fn err_text(e: &ChannelError) -> String {
    format!("{e} {e:?}")
}

// ------------------------------------------------------------------ telegram

async fn telegram() -> (MockTelegram, Box<dyn ochna_omni::Channel>) {
    let mock = MockTelegram::start("123456:SECRET-bot-token", "-1001234").await;
    let a = Adapters::new(&cfg(Some(&mock), None)).unwrap();
    let ch = a
        .build(
            Kind::Telegram,
            &json!({"chat_id": "-1001234"}),
            &json!({"bot_token": mock.token()}),
        )
        .unwrap();
    (mock, ch)
}

#[tokio::test]
async fn telegram_validates_publishes_and_deletes() {
    let (mock, ch) = telegram().await;
    let info = ch.validate_credentials().await.unwrap();
    assert!(info.display_name.contains("mock_bot"));

    let mut r = req("k1", "Hello world");
    r.link = Some("https://example.com/post".into());
    let p = ch.publish(&r).await.unwrap();
    assert_eq!(
        p.url.as_deref(),
        Some(&*format!("https://t.me/mock_channel/{}", p.external_id))
    );
    let msgs = mock.messages();
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        msgs[0].text.as_deref(),
        Some("Hello world\n\nhttps://example.com/post")
    );
    // plain text: no parse_mode is sent
    assert!(
        mock.requests_to("sendMessage")[0]
            .json()
            .get("parse_mode")
            .is_none()
    );

    let mut photo = req("k2", "A caption");
    photo.media = vec![Media {
        url: "https://img.example/a.png".into(),
        alt: None,
    }];
    ch.publish(&photo).await.unwrap();
    assert_eq!(
        mock.messages()[1].photo.as_deref(),
        Some("https://img.example/a.png")
    );
    assert_eq!(mock.messages()[1].caption.as_deref(), Some("A caption"));

    ch.delete(&p.external_id).await.unwrap();
    assert_eq!(mock.messages().len(), 1);
}

#[tokio::test]
async fn telegram_has_no_idempotency_so_a_repeat_duplicates() {
    let (mock, ch) = telegram().await;
    ch.publish(&req("same", "x")).await.unwrap();
    ch.publish(&req("same", "x")).await.unwrap();
    assert_eq!(mock.messages().len(), 2);
}

#[tokio::test]
async fn telegram_errors_are_classified() {
    let (mock, ch) = telegram().await;
    // too long: permanent
    let long = "x".repeat(4097);
    let e = ch.publish(&req("k", &long)).await.unwrap_err();
    assert_eq!(ch.classify_error(&e), ErrorClass::Permanent);
    // 429 with retry_after
    mock.inject(Fault::RateLimit(7));
    let e = ch.publish(&req("k", "x")).await.unwrap_err();
    assert_eq!(
        ch.classify_error(&e),
        ErrorClass::RateLimited {
            retry_after: Some(Duration::from_secs(7))
        }
    );
    // 5xx: retryable and the outcome is unknown
    mock.inject(Fault::ServerError(502));
    let e = ch.publish(&req("k", "x")).await.unwrap_err();
    assert_eq!(ch.classify_error(&e), ErrorClass::Retryable);
    assert!(e.outcome_unknown);
    // connection dropped after the post was created
    mock.inject(Fault::AcceptThenDrop);
    let e = ch.publish(&req("k", "dropped")).await.unwrap_err();
    assert_eq!(e.transport, Some(Transport::NoAnswer));
    assert!(e.outcome_unknown);
    assert_eq!(ch.classify_error(&e), ErrorClass::Retryable);
    assert_eq!(
        mock.messages().len(),
        1,
        "the dropped call did create the message"
    );
    // never answers: timeout, outcome unknown
    mock.inject(Fault::Hang);
    let e = ch.publish(&req("k", "x")).await.unwrap_err();
    assert_eq!(e.transport, Some(Transport::NoAnswer));
    assert!(e.outcome_unknown);
}

#[tokio::test]
async fn telegram_bad_token_is_credentials_invalid_and_never_echoed() {
    let mock = MockTelegram::start("123456:SECRET-bot-token", "-1001234").await;
    let a = Adapters::new(&cfg(Some(&mock), None)).unwrap();
    let ch = a
        .build(
            Kind::Telegram,
            &json!({"chat_id": "-1001234"}),
            &json!({"bot_token": "999:WRONG-token-value"}),
        )
        .unwrap();
    let e = ch.validate_credentials().await.unwrap_err();
    assert!(e.credentials_invalid);
    assert_eq!(ch.classify_error(&e), ErrorClass::Permanent);
    assert!(!err_text(&e).contains("WRONG-token-value"));
    // unknown chat
    let ch = a
        .build(
            Kind::Telegram,
            &json!({"chat_id": "42"}),
            &json!({"bot_token": mock.token()}),
        )
        .unwrap();
    let e = ch.validate_credentials().await.unwrap_err();
    assert!(e.message.contains("chat not found"));
    // nothing listens: connect error, nothing was sent
    mock.stop();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let e = ch.publish(&req("k", "x")).await.unwrap_err();
    assert_eq!(e.transport, Some(Transport::Connect));
    assert!(!e.outcome_unknown);
    assert!(!err_text(&e).contains("SECRET-bot-token"));
}

// ------------------------------------------------------------------ facebook

async fn facebook() -> (MockFacebook, Box<dyn ochna_omni::Channel>) {
    let mock = MockFacebook::start("1122334455", "EAAB-page-token-secret", "v25.0").await;
    let a = Adapters::new(&cfg(None, Some(&mock))).unwrap();
    let ch = a
        .build(
            Kind::Facebook,
            &json!({"page_id": "1122334455"}),
            &json!({"page_access_token": mock.token()}),
        )
        .unwrap();
    (mock, ch)
}

#[tokio::test]
async fn facebook_publishes_feed_and_photo_posts() {
    let (mock, ch) = facebook().await;
    assert_eq!(
        ch.validate_credentials().await.unwrap().display_name,
        "Mock Page"
    );
    let mut r = req("k", "Hello Page");
    r.link = Some("https://example.com/a".into());
    let p = ch.publish(&r).await.unwrap();
    assert!(p.external_id.starts_with("1122334455_"));
    assert_eq!(
        p.url,
        Some(format!("https://www.facebook.com/{}", p.external_id))
    );
    let sent = &mock.publish_requests()[0];
    assert!(sent.path.starts_with("/v25.0/1122334455/feed"));
    let form = sent.form();
    assert_eq!(form["message"], "Hello Page");
    assert_eq!(form["link"], "https://example.com/a");
    // the token is in the form body, never in the URL
    assert!(!sent.query.contains("token"));

    let mut photo = req("k2", "Look");
    photo.media = vec![Media {
        url: "https://img.example/b.jpg".into(),
        alt: None,
    }];
    let p2 = ch.publish(&photo).await.unwrap();
    assert!(p2.external_id.contains('_'), "post_id of the photo is used");
    assert_eq!(mock.posts().len(), 2);
    ch.delete(&p.external_id).await.unwrap();
    assert_eq!(mock.posts().len(), 1);
}

#[tokio::test]
async fn facebook_errors_follow_metas_codes() {
    let (mock, ch) = facebook().await;
    mock.inject(Fault::RateLimit(120));
    let e = ch.publish(&req("k", "x")).await.unwrap_err();
    assert_eq!(
        ch.classify_error(&e),
        ErrorClass::RateLimited {
            retry_after: Some(Duration::from_secs(120))
        }
    );
    mock.inject(Fault::ServerError(500));
    let e = ch.publish(&req("k", "x")).await.unwrap_err();
    assert_eq!(ch.classify_error(&e), ErrorClass::Retryable);
    assert!(e.outcome_unknown);
    mock.inject(Fault::Reject);
    let e = ch.publish(&req("k", "x")).await.unwrap_err();
    assert_eq!(ch.classify_error(&e), ErrorClass::Permanent);
    // expired token
    mock.expire_token();
    let e = ch.publish(&req("k", "x")).await.unwrap_err();
    assert!(e.credentials_invalid);
    assert!(!err_text(&e).contains("EAAB-page-token-secret"));
    // missing permission
    mock.set_token("EAAB-page-token-secret");
    mock.set_scopes(&["pages_read_engagement"]);
    let e = ch.publish(&req("k", "x")).await.unwrap_err();
    assert_eq!(ch.classify_error(&e), ErrorClass::Permanent);
    assert!(e.message.contains("pages_manage_posts"));
}

#[tokio::test]
async fn facebook_can_find_a_post_after_an_unknown_outcome() {
    let (mock, ch) = facebook().await;
    let before = chrono::Utc::now();
    mock.inject(Fault::AcceptThenDrop);
    let r = req("k", "Only once please");
    let e = ch.publish(&r).await.unwrap_err();
    assert!(e.outcome_unknown);
    let found = ch
        .find_existing(&r, before)
        .await
        .unwrap()
        .expect("the post exists");
    assert_eq!(mock.posts().len(), 1);
    assert_eq!(found.external_id, mock.posts()[0].id);
    // a different text is not found
    assert!(
        ch.find_existing(&req("k", "Something else"), before)
            .await
            .unwrap()
            .is_none()
    );
    // and a post older than `since` is not a match
    assert!(
        ch.find_existing(&r, before + chrono::Duration::minutes(30))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn facebook_duplicate_filter_is_a_permanent_error() {
    let (_mock, ch) = facebook().await;
    ch.publish(&req("a", "same text")).await.unwrap();
    let e = ch.publish(&req("b", "same text")).await.unwrap_err();
    assert_eq!(e.code.as_deref(), Some("506"));
    assert_eq!(ch.classify_error(&e), ErrorClass::Permanent);
}

// ------------------------------------------------------------------ mastodon

async fn mastodon() -> (MockMastodon, Box<dyn ochna_omni::Channel>) {
    let mock = MockMastodon::start("masto-access-token-secret").await;
    let a = Adapters::new(&cfg(None, None)).unwrap();
    let ch = a
        .build(
            Kind::Mastodon,
            &json!({"instance_url": mock.base_url(), "visibility": "unlisted"}),
            &json!({"access_token": mock.token()}),
        )
        .unwrap();
    (mock, ch)
}

#[tokio::test]
async fn mastodon_validates_and_learns_the_character_limit() {
    let (_mock, ch) = mastodon().await;
    let info = ch.validate_credentials().await.unwrap();
    assert_eq!(info.display_name, "@mockuser");
    assert_eq!(info.config["max_characters"], json!(500));
}

#[tokio::test]
async fn mastodon_idempotency_key_makes_a_repeat_safe() {
    let (mock, ch) = mastodon().await;
    let a = ch
        .publish(&req("ochna-1", "Hello fediverse"))
        .await
        .unwrap();
    let b = ch
        .publish(&req("ochna-1", "Hello fediverse"))
        .await
        .unwrap();
    assert_eq!(a, b);
    assert_eq!(mock.statuses().len(), 1);
    assert_eq!(mock.status_requests().len(), 2);
    assert_eq!(mock.statuses()[0].visibility, "unlisted");
    assert_eq!(
        mock.status_requests()[0].header("idempotency-key"),
        Some("ochna-1")
    );
    // another key is another post
    ch.publish(&req("ochna-2", "Hello fediverse"))
        .await
        .unwrap();
    assert_eq!(mock.statuses().len(), 2);
    // after an hour the key is forgotten (the engine accounts for that window)
    mock.expire_idempotency_keys();
    ch.publish(&req("ochna-1", "Hello fediverse"))
        .await
        .unwrap();
    assert_eq!(mock.statuses().len(), 3);
}

#[tokio::test]
async fn mastodon_survives_accept_then_drop_with_the_same_key() {
    let (mock, ch) = mastodon().await;
    mock.inject(Fault::AcceptThenDrop);
    let e = ch
        .publish(&req("ochna-k", "created but unanswered"))
        .await
        .unwrap_err();
    assert_eq!(e.transport, Some(Transport::NoAnswer));
    assert_eq!(ch.classify_error(&e), ErrorClass::Retryable);
    assert_eq!(mock.statuses().len(), 1);
    let p = ch
        .publish(&req("ochna-k", "created but unanswered"))
        .await
        .unwrap();
    assert_eq!(
        mock.statuses().len(),
        1,
        "the retry returned the first status"
    );
    assert_eq!(p.external_id, mock.statuses()[0].id);
}

#[tokio::test]
async fn mastodon_uploads_media_and_waits_for_processing() {
    let (mock, ch) = mastodon().await;
    mock.set_media_processing_polls(2);
    let mut r = req("ochna-m", "With a picture");
    r.media = vec![Media {
        url: mock.image_url(),
        alt: Some("a tiny square".into()),
    }];
    let p = ch.publish(&r).await.unwrap();
    assert!(p.url.unwrap().contains("/@mockuser/"));
    let media = mock.media();
    assert_eq!(media.len(), 1);
    assert_eq!(media[0].description.as_deref(), Some("a tiny square"));
    assert_eq!(mock.statuses()[0].media_ids, vec![media[0].id.clone()]);
    // not an image
    let mut bad = req("ochna-m2", "x");
    bad.media = vec![Media {
        url: format!("{}/_test/not-an-image", mock.base_url()),
        alt: None,
    }];
    let e = ch.publish(&bad).await.unwrap_err();
    assert_eq!(ch.classify_error(&e), ErrorClass::Permanent);
}

#[tokio::test]
async fn mastodon_errors_are_classified() {
    let (mock, ch) = mastodon().await;
    mock.inject(Fault::RateLimit(3));
    let e = ch.publish(&req("k", "x")).await.unwrap_err();
    assert_eq!(
        ch.classify_error(&e),
        ErrorClass::RateLimited {
            retry_after: Some(Duration::from_secs(3))
        }
    );
    mock.inject(Fault::ServerError(503));
    let e = ch.publish(&req("k", "x")).await.unwrap_err();
    assert_eq!(ch.classify_error(&e), ErrorClass::Retryable);
    let e = ch.publish(&req("k", &"x".repeat(501))).await.unwrap_err();
    assert_eq!(e.status, Some(422));
    assert_eq!(ch.classify_error(&e), ErrorClass::Permanent);
    mock.set_token("rotated");
    let e = ch.publish(&req("k", "x")).await.unwrap_err();
    assert!(e.credentials_invalid);
    assert!(!err_text(&e).contains("masto-access-token-secret"));
    // delete
    mock.set_token("masto-access-token-secret");
    let p = ch.publish(&req("del", "to delete")).await.unwrap();
    ch.delete(&p.external_id).await.unwrap();
    assert!(mock.statuses().is_empty());
}
