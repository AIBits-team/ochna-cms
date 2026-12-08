# ADR-014: Omnichannel publishing: channels, posts, deliveries, at-least-once with idempotency

- **Status:** Proposed
- **Date:** 2026-12-08
- **Deciders:** Ochna maintainers

## Context

Phase 3 needs a post to reach Telegram, a Facebook Page and Mastodon from Ochna, scheduled, approved by a
person, delivered once per platform, with the result recorded. The architecture proposal calls this the
omnichannel service: channel adapters, a post scheduler with idempotency and rate limits, a token vault and
approvals. Constraints:

- A publisher is a distributed system talking to systems it does not control. A call can succeed on the platform
  and still look failed to us (connection reset, timeout, a process killed between the answer and our write).
  Exactly-once is impossible; the achievable goal is **at-least-once with the duplicates prevented wherever the
  platform gives us a means**, and an honest, visible state where it does not.
- Credentials of third-party accounts are the most dangerous data Ochna stores. They must be encrypted, never
  logged, and never returned.
- Permissions are decided by the existing model (ADR-003, ADR-010); there is no `publish` permission in
  `ochna-auth` yet and the content workflow stream (parallel work) is adding draft/published states, which this
  stream must not depend on.
- One binary today (ADR-004): the engine must run inside `ochna-server`, but must not depend on its types, so that a
  separate service role can run it later.

## Decision

A new crate `ochna-omni` (own tables `ochna_omni_*`, own idempotent migrations like `ochna-audit`, advisory lock
`ochnaomn`) holds the engine ([`Omni`]). `ochna-server` mounts REST routes under `/omni` and, when configured,
runs the delivery worker in the same process. The engine depends on `ochna-audit` (activity log) and `ochna-auth`
(only for the permission helper), not on `ochna-server`.

### Data model

| Table | Content |
| ----- | ------- |
| `ochna_omni_channels` | A connected account: `kind` (`telegram`, `facebook`, `mastodon`), `name`, `status` (`active`, `disabled`, `credentials_invalid`), non-secret `config` (chat id, page id, instance URL, visibility, character limit), `credentials` (**encrypted envelope**), per-channel rate limit (`rate_per_minute`, `burst`, token bucket state), `backoff_until`, `consecutive_failures`, last ok / error. |
| `ochna_omni_posts` | Content (`body`, `link`, `media` image URLs with alt text, `title`), targets `channel_ids`, `publish_at` (null = as soon as approved), optional **source link** `source_collection` + `source_item`, `status` (`pending_approval`, `approved`, `rejected`, `cancelled`), who created and who decided. Immutable once approved. |
| `ochna_omni_deliveries` | One row per (post, channel) (unique): `state` (`queued`, `sending`, `sent`, `failed`, `cancelled`), `attempt`, `failures`, `max_attempts`, `next_attempt_at`, `deadline`, lease (`locked_by`, `locked_until`), `idempotency_key`, `ambiguous` + `first_ambiguous_at`, result (`external_id`, `external_url`, `sent_at`, `unpublished_at`), last error (class and text). |
| `ochna_omni_attempts` | History, one row per attempt: node, start, end, outcome (`started`, `sent`, `recovered`, `retry`, `rate_limited`, `credentials_invalid`, `failed`, `unknown_outcome`, `duplicate_suspected`, `abandoned`), HTTP status, error class, message. No secrets. |

Deliveries are created when a post is **approved**, in the approval's transaction (`ON CONFLICT DO NOTHING` on
`(post_id, channel_id)`), with the idempotency key `ochna-<delivery id>` stored in the row. Nothing is queued
before approval. A channel with history cannot be deleted (disable it); the history keeps its meaning.

**The CMS item as source.** A post may carry `source_collection` and `source_item` (the collection name and the
item key, validated as names only). The engine never reads the item: the caller (an editor in the admin, an
agent, a content workflow hook later) copies the text it wants announced into the post. The link makes
`GET /omni/posts?source_collection=&source_item=` answer "was this item announced, where, with what result?". We
do not depend on draft / published states: when the content workflow stream lands, a hook there can create a post
on publish; nothing in this ADR changes.

### Delivery protocol (at-least-once)

