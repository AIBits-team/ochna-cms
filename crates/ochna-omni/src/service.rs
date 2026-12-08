//! The engine: channels, posts, approvals and deliveries. The delivery
//! worker is in [`crate::worker`].

use std::sync::Arc;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use ochna_audit::{ActivityRecord, AuditService};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    adapters::Adapters,
    channel::{ChannelError, Kind, Media},
    config::OmniConfig,
    error::{OmniError, Result},
    http::truncate,
    model::*,
    vault::Vault,
};

/// The `NOTIFY` channel that wakes workers.
pub const NOTIFY_CHANNEL: &str = "ochna_omni";

pub const MAX_BODY_CHARS: usize = 20_000;
pub const MAX_CHANNELS_PER_POST: usize = 20;
/// Furthest in the future a post may be scheduled.
pub const MAX_SCHEDULE_AHEAD: ChronoDuration = ChronoDuration::days(366);

/// Audit actions.
pub mod actions {
    pub const CHANNEL_CREATE: &str = "omni.channel_create";
    pub const CHANNEL_UPDATE: &str = "omni.channel_update";
    pub const CHANNEL_DELETE: &str = "omni.channel_delete";
    pub const POST_CREATE: &str = "omni.post_create";
    pub const POST_UPDATE: &str = "omni.post_update";
    pub const POST_APPROVE: &str = "omni.post_approve";
    pub const POST_REJECT: &str = "omni.post_reject";
    pub const POST_CANCEL: &str = "omni.post_cancel";
    pub const POST_RESCHEDULE: &str = "omni.post_reschedule";
    pub const DELIVERY_SENT: &str = "omni.delivery_sent";
    pub const DELIVERY_FAILED: &str = "omni.delivery_failed";
    pub const DELIVERY_RETRY: &str = "omni.delivery_retry";
    pub const DELIVERY_CANCEL: &str = "omni.delivery_cancel";
    pub const DELIVERY_UNPUBLISH: &str = "omni.delivery_unpublish";
}

pub(crate) const CHANNELS_COLLECTION: &str = "ochna_omni_channels";
pub(crate) const POSTS_COLLECTION: &str = "ochna_omni_posts";
pub(crate) const DELIVERIES_COLLECTION: &str = "ochna_omni_deliveries";

/// The engine. Cheap to clone; every node (or a separate service later) owns
/// one. Holds no HTTP-server types.
#[derive(Clone)]
pub struct Omni {
    pub(crate) pool: PgPool,
    pub(crate) vault: Arc<Vault>,
    pub(crate) cfg: Arc<OmniConfig>,
    pub(crate) adapters: Adapters,
    pub(crate) audit: AuditService,
}

fn sel(table: &str, columns: &str, tail: &str) -> AssertSqlSafe<String> {
    // Only called with this crate's constants.
    AssertSqlSafe(format!("SELECT {columns} FROM {table} {tail}"))
}

fn page(p: Paging) -> (i64, i64) {
    (p.limit.clamp(0, 500), p.offset.max(0))
}

fn actor_json(caller: &Caller) -> Value {
    serde_json::to_value(caller.actor).unwrap_or(Value::Null)
}

/// Turn a failed synchronous platform call into an API error.
fn platform_error(e: ChannelError) -> OmniError {
    if e.credentials_invalid || matches!(e.status, Some(400..=499) if e.status != Some(429)) {
        OmniError::Credentials(format!(
            "the platform refused the credentials or the target: {}",
            e.message
        ))
    } else {
        OmniError::Platform(format!("the platform could not be reached: {}", e.message))
    }
}

impl Omni {
    /// Migrate and build the engine on `pool`.
    pub async fn start(pool: PgPool, vault: Vault, cfg: OmniConfig) -> Result<Omni> {
        crate::migrate(&pool).await?;
        let adapters = Adapters::new(&cfg)?;
        let omni = Omni {
            audit: AuditService::new(pool.clone()),
            pool,
            vault: Arc::new(vault),
            cfg: Arc::new(cfg),
            adapters,
        };
        omni.reencrypt_credentials().await?;
        Ok(omni)
    }

    pub fn config(&self) -> &OmniConfig {
        &self.cfg
    }

