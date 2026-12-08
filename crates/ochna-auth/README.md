# ochna-auth

Users, roles, permissions, sessions and API tokens for Ochna CMS, plus the policy
evaluator the enforcement point (ADR-003) uses to decide what a caller may do.

* PostgreSQL only (16+: it relies on `NULLS NOT DISTINCT` unique indexes).
* Owns its own tables and migrations (`ochna_auth_migrations`), independent of the
  workspace sqlx migrator that `ochna-db` owns.
* Transport agnostic: no HTTP types. `AuthError::code()` and `AuthError::http_status()`
  are provided for adapters.

## Quick start

```rust
use ochna_auth::{AuthConfig, AuthService};

let cfg = AuthConfig::from_env()?;                    // OCHNA_JWT_SECRET (>= 32 bytes) etc.
let auth = AuthService::init(pool.clone(), cfg).await?; // migrate + build + load policy
let _listener = auth.policy().start_listener(&pool, std::time::Duration::from_secs(30)).await?;
auth.bootstrap_admin("admin@example.com", &initial_password).await?; // no-op once users exist

// per request
let who = match bearer_from_header(auth_header) {
    Some(token) => auth.verify_bearer(token).await?,   // JWT or ochna_pat_ token
    None => Accountability::anonymous(),
};
match auth.policy().resolve(&who, "articles", Action::Read) {
    Some(p) => { /* restrict to p.fields, AND p.filter into the query */ }
    None => { /* forbidden */ }
}
```

## Data model

| table | purpose |
| ----- | ------- |
| `ochna_auth_migrations` | `(name, applied_at, checksum)`: steps applied by this crate |
| `ochna_roles` | `id, name (unique, case-insensitive), description, admin_access, app_access, is_system, created_at, updated_at` |
| `ochna_users` | `id, email (stored lower-case, unique, CHECK email = lower(email)), password_hash (argon2id PHC, NULL for invited), first_name, last_name, status (active/suspended/invited), role_id -> roles (RESTRICT, nullable), created_at, updated_at, last_login_at` |
| `ochna_permissions` | `id, role_id -> roles (CASCADE; NULL = Public), collection, action (create/read/update/delete/publish), fields text[] (NULL = all), filter jsonb (object, opaque), validation jsonb, presets jsonb`; unique `(role_id, collection, action) NULLS NOT DISTINCT` |
| `ochna_api_tokens` | `id, user_id, name, token_hash bytea (sha256, unique), prefix, created_at, expires_at, last_used_at, revoked_at` |
| `ochna_refresh_tokens` | `id, user_id, token_hash bytea (sha256, unique), family_id, expires_at, revoked_at, replaced_by, created_at, user_agent, ip` |

Notable details:

* A trigger on `ochna_permissions` runs `pg_notify('ochna_auth', 'permissions')` for any
  change (service calls, direct SQL, role-deletion cascades), so every node's policy
  reloads without the application having to remember to notify.
* `filter` is stored and returned verbatim. This crate never interprets it; it only
  requires it to be a JSON object (also enforced by a CHECK constraint).
* Indexes: unique email, unique token hashes, `family_id`, partial index on active
  refresh tokens per user, `expires_at` (purging), `role_id`, `status`, permission `collection`.
* Migrations run in ONE transaction under `pg_advisory_xact_lock`, so nodes starting
  together serialise and each step is applied exactly once. A step whose SQL changed after
  it was applied is refused (checksum mismatch). Never edit a released step; append one.

### Roles

* `Administrator` (`admin_access = true`) is created by `bootstrap_admin` and flagged
  `is_system`: it cannot be deleted, renamed or demoted. `Administrator` and `Public` are
  reserved names for ordinary roles.
* **Public** is a pseudo role with no row: permissions with `role_id IS NULL`.
  `Role::public()` represents it (nil UUID). It applies to anonymous callers and to
  users that have no role. Authenticated users with a role do **not** inherit Public.
* A role cannot be deleted while users have it (foreign key `RESTRICT`, mapped to
  `AuthError::RoleInUse`; no check-then-delete race).

## Policy evaluation

`PolicyEngine` keeps an immutable `PolicySnapshot` behind `ArcSwap`. `resolve` is a
lock-free hash lookup:

```
resolve(&Accountability, collection, Action) -> Option<ResolvedPermission>
```

* authenticated admin -> `fields: None, filter: None, validation: None, presets: {}` for anything
* role user -> that role's row for (collection, action), else `None`
* no role / anonymous -> the Public row, else `None`
* `fields: None` = all fields, `Some([])` = none. `"*"` in input is normalised to `None`.
* `presets` is always a JSON object. `filter`/`validation` are passed through untouched.
* Fail-closed: an engine that has not loaded yet denies every non-admin.
* `Accountability.admin` is trusted, but an anonymous accountability (nil user id) is never
  treated as admin even if the flag is forged.

Keeping `engine.snapshot()` for the whole request makes every check in that request see
the same permissions while the next request already sees new ones.

Reload paths: `reload(&PgPool)` (immediate, used by the writing node after commit),
`start_listener` (LISTEN on `ochna_auth`, reload on notification, plus a periodic
fallback reload because notifications are lost while a connection is down). Measured
propagation to another node is about 10-15 ms in the tests.

## Token lifecycle

