# Runbook: publishing to Telegram, a Facebook Page and Mastodon with real accounts

> **Status: NOT RUN.** The author of this runbook had no real accounts and was not allowed to contact the real
> platforms. Everything in `ochna-omni` was exercised against local servers that implement each platform's documented
> API contract (`crates/ochna-omni/src/testing`), never against Telegram, Meta or a Mastodon server. Treat the first run
> as the real acceptance test of roadmap exit gate 2, and expect small differences (an error code, a field name, a
> permission). Platform consoles change often; where this page and the platform's current documentation disagree, the
> documentation wins. Please record what you saw (see [Record the result](#record-the-result)) and fix the adapter or this
> page.

Use throwaway accounts: a test Telegram channel, a test Facebook Page and an account on a test Mastodon instance, so a
mistake is not public. Everything below needs credentials that **you** create; Ochna's maintainers never see them.

## 0. Ochna

1. PostgreSQL and the server as in [quickstart.md](quickstart.md). Create an administrator.
2. Generate the vault key and keep it with your other secrets:

   ```sh
   export OCHNA_OMNI_SECRET_KEY=$(openssl rand -base64 32)
   ```

3. Start the server. Leave `OCHNA_OMNI_ALLOW_INSECURE_URLS` and the `*_BASE` overrides unset (they point at the real
   platforms by default). Use `RUST_LOG=info,ochna_omni=debug` while testing; credentials are never logged at any level
   (a test checks this), but do not paste debug logs into a public place anyway.
4. Check `GET /omni/status` returns `{"data":{"enabled":true,"worker":true,...}}`.

```sh
API=http://localhost:8080
TOKEN=$(curl -s $API/auth/login -H 'content-type: application/json' \
  -d '{"email":"admin@example.com","password":"..."}' | jq -r .data.access_token)
```

## 1. Telegram

Contract: <https://core.telegram.org/bots/api> (`sendMessage`, `sendPhoto`, `deleteMessage`, `getMe`, `getChat`).

1. In Telegram open **@BotFather**, send `/newbot`, choose a name and a user name ending in `bot`. BotFather answers with
   the **bot token** (`123456789:AA...`). Treat it like a password.
2. Create a **channel** (or a group) for the test. Make it public with a user name such as `@my_ochna_test`, or private.
3. Add the bot to the channel as an **administrator** with the permission to post messages (channel: Administrators > Add
   administrator > the bot > "Post messages"). In a group, adding the bot as a member is enough.
4. The **chat id**: for a public channel use the `@user_name`. For a private channel or group send any message, then open
   `https://api.telegram.org/bot<TOKEN>/getUpdates` (groups) or forward a channel post to `@RawDataBot`; channel ids look like
   `-100123456789`. (Do this in your own browser; the token is in the URL.)
5. Connect it:

   ```sh
   curl -s $API/omni/channels -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -d '{
     "kind":"telegram","name":"Telegram test","config":{"chat_id":"@my_ochna_test"},
     "credentials":{"bot_token":"<BOT TOKEN>"}}'
   ```

   `201` with an `account_label` such as `@my_bot -> My channel` means `getMe` and `getChat` worked. `422
   credentials_rejected` means the token is wrong or the bot cannot see the chat (not an administrator yet).

Telegram limits to remember: about 1 message per second to one chat and 20 per minute to a group (Ochna's default
limit per channel is conservative); text 4096 characters, photo caption 1024. Telegram has **no idempotency key**: a lost answer
becomes `outcome_unknown` and needs a person (step 5 below).

## 2. Facebook Page

Contract: Meta's Pages API, <https://developers.facebook.com/docs/pages-api/posts> and the Graph API error handling guide.
Ochna uses Graph API `v25.0` (`OCHNA_OMNI_FACEBOOK_API_VERSION` changes it; Meta supports a version for about two years, so
check <https://developers.facebook.com/docs/graph-api/changelog> when you run this).

1. You need a Facebook **Page** that you administer (create a test Page) and a Meta developer account
   (<https://developers.facebook.com>).
2. Create an **App** (type "Business" is the usual one for Page publishing; the console's wording changes). Add the
   Facebook Login product if the console asks for it.
3. Permissions the adapter needs on the token: **`pages_manage_posts`** (publish and delete), **`pages_read_engagement`**
   (read the Page's posts back, which Ochna does to avoid duplicates after a lost answer), and **`pages_show_list`** (to
   find the Page and its token). The Page publishing guide may list additional ones for your case (for example
   `business_management` when the Page belongs to a Business Portfolio); follow it.
4. **Development mode is enough for a test.** While the app is in development mode, people with a role on the app
   (administrator, developer, tester) who are also administrators of the Page can use these permissions without App Review.
   Add yourself, then use the **Graph API Explorer** (<https://developers.facebook.com/tools/explorer>): select your app,
   "Get User Access Token", tick the three permissions, grant them for your Page, then `GET /me/accounts`: the answer lists
   your Pages with an `access_token` per Page. That is the **Page access token** and the Page's `id` is the **Page id**.
5. A Page token obtained from a short-lived user token expires within hours. For a longer test, exchange the user token for
   a long-lived one first (`GET /oauth/access_token?grant_type=fb_exchange_token&client_id=<APP ID>&client_secret=<APP SECRET>&fb_exchange_token=<USER TOKEN>`),
   then call `/me/accounts` with it; Page tokens obtained from a long-lived user token do not have an expiry date. Check
   the token in <https://developers.facebook.com/tools/debug/accesstoken>.
6. Connect it:

   ```sh
   curl -s $API/omni/channels -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -d '{
     "kind":"facebook","name":"Facebook test","config":{"page_id":"<PAGE ID>"},
     "credentials":{"page_access_token":"<PAGE TOKEN>"}}'
   ```

**What changes in production (Meta's review requirements).** Posting to Pages you do not administer yourself, or by
people who have no role on your app, needs the app to be in **Live** mode with **Advanced Access** to
`pages_manage_posts` and `pages_read_engagement`, which requires **App Review** (a screencast of the use case, a privacy
policy URL, a data deletion URL or callback, an app icon and category), and for Advanced Access normally **Business
Verification** of the company that owns the app. Review takes days to weeks and can be refused. Plan for it before
promising a date. Page access tokens also stop working when the person who created them loses the Page role, changes their
password, or revokes the app: Ochna then marks the channel `credentials_invalid` (Graph error codes 190 and 102) and holds
its deliveries until you re-key it.

Facebook has **no idempotency key**. After a lost answer Ochna reads `GET /{page-id}/posts` and publishes again only if
the message is not there (this is why `pages_read_engagement` is needed). Facebook also rejects an identical status posted
shortly after (code 506); Ochna records that as a duplicate suspicion, not as success.

## 3. Mastodon

Contract: <https://docs.joinmastodon.org/methods/statuses/>, <https://docs.joinmastodon.org/methods/media/>,
<https://docs.joinmastodon.org/api/rate-limits/>.

1. Use an account on an instance you may test on (your own, or an account on one that allows bots; read its rules).
2. In the web interface: **Preferences > Development > New application**. Name it (for example "Ochna"). Scopes: tick
   **`write:statuses`** and **`write:media`** (only needed when posts have images) and **`profile`** (used to validate
   the token with `verify_credentials`; `read:accounts` also works). Untick everything else. Submit, open the application
   and copy **Your access token**. (If you build the token through the OAuth flow instead, request the same scopes.)
3. Connect it. `instance_url` is the origin only, `https`:

   ```sh
   curl -s $API/omni/channels -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -d '{
     "kind":"mastodon","name":"Mastodon test",
     "config":{"instance_url":"https://your.instance","visibility":"unlisted"},
     "credentials":{"access_token":"<ACCESS TOKEN>"}}'
   ```

   Use `"visibility":"unlisted"` or `"private"` for the test so the post does not appear on the public timeline. The answer
   shows your handle in `account_label` and the learned `max_characters` (500 by default on Mastodon, more on some
   instances).

Mastodon supports an `Idempotency-Key`, which Ochna sets for every delivery, so a retry after a lost answer is safe
for an hour. Instances limit an account to 300 calls per 5 minutes and 30 media uploads per 30 minutes.

## 4. The exit-gate scenario

1. Note the three channel ids from the create answers (or `GET /omni/channels`).
2. As a person **without** the publish ability (an Editor role with `ochna_omni_posts` create/read and
   `ochna_omni_channels` read) create a post scheduled two minutes ahead:

   ```sh
   curl -s $API/omni/posts -H "authorization: Bearer $EDITOR" -H 'content-type: application/json' -d '{
     "body":"Ochna omni test, please ignore","link":"https://example.com",
     "channel_ids":["<tg>","<fb>","<ms>"],"publish_at":"'$(date -u -d '+2 min' +%FT%TZ)'"}'
   ```

   Expect `status: pending_approval`, no deliveries, nothing on any platform.
3. Try `POST /omni/posts/{id}/approve` as the editor: `403 forbidden`.
4. As a person **with** the publish ability (`ochna_omni_publish` update, or an administrator) approve it. Three deliveries
   are `queued` with `next_attempt_at` at the scheduled time.
5. After the scheduled time (within `OCHNA_OMNI_POLL_SECS`, 5 s by default) `GET /omni/posts/{id}` shows three deliveries
   `sent` with `external_url`. Open each URL and confirm **exactly one** post per platform.
6. `GET /activity?action=omni.delivery_sent` (and the other `omni.*` actions) lists the entries (`omni.post_create`, `omni.post_approve`,
   `omni.delivery_sent` x3).

### Things to try (each should behave as described)

| Try | Expected |
| --- | -------- |
| Stop Ochna during the minute before the scheduled time and start it after | all three are sent after the start, once each |
| Run two Ochna processes on the same database | each delivery is sent once, by one of them |
| Revoke the Mastodon token (Preferences > Authorized apps), then publish a post | the Mastodon channel becomes `credentials_invalid`, its delivery waits, Telegram and Facebook succeed; re-key with `PATCH /omni/channels/{id}` and the delivery goes out |
| Block the network to one platform (for example drop its host in a firewall) | only that delivery retries with growing delay; the others are `sent` |
| Post 25 messages to the Telegram test group quickly | Ochna spaces them out by the channel limit; a `429` is waited out |
| `POST /omni/deliveries/{id}/unpublish` | the post disappears from the platform |
| Kill Ochna (`kill -9`) right after Telegram accepts a post, if you can time it | after the lease (`OCHNA_OMNI_LEASE_SECS`, 5 min), Telegram's delivery is `failed` with `outcome_unknown`, the others recover without a duplicate; check the channel, and only if the post is missing retry with `{"allow_duplicate":true}` |

## 5. Clean up

- `PATCH` the channels to `status: disabled` or `DELETE` them (a channel with posts can only be disabled).
- Telegram: `/revoke` the token in BotFather. Facebook: remove the app from the Page's settings (Business Integrations) and
  rotate the app secret. Mastodon: delete the application under Development.
- Rotate `OCHNA_OMNI_SECRET_KEY` if it was ever exposed: set the new value and put the old one in
  `OCHNA_OMNI_SECRET_KEY_PREVIOUS`; stored credentials are re-encrypted at startup.

## Record the result

Please write down, for each platform: the date, the platform/API version you saw (Graph version, Mastodon `version` from
`/api/v2/instance`, Bot API changelog date), what worked, and anything that differed from this page or from the adapters'
module documentation in `crates/ochna-omni/src/adapters/` (error codes, headers, limits, required permissions). Open an
issue or change the adapter and the mocks together, then tick the manual item of roadmap exit gate 2.

## Troubleshooting

| Symptom | Likely cause |
| ------- | ------------ |
| `503 omni_disabled` | `OCHNA_OMNI_SECRET_KEY` not set, or `OCHNA_OMNI_ENABLED=false` |
| `422 credentials_rejected` when connecting | wrong token, missing scope/permission, bot not an administrator, wrong Page id |
| `422 invalid_value` naming a channel when creating a post | the text is longer than that platform's limit; shorten it or drop the channel |
| Delivery `queued` for long | `next_attempt_at` in the future (schedule, back-off, rate limit), channel `disabled`/`credentials_invalid`, or the worker is off (`OCHNA_OMNI_WORKER=false` on that node and no other node runs it) |
| Delivery `failed`, `last_error_class: outcome_unknown` | the answer was lost; check the platform, then retry with `allow_duplicate` only if the post is missing |
| Delivery `failed`, `permanent` | the platform refused the content (read `last_error`); fix the post and create a new one |
| Facebook `code 190` / `102` | Page token expired or revoked: get a new one and re-key the channel |
| Facebook `code 10` / `200`-`299` | the token lacks `pages_manage_posts`, or the app is not allowed to post for this Page (app mode / review) |