    /// The activity log service (read side).
    pub fn audit(&self) -> &AuditService {
        &self.audit
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Re-seal credentials that were sealed with a previous key (after a key
    /// rotation). Rows that cannot be opened are left alone and logged.
    async fn reencrypt_credentials(&self) -> Result<()> {
        let rows: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT id, credentials FROM ochna_omni_channels")
                .fetch_all(&self.pool)
                .await?;
        for (id, env) in rows {
            if self.vault.is_current(&env) {
                continue;
            }
            match self
                .vault
                .open(id, &env)
                .and_then(|v| self.vault.seal(id, &v))
            {
                Ok(new) => {
                    sqlx::query("UPDATE ochna_omni_channels SET credentials = $2 WHERE id = $1 AND credentials = $3")
                        .bind(id)
                        .bind(new)
                        .bind(env)
                        .execute(&self.pool)
                        .await?;
                    tracing::info!(channel = %id, "re-encrypted channel credentials with the current key");
                }
                Err(_) => {
                    tracing::error!(channel = %id, "channel credentials cannot be decrypted with the configured keys");
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn notify(&self, conn: &mut PgConnection) -> Result<()> {
        sqlx::query("SELECT pg_notify($1, 'wake')")
            .bind(NOTIFY_CHANNEL)
            .execute(conn)
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn log(
        &self,
        conn: &mut PgConnection,
        actor: ochna_audit::Actor,
        ip: Option<String>,
        action: &str,
        collection: &str,
        key: Uuid,
        summary: Value,
    ) -> Result<()> {
        self.audit
            .record(
                conn,
                ActivityRecord::new(actor, action)
                    .item(collection, key.to_string())
                    .ip(ip)
                    .summary(summary),
                None,
            )
            .await?;
        Ok(())
    }

    async fn log_c(
        &self,
        conn: &mut PgConnection,
        caller: &Caller,
        action: &str,
        collection: &str,
        key: Uuid,
        summary: Value,
    ) -> Result<()> {
        self.log(
            conn,
            caller.actor,
            caller.ip.clone(),
            action,
            collection,
            key,
            summary,
        )
        .await
    }

    // ------------------------------------------------------------ channels

    pub async fn list_channels(&self, paging: Paging) -> Result<Vec<ChannelRecord>> {
        let (limit, offset) = page(paging);
        Ok(sqlx::query_as(sel(
            "ochna_omni_channels",
            CHANNEL_COLUMNS,
            "ORDER BY lower(name) LIMIT $1 OFFSET $2",
        ))
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn get_channel(&self, id: Uuid) -> Result<ChannelRecord> {
        sqlx::query_as(sel("ochna_omni_channels", CHANNEL_COLUMNS, "WHERE id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(OmniError::NotFound("channel"))
    }

    fn check_rate(
        &self,
        kind: Kind,
        config: &Value,
        rate: Option<i32>,
        burst: Option<i32>,
    ) -> Result<(i32, i32)> {
        let caps = Adapters::capabilities(kind, config);
        let default_rate = self
            .cfg
            .default_rate_per_minute
            .unwrap_or(caps.default_rate_per_minute) as i32;
        let rate = rate.unwrap_or(default_rate);
        let burst = burst.unwrap_or_else(|| (caps.default_burst as i32).min(rate.max(1)));
        if !(1..=6000).contains(&rate) {
            return Err(OmniError::invalid(
                "rate_per_minute must be between 1 and 6000",
            ));
        }
        if !(1..=1000).contains(&burst) {
            return Err(OmniError::invalid("burst must be between 1 and 1000"));
        }
        Ok((rate, burst))
    }

    /// Validate with the platform; returns the account label and the extra
    /// config the platform told us.
    async fn check_with_platform(
        &self,
        kind: Kind,
        config: &Value,
        credentials: &Value,
    ) -> Result<(String, serde_json::Map<String, Value>)> {
        let adapter = self.adapters.build(kind, config, credentials)?;
        let info = adapter
            .validate_credentials()
            .await
            .map_err(platform_error)?;
        Ok((info.display_name, info.config))
    }

    /// Connect a channel: validate the shape, check the credentials against
    /// the platform, encrypt and store them.
    pub async fn create_channel(&self, caller: &Caller, new: NewChannel) -> Result<ChannelRecord> {
        let kind = Kind::parse(&new.kind)
            .ok_or_else(|| OmniError::invalid("kind must be telegram, facebook or mastodon"))?;
        let name = new.name.trim().to_string();
        if name.is_empty() || name.chars().count() > 200 {
            return Err(OmniError::invalid("name must be 1-200 characters"));
        }
        let config_in = if new.config.is_null() {
            json!({})
        } else {
            new.config.clone()
        };
        let mut config = self
            .adapters
            .normalize(kind, &config_in, &new.credentials)?;
        let (label, learned) = self
            .check_with_platform(kind, &config, &new.credentials)
            .await?;
        for (k, v) in learned {
            if config.get(&k).is_none() {
                config[k] = v;
            }
        }
        let (rate, burst) = self.check_rate(kind, &config, new.rate_per_minute, new.burst)?;
        let id = Uuid::new_v4();
        let sealed = self.vault.seal(id, &new.credentials)?;
        let mut tx = self.pool.begin().await?;
        let row: ChannelRecord = sqlx::query_as(AssertSqlSafe(format!(
            "INSERT INTO ochna_omni_channels \
             (id, kind, name, config, credentials, account_label, rate_per_minute, burst, bucket_tokens, last_ok_at, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, now(), $9) RETURNING {CHANNEL_COLUMNS}"
        )))
        .bind(id)
        .bind(kind.as_str())
        .bind(&name)
        .bind(&config)
        .bind(&sealed)
        .bind(&label)
        .bind(rate)
        .bind(burst)
        .bind(actor_json(caller))
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| unique_name_error(e, "a channel with this name already exists"))?;
        self.log_c(
            &mut tx,
            caller,
            actions::CHANNEL_CREATE,
            CHANNELS_COLLECTION,
            id,
            json!({ "kind": kind.as_str(), "name": name }),
        )
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    async fn channel_secret(&self, id: Uuid) -> Result<(Kind, Value, Value)> {
        let (kind, config, sealed): (String, Value, String) = sqlx::query_as(
            "SELECT kind, config, credentials FROM ochna_omni_channels WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(OmniError::NotFound("channel"))?;
        let kind =
            Kind::parse(&kind).ok_or_else(|| OmniError::Internal("unknown channel kind".into()))?;
        Ok((kind, config, self.vault.open(id, &sealed)?))
    }

    /// Change a channel. New credentials or config are validated against the
    /// platform first; replacing credentials re-activates a channel whose
    /// token had been rejected.
    pub async fn update_channel(
        &self,
        caller: &Caller,
        id: Uuid,
        patch: ChannelPatch,
    ) -> Result<ChannelRecord> {
        let current = self.get_channel(id).await?;
        let (kind, old_config, old_creds) = self.channel_secret(id).await?;
        let mut changed: Vec<&str> = Vec::new();

        let name = match &patch.name {
            Some(n) => {
                let n = n.trim().to_string();
                if n.is_empty() || n.chars().count() > 200 {
                    return Err(OmniError::invalid("name must be 1-200 characters"));
                }
                changed.push("name");
                n
            }
            None => current.name.clone(),
        };
        let mut status = current.status.clone();
        if let Some(s) = &patch.status {
            if !["active", "disabled"].contains(&s.as_str()) {
                return Err(OmniError::invalid("status must be active or disabled"));
            }
            status = s.clone();
            changed.push("status");
        }
        let creds = patch
            .credentials
            .clone()
            .unwrap_or_else(|| old_creds.clone());
        let mut config = match &patch.config {
            Some(c) => {
                let mut merged = c.clone();
                // keep what the platform told us unless the client overrides it
                if let (Some(m), Some(old)) = (merged.as_object_mut(), old_config.as_object())
                    && let Some(v) = old.get("max_characters")
                {
                    m.entry("max_characters").or_insert(v.clone());
                }
                merged
            }
            None => old_config.clone(),
        };
        let mut label = current.account_label.clone();
        if patch.config.is_some() || patch.credentials.is_some() {
            config = self.adapters.normalize(kind, &config, &creds)?;
            let (l, learned) = self.check_with_platform(kind, &config, &creds).await?;
            label = Some(l);
            for (k, v) in learned {
                if patch.config.as_ref().and_then(|c| c.get(&k)).is_none() {
                    config[k] = v;
                }
            }
            if patch.config.is_some() {
                changed.push("config");
            }
            if patch.credentials.is_some() {
                changed.push("credentials");
                if status == "credentials_invalid" {
                    status = "active".into();
                }
            }
        }
        let (rate, burst) = self.check_rate(
            kind,
            &config,
            patch.rate_per_minute.or(Some(current.rate_per_minute)),
            patch.burst.or(Some(current.burst)),
        )?;
        if patch.rate_per_minute.is_some() || patch.burst.is_some() {
            changed.push("rate");
        }
        if changed.is_empty() {
            return Err(OmniError::invalid("nothing to update"));
        }
        let sealed = match patch.credentials {
            Some(_) => Some(self.vault.seal(id, &creds)?),
            None => None,
        };
        let mut tx = self.pool.begin().await?;
        let row: ChannelRecord = sqlx::query_as(AssertSqlSafe(format!(
            "UPDATE ochna_omni_channels SET name = $2, status = $3, config = $4, \
             credentials = COALESCE($5, credentials), account_label = $6, rate_per_minute = $7, burst = $8, \
             bucket_tokens = LEAST(bucket_tokens, $8::float8), \
             backoff_until = CASE WHEN $9 THEN NULL ELSE backoff_until END, \
             consecutive_failures = CASE WHEN $9 THEN 0 ELSE consecutive_failures END, \
             last_error = CASE WHEN $9 THEN NULL ELSE last_error END, \
             updated_at = now() WHERE id = $1 RETURNING {CHANNEL_COLUMNS}"
        )))
        .bind(id)
        .bind(&name)
        .bind(&status)
        .bind(&config)
        .bind(&sealed)
        .bind(&label)
        .bind(rate)
        .bind(burst)
        .bind(patch.credentials_given())
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| unique_name_error(e, "a channel with this name already exists"))?;
        // Never put values in the log: only which settings changed.
        self.log_c(
            &mut tx,
            caller,
            actions::CHANNEL_UPDATE,
            CHANNELS_COLLECTION,
            id,
            json!({ "changed": changed }),
        )
        .await?;
        self.notify(&mut tx).await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Check the stored credentials against the platform now.
    pub async fn validate_channel(&self, id: Uuid) -> Result<ChannelRecord> {
        let (kind, config, creds) = self.channel_secret(id).await?;
        let adapter = self.adapters.build(kind, &config, &creds)?;
        match adapter.validate_credentials().await {
            Ok(info) => Ok(sqlx::query_as(AssertSqlSafe(format!(
                "UPDATE ochna_omni_channels SET account_label = $2, last_ok_at = now(), last_error = NULL, \
                 status = CASE WHEN status = 'credentials_invalid' THEN 'active' ELSE status END, \
                 updated_at = now() WHERE id = $1 RETURNING {CHANNEL_COLUMNS}"
            )))
            .bind(id)
            .bind(info.display_name)
            .fetch_one(&self.pool)
            .await?),
            Err(e) => {
                let msg = truncate(&e.message, 500);
                sqlx::query(
                    "UPDATE ochna_omni_channels SET last_error = $2, last_error_at = now(), \
                     status = CASE WHEN $3 AND status = 'active' THEN 'credentials_invalid' ELSE status END, \
                     updated_at = now() WHERE id = $1",
                )
                .bind(id)
                .bind(&msg)
                .bind(e.credentials_invalid)
                .execute(&self.pool)
                .await?;
                Err(platform_error(e))
            }
        }
    }

    pub async fn delete_channel(&self, caller: &Caller, id: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let found: Option<(String,)> =
            sqlx::query_as("SELECT name FROM ochna_omni_channels WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let (name,) = found.ok_or(OmniError::NotFound("channel"))?;
        let used: (i64,) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM ochna_omni_deliveries WHERE channel_id = $1) \
                  + (SELECT count(*) FROM ochna_omni_posts WHERE $1 = ANY (channel_ids) AND status = 'pending_approval')",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if used.0 > 0 {
            return Err(OmniError::conflict(
                "the channel has posts or deliveries; disable it instead (its history is kept)",
            ));
        }
        sqlx::query("DELETE FROM ochna_omni_channels WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        self.log_c(
            &mut tx,
            caller,
            actions::CHANNEL_DELETE,
            CHANNELS_COLLECTION,
            id,
            json!({ "name": name }),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    // --------------------------------------------------------------- posts

    /// Check the content of a post against every target channel.
    async fn validate_post(
        &self,
        conn: &mut PgConnection,
        channel_ids: &[Uuid],
        body: &str,
        link: &Option<String>,
        media: &[Media],
    ) -> Result<()> {
        if channel_ids.is_empty() {
            return Err(OmniError::invalid(
                "channel_ids must name at least one channel",
            ));
        }
        if channel_ids.len() > MAX_CHANNELS_PER_POST {
            return Err(OmniError::invalid(format!(
                "a post can target at most {MAX_CHANNELS_PER_POST} channels"
            )));
        }
        let mut unique = channel_ids.to_vec();
        unique.sort();
        unique.dedup();
        if unique.len() != channel_ids.len() {
            return Err(OmniError::invalid("channel_ids contains a channel twice"));
        }
        if body.chars().count() > MAX_BODY_CHARS {
            return Err(OmniError::invalid(format!(
                "body is longer than {MAX_BODY_CHARS} characters"
            )));
        }
        if body.trim().is_empty() && media.is_empty() && link.is_none() {
            return Err(OmniError::invalid(
                "a post needs a body, a link or an image",
            ));
        }
        if let Some(l) = link {
            let ok = url::Url::parse(l)
                .map(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some())
                .unwrap_or(false);
            if !ok {
                return Err(OmniError::invalid("link must be an http(s) URL"));
            }
        }
        for m in media {
            let ok = url::Url::parse(&m.url)
                .map(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some())
                .unwrap_or(false);
            if !ok {
                return Err(OmniError::invalid("media url must be an http(s) URL"));
            }
        }
        let channels: Vec<(Uuid, String, String, Value)> = sqlx::query_as(
            "SELECT id, name, kind, config FROM ochna_omni_channels WHERE id = ANY($1)",
        )
        .bind(channel_ids)
        .fetch_all(&mut *conn)
        .await?;
        if channels.len() != channel_ids.len() {
            return Err(OmniError::invalid(
                "channel_ids names a channel that does not exist",
            ));
        }
        let text = match (link, body.is_empty()) {
            (Some(l), true) => l.clone(),
            (Some(l), false) => format!("{body}\n\n{l}"),
            (None, _) => body.to_string(),
        };
        for (_, name, kind, config) in channels {
            let kind =
                Kind::parse(&kind).ok_or_else(|| OmniError::Internal("unknown kind".into()))?;
            let caps = Adapters::capabilities(kind, &config);
            if media.len() > caps.max_media {
                return Err(OmniError::invalid(format!(
                    "channel '{name}' ({kind}) accepts at most {} image(s)",
                    caps.max_media
                )));
            }
            let limit = if media.is_empty() {
                caps.max_text
            } else {
                caps.max_caption
            };
            let len = (caps.length)(&text);
            if len > limit {
                return Err(OmniError::invalid(format!(
                    "the text is {len} characters, channel '{name}' ({kind}) allows {limit}"
                )));
            }
        }
        Ok(())
    }

    fn check_schedule(publish_at: Option<DateTime<Utc>>) -> Result<()> {
        if let Some(t) = publish_at
            && t > Utc::now() + MAX_SCHEDULE_AHEAD
        {
            return Err(OmniError::invalid("publish_at is more than a year ahead"));
        }
        Ok(())
    }

    fn check_source(collection: &Option<String>, item: &Option<String>) -> Result<()> {
        match (collection, item) {
            (None, None) => Ok(()),
            (Some(c), Some(i)) => {
                let ident = !c.is_empty()
                    && c.len() <= 63
                    && c.starts_with(|ch: char| ch.is_ascii_lowercase())
                    && c.chars()
                        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_');
                if !ident {
                    return Err(OmniError::invalid(
                        "source_collection is not a collection name",
                    ));
                }
                if i.is_empty() || i.len() > 200 {
                    return Err(OmniError::invalid("source_item must be 1-200 characters"));
                }
                Ok(())
            }
            _ => Err(OmniError::invalid(
                "source_collection and source_item go together",
            )),
        }
    }

    /// Create a post. It always starts as `pending_approval`: whoever writes
    /// it only proposes, someone with the publish ability approves.
    pub async fn create_post(&self, caller: &Caller, new: NewPost) -> Result<PostRecord> {
        Self::check_schedule(new.publish_at)?;
        Self::check_source(&new.source_collection, &new.source_item)?;
        let title = new
            .title
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        if title.as_ref().is_some_and(|t| t.chars().count() > 200) {
            return Err(OmniError::invalid("title is longer than 200 characters"));
        }
        let id = Uuid::new_v4();
        let mut tx = self.pool.begin().await?;
        self.validate_post(&mut tx, &new.channel_ids, &new.body, &new.link, &new.media)
            .await?;
        let row: PostRecord = sqlx::query_as(AssertSqlSafe(format!(
            "INSERT INTO ochna_omni_posts (id, title, body, link, media, channel_ids, publish_at, \
             source_collection, source_item, created_by) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
             RETURNING {POST_COLUMNS}"
        )))
        .bind(id)
        .bind(&title)
        .bind(&new.body)
        .bind(&new.link)
        .bind(serde_json::to_value(&new.media).map_err(|e| OmniError::Internal(e.to_string()))?)
        .bind(&new.channel_ids)
        .bind(new.publish_at)
        .bind(&new.source_collection)
        .bind(&new.source_item)
        .bind(actor_json(caller))
        .fetch_one(&mut *tx)
        .await?;
        self.log_c(
            &mut tx,
            caller,
            actions::POST_CREATE,
            POSTS_COLLECTION,
            id,
            json!({
                "channels": new.channel_ids,
                "publish_at": new.publish_at,
                "source": new.source_collection.as_ref().map(|c| json!({"collection": c, "item": new.source_item})),
            }),
        )
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    pub async fn get_post(&self, id: Uuid) -> Result<PostDetail> {
        let post: PostRecord =
            sqlx::query_as(sel("ochna_omni_posts", POST_COLUMNS, "WHERE id = $1"))
                .bind(id)
                .fetch_optional(&self.pool)
                .await?
                .ok_or(OmniError::NotFound("post"))?;
        let deliveries = sqlx::query_as(sel(
            "ochna_omni_deliveries",
            DELIVERY_COLUMNS,
            "WHERE post_id = $1 ORDER BY created_at, id",
        ))
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        Ok(PostDetail { post, deliveries })
    }

    pub async fn list_posts(&self, filter: &PostFilter, paging: Paging) -> Result<Vec<PostRecord>> {
        let (limit, offset) = page(paging);
        Ok(sqlx::query_as(sel(
            "ochna_omni_posts",
            POST_COLUMNS,
            "WHERE ($1::text IS NULL OR status = $1) AND ($2::text IS NULL OR source_collection = $2) \
             AND ($3::text IS NULL OR source_item = $3) ORDER BY created_at DESC, id LIMIT $4 OFFSET $5",
        ))
        .bind(&filter.status)
        .bind(&filter.source_collection)
        .bind(&filter.source_item)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?)
    }

    async fn lock_post(&self, conn: &mut PgConnection, id: Uuid) -> Result<PostRecord> {
        sqlx::query_as(sel(
            "ochna_omni_posts",
            POST_COLUMNS,
            "WHERE id = $1 FOR UPDATE",
        ))
        .bind(id)
        .fetch_optional(conn)
        .await?
        .ok_or(OmniError::NotFound("post"))
    }

    /// Edit a post that is still waiting for approval.
    pub async fn update_post(
        &self,
        caller: &Caller,
        id: Uuid,
        patch: PostPatch,
    ) -> Result<PostRecord> {
        let mut tx = self.pool.begin().await?;
        let cur = self.lock_post(&mut tx, id).await?;
        if cur.status != "pending_approval" {
            return Err(OmniError::conflict(format!(
                "a post that is {} can no longer be edited",
                cur.status
            )));
        }
        let title = match patch.title {
            Some(t) => t.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()),
            None => cur.title.clone(),
        };
        let body = patch.body.unwrap_or_else(|| cur.body.clone());
        let link = patch.link.unwrap_or_else(|| cur.link.clone());
        let media: Vec<Media> = match patch.media {
            Some(m) => m,
            None => serde_json::from_value(cur.media.clone()).unwrap_or_default(),
        };
        let channels = patch.channel_ids.unwrap_or_else(|| cur.channel_ids.clone());
        let publish_at = patch.publish_at.unwrap_or(cur.publish_at);
        Self::check_schedule(publish_at)?;
        self.validate_post(&mut tx, &channels, &body, &link, &media)
            .await?;
        let row: PostRecord = sqlx::query_as(AssertSqlSafe(format!(
            "UPDATE ochna_omni_posts SET title = $2, body = $3, link = $4, media = $5, channel_ids = $6, \
             publish_at = $7, updated_at = now() WHERE id = $1 RETURNING {POST_COLUMNS}"
        )))
        .bind(id)
        .bind(&title)
        .bind(&body)
        .bind(&link)
        .bind(serde_json::to_value(&media).map_err(|e| OmniError::Internal(e.to_string()))?)
        .bind(&channels)
        .bind(publish_at)
        .fetch_one(&mut *tx)
        .await?;
        self.log_c(
            &mut tx,
            caller,
            actions::POST_UPDATE,
            POSTS_COLLECTION,
            id,
            json!({}),
        )
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    fn require_publish(caller: &Caller) -> Result<()> {
        if caller.can_approve {
            Ok(())
        } else {
            Err(OmniError::Forbidden(
                "this needs the publish ability (and, for an agent, publish autonomy)".into(),
            ))
        }
    }

    /// Approve a post: create one queued delivery per channel, due at
    /// `publish_at` (or now). Needs the publish ability.
    pub async fn approve_post(
        &self,
        caller: &Caller,
        id: Uuid,
        note: Option<String>,
    ) -> Result<PostDetail> {
        Self::require_publish(caller)?;
        let mut tx = self.pool.begin().await?;
        let post = self.lock_post(&mut tx, id).await?;
        if post.status != "pending_approval" {
            return Err(OmniError::conflict(format!(
                "the post is {}, not pending approval",
                post.status
            )));
        }
        // The channels may have been removed or disabled since the post was written.
        let found: Vec<(Uuid,)> =
            sqlx::query_as("SELECT id FROM ochna_omni_channels WHERE id = ANY($1)")
                .bind(&post.channel_ids)
                .fetch_all(&mut *tx)
                .await?;
        if found.len() != post.channel_ids.len() {
            return Err(OmniError::conflict("a target channel no longer exists"));
        }
        let max_age = ChronoDuration::from_std(self.cfg.max_age).unwrap_or(ChronoDuration::days(1));
        for channel in &post.channel_ids {
            let delivery_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO ochna_omni_deliveries \
                 (id, post_id, channel_id, max_attempts, next_attempt_at, deadline, idempotency_key) \
                 VALUES ($1, $2, $3, $4, COALESCE($5, now()), COALESCE($5, now()) + $6, $7) \
                 ON CONFLICT (post_id, channel_id) DO NOTHING",
            )
            .bind(delivery_id)
            .bind(id)
            .bind(channel)
            .bind(self.cfg.max_attempts)
            .bind(post.publish_at)
            .bind(max_age)
            // Stored with the row, before any call: the platform sees this key.
            .bind(format!("ochna-{delivery_id}"))
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "UPDATE ochna_omni_posts SET status = 'approved', approved_by = $2, approved_at = now(), \
             decision_note = $3, updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(actor_json(caller))
        .bind(&note)
        .execute(&mut *tx)
        .await?;
        self.log_c(
            &mut tx,
            caller,
            actions::POST_APPROVE,
            POSTS_COLLECTION,
            id,
            json!({ "channels": post.channel_ids, "publish_at": post.publish_at, "note": note }),
        )
        .await?;
        self.notify(&mut tx).await?;
        tx.commit().await?;
        self.get_post(id).await
    }

    pub async fn reject_post(
        &self,
        caller: &Caller,
        id: Uuid,
        note: Option<String>,
    ) -> Result<PostRecord> {
        Self::require_publish(caller)?;
        let mut tx = self.pool.begin().await?;
        let post = self.lock_post(&mut tx, id).await?;
        if post.status != "pending_approval" {
            return Err(OmniError::conflict(format!(
                "the post is {}, not pending approval",
                post.status
            )));
        }
        let row: PostRecord = sqlx::query_as(AssertSqlSafe(format!(
            "UPDATE ochna_omni_posts SET status = 'rejected', decision_note = $2, approved_by = $3, \
             approved_at = now(), updated_at = now() WHERE id = $1 RETURNING {POST_COLUMNS}"
        )))
        .bind(id)
        .bind(&note)
        .bind(actor_json(caller))
        .fetch_one(&mut *tx)
        .await?;
        self.log_c(
            &mut tx,
            caller,
            actions::POST_REJECT,
            POSTS_COLLECTION,
            id,
            json!({ "note": note }),
        )
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Cancel a post: nothing further is sent. Deliveries already sent stay
    /// (use `unpublish`); one that is being sent right now may still finish.
    pub async fn cancel_post(&self, caller: &Caller, id: Uuid) -> Result<PostDetail> {
        let mut tx = self.pool.begin().await?;
        let post = self.lock_post(&mut tx, id).await?;
        if !matches!(post.status.as_str(), "pending_approval" | "approved") {
            return Err(OmniError::conflict(format!(
                "the post is already {}",
                post.status
            )));
        }
        let cancelled: Vec<(Uuid,)> = sqlx::query_as(
            "UPDATE ochna_omni_deliveries SET state = 'cancelled', updated_at = now() \
             WHERE post_id = $1 AND state = 'queued' RETURNING id",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE ochna_omni_posts SET status = 'cancelled', updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        self.log_c(
            &mut tx,
            caller,
            actions::POST_CANCEL,
            POSTS_COLLECTION,
            id,
            json!({ "cancelled_deliveries": cancelled.len() }),
        )
        .await?;
        tx.commit().await?;
        self.get_post(id).await
    }

    /// Change when an approved post goes out (queued deliveries only).
    pub async fn reschedule_post(
        &self,
        caller: &Caller,
        id: Uuid,
        publish_at: Option<DateTime<Utc>>,
    ) -> Result<PostDetail> {
        Self::require_publish(caller)?;
        Self::check_schedule(publish_at)?;
        let mut tx = self.pool.begin().await?;
        let post = self.lock_post(&mut tx, id).await?;
        if !matches!(post.status.as_str(), "pending_approval" | "approved") {
            return Err(OmniError::conflict(format!("the post is {}", post.status)));
        }
        sqlx::query(
            "UPDATE ochna_omni_posts SET publish_at = $2, updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(publish_at)
        .execute(&mut *tx)
        .await?;
        let max_age = ChronoDuration::from_std(self.cfg.max_age).unwrap_or(ChronoDuration::days(1));
        sqlx::query(
            "UPDATE ochna_omni_deliveries SET next_attempt_at = COALESCE($2, now()), \
             deadline = COALESCE($2, now()) + $3, updated_at = now() \
             WHERE post_id = $1 AND state = 'queued' AND attempt = 0",
        )
        .bind(id)
        .bind(publish_at)
        .bind(max_age)
        .execute(&mut *tx)
        .await?;
        self.log_c(
            &mut tx,
            caller,
            actions::POST_RESCHEDULE,
            POSTS_COLLECTION,
            id,
            json!({ "publish_at": publish_at }),
        )
        .await?;
        self.notify(&mut tx).await?;
        tx.commit().await?;
        self.get_post(id).await
    }

    // ---------------------------------------------------------- deliveries

    pub async fn list_deliveries(
        &self,
        filter: &DeliveryFilter,
        paging: Paging,
    ) -> Result<Vec<DeliveryRecord>> {
        let (limit, offset) = page(paging);
        Ok(sqlx::query_as(sel(
            "ochna_omni_deliveries",
            DELIVERY_COLUMNS,
            "WHERE ($1::uuid IS NULL OR post_id = $1) AND ($2::uuid IS NULL OR channel_id = $2) \
             AND ($3::text IS NULL OR state = $3) ORDER BY created_at DESC, id LIMIT $4 OFFSET $5",
        ))
        .bind(filter.post_id)
        .bind(filter.channel_id)
        .bind(&filter.state)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn get_delivery(&self, id: Uuid) -> Result<DeliveryDetail> {
        let delivery: DeliveryRecord = sqlx::query_as(sel(
            "ochna_omni_deliveries",
            DELIVERY_COLUMNS,
            "WHERE id = $1",
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(OmniError::NotFound("delivery"))?;
        let attempts = sqlx::query_as(
            "SELECT id, attempt, node, started_at, finished_at, outcome, http_status, error_class, message \
             FROM ochna_omni_attempts WHERE delivery_id = $1 ORDER BY id",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        Ok(DeliveryDetail { delivery, attempts })
    }

    /// Queue a failed delivery again. If a previous attempt may have reached
    /// the platform (`ambiguous`), the caller must confirm that a duplicate is
    /// acceptable (`allow_duplicate`); the delivery then gets a new
    /// idempotency key.
    pub async fn retry_delivery(
        &self,
        caller: &Caller,
        id: Uuid,
        allow_duplicate: bool,
    ) -> Result<DeliveryDetail> {
        Self::require_publish(caller)?;
        let mut tx = self.pool.begin().await?;
        let d: DeliveryRecord = sqlx::query_as(sel(
            "ochna_omni_deliveries",
            DELIVERY_COLUMNS,
            "WHERE id = $1 FOR UPDATE",
        ))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(OmniError::NotFound("delivery"))?;
        if d.state != "failed" {
            return Err(OmniError::conflict(format!(
                "the delivery is {}, only a failed one can be retried",
                d.state
            )));
        }
        let post_status: (String,) =
            sqlx::query_as("SELECT status FROM ochna_omni_posts WHERE id = $1")
                .bind(d.post_id)
                .fetch_one(&mut *tx)
                .await?;
        if post_status.0 != "approved" {
            return Err(OmniError::conflict(format!(
                "the post is {}",
                post_status.0
            )));
        }
        if d.ambiguous && !allow_duplicate {
            return Err(OmniError::conflict(
                "an earlier attempt may have published this post already (outcome unknown). \
                 Check the platform; if the post is missing, retry with allow_duplicate=true",
            ));
        }
        let max_age = ChronoDuration::from_std(self.cfg.max_age).unwrap_or(ChronoDuration::days(1));
        let key = if d.ambiguous {
            format!("ochna-{}-r{}", d.id, d.attempt)
        } else {
            d.idempotency_key.clone()
        };
        sqlx::query(
            "UPDATE ochna_omni_deliveries SET state = 'queued', max_attempts = failures + $2, next_attempt_at = now(), \
             deadline = GREATEST(deadline, now() + $3), ambiguous = false, first_ambiguous_at = NULL, \
             idempotency_key = $4, locked_by = NULL, locked_until = NULL, updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(self.cfg.max_attempts)
        .bind(max_age)
        .bind(&key)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE ochna_omni_channels SET backoff_until = NULL WHERE id = $1")
            .bind(d.channel_id)
            .execute(&mut *tx)
            .await?;
        self.log_c(
            &mut tx,
            caller,
            actions::DELIVERY_RETRY,
            DELIVERIES_COLLECTION,
            id,
            json!({ "post": d.post_id, "channel": d.channel_id, "allow_duplicate": allow_duplicate && d.ambiguous }),
        )
        .await?;
        self.notify(&mut tx).await?;
        tx.commit().await?;
        self.get_delivery(id).await
    }

    /// Cancel a delivery that has not started.
    pub async fn cancel_delivery(&self, caller: &Caller, id: Uuid) -> Result<DeliveryDetail> {
        let mut tx = self.pool.begin().await?;
        let row: Option<(String, Uuid)> = sqlx::query_as(
            "UPDATE ochna_omni_deliveries SET state = 'cancelled', updated_at = now() \
             WHERE id = $1 AND state = 'queued' RETURNING state, post_id",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((_, post_id)) = row else {
            let exists: Option<(String,)> =
                sqlx::query_as("SELECT state FROM ochna_omni_deliveries WHERE id = $1")
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?;
            return Err(match exists {
                None => OmniError::NotFound("delivery"),
                Some((s,)) => OmniError::conflict(format!(
                    "the delivery is {s}; only a queued one can be cancelled"
                )),
            });
        };
        self.log_c(
            &mut tx,
            caller,
            actions::DELIVERY_CANCEL,
            DELIVERIES_COLLECTION,
            id,
            json!({ "post": post_id }),
        )
        .await?;
        tx.commit().await?;
        self.get_delivery(id).await
    }

    /// Delete a sent post from its platform.
    pub async fn unpublish_delivery(&self, caller: &Caller, id: Uuid) -> Result<DeliveryDetail> {
        Self::require_publish(caller)?;
        let d = self.get_delivery(id).await?.delivery;
        if d.state != "sent" || d.unpublished_at.is_some() {
            return Err(OmniError::conflict(
                "only a sent delivery that is still published can be unpublished",
            ));
        }
        let external = d
            .external_id
            .clone()
            .ok_or_else(|| OmniError::Internal("sent without an id".into()))?;
        let (kind, config, creds) = self.channel_secret(d.channel_id).await?;
        let adapter = self.adapters.build(kind, &config, &creds)?;
        if !adapter.capabilities().can_delete {
            return Err(OmniError::conflict(
                "this platform adapter cannot delete posts",
            ));
        }
        adapter.delete(&external).await.map_err(platform_error)?;
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE ochna_omni_deliveries SET unpublished_at = now(), updated_at = now() WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        self.log_c(
            &mut tx,
            caller,
            actions::DELIVERY_UNPUBLISH,
            DELIVERIES_COLLECTION,
            id,
            json!({ "post": d.post_id }),
        )
        .await?;
        tx.commit().await?;
        self.get_delivery(id).await
    }

    pub async fn status(&self) -> Result<Status> {
        let rows: Vec<(String, i64)> =
            sqlx::query_as("SELECT state, count(*) FROM ochna_omni_deliveries GROUP BY state")
                .fetch_all(&self.pool)
                .await?;
        let (attention,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM ochna_omni_channels WHERE status = 'credentials_invalid'",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(Status {
            deliveries: rows.into_iter().collect(),
            channels_needing_attention: attention,
            vault_key_id: self.vault.key_id().to_string(),
        })
    }
}

impl ChannelPatch {
    fn credentials_given(&self) -> bool {
        self.credentials.is_some()
    }
}

fn unique_name_error(e: sqlx::Error, message: &str) -> OmniError {
    match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => OmniError::conflict(message),
        _ => OmniError::Database(e),
    }
}
