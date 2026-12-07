-- Agents: first-class principals with an owner (ADR-010), and their tokens.

CREATE TABLE IF NOT EXISTS ochna_agents (
    id                 uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    name               text        NOT NULL,
    description        text        NOT NULL DEFAULT '',
    -- The user the agent acts for. Deleting the user deletes their agents.
    owner_user_id      uuid        NOT NULL REFERENCES ochna_users (id) ON DELETE CASCADE,
    status             text        NOT NULL DEFAULT 'active',
    autonomy_level     text        NOT NULL DEFAULT 'draft',
    -- A role whose permissions cap the agent (NULL = the owner's role only).
    -- RESTRICT: deleting the cap role would silently widen the agent's rights.
    cap_role_id        uuid        REFERENCES ochna_roles (id) ON DELETE RESTRICT,
    -- Budgets: stored only, not enforced yet.
    max_runs_per_day   integer,
    max_tokens_per_day bigint,
    created_at         timestamptz NOT NULL DEFAULT now(),
    updated_at         timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT ochna_agents_status_valid CHECK (status IN ('active', 'paused')),
    CONSTRAINT ochna_agents_autonomy_valid
        CHECK (autonomy_level IN ('suggest', 'draft', 'edit', 'publish')),
    CONSTRAINT ochna_agents_name_not_blank CHECK (btrim(name) <> ''),
    CONSTRAINT ochna_agents_budgets_positive
        CHECK ((max_runs_per_day IS NULL OR max_runs_per_day >= 0)
           AND (max_tokens_per_day IS NULL OR max_tokens_per_day >= 0))
);
CREATE INDEX IF NOT EXISTS ochna_agents_owner_idx ON ochna_agents (owner_user_id);
CREATE INDEX IF NOT EXISTS ochna_agents_cap_role_idx ON ochna_agents (cap_role_id);

-- Agent tokens (`ochna_agt_...`). Only the sha256 of the secret is stored.
CREATE TABLE IF NOT EXISTS ochna_agent_tokens (
    id           uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id     uuid        NOT NULL REFERENCES ochna_agents (id) ON DELETE CASCADE,
    name         text        NOT NULL,
    token_hash   bytea       NOT NULL,
    prefix       text        NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    expires_at   timestamptz,
    last_used_at timestamptz,
    revoked_at   timestamptz,
    CONSTRAINT ochna_agent_tokens_hash_len CHECK (octet_length(token_hash) = 32)
);
CREATE UNIQUE INDEX IF NOT EXISTS ochna_agent_tokens_hash_key ON ochna_agent_tokens (token_hash);
CREATE INDEX IF NOT EXISTS ochna_agent_tokens_agent_idx ON ochna_agent_tokens (agent_id);
