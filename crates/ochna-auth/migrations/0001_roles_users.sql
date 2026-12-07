-- Roles and users.

CREATE TABLE IF NOT EXISTS ochna_roles (
    id           uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    name         text        NOT NULL,
    description  text        NOT NULL DEFAULT '',
    -- Unrestricted access to everything (bypasses every permission row).
    admin_access boolean     NOT NULL DEFAULT false,
    -- May use the admin application.
    app_access   boolean     NOT NULL DEFAULT true,
    -- Built-in role (the Administrator): cannot be deleted or demoted.
    is_system    boolean     NOT NULL DEFAULT false,
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT ochna_roles_name_not_blank CHECK (btrim(name) <> '')
);
-- Role names are unique case-insensitively.
CREATE UNIQUE INDEX IF NOT EXISTS ochna_roles_name_key ON ochna_roles (lower(name));

CREATE TABLE IF NOT EXISTS ochna_users (
    id            uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    -- Stored lower-case; the CHECK makes "citext-like" uniqueness hold even
    -- for writers that bypass this crate.
    email         text        NOT NULL,
    -- argon2id PHC string; NULL for invited users that have not set a password.
    password_hash text,
    first_name    text,
    last_name     text,
    status        text        NOT NULL DEFAULT 'active',
    -- NULL = no role: the user is treated like the Public role.
    role_id       uuid        REFERENCES ochna_roles (id) ON DELETE RESTRICT,
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now(),
    last_login_at timestamptz,
    CONSTRAINT ochna_users_email_lowercase CHECK (email = lower(email)),
    CONSTRAINT ochna_users_email_not_blank CHECK (btrim(email) <> ''),
    CONSTRAINT ochna_users_status_valid CHECK (status IN ('active', 'suspended', 'invited'))
);
CREATE UNIQUE INDEX IF NOT EXISTS ochna_users_email_key ON ochna_users (email);
CREATE INDEX IF NOT EXISTS ochna_users_role_id_idx ON ochna_users (role_id);
CREATE INDEX IF NOT EXISTS ochna_users_status_idx ON ochna_users (status);
