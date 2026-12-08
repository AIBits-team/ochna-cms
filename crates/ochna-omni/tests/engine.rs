//! The engine against a real PostgreSQL and the mock platforms.
//!
//! Needs `TEST_DATABASE_URL` (see `crates/scripts/test-pg.sh`).

mod common;

use std::time::Duration;

use chrono::Utc;
use common::*;
use ochna_omni::{
    ChannelPatch, DeliveryFilter, NewPost, Omni, OmniError, Paging, PostFilter, Vault,
    testing::Fault,
};
use serde_json::json;
use uuid::Uuid;

async fn state_of(env: &Env, post: Uuid, channel: Uuid) -> String {
    env.delivery(post, channel).await.delivery.state
}

// -------------------------------------------------------------- exit gate

#[tokio::test]
async fn one_scheduled_post_is_delivered_once_to_each_platform() {
    let env = Env::new().await;
    let editor = editor();
    let approver = admin();
    let publish_at = Utc::now() + chrono::Duration::seconds(2);
    let post = env
        .omni
        .create_post(
            &editor,
            NewPost {
                title: Some("Launch".into()),
                body: "We launched the new site".into(),
                link: Some("https://example.com/launch".into()),
                channel_ids: env.all(),
                publish_at: Some(publish_at),
                source_collection: Some("articles".into()),
                source_item: Some(Uuid::new_v4().to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(post.status, "pending_approval");

    // Nothing is queued before the approval, and the editor cannot approve.
    assert!(matches!(
        env.omni.approve_post(&editor, post.id, None).await,
        Err(OmniError::Forbidden(_))
    ));
    assert_eq!(env.omni.tick("node-1").await.unwrap(), 0);
    assert!(
        env.omni
            .list_deliveries(&Default::default(), Paging::default())
            .await
            .unwrap()
            .is_empty()
    );

    let approved = env
        .omni
        .approve_post(&approver, post.id, Some("looks good".into()))
        .await
        .unwrap();
    assert_eq!(approved.post.status, "approved");
    assert_eq!(approved.deliveries.len(), 3);
    assert!(approved.deliveries.iter().all(|d| d.state == "queued"));

    // Scheduled: not yet.
    assert_eq!(env.omni.tick("node-1").await.unwrap(), 0);
    assert!(env.tg.messages().is_empty());

    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert_eq!(env.omni.tick("node-1").await.unwrap(), 3);
    // Once more: nothing left to do, nothing is sent again.
    assert_eq!(env.omni.tick("node-1").await.unwrap(), 0);

    assert_eq!(env.tg.messages().len(), 1);
    assert_eq!(env.fb.posts().len(), 1);
    assert_eq!(env.ms.statuses().len(), 1);
    assert_eq!(
        env.tg.messages()[0].text.as_deref(),
        Some("We launched the new site\n\nhttps://example.com/launch")
    );

    let detail = env.omni.get_post(post.id).await.unwrap();
    for d in &detail.deliveries {
        assert_eq!(d.state, "sent");
        assert_eq!(d.attempt, 1);
        assert!(d.external_id.is_some() && d.external_url.is_some() && d.sent_at.is_some());
    }
    assert_eq!(
        detail.post.approved_by.as_ref().unwrap()["id"],
        json!(approver.actor.id)
    );

    // The result is in the activity log.
    let log = env
        .omni
        .audit()
        .list_activity(&Default::default(), ochna_audit::Page::default())
        .await
        .unwrap()
        .0;
    let actions: Vec<&str> = log.iter().map(|a| a.action.as_str()).collect();
    assert_eq!(
        actions
            .iter()
            .filter(|a| **a == "omni.delivery_sent")
            .count(),
        3
    );
    assert!(actions.contains(&"omni.post_approve") && actions.contains(&"omni.post_create"));
    assert!(
        actions
            .iter()
            .filter(|a| a.starts_with("omni.channel_create"))
            .count()
            == 3
    );
    env.cleanup().await;
}

// ------------------------------------------------- duplicates and retries

#[tokio::test]
async fn a_failed_attempt_is_retried_without_duplicating_anything() {
    let env = Env::new().await;
    env.tg.inject(Fault::ServerError(503)); // nothing created
    env.fb.inject(Fault::ServerError(503));
    env.ms.inject(Fault::ServerError(503));
    let post = env.published_post(env.all(), "retry me").await;
    assert_eq!(env.omni.tick("n").await.unwrap(), 3);
    for ch in env.all() {
        let d = env.delivery(post, ch).await;
        assert_eq!(
            d.delivery.state, "queued",
            "retryable errors keep the delivery"
        );
        assert_eq!(d.delivery.failures, 1);
        assert!(d.delivery.next_attempt_at > Utc::now(), "backoff applies");
    }
    // Not due yet: another pass does nothing.
    assert_eq!(env.omni.tick("n").await.unwrap(), 0);
    env.make_due().await;
    assert_eq!(env.omni.tick("n").await.unwrap(), 3);
    env.make_due().await;
    assert_eq!(env.omni.tick("n").await.unwrap(), 0);
    assert_eq!(env.tg.messages().len(), 1);
    assert_eq!(env.fb.posts().len(), 1);
    assert_eq!(env.ms.statuses().len(), 1);
    let d = env.delivery(post, env.ms_ch).await;
    assert_eq!(d.delivery.attempt, 2);
    assert_eq!(
        d.attempts
            .iter()
            .map(|a| a.outcome.as_str())
            .collect::<Vec<_>>(),
        ["retry", "sent"]
    );
    env.cleanup().await;
}

#[tokio::test]
async fn approving_twice_or_cancelling_never_creates_extra_deliveries() {
    let env = Env::new().await;
    let post = env.published_post(vec![env.tg_ch], "once").await;
    assert!(matches!(
        env.omni.approve_post(&admin(), post, None).await,
        Err(OmniError::Conflict(_))
    ));
    env.omni.tick("n").await.unwrap();
    env.omni.tick("n").await.unwrap();
    assert_eq!(env.tg.messages().len(), 1);
    assert_eq!(
        env.omni
            .list_deliveries(
                &DeliveryFilter {
                    post_id: Some(post),
                    ..Default::default()
                },
                Paging::default()
            )
            .await
            .unwrap()
            .len(),
        1
    );
    env.cleanup().await;
}

// -------------------------------------------------------------- the race

#[tokio::test]
async fn two_worker_nodes_never_take_the_same_delivery() {
    let env = Env::new().await;
    // A second node: its own pool and engine on the same database.
    let pool2 = env.db.pool().await;
    let omni2 = Omni::start(
        pool2,
        Vault::new(KEY, []).unwrap(),
        env.omni.config().clone(),
    )
    .await
    .unwrap();
    for i in 0..24 {
        env.published_post(vec![env.ms_ch, env.tg_ch], &format!("post number {i}"))
            .await;
    }
    let (a, b) = tokio::join!(env.omni.tick("node-a"), omni2.tick("node-b"));
    assert_eq!(
        a.unwrap() + b.unwrap(),
        48,
        "every delivery processed exactly once"
    );
    assert_eq!(env.ms.statuses().len(), 24);
    assert_eq!(
        env.ms.status_requests().len(),
        24,
        "no delivery was sent twice"
    );
    assert_eq!(env.tg.messages().len(), 24);
    assert_eq!(env.tg.requests_to("sendMessage").len(), 24);
    let (attempts,): (i64,) =
        sqlx::query_as("SELECT max(attempt)::bigint FROM ochna_omni_deliveries")
            .fetch_one(&env.db.pool)
            .await
            .unwrap();
    assert_eq!(attempts, 1);
    env.cleanup().await;
}

#[tokio::test]
async fn claiming_is_exclusive_even_for_one_delivery() {
    let env = Env::new().await;
    env.published_post(vec![env.ms_ch], "only one worker may win")
        .await;
    let pool2 = env.db.pool().await;
    let omni2 = Omni::start(
        pool2,
        Vault::new(KEY, []).unwrap(),
        env.omni.config().clone(),
    )
    .await
    .unwrap();
    let (a, b) = tokio::join!(env.omni.claim_next("a"), omni2.claim_next("b"));
    let won = [a.unwrap(), b.unwrap()].into_iter().flatten().count();
    assert_eq!(won, 1);
    env.cleanup().await;
}

// ------------------------------------------------------- outage and limits

#[tokio::test]
async fn an_outage_delays_only_that_platform() {
    let env = Env::new().await;
    env.tg.set_outage(Some(Fault::ServerError(503)));
    let first = env.published_post(env.all(), "during the outage").await;
    env.omni.tick("n").await.unwrap();
    assert_eq!(env.fb.posts().len(), 1);
    assert_eq!(env.ms.statuses().len(), 1);
    assert!(env.tg.messages().is_empty());
    assert_eq!(state_of(&env, first, env.tg_ch).await, "queued");
    assert_eq!(state_of(&env, first, env.fb_ch).await, "sent");

    // A later post: Facebook and Mastodon go out at once, Telegram waits
    // for the channel's back-off without being tried.
    let second = env.published_post(env.all(), "second post").await;
    let requests_before = env.tg.requests().len();
    env.omni.tick("n").await.unwrap();
    assert_eq!(env.fb.posts().len(), 2);
    assert_eq!(env.ms.statuses().len(), 2);
    assert_eq!(
        env.tg.requests().len(),
        requests_before,
        "the failing channel is left alone"
    );
    assert_eq!(state_of(&env, second, env.tg_ch).await, "queued");

    // The platform recovers: both Telegram posts arrive, once.
    env.tg.set_outage(None);
    env.make_due().await;
    env.omni.tick("n").await.unwrap();
    assert_eq!(env.tg.messages().len(), 2);
    assert_eq!(state_of(&env, first, env.tg_ch).await, "sent");
    let ch = env.omni.get_channel(env.tg_ch).await.unwrap();
    assert_eq!(ch.consecutive_failures, 0);
    assert!(ch.backoff_until.is_none());
    env.cleanup().await;
}

#[tokio::test]
async fn a_platform_rate_limit_backs_off_the_channel_and_does_not_burn_attempts() {
    let env = Env::new().await;
    env.tg.inject(Fault::RateLimit(2));
    let p1 = env.published_post(vec![env.tg_ch], "first").await;
    let p2 = env.published_post(vec![env.tg_ch], "second").await;
    assert_eq!(
        env.omni.tick("n").await.unwrap(),
        1,
        "one call hits the limit"
    );
    let d = env.delivery(p1, env.tg_ch).await;
    assert_eq!(d.delivery.state, "queued");
    assert_eq!(
        d.delivery.failures, 0,
        "a rate limit answer is not a failure"
    );
    assert_eq!(d.attempts.last().unwrap().outcome, "rate_limited");
    let delay = (d.delivery.next_attempt_at - Utc::now()).num_milliseconds();
    assert!(
        (500..=2500).contains(&delay),
        "waits the platform's retry_after, got {delay} ms"
    );
    // The whole channel waits: the second post is not even tried.
    assert_eq!(env.omni.tick("n").await.unwrap(), 0);
    assert_eq!(env.tg.requests_to("sendMessage").len(), 1);
    tokio::time::sleep(Duration::from_millis(2300)).await;
    assert_eq!(env.omni.tick("n").await.unwrap(), 2);
    assert_eq!(env.tg.messages().len(), 2);
    assert_eq!(state_of(&env, p2, env.tg_ch).await, "sent");
    env.cleanup().await;
}

#[tokio::test]
async fn the_per_channel_limiter_spaces_out_attempts() {
    let env = Env::new().await;
    env.omni
        .update_channel(
            &admin(),
            env.tg_ch,
            ChannelPatch {
                rate_per_minute: Some(60),
                burst: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    for i in 0..3 {
        env.published_post(vec![env.tg_ch], &format!("paced {i}"))
            .await;
    }
    // The bucket was full (it starts full and burst was lowered): one goes out.
    assert_eq!(env.omni.tick("n").await.unwrap(), 1);
    assert_eq!(env.omni.tick("n").await.unwrap(), 0, "the bucket is empty");
    assert_eq!(env.tg.messages().len(), 1);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(env.omni.tick("n").await.unwrap(), 1);
    assert_eq!(env.tg.messages().len(), 2);
    // Other channels are not slowed by it.
    let other = env.published_post(vec![env.ms_ch], "unaffected").await;
    assert_eq!(env.omni.tick("n").await.unwrap(), 1);
    assert_eq!(state_of(&env, other, env.ms_ch).await, "sent");
    env.cleanup().await;
}

// ------------------------------------------------------------- failures

#[tokio::test]
async fn a_permanent_failure_is_recorded_and_does_not_affect_the_others() {
    let env = Env::new().await;
    env.tg.inject(Fault::Reject);
    let post = env.published_post(env.all(), "bad for telegram").await;
    env.omni.tick("n").await.unwrap();
    let d = env.delivery(post, env.tg_ch).await;
    assert_eq!(d.delivery.state, "failed");
    assert_eq!(d.delivery.last_error_class.as_deref(), Some("permanent"));
    assert!(
        d.delivery
            .last_error
            .unwrap()
            .contains("can't parse entities")
    );
    assert_eq!(d.attempts.len(), 1);
    assert_eq!(d.attempts[0].outcome, "failed");
    assert_eq!(d.attempts[0].http_status, Some(400));
    assert_eq!(state_of(&env, post, env.fb_ch).await, "sent");
    assert_eq!(state_of(&env, post, env.ms_ch).await, "sent");
    let log = env
        .omni
        .audit()
        .list_activity(&Default::default(), ochna_audit::Page::default())
        .await
        .unwrap()
        .0;
    assert!(
        log.iter()
            .any(|a| a.action == "omni.delivery_failed" && a.summary["class"] == "permanent")
    );

    // A person retries it (the failure was not ambiguous) and it goes out.
    let retried = env
        .omni
        .retry_delivery(&admin(), d.delivery.id, false)
        .await
        .unwrap();
    assert_eq!(retried.delivery.state, "queued");
    env.omni.tick("n").await.unwrap();
    assert_eq!(state_of(&env, post, env.tg_ch).await, "sent");
    assert_eq!(env.tg.messages().len(), 1);
    // a sent delivery cannot be retried
    assert!(matches!(
        env.omni
            .retry_delivery(&admin(), d.delivery.id, false)
            .await,
        Err(OmniError::Conflict(_))
    ));
    env.cleanup().await;
}

#[tokio::test]
async fn retries_end_after_the_attempt_limit() {
    let env = Env::with(|c| c.max_attempts = 3).await;
    env.ms.set_outage(Some(Fault::ServerError(500)));
    let post = env.published_post(vec![env.ms_ch], "never works").await;
    for _ in 0..3 {
        env.omni.tick("n").await.unwrap();
        env.make_due().await;
    }
    let d = env.delivery(post, env.ms_ch).await;
    assert_eq!(d.delivery.state, "failed");
    assert_eq!(
        d.delivery.last_error_class.as_deref(),
        Some("retries_exhausted")
    );
    assert_eq!(d.delivery.attempt, 3);
    assert_eq!(env.ms.status_requests().len(), 3);
    env.cleanup().await;
}

#[tokio::test]
async fn a_stale_delivery_is_not_published() {
    let env = Env::new().await;
    let post = env.published_post(vec![env.tg_ch], "too late").await;
    sqlx::query("UPDATE ochna_omni_deliveries SET deadline = now() - interval '1 minute'")
        .execute(&env.db.pool)
        .await
        .unwrap();
    env.omni.tick("n").await.unwrap();
    let d = env.delivery(post, env.tg_ch).await;
    assert_eq!(d.delivery.state, "failed");
    assert_eq!(d.delivery.last_error_class.as_deref(), Some("expired"));
    assert!(env.tg.requests_to("sendMessage").is_empty());
    env.cleanup().await;
}

#[tokio::test]
async fn rejected_credentials_hold_deliveries_until_they_are_replaced() {
    let env = Env::new().await;
    env.fb.expire_token();
    let post = env
        .published_post(vec![env.fb_ch], "waits for a new token")
        .await;
    env.omni.tick("n").await.unwrap();
    let d = env.delivery(post, env.fb_ch).await;
    assert_eq!(
        d.delivery.state, "queued",
        "not failed: nothing was wrong with the post"
    );
    assert_eq!(d.delivery.failures, 0);
    let ch = env.omni.get_channel(env.fb_ch).await.unwrap();
    assert_eq!(ch.status, "credentials_invalid");
    assert!(!ch.last_error.unwrap().contains(FB_TOKEN));
    assert_eq!(
        env.omni.tick("n").await.unwrap(),
        0,
        "no attempts while the channel needs attention"
    );

    // Replacing the token validates it first.
    let bad = env
        .omni
        .update_channel(
            &admin(),
            env.fb_ch,
            ChannelPatch {
                credentials: Some(json!({"page_access_token": "still-wrong-token"})),
                ..Default::default()
            },
        )
        .await;
    assert!(matches!(bad, Err(OmniError::Credentials(_))));
    env.fb.set_token("EAAB-new-token-value");
    let ch = env
        .omni
        .update_channel(
            &admin(),
            env.fb_ch,
            ChannelPatch {
                credentials: Some(json!({"page_access_token": "EAAB-new-token-value"})),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(ch.status, "active");
    env.make_due().await;
    env.omni.tick("n").await.unwrap();
    assert_eq!(state_of(&env, post, env.fb_ch).await, "sent");
    assert_eq!(env.fb.posts().len(), 1);
    env.cleanup().await;
}

// ------------------------------------------------- crashes and the window

#[tokio::test]
async fn accepted_but_connection_dropped_mastodon_is_deduplicated_by_the_key() {
    let env = Env::new().await;
    env.ms.inject(Fault::AcceptThenDrop);
    let post = env
        .published_post(vec![env.ms_ch], "created, answer lost")
        .await;
    env.omni.tick("n").await.unwrap();
    let d = env.delivery(post, env.ms_ch).await;
    assert_eq!(d.delivery.state, "queued");
    assert!(d.delivery.ambiguous);
    assert_eq!(env.ms.statuses().len(), 1);
    env.make_due().await;
    env.omni.tick("n").await.unwrap();
    let d = env.delivery(post, env.ms_ch).await;
    assert_eq!(d.delivery.state, "sent");
    assert!(!d.delivery.ambiguous);
    assert_eq!(
        env.ms.statuses().len(),
        1,
        "same Idempotency-Key, same status"
    );
    assert_eq!(env.ms.status_requests().len(), 2);
    assert_eq!(
        d.delivery.external_id.as_deref(),
        Some(env.ms.statuses()[0].id.as_str())
    );
    let keys: Vec<_> = env
        .ms
        .status_requests()
        .iter()
        .map(|r| r.header("idempotency-key").map(str::to_string))
        .collect();
    assert_eq!(keys[0], keys[1]);
    assert_eq!(keys[0].as_deref(), Some(&*d.delivery.idempotency_key));
    env.cleanup().await;
}

#[tokio::test]
async fn accepted_but_connection_dropped_facebook_is_found_not_reposted() {
    let env = Env::new().await;
    env.fb.set_duplicate_filter(false); // so only our own logic can prevent the duplicate
    env.fb.inject(Fault::AcceptThenDrop);
    let post = env
        .published_post(vec![env.fb_ch], "created, answer lost")
        .await;
    env.omni.tick("n").await.unwrap();
    assert!(env.delivery(post, env.fb_ch).await.delivery.ambiguous);
    env.make_due().await;
    env.omni.tick("n").await.unwrap();
    let d = env.delivery(post, env.fb_ch).await;
    assert_eq!(d.delivery.state, "sent");
    assert_eq!(env.fb.posts().len(), 1);
    assert_eq!(
        env.fb.publish_requests().len(),
        1,
        "the second attempt only looked"
    );
    assert_eq!(d.attempts.last().unwrap().outcome, "recovered");
    assert_eq!(
        d.delivery.external_id.as_deref(),
        Some(env.fb.posts()[0].id.as_str())
    );

    // When the post is not there, the retry publishes it.
    env.fb.inject(Fault::DropWithoutProcessing);
    let post2 = env.published_post(vec![env.fb_ch], "never arrived").await;
    env.omni.tick("n").await.unwrap();
    env.make_due().await;
    env.omni.tick("n").await.unwrap();
    assert_eq!(state_of(&env, post2, env.fb_ch).await, "sent");
    assert_eq!(env.fb.posts().len(), 2);
    env.cleanup().await;
}

#[tokio::test]
async fn telegram_cannot_tell_so_an_unknown_outcome_waits_for_a_person() {
    let env = Env::new().await;
    env.tg.inject(Fault::AcceptThenDrop);
    let post = env
        .published_post(vec![env.tg_ch], "created, answer lost")
        .await;
    env.omni.tick("n").await.unwrap();
    assert!(env.delivery(post, env.tg_ch).await.delivery.ambiguous);
    env.make_due().await;
    env.omni.tick("n").await.unwrap();
    let d = env.delivery(post, env.tg_ch).await;
    assert_eq!(d.delivery.state, "failed");
    assert_eq!(
        d.delivery.last_error_class.as_deref(),
        Some("outcome_unknown")
    );
    assert_eq!(env.tg.messages().len(), 1, "nothing was sent a second time");
    assert_eq!(env.tg.requests_to("sendMessage").len(), 1);

    // Retrying without confirmation is refused; with it, a duplicate may result.
    let refused = env
        .omni
        .retry_delivery(&admin(), d.delivery.id, false)
        .await;
    assert!(matches!(refused, Err(OmniError::Conflict(m)) if m.contains("outcome unknown")));
    env.omni
        .retry_delivery(&admin(), d.delivery.id, true)
        .await
        .unwrap();
    env.omni.tick("n").await.unwrap();
    assert_eq!(
        env.tg.messages().len(),
        2,
        "the person accepted the duplicate risk"
    );
    env.cleanup().await;
}

#[tokio::test]
async fn telegram_can_be_configured_to_retry_blindly() {
    let env = Env::new().await;
    env.omni
        .update_channel(
            &admin(),
            env.tg_ch,
            ChannelPatch {
                config: Some(json!({"chat_id": "-1001234", "retry_unknown_outcome": true})),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    env.tg.inject(Fault::DropWithoutProcessing);
    let post = env.published_post(vec![env.tg_ch], "retry blindly").await;
    env.omni.tick("n").await.unwrap();
    env.make_due().await;
    env.omni.tick("n").await.unwrap();
    assert_eq!(state_of(&env, post, env.tg_ch).await, "sent");
    assert_eq!(env.tg.messages().len(), 1);
    env.cleanup().await;
}

#[tokio::test]
async fn a_worker_that_dies_after_claiming_is_recovered_without_duplicates() {
    let env = Env::new().await;
    let post = env
        .published_post(env.all(), "the node died mid-flight")
        .await;
    // Three workers claim and then "crash" before calling anything.
    for _ in 0..3 {
        assert!(env.omni.claim_next("dead-node").await.unwrap().is_some());
    }
    assert!(env.omni.claim_next("dead-node").await.unwrap().is_none());
    assert_eq!(
        env.omni.tick("live-node").await.unwrap(),
        0,
        "leases are still held"
    );
    sqlx::query("UPDATE ochna_omni_deliveries SET locked_until = now() - interval '1 second'")
        .execute(&env.db.pool)
        .await
        .unwrap();
    env.omni.tick("live-node").await.unwrap();
    // Mastodon: same key. Facebook: looked up, not found, published. Telegram:
    // cannot be sure the dead worker did not send, so a person decides.
    assert_eq!(state_of(&env, post, env.ms_ch).await, "sent");
    assert_eq!(state_of(&env, post, env.fb_ch).await, "sent");
    let tg = env.delivery(post, env.tg_ch).await;
    assert_eq!(tg.delivery.state, "failed");
    assert_eq!(
        tg.delivery.last_error_class.as_deref(),
        Some("outcome_unknown")
    );
    assert_eq!(env.ms.statuses().len(), 1);
    assert_eq!(env.fb.posts().len(), 1);
    assert!(env.tg.messages().is_empty());
    assert!(tg.attempts.iter().any(|a| a.outcome == "unknown_outcome"));
    env.cleanup().await;
}

#[tokio::test]
async fn mastodon_does_not_retry_blindly_after_the_key_window() {
    let env = Env::new().await;
    let post = env
        .published_post(vec![env.ms_ch], "too old to be sure")
        .await;
    env.omni.claim_next("dead").await.unwrap().unwrap();
    sqlx::query("UPDATE ochna_omni_deliveries SET locked_until = now() - interval '1 second'")
        .execute(&env.db.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE ochna_omni_attempts SET started_at = now() - interval '2 hours'")
        .execute(&env.db.pool)
        .await
        .unwrap();
    env.omni.tick("n").await.unwrap();
    let d = env.delivery(post, env.ms_ch).await;
    assert_eq!(d.delivery.state, "failed");
    assert_eq!(
        d.delivery.last_error_class.as_deref(),
        Some("outcome_unknown")
    );
    assert!(env.ms.status_requests().is_empty());
    env.cleanup().await;
}

// ----------------------------------------------------------- lifecycle

#[tokio::test]
async fn cancelling_stops_what_has_not_started() {
    let env = Env::new().await;
    let post = env.pending_post(env.all(), "never mind").await;
    let cancelled = env.omni.cancel_post(&editor(), post).await.unwrap();
    assert_eq!(cancelled.post.status, "cancelled");
    assert!(matches!(
        env.omni.approve_post(&admin(), post, None).await,
        Err(OmniError::Conflict(_))
    ));

    let post = env.published_post(env.all(), "changed my mind").await;
    let d = env.delivery(post, env.tg_ch).await.delivery.id;
    env.omni.cancel_delivery(&editor(), d).await.unwrap();
    assert_eq!(state_of(&env, post, env.tg_ch).await, "cancelled");
    env.omni.cancel_post(&editor(), post).await.unwrap();
    assert_eq!(env.omni.tick("n").await.unwrap(), 0);
    assert!(
        env.tg.messages().is_empty() && env.fb.posts().is_empty() && env.ms.statuses().is_empty()
    );
    env.cleanup().await;
}

#[tokio::test]
async fn rejecting_and_editing_and_rescheduling() {
    let env = Env::new().await;
    let post = env.pending_post(vec![env.tg_ch], "draft text").await;
    let edited = env
        .omni
        .update_post(
            &editor(),
            post,
            ochna_omni::PostPatch {
                body: Some("better text".into()),
                publish_at: Some(Some(Utc::now() + chrono::Duration::hours(2))),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(edited.body, "better text");
    let rejected = env
        .omni
        .reject_post(&admin(), post, Some("not now".into()))
        .await
        .unwrap();
    assert_eq!(rejected.status, "rejected");
    assert_eq!(rejected.decision_note.as_deref(), Some("not now"));
    assert!(matches!(
        env.omni
            .update_post(&editor(), post, Default::default())
            .await,
        Err(OmniError::Conflict(_))
    ));

    let post = env.pending_post(vec![env.tg_ch], "scheduled").await;
    env.omni
        .reschedule_post(
            &admin(),
            post,
            Some(Utc::now() + chrono::Duration::hours(1)),
        )
        .await
        .unwrap();
    let approved = env.omni.approve_post(&admin(), post, None).await.unwrap();
    assert!(approved.deliveries[0].next_attempt_at > Utc::now() + chrono::Duration::minutes(59));
    // after approval the approver can still move it
    env.omni
        .reschedule_post(&admin(), post, None)
        .await
        .unwrap();
    assert_eq!(env.omni.tick("n").await.unwrap(), 1);
    assert!(matches!(
        env.omni.reschedule_post(&editor(), post, None).await,
        Err(OmniError::Forbidden(_))
    ));
    env.cleanup().await;
}

#[tokio::test]
async fn unpublish_deletes_from_the_platform() {
    let env = Env::new().await;
    let post = env.published_post(env.all(), "to be removed").await;
    env.omni.tick("n").await.unwrap();
    for ch in env.all() {
        let id = env.delivery(post, ch).await.delivery.id;
        let d = env.omni.unpublish_delivery(&admin(), id).await.unwrap();
        assert!(d.delivery.unpublished_at.is_some());
        assert!(matches!(
            env.omni.unpublish_delivery(&admin(), id).await,
            Err(OmniError::Conflict(_))
        ));
    }
    assert!(
        env.tg.messages().is_empty() && env.fb.posts().is_empty() && env.ms.statuses().is_empty()
    );
    env.cleanup().await;
}

#[tokio::test]
async fn media_is_delivered_to_each_platform() {
    let env = Env::new().await;
    let post = env.post_with_image(env.all(), "a picture").await;
    env.omni.tick("n").await.unwrap();
    assert_eq!(
        env.tg.messages()[0].photo.as_deref(),
        Some(env.ms.image_url().as_str())
    );
    assert!(env.fb.posts()[0].photo_url.is_some());
    assert_eq!(env.ms.statuses()[0].media_ids.len(), 1);
    assert_eq!(state_of(&env, post, env.ms_ch).await, "sent");
    env.cleanup().await;
}

// ------------------------------------------------------------ validation

#[tokio::test]
async fn posts_are_validated_per_platform() {
    let env = Env::new().await;
    let make = |body: String, media: usize, channels: Vec<Uuid>| NewPost {
        body,
        channel_ids: channels,
        media: (0..media)
            .map(|_| ochna_omni::Media {
                url: env.ms.image_url(),
                alt: None,
            })
            .collect(),
        ..Default::default()
    };
    let invalid = |r: Result<ochna_omni::PostRecord, OmniError>| match r {
        Err(OmniError::Invalid(m)) => m,
        other => panic!("expected a validation error, got {other:?}"),
    };
    // Mastodon's 500 characters, Telegram's 4096
    assert!(
        invalid(
            env.omni
                .create_post(&editor(), make("x".repeat(501), 0, vec![env.ms_ch]))
                .await
        )
        .contains("500")
    );
    env.omni
        .create_post(
            &editor(),
            make("x".repeat(501), 0, vec![env.tg_ch, env.fb_ch]),
        )
        .await
        .unwrap();
    assert!(
        invalid(
            env.omni
                .create_post(&editor(), make("x".repeat(4097), 0, vec![env.tg_ch]))
                .await
        )
        .contains("4096")
    );
    // a caption is limited to 1024 on Telegram
    assert!(
        invalid(
            env.omni
                .create_post(&editor(), make("x".repeat(1100), 1, vec![env.tg_ch]))
                .await
        )
        .contains("1024")
    );
    // Telegram and Facebook take one image, Mastodon four
    assert!(
        invalid(
            env.omni
                .create_post(&editor(), make("x".into(), 2, vec![env.tg_ch]))
                .await
        )
        .contains("at most 1")
    );
    env.omni
        .create_post(&editor(), make("x".into(), 4, vec![env.ms_ch]))
        .await
        .unwrap();
    assert!(
        invalid(
            env.omni
                .create_post(&editor(), make("x".into(), 5, vec![env.ms_ch]))
                .await
        )
        .contains("at most 4")
    );
    // empty, unknown channel, duplicate channel, bad link, source half set
    assert!(
        invalid(
            env.omni
                .create_post(&editor(), make("".into(), 0, vec![env.ms_ch]))
                .await
        )
        .contains("needs a body")
    );
    assert!(
        invalid(
            env.omni
                .create_post(&editor(), make("x".into(), 0, vec![Uuid::new_v4()]))
                .await
        )
        .contains("does not exist")
    );
    assert!(
        invalid(
            env.omni
                .create_post(&editor(), make("x".into(), 0, vec![env.ms_ch, env.ms_ch]))
                .await
        )
        .contains("twice")
    );
    assert!(
        invalid(
            env.omni
                .create_post(&editor(), make("x".into(), 0, vec![]))
                .await
        )
        .contains("at least one")
    );
    let mut bad = make("x".into(), 0, vec![env.ms_ch]);
    bad.link = Some("javascript:alert(1)".into());
    assert!(invalid(env.omni.create_post(&editor(), bad).await).contains("link"));
    let mut half = make("x".into(), 0, vec![env.ms_ch]);
    half.source_collection = Some("articles".into());
    assert!(invalid(env.omni.create_post(&editor(), half).await).contains("go together"));
    // a post can be found by the CMS item it announces
    let item = Uuid::new_v4().to_string();
    let mut src = make("x".into(), 0, vec![env.ms_ch]);
    src.source_collection = Some("articles".into());
    src.source_item = Some(item.clone());
    env.omni.create_post(&editor(), src).await.unwrap();
    let found = env
        .omni
        .list_posts(
            &PostFilter {
                source_collection: Some("articles".into()),
                source_item: Some(item),
                ..Default::default()
            },
            Paging::default(),
        )
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    env.cleanup().await;
}

#[tokio::test]
async fn channels_are_validated_stored_encrypted_and_protected() {
    let env = Env::new().await;
    // wrong credentials are refused and nothing is stored
    let bad = env
        .omni
        .create_channel(
            &admin(),
            ochna_omni::NewChannel {
                kind: "telegram".into(),
                name: "bad".into(),
                config: json!({"chat_id": "-1001234"}),
                credentials: json!({"bot_token": "999:WRONG-token"}),
                rate_per_minute: None,
                burst: None,
            },
        )
        .await;
    assert!(matches!(bad, Err(OmniError::Credentials(m)) if !m.contains("WRONG-token")));
    assert_eq!(
        env.omni
            .list_channels(Paging::default())
            .await
            .unwrap()
            .len(),
        3
    );
    // a duplicate name
    let dup = env
        .omni
        .create_channel(
            &admin(),
            ochna_omni::NewChannel {
                kind: "telegram".into(),
                name: "news on telegram".into(),
                config: json!({"chat_id": "-1001234"}),
                credentials: json!({"bot_token": TG_TOKEN}),
                rate_per_minute: None,
                burst: None,
            },
        )
        .await;
    assert!(matches!(dup, Err(OmniError::Conflict(_))));
    // credentials are encrypted at rest, in no other column either
    let rows: Vec<(String, serde_json::Value)> =
        sqlx::query_as("SELECT credentials, config FROM ochna_omni_channels")
            .fetch_all(&env.db.pool)
            .await
            .unwrap();
    for (sealed, config) in rows {
        assert!(sealed.starts_with("ov1."));
        for secret in [TG_TOKEN, FB_TOKEN, MS_TOKEN] {
            assert!(!sealed.contains(secret) && !config.to_string().contains(secret));
        }
    }
    // the mastodon limit was learned from the instance
    let ms = env.omni.get_channel(env.ms_ch).await.unwrap();
    assert_eq!(ms.config["max_characters"], json!(500));
    assert_eq!(ms.account_label.as_deref(), Some("@mockuser"));
    // the API types have no credentials
    let dump =
        serde_json::to_string(&env.omni.list_channels(Paging::default()).await.unwrap()).unwrap();
    for secret in [TG_TOKEN, FB_TOKEN, MS_TOKEN, "ov1."] {
        assert!(!dump.contains(secret));
    }
    // a channel with history cannot be deleted, an unused one can
    env.published_post(vec![env.tg_ch], "history").await;
    assert!(matches!(
        env.omni.delete_channel(&admin(), env.tg_ch).await,
        Err(OmniError::Conflict(_))
    ));
    env.omni.delete_channel(&admin(), env.fb_ch).await.unwrap();
    assert!(matches!(
        env.omni.get_channel(env.fb_ch).await,
        Err(OmniError::NotFound(_))
    ));
    // a disabled channel is not used
    env.omni
        .update_channel(
            &admin(),
            env.tg_ch,
            ChannelPatch {
                status: Some("disabled".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(env.omni.tick("n").await.unwrap(), 0);
    env.cleanup().await;
}

#[tokio::test]
async fn credentials_survive_a_key_rotation() {
    let env = Env::new().await;
    let old_key = KEY;
    let new_key = "ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";
    // restart with the new key and the old one as previous: rows are re-sealed
    let omni2 = Omni::start(
        env.db.pool.clone(),
        Vault::new(new_key, [old_key]).unwrap(),
        env.omni.config().clone(),
    )
    .await
    .unwrap();
    let rows: Vec<(String,)> = sqlx::query_as("SELECT credentials FROM ochna_omni_channels")
        .fetch_all(&env.db.pool)
        .await
        .unwrap();
    let key_id = omni2.status().await.unwrap().vault_key_id;
    assert!(
        rows.iter()
            .all(|(c,)| c.starts_with(&format!("ov1.{key_id}.")))
    );
    let post = env.published_post(vec![env.ms_ch], "after rotation").await;
    omni2.tick("n").await.unwrap();
    assert_eq!(state_of(&env, post, env.ms_ch).await, "sent");
    // an engine with a key that cannot open the rows cannot publish, and the delivery waits
    let omni3 = Omni::start(
        env.db.pool.clone(),
        Vault::new(
            "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
            [],
        )
        .unwrap(),
        env.omni.config().clone(),
    )
    .await
    .unwrap();
    let post2 = env.published_post(vec![env.ms_ch], "wrong key").await;
    omni3.tick("n").await.unwrap();
    let d = env.delivery(post2, env.ms_ch).await;
    assert_eq!(d.delivery.state, "queued");
    assert_eq!(d.delivery.failures, 0);
    assert!(env.ms.statuses().len() == 1);
    env.cleanup().await;
}

#[tokio::test]
async fn the_background_worker_wakes_on_notify() {
    let env = Env::with(|c| c.poll_interval = Duration::from_secs(30)).await;
    let worker = env.omni.spawn_worker("bg".into());
    tokio::time::sleep(Duration::from_millis(300)).await; // let it LISTEN
    let post = env.published_post(env.all(), "woken by NOTIFY").await;
    for _ in 0..40 {
        if env.ms.statuses().len() == 1 && env.fb.posts().len() == 1 && env.tg.messages().len() == 1
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        env.ms.statuses().len(),
        1,
        "delivered long before the 30 s poll"
    );
    assert_eq!(state_of(&env, post, env.tg_ch).await, "sent");
    worker.shutdown().await;
    env.cleanup().await;
}