```
login(email, password, ip, ua)
   |   throttle check -> argon2id verify (dummy verify for unknown accounts)
   v
access JWT (HS256, 15 min)   +   refresh token (ochna_rt_<256 bit>, 30 days, new family)
   |                                   |
   | Authorization: Bearer ...         | refresh(token)
   v                                   v
verify_bearer -> Accountability     old token marked used (revoked_at, replaced_by = new)
                                    new refresh token, SAME family + new access JWT
```

* **Access tokens**: HS256 JWT with claims `sub` (user), `role`, `admin`, `app`, `iat`, `exp`,
  `jti`, `iss`. The algorithm is pinned: `none`, HS384/512, RS*/ES* headers are rejected.
  The secret must be at least 32 bytes. Verification is stateless by default, so a
  suspended user's (or demoted admin's) access token is accepted until it expires (at
  most `access_ttl`, 15 minutes). Set `revalidate_jwt` to re-read user and role from the
  database on every request instead.
* **Refresh tokens**: random 256-bit secret, only `sha256` stored. Single use: refreshing
  consumes the token and issues its successor in the same family.
  **Reuse detection**: presenting a token that was already used or revoked revokes the whole
  family (the session that may have been stolen) and returns `token_invalid`. Two
  concurrent refreshes with the same token therefore end the session; clients must
  serialise refreshes. Rows are locked (`FOR UPDATE`) so exactly one rotation can win.
* `logout(refresh_token)` revokes the token's family (idempotent, silent for unknown tokens).
  `change_password` / `set_password`, suspending a user and `revoke_all_sessions` revoke
  all of a user's refresh tokens.
* **API tokens**: `ochna_pat_<256 bit>`, shown once at creation, only `sha256` stored, with the
  first 8 characters of the random part kept as `prefix` for display. They act as their
  user with the user's *current* role; every use checks revocation, expiry and user status
  in the database. `last_used_at` is updated at most once a minute per token. Comparison of
  the stored hash is constant-time.
* **Login throttling**: in-memory per `(email, ip)`. 5 free failures, then lockouts of
  5 s, 10 s, 20 s ... up to 15 min; success clears the key. Throttled callers get
  `too_many_attempts` without any credential check. Implement `LoginLimiter` for a
  cluster-wide limiter and pass it with `AuthService::with_limiter`. The same limiter guards
  current-password guesses in `change_password`.
* `purge_expired_tokens()` deletes expired refresh tokens; call it periodically.

## Passwords

argon2id, PHC strings, default `m = 46 MiB, t = 1, p = 1` (OWASP). Policy: 10 to 128
characters, not blank, not equal to the email. Hashing runs on the blocking pool behind a
semaphore. Hashes are upgraded on login when the configured parameters change. Unknown
accounts and accounts without a password trigger a dummy verification so timing does not
reveal which emails exist. Emails are trimmed and lower-cased (`normalize_email`).

## Errors

`AuthError::code()` is stable:

| code | meaning | HTTP |
| ---- | ------- | ---- |
| `invalid_credentials` | wrong/unknown/suspended/invited, deliberately indistinguishable | 401 |
| `token_expired` | JWT, API token or refresh token past expiry | 401 |
| `token_invalid` | malformed, tampered, revoked, unknown, reused, or the owner may not act | 401 |
| `forbidden` | authenticated but not allowed | 403 |
| `too_many_attempts` | throttled, `retry_after` in the variant | 429 |
| `user_exists`, `role_exists`, `role_in_use`, `duplicate_permission` | conflicts | 409 |
| `weak_password`, `invalid_input` | validation | 422 |
| `not_found` | referenced entity missing | 404 |
| `configuration_error`, `migration_failed`, `internal_error` | server side | 500 |

Database errors display as `internal error`; the cause is only available via `source()`.
Secrets use `SecretString`, whose `Debug` prints `[REDACTED]`; it has no `Display` and no
`Serialize`. `TokenPair` serialises its tokens (it is the response body) but its `Debug`
is redacted. Nothing in this crate logs tokens, passwords or hashes.

## Public API

* `migrate(&PgPool) -> Result<Vec<&'static str>>`
* `AuthService::{new, init, with_limiter, with_policy, policy, pool}`
* roles: `create_role, update_role, delete_role, get_role, list_roles`
* permissions: `set_permissions(Option<Uuid>, Vec<PermissionInput>)`, `list_permissions(Option<Uuid>)`
* users: `create_user, update_user, suspend_user, activate_user, delete_user, get_user, get_user_by_email, list_users`
* sessions: `login, refresh, logout, revoke_all_sessions, purge_expired_tokens`
* passwords: `change_password, set_password`
* API tokens: `create_api_token, revoke_api_token, list_api_tokens`
* `verify_bearer(&str) -> Result<Accountability>`, `verify_bearer_from(&str, Option<&str>)`, `bearer_from_header`
* `bootstrap_admin(email, password) -> BootstrapOutcome`
* `PolicyEngine::{new, from_records, snapshot, resolve, is_allowed, reload, start_listener}`
* pure pieces: `PolicySnapshot`, `JwtCodec`, `evaluate_refresh`, `MemoryLoginThrottle`,
  `validate_password`, `normalize_email`, `PasswordService`.

## Tests

Unit tests are pure. Integration tests create a database per test and need PostgreSQL 16:

```sh
crates/scripts/test-pg.sh start      # or any server; then
export TEST_DATABASE_URL=postgres://postgres@127.0.0.1:5433/ochna_test
cargo test -p ochna-auth
```

Test suites use `PasswordParams::insecure_fast_for_tests()` so they run in seconds; never
use it outside tests.
