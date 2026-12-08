# Omnichannel publishing

Ochna can publish one post to **Telegram** (a channel or chat), a **Facebook Page** and a **Mastodon** account. A post is
written once, approved by a person with the publish ability, delivered once per platform, and the result (platform id and
URL, or the error) is recorded. The design, the delivery protocol and its limits are in
[ADR-014](adr/014-omni-publishing.md); this page is the usage guide. To try it with real accounts, follow the
[runbook](omni-runbook.md) (which has **not** been run by the authors, see there).

The engine is the crate `crates/ochna-omni`. In the all-in-one binary it is mounted under `/omni` and a background worker
delivers the posts. It is **off until `OCHNA_OMNI_SECRET_KEY` is set**; without it `/omni/*` answers `503 omni_disabled`.

## Turn it on

```sh
export OCHNA_OMNI_SECRET_KEY=$(openssl rand -base64 32)   # keep it: it decrypts the stored credentials
```

Keep that key in your secret store. Lose it and the stored channel credentials are unreadable (connect the channels again).
All variables are in [configuration.md](configuration.md#omnichannel-publishing).

## Try it without real accounts

The crate ships local stand-ins for the three platforms that check authentication and request shape like the real
ones (they are also what the tests run against):

```sh
cargo run -p ochna-omni --features test-support --example mock_platforms
```

It prints the base URLs and the credentials the mocks accept, and every 5 seconds what the platforms received. Start the
server with the printed `OCHNA_OMNI_TELEGRAM_API_BASE`, `OCHNA_OMNI_FACEBOOK_GRAPH_BASE` and
`OCHNA_OMNI_ALLOW_INSECURE_URLS=true` (needed for the plain-http, loopback Mastodon mock; never set it in production).
The commands below were run this way against the real server binary and the mocks.

## Permissions

There is no separate permission system: three reserved collection names are used in the ordinary role permissions
(`PUT /roles/{id}/permissions`). Administrators have everything.

| Collection | `create` | `read` | `update` | `delete` |
| ---------- | -------- | ------ | -------- | -------- |
| `ochna_omni_channels` | connect a channel | list, get | edit, validate, change credentials | remove |
| `ochna_omni_posts` | write a post (it only proposes) | list, get posts and deliveries | edit, cancel | unused |
| `ochna_omni_publish` | unused | unused | **the publish ability**: approve, reject, reschedule, retry, unpublish | unused |

Field lists and row filters of these permissions are not evaluated; only "allowed or not" counts. A person who writes posts
but cannot publish proposes; a person with the publish ability approves. Agents (ADR-010) never manage channels, can write
posts, and approve only at autonomy level `publish`.

```sh
API=http://localhost:8080
TOKEN=...   # an administrator or publisher
# An Editor role that may write posts and read channels, plus a Publisher role that may also approve:
curl -s -X PUT $API/roles/$PUBLISHER_ROLE/permissions -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '[
  {"collection":"ochna_omni_channels","action":"read"},
  {"collection":"ochna_omni_posts","action":"create"},
  {"collection":"ochna_omni_posts","action":"read"},
  {"collection":"ochna_omni_posts","action":"update"},
  {"collection":"ochna_omni_publish","action":"update"}
]'
```

`GET /omni/status` tells the caller what it may do (`access`).

## Channels

Credentials are sent once, are encrypted (ChaCha20-Poly1305, key from `OCHNA_OMNI_SECRET_KEY`) and are never returned
again, never logged and never put in the activity log. Creating a channel makes one call to the platform to validate the
credentials and learn the account name; a rejected credential is `422 credentials_rejected` and nothing is stored.

```sh
# Telegram: bot token from @BotFather; the bot must be an administrator of the channel
curl -s $API/omni/channels -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -d '{
  "kind":"telegram","name":"News channel",
  "config":{"chat_id":"@mychannel"},
  "credentials":{"bot_token":"123456:ABC..."}}'

# Facebook Page: the Page id and a Page access token
curl -s $API/omni/channels -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -d '{
  "kind":"facebook","name":"Company page",
  "config":{"page_id":"1122334455"},
  "credentials":{"page_access_token":"EAAB..."}}'

# Mastodon: instance origin (https only) and the application's access token
curl -s $API/omni/channels -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -d '{
  "kind":"mastodon","name":"Fediverse",
  "config":{"instance_url":"https://mastodon.example","visibility":"public"},
  "credentials":{"access_token":"..."}}'
```

The answer (`201`) carries the channel without credentials: `id`, `kind`, `name`, `status`, `config`, `account_label`
(for example `@mockuser`), `rate_per_minute`, `burst`, `backoff_until`, `consecutive_failures`, `last_ok_at`, `last_error`.
Optional fields on create: `rate_per_minute` and `burst` (per-channel rate limit; defaults per platform, see the ADR) and in
`config` `"retry_unknown_outcome": true` (see [Guarantees](#guarantees-and-their-limits)).

| Route | Action |
| ----- | ------ |
| `GET /omni/channels`, `GET /omni/channels/{id}` | list, get |
| `PATCH /omni/channels/{id}` | change `name`, `status` (`active` / `disabled`), `config`, `credentials` (replaced as a whole, re-validated), limits. Re-keying a channel in `credentials_invalid` makes it `active` again. |
| `POST /omni/channels/{id}/validate` | check the stored credentials now |
| `DELETE /omni/channels/{id}` | remove; refused (`409`) when it has posts, disable it instead |

A channel whose platform rejects the credentials during delivery becomes `credentials_invalid` and is skipped until it is
re-keyed; its deliveries wait, they do not fail.

## Posts

```sh
CH='["<telegram id>","<facebook id>","<mastodon id>"]'
curl -s $API/omni/posts -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -d "{
  \"body\":\"Hello from Ochna\",
  \"link\":\"https://example.com/hello\",
  \"channel_ids\":$CH,
  \"publish_at\":\"2026-12-09T09:00:00Z\",
  \"media\":[{\"url\":\"https://example.com/cover.jpg\",\"alt\":\"The cover\"}],
  \"source_collection\":\"article\",\"source_item\":\"42\"
}"
```

- `body` is required (at most 20 000 characters, and within every target platform's own limit: Telegram 4096 or 1024 with a
  photo, Facebook 63 206, Mastodon the instance's `max_characters`, learned when the channel is created; a longer body is
  rejected with `422` naming the channel, nothing is cut).
- `link` is appended to the text (Telegram, Mastodon) or sent as the Facebook `link`.
- `media`: image URLs (one image per post on Telegram and Facebook, up to four on Mastodon). The URL must be public `https`.
  Telegram and Facebook fetch it themselves; for Mastodon Ochna downloads it (size cap `OCHNA_OMNI_MAX_MEDIA_BYTES`, no
  redirects, no private addresses) and uploads it.
- `publish_at`: omitted or `null` means as soon as it is approved; a time in the past publishes immediately. At most a year
  ahead.
- `source_collection` + `source_item`: optional link to the CMS item that is announced. Ochna does not read the item; it
  keeps the link so `GET /omni/posts?source_collection=article&source_item=42` answers "was this announced, where, what
  happened". It does not depend on the draft / published states of the content workflow.
- Add `"approve": true` to create and approve in one call (needs the publish ability).

The post starts `pending_approval`. A post is immutable after approval (change it with `PATCH /omni/posts/{id}` before).

| Route | Action |
| ----- | ------ |
| `POST /omni/posts` | create (propose) |
| `GET /omni/posts?status=&source_collection=&source_item=&limit=&offset=` | list |
| `GET /omni/posts/{id}` | the post with its deliveries |
| `PATCH /omni/posts/{id}` | edit while `pending_approval` |
| `POST /omni/posts/{id}/approve` `{"note":"..."}` | publish ability: approve, one delivery per channel is queued |
| `POST /omni/posts/{id}/reject` `{"note":"..."}` | publish ability |
| `POST /omni/posts/{id}/cancel` | cancel the post and every delivery that has not been sent |
| `POST /omni/posts/{id}/schedule` `{"publish_at": "..."}` | change the time (`null` = now); not for deliveries already sending or sent |

```sh
curl -s -X POST $API/omni/posts/$POST/approve -H "authorization: Bearer $TOKEN" -d '{"note":"ok"}'
curl -s $API/omni/posts/$POST -H "authorization: Bearer $TOKEN" | jq '.data.deliveries[] | {state, external_url}'
```

```json
{"state":"sent","external_url":"https://t.me/mock_channel/101"}
{"state":"sent","external_url":"https://www.facebook.com/1122334455_9001"}
{"state":"sent","external_url":"http://127.0.0.1:36695/@mockuser/10900001"}
```

## Deliveries

One row per (post, channel). `GET /omni/deliveries?post_id=&channel_id=&state=` lists them and
`GET /omni/deliveries/{id}` adds the attempt history (node, outcome, HTTP status, error class, no secrets).

| State | Meaning |
| ----- | ------- |
| `queued` | waiting for its time, a rate-limit slot, or a back-off (`next_attempt_at`) |
| `sending` | a worker owns it (lease); a crashed worker's lease expires and the delivery is recovered |
| `sent` | published; `external_id`, `external_url`, `sent_at` are set |
| `failed` | not published: a permanent error, attempts exhausted, `expired` (past the 24 h deadline), or `outcome_unknown` |
| `cancelled` | cancelled before it was sent |

`last_error_class` is `retryable`, `permanent`, `rate_limited`, `credentials_invalid`, `expired` or `outcome_unknown`.

| Route | Action |
| ----- | ------ |
| `POST /omni/deliveries/{id}/retry` `{"allow_duplicate":false}` | publish ability: queue a failed delivery again. A delivery that failed with `outcome_unknown` (the platform may have published) needs `"allow_duplicate": true`, a person's confirmation that a duplicate is acceptable, otherwise `409`. |
| `POST /omni/deliveries/{id}/cancel` | cancel a queued delivery |
| `POST /omni/deliveries/{id}/unpublish` | publish ability: delete the published post on the platform (Telegram, Facebook, Mastodon all support it) |

## Guarantees and their limits

- **At-least-once, with duplicates prevented where the platform allows.** Retries never duplicate a post that a platform
  answered for. The one unavoidable window is a connection lost after the platform accepted the post. Then:
  Mastodon is retried with the same `Idempotency-Key` (kept by Mastodon for an hour, so retries stop after 55 minutes);
  Facebook is checked by looking at the Page's recent posts for the message before posting again; **Telegram has no such
  mechanism**, so the delivery fails as `outcome_unknown` for a person to check the channel and retry with
  `allow_duplicate` (or the channel opts into blind retries with `"retry_unknown_outcome": true`).
- **A platform outage delays only that platform.** Back-off (30 s doubling to 1 h, with jitter; 8 failures; a 24 h deadline)
  is per delivery and per channel; the other channels of the post are delivered on time. A `429` is waited out with the
  platform's `Retry-After` and is not counted as a failure.
- **Rate limits per channel**, a shared token bucket across all nodes.
- **Several nodes** may run the worker against one database: a delivery is claimed with `FOR UPDATE SKIP LOCKED`, and one
  call per channel is in flight at a time.
- **Credentials are never returned or logged**, in responses, logs, the activity log or error messages.
- **Everything is recorded** in the activity log (`GET /activity?action=omni.delivery_sent` and the other `omni.*` actions, in the same transaction as the change)
  and in the attempt history.

Not covered: Instagram, X, scheduled posts held by the platform itself, editing a published post, replies or comments,
video, polls, threads, link previews configuration, webhook / delivery receipts, DNS-rebinding-proof media URL checks (the
host is checked as a name or literal, not after resolution; keep `OCHNA_OMNI_ALLOW_INSECURE_URLS` off and run Ochna in a
network that cannot reach internal services if media URLs come from untrusted people).

## What the admin needs (not built: `admin/` belongs to another stream)

- An **Omni** area with: channels (connect form per platform with the credentials fields, status badge, `account_label`,
  validate and re-key actions); a post editor (body with per-platform length counters from the channels'
  limits, link, one image with alt text, channel multi-select, schedule picker, "announce this item" from the content
  editor filling `source_collection` / `source_item`); a post list filtered by status.
- An **approval queue**: posts in `pending_approval` for people with the publish ability, with approve and reject (note).
- A **deliveries view** per post: state per channel, error, attempts history, `external_url` link; retry, cancel, unpublish.
  An `outcome_unknown` failure needs a confirmation dialog that explains that the post may already be on the platform
  before sending `allow_duplicate`.
- A **`credentials_invalid` indicator** on channels (and `channels_needing_attention` from `/omni/status` as a badge).
- **Permission matrix support** for the reserved collections `ochna_omni_channels`, `ochna_omni_posts` and
  `ochna_omni_publish` (they are not real collections and do not appear in `/collections`; the matrix must offer them,
  and show `update` on `ochna_omni_publish` as "may publish").
- Errors use the usual envelope with codes `invalid_value` (422), `not_found`, `conflict`, `forbidden`, `credentials_rejected` (422),
  `platform_unavailable` (502) and `omni_disabled` (503).

## OpenAPI

The routes are in `/openapi.json` under the `omni` tag.
