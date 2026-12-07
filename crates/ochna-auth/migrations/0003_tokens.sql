-- API tokens and refresh tokens. Only sha256 hashes of the secrets are stored.

CREATE TABLE IF NOT EXISTS ochna_api_tokens (
    id           uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id      uuid        NOT NULL REFERENCES ochna_users (id) ON DELETE CASCADE,
    name         text        NOT NULL,
    -- sha256 of the full token string.
    token_hash   bytea       NOT NULL,
    -- First 8 characters of the random part, for display only.
    prefix       text        NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    expires_at   timestamptz,
    last_used_at timestamptz,
    revoked_at   timestamptz,
    CONSTRAINT ochna_api_tokens_hash_len CHECK (octet_length(token_hash) = 32)
);
CREATE UNIQUE INDEX IF NOT EXISTS ochna_api_tokens_hash_key ON ochna_api_tokens (token_hash);
CREATE INDEX IF NOT EXISTS ochna_api_tokens_user_idx ON ochna_api_tokens (user_id);

CREATE TABLE IF NOT EXISTS ochna_refresh_tokens (
    id          uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id     uuid        NOT NULL REFERENCES ochna_users (id) ON DELETE CASCADE,
    token_hash  bytea       NOT NULL,
    -- All tokens descending from one login share a family; reuse of a spent
    -- token revokes the whole family.
    family_id   uuid        NOT NULL,
    expires_at  timestamptz NOT NULL,
    revoked_at  timestamptz,
    -- The token that replaced this one when it was rotated.
    replaced_by uuid        REFERENCES ochna_refresh_tokens (id) ON DELETE SET NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    user_agent  text,
    ip          text,
    CONSTRAINT ochna_refresh_tokens_hash_len CHECK (octet_length(token_hash) = 32)
);
CREATE UNIQUE INDEX IF NOT EXISTS ochna_refresh_tokens_hash_key
    ON ochna_refresh_tokens (token_hash);
CREATE INDEX IF NOT EXISTS ochna_refresh_tokens_family_idx ON ochna_refresh_tokens (family_id);
CREATE INDEX IF NOT EXISTS ochna_refresh_tokens_user_active_idx
    ON ochna_refresh_tokens (user_id) WHERE revoked_at IS NULL;
CREATE INDEX IF NOT EXISTS ochna_refresh_tokens_expires_idx
    ON ochna_refresh_tokens (expires_at);
