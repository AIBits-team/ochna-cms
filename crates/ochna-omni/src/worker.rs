//! The delivery worker: claim, call the platform, record the result.
//!
//! Delivery protocol (ADR-014):
//!
//! 1. **Claim** (one transaction): pick a due `queued` delivery with
//!    `FOR UPDATE SKIP LOCKED`, take a token from its channel's bucket, set
//!    `state = 'sending'`, `attempt = attempt + 1`, a lease, and write an
//!    `attempts` row `started`. This is committed BEFORE the platform is
//!    called; the idempotency key was stored when the delivery was created.
//! 2. **Call** the platform with the key.
//! 3. **Record** the outcome fenced by `(state, attempt, locked_by)`.
//!
//! A worker that dies between 1 and 3 leaves a `sending` row whose lease
//! expires; [`Omni::reap`] returns it to `queued` marked `ambiguous` (the
//! platform may have accepted the post). An ambiguous delivery is resolved
//! before anything is sent again: by looking the post up (Facebook), by
//! repeating the call with the same idempotency key inside the platform's
//! window (Mastodon), or - when neither exists (Telegram) - by failing
//! with `outcome_unknown` so that a person decides.

use std::{sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use sqlx::{AssertSqlSafe, postgres::PgListener};
use tokio::{sync::Notify, task::JoinSet};
use uuid::Uuid;

use crate::{
    backoff::{bucket_wait, random_unit, rate_limit_delay, retry_delay},
    channel::{
        Channel, ChannelError, ErrorClass, Kind, Media, PublishRequest, Published, Transport,
    },
    error::{OmniError, Result},
    http::truncate,
    model::Claimed,
    service::{DELIVERIES_COLLECTION, NOTIFY_CHANNEL, Omni, actions},
};

fn secs_pg(d: Duration) -> f64 {
    d.as_secs_f64()
}

impl Omni {
    /// Return deliveries whose worker vanished to the queue as "outcome
    /// unknown" (or fail them when out of attempts). Returns how many.
    pub async fn reap(&self) -> Result<usize> {
        let mut tx = self.pool.begin().await?;
        let rows: Vec<(Uuid, Uuid, Uuid, i32, String)> = sqlx::query_as(
            "UPDATE ochna_omni_deliveries d SET \
               failures = failures + 1, \
               state = CASE WHEN failures + 1 >= max_attempts THEN 'failed' ELSE 'queued' END, \
               ambiguous = true, \
               first_ambiguous_at = COALESCE(first_ambiguous_at, \
                   (SELECT a.started_at FROM ochna_omni_attempts a \
                     WHERE a.delivery_id = d.id AND a.attempt = d.attempt ORDER BY a.id DESC LIMIT 1), now()), \
               next_attempt_at = now(), locked_by = NULL, locked_until = NULL, \
               last_error_class = 'lease_expired', \
               last_error = 'a worker took this delivery and did not report a result (crash or timeout); the post may have been published', \
               last_error_at = now(), updated_at = now() \
             WHERE state = 'sending' AND locked_until < now() \
             RETURNING id, post_id, channel_id, attempt, state",
        )
        .fetch_all(&mut *tx)
        .await?;
        for (id, post, channel, attempt, state) in &rows {
            sqlx::query(
                "UPDATE ochna_omni_attempts SET finished_at = now(), outcome = 'unknown_outcome', \
                 error_class = 'lease_expired', message = 'no result was recorded' \
                 WHERE delivery_id = $1 AND attempt = $2 AND outcome = 'started'",
            )
            .bind(id)
            .bind(attempt)
            .execute(&mut *tx)
            .await?;
            if state == "failed" {
                self.log(
                    &mut tx,
                    ochna_audit::Actor::system(),
                    None,
                    actions::DELIVERY_FAILED,
                    DELIVERIES_COLLECTION,
                    *id,
                    serde_json::json!({ "post": post, "channel": channel, "class": "lease_expired" }),
                )
                .await?;
            }
        }
        tx.commit().await?;
        if !rows.is_empty() {
            tracing::warn!(
                count = rows.len(),
                "recovered deliveries whose worker did not report a result"
            );
        }
        Ok(rows.len())
    }

    /// Take the next due delivery, or `None`. See the module documentation.
    pub async fn claim_next(&self, node: &str) -> Result<Option<Claimed>> {
        let mut tx = self.pool.begin().await?;
        let mut limited: Vec<Uuid> = Vec::new();
        for _ in 0..32 {
            let cand: Option<(Uuid, Uuid, Uuid, bool)> = sqlx::query_as(
                "SELECT d.id, d.post_id, d.channel_id, d.deadline < now() \
                 FROM ochna_omni_deliveries d JOIN ochna_omni_channels c ON c.id = d.channel_id \
                 WHERE d.state = 'queued' AND d.next_attempt_at <= now() AND c.status = 'active' \
                   AND (c.backoff_until IS NULL OR c.backoff_until <= now()) \
                   AND NOT (d.channel_id = ANY($1)) \
                 ORDER BY d.next_attempt_at, d.created_at \
                 FOR UPDATE OF d SKIP LOCKED LIMIT 1",
            )
            .bind(&limited)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((id, post_id, channel_id, expired)) = cand else {
                tx.commit().await?;
                return Ok(None);
            };
            if expired {
                sqlx::query(
                    "UPDATE ochna_omni_deliveries SET state = 'failed', last_error_class = 'expired', \
                     last_error = 'the scheduled time is too long ago; the post was not published', \
                     last_error_at = now(), updated_at = now() WHERE id = $1",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                self.log(
                    &mut tx,
                    ochna_audit::Actor::system(),
                    None,
                    actions::DELIVERY_FAILED,
                    DELIVERIES_COLLECTION,
                    id,
                    serde_json::json!({ "post": post_id, "channel": channel_id, "class": "expired" }),
                )
                .await?;
                continue;
            }
            // The channel's bucket, shared by every node (row lock). Never
            // wait for the lock: another claimer holds it, so that channel is
            // taken care of (and waiting here could deadlock two claimers
            // that lock channels in different orders).
            let locked: Option<(f64, i32)> = sqlx::query_as(
                "SELECT LEAST(burst::float8, bucket_tokens + GREATEST(0, EXTRACT(EPOCH FROM now() - bucket_updated_at)) \
                        * rate_per_minute / 60.0), rate_per_minute \
                 FROM ochna_omni_channels WHERE id = $1 FOR NO KEY UPDATE SKIP LOCKED",
            )
            .bind(channel_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((tokens, rate)) = locked else {
                limited.push(channel_id);
                continue;
            };
            // One call at a time per channel (across all nodes): a platform
            // limit or outage is seen by the next claim, and order is kept.
            let (busy,): (bool,) = sqlx::query_as(
                "SELECT EXISTS (SELECT 1 FROM ochna_omni_deliveries WHERE channel_id = $1 AND state = 'sending')",
            )
            .bind(channel_id)
            .fetch_one(&mut *tx)
            .await?;
            if busy {
                limited.push(channel_id);
                continue;
            }
            if tokens < 1.0 {
                sqlx::query(
                    "UPDATE ochna_omni_channels SET bucket_tokens = $2, bucket_updated_at = now() WHERE id = $1",
                )
                .bind(channel_id)
                .bind(tokens)
                .execute(&mut *tx)
                .await?;
                // Not before the bucket holds a token again.
                sqlx::query(
                    "UPDATE ochna_omni_deliveries SET next_attempt_at = now() + make_interval(secs => $2), \
                     updated_at = now() WHERE id = $1",
                )
                .bind(id)
                .bind(secs_pg(bucket_wait(tokens, rate)))
                .execute(&mut *tx)
                .await?;
                limited.push(channel_id);
                continue;
            }
            sqlx::query(
                "UPDATE ochna_omni_channels SET bucket_tokens = $2, bucket_updated_at = now() WHERE id = $1",
            )
            .bind(channel_id)
            .bind(tokens - 1.0)
            .execute(&mut *tx)
            .await?;
            let row: (i32, String, bool, Option<DateTime<Utc>>, DateTime<Utc>) = sqlx::query_as(
                "UPDATE ochna_omni_deliveries SET state = 'sending', attempt = attempt + 1, locked_by = $2, \
                 locked_until = now() + make_interval(secs => $3), updated_at = now() \
                 WHERE id = $1 RETURNING attempt, idempotency_key, ambiguous, first_ambiguous_at, now()",
            )
            .bind(id)
            .bind(node)
            .bind(secs_pg(self.cfg.lease))
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO ochna_omni_attempts (delivery_id, attempt, node, outcome) VALUES ($1, $2, $3, 'started')",
            )
            .bind(id)
            .bind(row.0)
            .bind(node)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(Some(Claimed {
                delivery_id: id,
                post_id,
                channel_id,
                attempt: row.0,
                node: node.to_string(),
                idempotency_key: row.1,
                ambiguous: row.2,
                first_ambiguous_at: row.3,
                started_at: row.4,
            }));
        }
        tx.commit().await?;
        Ok(None)
    }

    /// Run one claimed delivery to an outcome. Database errors are returned
    /// (the lease then recovers the row); platform errors are recorded.
    pub async fn process(&self, c: Claimed) -> Result<()> {
        let post: Option<(String, Option<String>, serde_json::Value)> =
            sqlx::query_as("SELECT body, link, media FROM ochna_omni_posts WHERE id = $1")
                .bind(c.post_id)
                .fetch_optional(&self.pool)
                .await?;
        let Some((body, link, media)) = post else {
            return self
                .fail_plain(&c, "permanent", "the post no longer exists")
                .await;
        };
        let request = PublishRequest {
            idempotency_key: c.idempotency_key.clone(),
            text: body,
            link,
            media: serde_json::from_value::<Vec<Media>>(media).unwrap_or_default(),
        };
        let channel = self.load_adapter(c.channel_id).await;
        let (adapter, retry_unknown) = match channel {
            Ok(x) => x,
            Err(OmniError::NotFound(_)) => {
                return self
                    .fail_plain(&c, "permanent", "the channel no longer exists")
                    .await;
            }
            Err(e) => {
                // A vault problem is the operator's, not the platform's: wait, keep the delivery.
                tracing::error!(delivery = %c.delivery_id, error = %e, "cannot prepare the channel");
                return self
                    .defer(&c, Duration::from_secs(300), "vault", &e.to_string())
                    .await;
            }
        };

        if c.ambiguous {
            match self
                .resolve_unknown(&c, adapter.as_ref(), &request, retry_unknown)
                .await?
            {
                Resolution::Done => return Ok(()),
                Resolution::Proceed => {}
            }
        }

        let call = tokio::time::timeout(self.cfg.lease / 2, adapter.publish(&request)).await;
        let result = match call {
            Ok(r) => r,
            Err(_) => Err(ChannelError {
                transport: Some(Transport::NoAnswer),
                outcome_unknown: true,
                ..ChannelError::new("the call did not finish in time")
            }),
        };
        match result {
            Ok(p) => self.finish_success(&c, &p, false).await,
            Err(e) => {
                let class = adapter.classify_error(&e);
                self.finish_failure(&c, &e, class).await
            }
        }
    }

    async fn load_adapter(&self, channel_id: Uuid) -> Result<(Box<dyn Channel>, bool)> {
        let (kind, config, sealed): (String, serde_json::Value, String) = sqlx::query_as(
            "SELECT kind, config, credentials FROM ochna_omni_channels WHERE id = $1",
        )
        .bind(channel_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(OmniError::NotFound("channel"))?;
        let kind =
            Kind::parse(&kind).ok_or_else(|| OmniError::Internal("unknown channel kind".into()))?;
        let creds = self.vault.open(channel_id, &sealed)?;
        let retry = config["retry_unknown_outcome"].as_bool().unwrap_or(false);
        Ok((self.adapters.build(kind, &config, &creds)?, retry))
    }

    /// An earlier attempt may have created the post: find out before sending.
    async fn resolve_unknown(
        &self,
        c: &Claimed,
        adapter: &dyn Channel,
        request: &PublishRequest,
        retry_unknown: bool,
    ) -> Result<Resolution> {
        let caps = adapter.capabilities();
        let since = c.first_ambiguous_at.unwrap_or(c.started_at);
        if caps.can_lookup {
            return match adapter.find_existing(request, since).await {
                Ok(Some(found)) => {
                    self.finish_success(c, &found, true).await?;
                    Ok(Resolution::Done)
                }
                Ok(None) => Ok(Resolution::Proceed),
                Err(e) => {
                    let class = adapter.classify_error(&e);
                    self.finish_failure(c, &e, class).await?;
                    Ok(Resolution::Done)
                }
            };
        }
        if let Some(window) = caps.idempotency_window {
            let age = (Utc::now() - since).to_std().unwrap_or_default();
            if age <= window {
                // Same key: the platform returns the first post if there was one.
                return Ok(Resolution::Proceed);
            }
            self.fail_unknown_outcome(
                c,
                "an earlier attempt may have published this post, and the platform no longer remembers the idempotency key",
            )
            .await?;
            return Ok(Resolution::Done);
        }
        if retry_unknown {
            return Ok(Resolution::Proceed);
        }
        self.fail_unknown_outcome(
            c,
            "an earlier attempt may have published this post and the platform cannot tell; check the platform, then retry with allow_duplicate if it is missing",
        )
        .await?;
        Ok(Resolution::Done)
    }

    // ------------------------------------------------------------ results

    async fn close_attempt(
        &self,
        conn: &mut sqlx::PgConnection,
        c: &Claimed,
        outcome: &str,
        status: Option<u16>,
        class: Option<&str>,
        message: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE ochna_omni_attempts SET finished_at = now(), outcome = $3, http_status = $4, \
             error_class = $5, message = $6 WHERE delivery_id = $1 AND attempt = $2 AND outcome = 'started'",
        )
        .bind(c.delivery_id)
        .bind(c.attempt)
        .bind(outcome)
        .bind(status.map(i32::from))
        .bind(class)
        .bind(message)
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Record a published post. Not fenced: the post exists, whoever owns the
    /// lease now.
    pub(crate) async fn finish_success(
        &self,
        c: &Claimed,
        p: &Published,
        recovered: bool,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE ochna_omni_deliveries SET state = 'sent', external_id = $2, external_url = $3, sent_at = now(), \
             locked_by = NULL, locked_until = NULL, ambiguous = false, last_error_class = NULL, last_error = NULL, \
             updated_at = now() WHERE id = $1 AND state <> 'sent'",
        )
        .bind(c.delivery_id)
        .bind(&p.external_id)
        .bind(&p.url)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated == 0 {
            // Another worker recorded a post for this delivery already: the
            // platform has two. Only possible when a lease expired during a call.
            tracing::error!(delivery = %c.delivery_id, "a delivery was published twice (lease expired during a call)");
            self.close_attempt(
                &mut tx,
                c,
                "duplicate_suspected",
                None,
                None,
                Some(&p.external_id),
            )
            .await?;
        } else {
            self.close_attempt(
                &mut tx,
                c,
                if recovered { "recovered" } else { "sent" },
                None,
                None,
                Some(&p.external_id),
            )
            .await?;
            self.log(
                &mut tx,
                ochna_audit::Actor::system(),
                None,
                actions::DELIVERY_SENT,
                DELIVERIES_COLLECTION,
                c.delivery_id,
                serde_json::json!({
                    "post": c.post_id, "channel": c.channel_id, "external_id": p.external_id,
                    "attempt": c.attempt, "recovered": recovered,
                }),
            )
            .await?;
        }
        sqlx::query(
            "UPDATE ochna_omni_channels SET consecutive_failures = 0, backoff_until = NULL, last_ok_at = now(), \
             last_error = NULL WHERE id = $1",
        )
        .bind(c.channel_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Record a failed call according to its class.
    pub(crate) async fn finish_failure(
        &self,
        c: &Claimed,
        e: &ChannelError,
        class: ErrorClass,
    ) -> Result<()> {
        let message = truncate(&e.message, 500);
        let mut tx = self.pool.begin().await?;
        let fence = "WHERE id = $1 AND state = 'sending' AND attempt = $2 AND locked_by = $3";
        let owned: bool;
        let mut final_failure = false;
        match class {
            ErrorClass::RateLimited { retry_after } => {
                let delay = rate_limit_delay(retry_after.or(e.retry_after));
                owned = sqlx::query(AssertSqlSafe(format!(
                    "UPDATE ochna_omni_deliveries SET state = 'queued', next_attempt_at = now() + make_interval(secs => $4), \
                     locked_by = NULL, locked_until = NULL, last_error_class = 'rate_limited', last_error = $5, \
                     last_error_at = now(), updated_at = now() {fence}"
                )))
                .bind(c.delivery_id)
                .bind(c.attempt)
                .bind(&c.node)
                .bind(secs_pg(delay))
                .bind(&message)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                    == 1;
                sqlx::query(
                    "UPDATE ochna_omni_channels SET backoff_until = GREATEST(COALESCE(backoff_until, now()), now() + make_interval(secs => $2)), \
                     last_error = $3, last_error_at = now() WHERE id = $1",
                )
                .bind(c.channel_id)
                .bind(secs_pg(delay))
                .bind(&message)
                .execute(&mut *tx)
                .await?;
            }
            _ if e.credentials_invalid => {
                owned = sqlx::query(AssertSqlSafe(format!(
                    "UPDATE ochna_omni_deliveries SET state = 'queued', next_attempt_at = now(), locked_by = NULL, \
                     locked_until = NULL, last_error_class = 'credentials_invalid', last_error = $4, last_error_at = now(), \
                     updated_at = now() {fence}"
                )))
                .bind(c.delivery_id)
                .bind(c.attempt)
                .bind(&c.node)
                .bind(&message)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                    == 1;
                // Deliveries wait until someone replaces the credentials.
                sqlx::query(
                    "UPDATE ochna_omni_channels SET status = CASE WHEN status = 'active' THEN 'credentials_invalid' ELSE status END, \
                     last_error = $2, last_error_at = now() WHERE id = $1",
                )
                .bind(c.channel_id)
                .bind(&message)
                .execute(&mut *tx)
                .await?;
            }
            ErrorClass::Permanent => {
                final_failure = true;
                owned = sqlx::query(AssertSqlSafe(format!(
                    "UPDATE ochna_omni_deliveries SET state = 'failed', locked_by = NULL, locked_until = NULL, \
                     last_error_class = 'permanent', last_error = $4, last_error_at = now(), updated_at = now() {fence}"
                )))
                .bind(c.delivery_id)
                .bind(c.attempt)
                .bind(&c.node)
                .bind(&message)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                    == 1;
            }
            ErrorClass::Retryable => {
                let failures: Option<(i32, i32)> = sqlx::query_as(AssertSqlSafe(format!(
                    "SELECT failures + 1, max_attempts FROM ochna_omni_deliveries d {fence} FOR UPDATE"
                )))
                .bind(c.delivery_id)
                .bind(c.attempt)
                .bind(&c.node)
                .fetch_optional(&mut *tx)
                .await?;
                owned = failures.is_some();
                if let Some((failures, max)) = failures {
                    final_failure = failures >= max;
                    let delay = retry_delay(
                        failures,
                        self.cfg.backoff_base,
                        self.cfg.backoff_cap,
                        random_unit(),
                    );
                    sqlx::query(
                        "UPDATE ochna_omni_deliveries SET failures = failures + 1, \
                         state = CASE WHEN $4 THEN 'failed' ELSE 'queued' END, \
                         next_attempt_at = now() + make_interval(secs => $5), locked_by = NULL, locked_until = NULL, \
                         ambiguous = ambiguous OR $6, \
                         first_ambiguous_at = CASE WHEN NOT ambiguous AND $6 THEN $7 ELSE first_ambiguous_at END, \
                         last_error_class = CASE WHEN $4 THEN 'retries_exhausted' ELSE 'retryable' END, \
                         last_error = $8, last_error_at = now(), updated_at = now() WHERE id = $1",
                    )
                    .bind(c.delivery_id)
                    .bind(c.attempt)
                    .bind(&c.node)
                    .bind(final_failure)
                    .bind(secs_pg(delay))
                    .bind(e.outcome_unknown)
                    .bind(c.started_at)
                    .bind(&message)
                    .execute(&mut *tx)
                    .await?;
                    // The whole channel waits (an outage delays only this platform).
                    let (n,): (i32,) = sqlx::query_as(
                        "UPDATE ochna_omni_channels SET consecutive_failures = consecutive_failures + 1, \
                         last_error = $2, last_error_at = now() WHERE id = $1 RETURNING consecutive_failures",
                    )
                    .bind(c.channel_id)
                    .bind(&message)
                    .fetch_one(&mut *tx)
                    .await?;
                    let channel_delay = retry_delay(
                        n,
                        self.cfg.backoff_base,
                        self.cfg.backoff_cap,
                        random_unit(),
                    );
                    sqlx::query(
                        "UPDATE ochna_omni_channels SET backoff_until = GREATEST(COALESCE(backoff_until, now()), now() + make_interval(secs => $2)) WHERE id = $1",
                    )
                    .bind(c.channel_id)
                    .bind(secs_pg(channel_delay))
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }
        let outcome = if !owned {
            "abandoned"
        } else {
            match class {
                _ if e.credentials_invalid => "credentials_invalid",
                ErrorClass::RateLimited { .. } => "rate_limited",
                ErrorClass::Permanent => "failed",
                ErrorClass::Retryable if final_failure => "failed",
                ErrorClass::Retryable => "retry",
            }
        };
        self.close_attempt(
            &mut tx,
            c,
            outcome,
            e.status,
            Some(class.as_str()),
            Some(&message),
        )
        .await?;
        if owned && final_failure {
            self.log(
                &mut tx,
                ochna_audit::Actor::system(),
                None,
                actions::DELIVERY_FAILED,
                DELIVERIES_COLLECTION,
                c.delivery_id,
                serde_json::json!({ "post": c.post_id, "channel": c.channel_id, "class": class.as_str(), "attempt": c.attempt }),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn fail_plain(&self, c: &Claimed, class: &str, message: &str) -> Result<()> {
        self.finish_failure(
            c,
            &ChannelError::new(message),
            if class == "permanent" {
                ErrorClass::Permanent
            } else {
                ErrorClass::Retryable
            },
        )
        .await
    }

    /// Wait without counting the attempt as a failure.
    async fn defer(&self, c: &Claimed, delay: Duration, class: &str, message: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE ochna_omni_deliveries SET state = 'queued', next_attempt_at = now() + make_interval(secs => $4), \
             locked_by = NULL, locked_until = NULL, last_error_class = $5, last_error = $6, last_error_at = now(), \
             updated_at = now() WHERE id = $1 AND state = 'sending' AND attempt = $2 AND locked_by = $3",
        )
        .bind(c.delivery_id)
        .bind(c.attempt)
        .bind(&c.node)
        .bind(secs_pg(delay))
        .bind(class)
        .bind(truncate(message, 500))
        .execute(&mut *tx)
        .await?;
        self.close_attempt(&mut tx, c, "retry", None, Some(class), Some(message))
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn fail_unknown_outcome(&self, c: &Claimed, message: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let owned = sqlx::query(
            "UPDATE ochna_omni_deliveries SET state = 'failed', locked_by = NULL, locked_until = NULL, \
             last_error_class = 'outcome_unknown', last_error = $4, last_error_at = now(), updated_at = now() \
             WHERE id = $1 AND state = 'sending' AND attempt = $2 AND locked_by = $3",
        )
        .bind(c.delivery_id)
        .bind(c.attempt)
        .bind(&c.node)
        .bind(message)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        self.close_attempt(
            &mut tx,
            c,
            "unknown_outcome",
            None,
            Some("outcome_unknown"),
            Some(message),
        )
        .await?;
        if owned {
            self.log(
                &mut tx,
                ochna_audit::Actor::system(),
                None,
                actions::DELIVERY_FAILED,
                DELIVERIES_COLLECTION,
                c.delivery_id,
                serde_json::json!({ "post": c.post_id, "channel": c.channel_id, "class": "outcome_unknown" }),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    // --------------------------------------------------------------- loop

    /// One pass: recover lost leases, then process everything that is due.
    /// Returns the number of deliveries processed. Safe to run on many nodes.
    pub async fn tick(&self, node: &str) -> Result<usize> {
        self.reap().await?;
        let mut set: JoinSet<()> = JoinSet::new();
        let mut processed = 0;
        loop {
            while set.len() < self.cfg.concurrency.max(1) {
                match self.claim_next(node).await? {
                    Some(c) => {
                        processed += 1;
                        let me = self.clone();
                        set.spawn(async move {
                            let id = c.delivery_id;
                            if let Err(e) = me.process(c).await {
                                tracing::error!(delivery = %id, error = %e, "processing a delivery failed; its lease will recover it");
                            }
                        });
                    }
                    None => break,
                }
            }
            if set.is_empty() {
                return Ok(processed);
            }
            set.join_next().await;
        }
    }

    /// Start the background worker: wakes on `NOTIFY ochna_omni` and on a
    /// poll interval. Dropping the handle stops it (in-flight deliveries
    /// that do not finish are recovered by their lease).
    pub fn spawn_worker(&self, node: String) -> WorkerHandle {
        let stop = Arc::new(Notify::new());
        let me = self.clone();
        let stop2 = stop.clone();
        let task = tokio::spawn(async move {
            let mut listener = connect_listener(&me).await;
            loop {
                if let Err(e) = me.tick(&node).await {
                    tracing::error!(error = %e, "delivery worker pass failed");
                }
                if listener.is_none() {
                    listener = connect_listener(&me).await;
                }
                let wait = async {
                    match listener.as_mut() {
                        Some(l) => {
                            if let Ok(Err(e)) =
                                tokio::time::timeout(me.cfg.poll_interval, l.recv()).await
                            {
                                tracing::warn!(error = %e, "omni worker lost its LISTEN connection");
                                tokio::time::sleep(Duration::from_secs(1)).await;
                            }
                        }
                        None => tokio::time::sleep(me.cfg.poll_interval).await,
                    }
                };
                tokio::select! {
                    _ = wait => {}
                    _ = stop2.notified() => return,
                }
            }
        });
        WorkerHandle {
            task: Some(task),
            stop,
        }
    }
}

enum Resolution {
    Done,
    Proceed,
}

async fn connect_listener(omni: &Omni) -> Option<PgListener> {
    let mut l = match PgListener::connect_with(&omni.pool).await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(error = %e, "omni worker cannot LISTEN, polling only");
            return None;
        }
    };
    match l.listen(NOTIFY_CHANNEL).await {
        Ok(()) => Some(l),
        Err(e) => {
            tracing::warn!(error = %e, "omni worker cannot LISTEN, polling only");
            None
        }
    }
}

/// The running worker; dropping it stops the loop.
pub struct WorkerHandle {
    task: Option<tokio::task::JoinHandle<()>>,
    stop: Arc<Notify>,
}

impl WorkerHandle {
    /// Stop after the current pass.
    pub async fn shutdown(mut self) {
        self.stop.notify_one();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
