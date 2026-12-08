# Resilience and the chaos suite

This is the Phase 3 "Resilience" stream: what a node does when something around it fails, and the harness that proves
it. The design is in [ADR-016](adr/016-resilience.md); the pass criteria are exit gate 1 of the
[roadmap](roadmap.md#phase-3---content-publishing-ai-panel-months-5-8).

## What the server does (operators)

| Situation | What happens | Setting |
| --------- | ------------ | ------- |
| PostgreSQL is restarted or unreachable | Requests fail with `503 database_unavailable` and `Retry-After: 1` (a GraphQL resolver error carries the same code and `status: 503` in its extensions); `/ready` is `503` within 2 s; nodes keep running and serve again when the database is back | `OCHNA_DB_ACQUIRE_TIMEOUT_MS` (5000) |
| A node starts while PostgreSQL is down | It retries with backoff and comes up when the database answers | `OCHNA_DB_CONNECT_WAIT_SECS` (30) |
| A node was frozen (SIGSTOP, VM pause) or lost a schema notification | The first request after the pause compares the node's schema version with the database's and reloads before it is served; `/ready` does the same. A node never serves a schema older than the one committed before it resumed | `OCHNA_SCHEMA_LEASE_MS` (1000) |
| The Flex database is down | Flex collections answer `503 flex_unavailable` at once (not after a 10 s wait); typed collections are unaffected; `/ready` stays green and reports `"flex": "unavailable"`; a node can start while Flex is down and brings Flex up by itself | `OCHNA_FLEX_DB_ACQUIRE_TIMEOUT_MS` (2000) |
| A request hangs | `504 request_timeout` after the limit (the outcome of a timed-out write is unknown) | `OCHNA_REQUEST_TIMEOUT_SECS` (30) |
| SIGTERM | The node stops accepting connections, finishes requests in flight, and exits after the grace period at the latest | `OCHNA_SHUTDOWN_GRACE_SECS` (10) |

Use `/ready` (not `/health`) for load balancer checks: green means the database answers and this node serves the current
schema. `/health` is liveness only. Clients should retry `503` (idempotent requests freely; for a write whose response was
lost or was a `5xx`/`504`, check before repeating, because the API has no idempotency keys yet).

## Running the chaos suite

Needs PostgreSQL 16 binaries (`initdb`, `pg_ctl`, `postgres`; found through `PGBIN`, `pg_config` or
`/usr/lib/postgresql/*/bin`) and a Rust toolchain. No docker. The harness starts **two PostgreSQL instances of its own**
(the main database and the Flex database, in a temporary directory) and **three real `ochna-server` processes**, so it never
touches a database you have. As root it runs PostgreSQL through `su postgres`.

```sh
# the full scenario of the gate: every fault once (10 s freeze), then a random sequence, about 2 minutes by default
cargo run -p ochna-chaos -- --seed 7 --duration 150

# the same faults with short pauses (about 40 to 60 s), as a test
cargo build -p ochna-server
OCHNA_CHAOS_SEED=1 cargo test -p ochna-chaos --test smoke -- --ignored --nocapture
```

Options of the binary (`--help` lists them all): `--seed N` (the fault plan and the load are a function of the seed; it is
printed and repeated in the failure report), `--duration SECS` (budget of the random sequence), `--profile smoke|full`,
`--faults a,b,c,d,e,f`, `--freeze SECS`, `--hold SECS`, `--rps N`, `--workdir DIR --keep` (logs of every node,
the ledger, the plan), `--server-bin`, `--pg-bin`, `--pg-ports A,B` (two fixed ports instead of free ones).
`OCHNA_SERVER_BIN` skips the `cargo build`. Exit code `0`: pass; `1`: a criterion failed (the report lists each violation
with its time and the seed to repeat it); `2`/`3`: usage or harness error.

Nothing in the per-PR CI runs it: the smoke test is `#[ignore]`d (it needs PostgreSQL binaries, spawns processes and runs a
minute), and the `chaos` job of `.github/workflows/nightly.yml` runs the full scenario nightly and on demand
(`workflow_dispatch`, with a seed input) and uploads the work directory when it fails.

## What it does

**Load.** An open loop (a frozen node does not slow the others down) of about 80 requests per second against random nodes:
creates, updates, deletes, reads and lists over REST, GraphQL and SOAP, on three typed collections (`alpha`, `beta`, `gamma`),
one typed collection that also receives schema changes (`evolving`) and one flex collection (`flexi`). Schema changes
(new collections, new fields, drops) run all the time through random nodes, and a checker reads the registry and the physical
columns in one repeatable-read snapshot over and over.

**Ledger.** Every write is recorded with what the client learned: *acknowledged* (2xx), *refused* (4xx, so nothing
changed) or *unknown* (connection lost, timeout, 5xx: it may or may not have been applied). Every document is derived
from `(token, n)` including a SHA-256 checksum, so a row that is torn or mixed up is detected from the row alone. A row is
written by one request at a time, which turns its history into a sequence whose allowed final states can be computed.

**Faults** (one at a time, then a seeded random sequence; after each one the harness waits for recovery and checks the
convergence):

| | Fault | What it proves |
| - | ----- | -------------- |
| (a) | `kill -9` of a node, restarted after 1 to 3 s | Acknowledged writes survive a node that dies mid-request; the node rejoins on the current schema; the cluster serves meanwhile |
| (b) | PostgreSQL restart: `fast`, `immediate`, all backends terminated, and (full profile) PostgreSQL stopped for 3 to 14 s with and without a node starting meanwhile | Nothing acknowledged is lost across a database restart; requests fail with 503, not 500 or a hang; every node's listener catches up; nodes can start while the database is down |
| (c) | `SIGSTOP` of a node for 10 s, then `SIGCONT`; requests are already queued in its socket when it wakes | Requests to unaffected collections on the other nodes keep succeeding (at most 1 % errors, counted from the moment of the stop); the woken node never serves a schema older than the database's, and `/ready` is not green while it is behind |
| (d) | A schema change (create, add field, drop) through the other nodes while one node is killed (`kill -9`) or frozen; the node then rejoins | No acknowledged schema change is lost; no half-applied change is ever visible (registry and tables agree in every snapshot); the rejoined node serves the new schema from its first answer |
| (e) | The Flex database stopped (`fast` or `immediate`), also with a node restarted during the outage | Typed collections on every node keep succeeding (at most 1 % errors); flex requests fail fast with 503 and recover on their own within the bound; a node can start without Flex |
| (f) | `SIGTERM` (beyond the gate) | A node drains and exits within 10 s; its in-flight requests finish |

**Verification** (any failure is a violation and a non-zero exit):

1. *No acknowledged write lost, no corruption.* After the run every row of the five data collections is read straight from
   PostgreSQL (the flex collection through the API) and compared with the ledger: a row the ledger says exists must exist in
   an allowed state (`acked_write_lost`, `wrong_state`), no row may fail its checksum (`corrupt_row`), none may be duplicated
   (`duplicate_row`), none may be one the load never wrote (`phantom_row`). Schema changes are compared with the registry
   the nodes serve (`schema_change_lost`).
2. *Registry and tables never disagree.* The snapshot checker runs through the whole run and again at the end
   (`registry_physical_disagree`).
3. *Availability.* During (c) and (e) at most 1 % of the requests to the unaffected typed collections may fail
   (`availability_budget`). Requests to the frozen or restarted node itself, and flex requests during (e), are excluded and
   only reported.
4. *Convergence.* After every fault all nodes must serve the same schema version, equal to the database's, with the same
   content model, and `/ready` must be green within 5 s of the recovery. The report prints the measured times.
5. *No stale schema after a rejoin.* From the first answer of a node that was killed, restarted or resumed, every
   `GET /schema` must show at least the version the database had before the rejoin, and the first `/ready` 200 must too
   (`stale_schema_served`, `ready_but_stale`).
6. *The nodes themselves.* A node that dies on its own (`node_died`) or logs a panic is a violation; the report counts
   ERROR and WARN lines of each node's log.

## What each regression test protects

`crates/ochna-server/tests/resilience.rs` (runs in the normal test job, about one second): a node that missed a notification
catches up before it serves; a listener that reconnected catches up from the table; an unreachable database is 503
with `Retry-After` (REST and GraphQL) and `/ready` goes red quickly; a node starts without the Flex database and Flex
comes up by itself. Unit tests cover the 503 classification, the configuration, the shutdown deadline, the fault plan
and the ledger arithmetic.

## Known limits

- One PostgreSQL instance per database. A replica failover, a partition between a node and PostgreSQL that leaves the
  TCP connection half-open, and clock faults are not exercised; the acquire and request timeouts are the only defence
  against a half-open connection.
- Three nodes, one host, loopback networking: a real network adds latency and loss that the harness does not model.
- The harness's client is a plain client without retries or failover; writes whose outcome is unknown are accepted in both
  states and count as unknown in the report. The API has no idempotency keys, so a real client that retries a write whose
  response was lost can apply it twice.
- Flex rows are verified through the API (the EAV tables are not read directly).
- The 10 s freeze exercises the lease with the 1 s default; the claim "a node never serves a stale schema after a pause" holds
  for requests that reach the middleware, that is every route but `/health`. `/mcp` streams are not bounded by the request
  timeout.
- Seeds make the plan and the load reproducible, not the interleaving with the operating system: a failing seed usually
  fails again, but it is not a guarantee.
- Results: see the stream's row in the [roadmap](roadmap.md) for the runs this was verified with.
