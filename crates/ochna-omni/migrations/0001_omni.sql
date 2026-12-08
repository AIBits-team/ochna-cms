-- ochna-omni (ADR-014): channels, posts, deliveries, attempts.

-- A connected account on one platform. `credentials` is an encrypted envelope
-- (see vault.rs), never plain text; `config` holds the non-secret settings
-- (chat id, page id, instance URL).
CREATE TABLE IF NOT EXISTS ochna_omni_channels (
    id                   uuid             PRIMARY KEY,
    kind                 text             NOT NULL
        CHECK (kind IN ('telegram', 'facebook', 'mastodon')),
    name                 text             NOT NULL
        CHECK (btrim(name) <> '' AND length(name) <= 200),
    -- 'credentials_invalid': the platform rejected the token; deliveries wait
    -- until the credentials are replaced.
    status               text             NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'disabled', 'credentials_invalid')),
    config               jsonb            NOT NULL DEFAULT '{}'
        CHECK (jsonb_typeof(config) = 'object'),
    credentials          text             NOT NULL,
    -- What the platform said the account is ("@bot -> My channel"), shown in lists.
    account_label        text,
    -- Token bucket shared by all nodes: refilled at rate_per_minute, holds
    -- at most `burst` tokens; one attempt takes one token.
    rate_per_minute      integer          NOT NULL CHECK (rate_per_minute > 0),
    burst                integer          NOT NULL CHECK (burst > 0),
    bucket_tokens        double precision NOT NULL,
    bucket_updated_at    timestamptz      NOT NULL DEFAULT now(),
    -- No attempt on this channel before this time (platform rate limit or
    -- outage); other channels are not affected.
    backoff_until        timestamptz,
    consecutive_failures integer          NOT NULL DEFAULT 0,
    last_ok_at           timestamptz,
    last_error           text,
    last_error_at        timestamptz,
    created_by           jsonb            NOT NULL,
    created_at           timestamptz      NOT NULL DEFAULT now(),
    updated_at           timestamptz      NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX IF NOT EXISTS ochna_omni_channels_name_idx
    ON ochna_omni_channels (lower(name));

-- Content plus its targets. Immutable once approved.
CREATE TABLE IF NOT EXISTS ochna_omni_posts (
    id                uuid        PRIMARY KEY,
    title             text,
    body              text        NOT NULL DEFAULT '',
    link              text,
    media             jsonb       NOT NULL DEFAULT '[]'
        CHECK (jsonb_typeof(media) = 'array'),
    channel_ids       uuid[]      NOT NULL CHECK (cardinality(channel_ids) > 0),
    -- NULL = as soon as approved.
    publish_at        timestamptz,
    -- Optional link to the CMS item this post announces.
    source_collection text,
    source_item       text,
    status            text        NOT NULL DEFAULT 'pending_approval'
        CHECK (status IN ('pending_approval', 'approved', 'rejected', 'cancelled')),
    decision_note     text,
    approved_by       jsonb,
    approved_at       timestamptz,
    created_by        jsonb       NOT NULL,
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now(),
    CHECK ((source_collection IS NULL) = (source_item IS NULL))
);
CREATE INDEX IF NOT EXISTS ochna_omni_posts_status_idx
    ON ochna_omni_posts (status, created_at DESC);
CREATE INDEX IF NOT EXISTS ochna_omni_posts_source_idx
    ON ochna_omni_posts (source_collection, source_item)
    WHERE source_collection IS NOT NULL;

-- One row per (post, channel): the unit of work of the scheduler.
CREATE TABLE IF NOT EXISTS ochna_omni_deliveries (
    id                  uuid        PRIMARY KEY,
    post_id             uuid        NOT NULL REFERENCES ochna_omni_posts (id) ON DELETE CASCADE,
    channel_id          uuid        NOT NULL REFERENCES ochna_omni_channels (id),
    state               text        NOT NULL DEFAULT 'queued'
        CHECK (state IN ('queued', 'sending', 'sent', 'failed', 'cancelled')),
    -- Attempts started so far (incremented when a worker claims the row, i.e.
    -- BEFORE the platform is called).
    attempt             integer     NOT NULL DEFAULT 0,
    -- Failed attempts (retryable errors and lost leases); rate limit answers
    -- and rejected credentials are not failures. `failures >= max_attempts`
    -- ends in 'failed'.
    failures            integer     NOT NULL DEFAULT 0,
    max_attempts        integer     NOT NULL,
    next_attempt_at     timestamptz NOT NULL,
    -- Past this moment the post is stale and is not published any more.
    deadline            timestamptz NOT NULL,
    -- Lease of the worker holding the row in state 'sending'.
    locked_by           text,
    locked_until        timestamptz,
    -- Stored before the first call; sent to platforms that honour one.
    idempotency_key     text        NOT NULL,
    -- An attempt may have reached the platform without us seeing the answer.
    ambiguous           boolean     NOT NULL DEFAULT false,
    first_ambiguous_at  timestamptz,
    external_id         text,
    external_url        text,
    sent_at             timestamptz,
    unpublished_at      timestamptz,
    last_error_class    text,
    last_error          text,
    last_error_at       timestamptz,
    created_at          timestamptz NOT NULL DEFAULT now(),
    updated_at          timestamptz NOT NULL DEFAULT now(),
    UNIQUE (post_id, channel_id)
);
CREATE INDEX IF NOT EXISTS ochna_omni_deliveries_due_idx
    ON ochna_omni_deliveries (next_attempt_at) WHERE state = 'queued';
CREATE INDEX IF NOT EXISTS ochna_omni_deliveries_lease_idx
    ON ochna_omni_deliveries (locked_until) WHERE state = 'sending';
CREATE INDEX IF NOT EXISTS ochna_omni_deliveries_channel_idx
    ON ochna_omni_deliveries (channel_id, state);

-- History of attempts (append-only by convention): what was tried and what
-- came back, without secrets.
CREATE TABLE IF NOT EXISTS ochna_omni_attempts (
    id           bigserial   PRIMARY KEY,
    delivery_id  uuid        NOT NULL REFERENCES ochna_omni_deliveries (id) ON DELETE CASCADE,
    attempt      integer     NOT NULL,
    node         text        NOT NULL,
    started_at   timestamptz NOT NULL DEFAULT now(),
    finished_at  timestamptz,
    -- started | sent | retry | rate_limited | failed | recovered |
    -- unknown_outcome | duplicate_suspected | abandoned
    outcome      text        NOT NULL,
    http_status  integer,
    error_class  text,
    message      text
);
CREATE INDEX IF NOT EXISTS ochna_omni_attempts_delivery_idx
    ON ochna_omni_attempts (delivery_id, id);