1. **Claim** (one transaction): `SELECT ... FOR UPDATE OF d SKIP LOCKED` picks a due `queued` delivery whose channel
   is `active` and not in back-off; the channel row is locked with `FOR NO KEY UPDATE SKIP LOCKED` (a claimer never
   waits for a lock: two nodes locking channels in different orders would deadlock, which the test of two racing
   nodes found), one token is taken from the channel's bucket, no other delivery of the channel may be `sending`
   (one call at a time per channel across all nodes, so a rate limit or outage is seen by the next claim and order
   is kept), then `state = 'sending'`, `attempt = attempt + 1`, a lease (`OCHNA_OMNI_LEASE_SECS`) and an `attempts`
   row `started` are written and committed **before** the platform is called. The idempotency key was stored at
   approval.
2. **Call** the adapter with the key.
3. **Record** the outcome in one transaction, fenced by `(state = 'sending', attempt, locked_by)` so a worker whose
   lease was taken over cannot overwrite the new owner. A **success is not fenced** (the post exists whoever owns
   the lease now) and is recorded unless the delivery is already `sent`; in that case the attempt is marked
   `duplicate_suspected` and an error is logged (the one remaining double-publish path: a lease expiring in the
   middle of a call, see below).

`NOTIFY ochna_omni` (sent on approve, retry, reschedule, channel change) wakes workers; they also poll
(`OCHNA_OMNI_POLL_SECS`). Several workers on several nodes are the normal case; there is no leader.

**Crash recovery.** A worker that dies after step 1 leaves a `sending` row. Each pass first runs the reaper: rows
with an expired lease go back to `queued` with `ambiguous = true` (and `failures + 1`), because the platform may
have accepted the post. An **ambiguous delivery is resolved before anything is sent again** (below).

### The unavoidable window and how each platform is handled

The window: the platform accepted the post, then we lost the answer (connection dropped, timeout, 5xx after
processing, a crash before step 3). We cannot know. What can be done differs per platform:

| Platform | Idempotency key | Look-up | What the engine does after an unknown outcome |
| -------- | --------------- | ------- | --------------------------------------------- |
| Mastodon | `Idempotency-Key` header, kept 1 hour | no need | Retry **with the same key**: the instance returns the first status if it exists. Inside the window (55 minutes, a margin below the documented hour) this is safe. After the window the delivery **fails as `outcome_unknown`** instead of retrying blindly. |
| Facebook Page | none (a duplicate-text filter, error 506, is a filter, not a guarantee) | `GET /{page}/posts` | **Look the post up**: a post with the same text created since the first ambiguous attempt means "it was published": the delivery becomes `sent` (attempt outcome `recovered`) and nothing is sent. Not found: publish. Needs `pages_read_engagement`. Residual risk: the Graph API listing is eventually consistent, so a post made seconds ago may not be listed yet; retries are spaced by the back-off (30 s and more). |
| Telegram | none | none (bots cannot list what they sent) | **Do not retry blindly.** The delivery fails with class `outcome_unknown` and a person decides: check the chat, and if the message is missing `POST /omni/deliveries/{id}/retry` with `allow_duplicate: true` (the delivery gets a new key). A channel may opt into blind retries with `config.retry_unknown_outcome: true` (then a duplicate is possible). Only 500, 502, 504 and "no answer" count as unknown for Telegram; 503 means the service refused the request, and 429/4xx are definite. |

What is *not* ambiguous and retried freely: connection refused (nothing sent), `429` and the platforms' rate-limit
codes (not processed), any definite 4xx. Rejected credentials are not ambiguous either.

The remaining double-publish path is a **lease that expires while the call is still running** (a call slower than the
lease, 5 minutes by default, against a 30 s client timeout, so only a frozen process): the reaper may then let
another worker publish. Mastodon is protected by its key, Facebook by the look-up, Telegram is not. This is the
reason the lease is much longer than the request timeout.

### Retry, back-off and rate limits

- **Classification** is the adapter's job (`Channel::classify_error`): `Retryable`, `Permanent`,
  `RateLimited { retry_after }`. The raw error carries HTTP status, platform code, a credential-free message,
  `retry_after`, where the call failed (`Connect` = nothing sent, `NoAnswer`) and flags `credentials_invalid` and
  `outcome_unknown`.
- **Retryable**: `failures + 1`; delay `base * 2^(failures-1)` capped, +-20 % jitter (defaults 30 s, cap 1 h); at
  `OCHNA_OMNI_MAX_ATTEMPTS` (8) the delivery fails (`retries_exhausted`). The channel also backs off (its own
  `consecutive_failures` drive `backoff_until`), so **an outage delays only that platform** and the other channels
  are untouched, without hammering the failing one with every queued post.
- **Rate limited** (429, Telegram `retry_after`, Mastodon `Retry-After` / `X-RateLimit-Reset`, Facebook codes 4,
  17, 32, 341, 613 and 80000-80099 with the wait from `x-business-use-case-usage` when present): the delivery is
  requeued after the hint (clamped to 1 s .. 6 h, default 60 s), the channel waits too, and it is **not counted as a
  failure**.
- **Rejected credentials** (401/403, Facebook 190/102, Mastodon 403): the delivery is requeued without counting a
  failure and the channel becomes `credentials_invalid`; nothing is attempted until someone replaces the
  credentials (`PATCH /omni/channels/{id}`, which validates them first). Deliveries wait; they are not failed for a
  problem that is not theirs.
- **Staleness**: a delivery whose `deadline` (scheduled time + `OCHNA_OMNI_MAX_AGE_SECS`, 24 h) has passed is
  failed as `expired` instead of publishing an old announcement.
- **Per-channel limiter**: a token bucket in the channel row, shared by all nodes (refilled at `rate_per_minute`, at
  most `burst`), one token per attempt. Defaults by platform (Telegram 20/min, Facebook 20/min, Mastodon 30/min;
  global default `OCHNA_OMNI_RATE_PER_MINUTE`), per-channel override. When empty, the delivery is pushed to the
  time the bucket holds a token again.

### Secrets

- `OCHNA_OMNI_SECRET_KEY` (32 random bytes, base64 or 64 hex digits) encrypts credentials with
  **ChaCha20-Poly1305** (`chacha20poly1305` from RustCrypto, MIT OR Apache-2.0; `cargo deny` passes), a random
  96-bit nonce per encryption, and the channel id as associated data (a ciphertext cannot be moved to another
  row). Envelope: `ov1.<key id>.<base64url(nonce || ciphertext)>`. `OCHNA_OMNI_SECRET_KEY_PREVIOUS` (comma
  separated) lets old rows decrypt during a rotation; at start every row sealed with another key is re-sealed with
  the current one. Without a key the feature is off (`/omni` answers `503 omni_disabled`); a key that is set but
  invalid stops the server.
- Credentials are accepted only at creation or replacement, validated against the platform, and **never returned**:
  the channel type has no credentials field, the SQL that fills it does not select the column. `config` is stored in
  clear, so unknown keys are refused (a token pasted into `config` is an error, not a leak). Error messages from
  adapters have the token removed; the HTTP client strips URLs from errors (a Telegram URL contains the bot token);
  the activity log records only *which* settings changed. A test drives failing deliveries under TRACE logging and
  asserts no secret appears in responses, logs, activity or any table other than the sealed column.
- Server-side request forgery: URLs that clients choose and the server calls (the Mastodon instance, images it
  downloads) must be `https` and not an IP literal in a loopback, private or link-local range, nor `localhost`,
  `.local`, `.internal`; the client follows no redirects. A host *name* that resolves to a private address is not
  caught (DNS rebinding): restrict egress at the network level where that matters. `OCHNA_OMNI_ALLOW_INSECURE_URLS`
  disables the checks for tests and local demos.
- The platform base URLs of Telegram and Facebook are server configuration, not channel data, so an API user cannot
  redirect credentials.

### Approvals and permissions

No new permission system: three reserved pseudo-collections in the ordinary role permissions
(`PUT /roles/{id}/permissions`), only "allowed or not" is evaluated (field lists and row filters do not apply):

- `ochna_omni_channels` create / read / update / delete: manage connected accounts;
- `ochna_omni_posts` create / read / update: write, list, edit, cancel posts and deliveries;
- `ochna_omni_publish` **update**: **the publish ability**: approve, reject, schedule, retry, unpublish.

Administrators have everything. A post is always created `pending_approval`; creating one only *proposes*. Approval
needs the publish ability; `"approve": true` on creation is honoured only for such callers (anyone else gets 403 and
nothing is created). Agents (ADR-010): their permissions are the owner's intersected with the cap role as usual and,
in addition, an agent **has the publish ability only at autonomy `publish`**; below it, it can only propose. Agents
never manage channels (they hold credentials), also when admin-owned with an admin cap. A person approving their own
post is allowed (no four-eyes rule yet). When the content workflow stream adds a first-class `publish` permission
to `ochna-auth`, `authz.rs` is the one place to switch over.

Every state-changing call writes an `ochna-audit` activity entry in the same transaction (`omni.channel_create`,
`..._update`, `..._delete`, `omni.post_create`, `..._update`, `..._approve`, `..._reject`, `..._cancel`,
`..._reschedule`, `omni.delivery_sent`, `..._failed`, `..._retry`, `..._cancel`, `..._unpublish`); the worker's
entries have the actor `system`.

### Adapter contract

`trait Channel`: `validate_credentials`, `publish(request) -> {external_id, url}`, `delete`, `find_existing`,
`classify_error`, `capabilities` (text and caption limits, image count, idempotency window, look-up, default rate).
Adapters are built per call from the decrypted credentials. Telegram (sendMessage / sendPhoto), Facebook Page
(`/feed`, `/photos`) and Mastodon (`/api/v1/statuses` with `Idempotency-Key`, media upload with processing poll) are
implemented against the documented contracts, cited in the adapter modules. Posts are validated against every
target at creation (length with each platform's counting, image count).

### Deployment

`ochna-server` starts the engine and its worker when `OCHNA_OMNI_SECRET_KEY` is set (`OCHNA_OMNI_WORKER=false`
serves the API without delivering). All nodes may run workers. A later service role can run
`Omni::spawn_worker` alone against the same database.

## Consequences

- Posts do not duplicate where the platform lets us prevent it (Mastodon key, Facebook look-up) and are never
  silently retried blind where it does not (Telegram): the cost is a delivery in `failed` / `outcome_unknown` that
  a person must settle, visible in the API, with a clear retry path.
- One call at a time per channel bounds throughput to one platform call latency per channel (a few per second),
  far above the platform limits, and makes limits and outages deterministic.
- Facebook's look-up depends on an extra permission and on listing consistency; the engine degrades to publishing
  after the back-off, which is the residual duplicate risk named above.
- Approval-time delivery creation means editing an approved post is not possible (cancel and create again).
- Permission rows for pseudo-collections are interim. The admin's permission matrix lists the schema's
  collections only, so these rows are set through `PUT /roles/{id}/permissions` (the matrix works on the saved list,
  so it should keep them when it saves a role; not verified in a browser) until the admin gains an Omni screen or a
  real `publish` permission exists.
- Not done: OAuth connect flows (tokens are pasted, Facebook Page tokens are long-lived and must be renewed by a
  person; the `credentials_invalid` state makes expiry visible), per-channel text variants, several images per post
  on Telegram and Facebook, video, scheduled posts delegated to the platform (we schedule ourselves), reading
  engagement back, webhooks, four-eyes approval, a worker-only service role binary, per-tenant keys. Nothing was run
  against the real platforms (no credentials): see `docs/omni-runbook.md`.

## Alternatives considered

- **Exactly-once through a transactional outbox only.** The outbox (our `queued` -> `sending` -> `sent` rows) gives
  durability, not exactly-once across the network boundary; pretending otherwise hides the window.
- **Retry blindly everywhere and accept duplicates.** Simple, and wrong for a public post; rejected for Telegram and
  for Mastodon past the key window. Available per channel as an explicit opt-in.
- **Fail every unknown outcome.** Safe but needlessly manual where a key or look-up exists.
- **Platform-side scheduling** (Facebook `scheduled_publish_time`, Mastodon `scheduled_at`, Telegram has none):
  uneven across the three and bypasses our approval and rate model; we schedule ourselves.
- **Advisory locks or an in-memory queue per node** instead of `SKIP LOCKED` rows: lose work on restart or serialise
  nodes; rows survive crashes and give an audit trail.
- **A message broker** (NATS appears in the dev compose file): one more moving part for a volume PostgreSQL handles;
  can be revisited behind the same `Omni` API.
- **A new `publish` action in `ochna-auth`** now: touches the permission schema owned by other streams and the
  content workflow; the reserved collections work with today's model and are easy to migrate.
- **External secret managers (KMS, Vault)**: the right production answer for some deployments; the `Vault` type is
  the seam for one. An environment key is the smallest thing that is not plain text in the database.
