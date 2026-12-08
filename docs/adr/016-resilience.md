# ADR-016: Resilience: schema freshness lease, readiness semantics, 503 for an unavailable database, flex isolation, request timeout

- **Status:** Proposed
- **Date:** 2026-12-08
- **Deciders:** TODO

## Context

The Phase 3 exit gate (docs/roadmap.md) asks that three server nodes on one PostgreSQL, plus the Flex database, survive
`kill -9` of a node, a PostgreSQL restart, a node frozen for 10 seconds, a schema change made while a node is down, and the
Flex database going away, without losing an acknowledged write and without serving a stale schema after recovery.

Until the chaos harness (`crates/ochna-chaos`, [docs/resilience.md](../resilience.md)) existed, none of this had been
tried against real processes. Running it found real defects:

1. **A frozen node answered with an old schema.** Schema changes reach other nodes by `LISTEN/NOTIFY` plus a 5 s poll
   (ADR-002). A node stopped with SIGSTOP (or paused by a VM) wakes up with the notification still queued and a poll
   timer that fires "soon", but requests are accepted at once: it answered `200` on `/ready` and `422 unknown_field`
   for a field added while it slept.
2. **A lost notification was never recovered.** `PgListener::recv` reconnects under the caller after a lost connection
   and reports nothing; notifications sent meanwhile are gone. After a PostgreSQL restart a node could stay on an old
   version until the next change (the 5 s poll was the only net, and `OCHNA_SYNC_POLL_MS=0`/a proxy removed it).
3. **A database that is down was a 500.** A pool timeout or a refused connection surfaced as `internal_error`, so
   clients and load balancers could not tell "retry" from "bug"; a request waited 10 s for a connection.
4. **A node could not start while its database was down**, which makes a PostgreSQL restart plus a node restart (a
   rolling restart, an orchestrator reacting to the same incident) fail the node permanently.
5. **A Flex outage was not contained.** Starting a node with the Flex database down exited the process; with the node
   running, every flex request waited for the pool's 10 s acquire timeout, holding request tasks and (for GraphQL
   and SOAP) sockets, which degrades typed collections on the same node.
6. **Nothing bounded a request.** A statement stuck on a lock or a half-open connection kept a request alive forever,
   and a SIGTERM waited for it forever.

## Decision

**Schema freshness lease.** Each `SchemaService` remembers when it last compared its schema version with the
database's (`Freshness`, set at start and after every comparison, successful reload included). Middleware in front of
every route except `/health` calls `SchemaService::ensure_fresh()`: if the last comparison is older than the lease
(`OCHNA_SCHEMA_LEASE_MS`, default 1000, `0` = off) it makes the comparison itself (`SELECT version FROM
ochna_schema_counter`, one at a time, concurrent requests wait for that one) and reloads the snapshot when behind, before
the request is served. A node therefore serves a schema at most one lease older than the committed one **while it is
running normally**, and **never** an older one after a pause: the first request after SIGCONT finds the lease expired
and catches up first. The check is bounded (2 s); if the database cannot be asked the request goes on with the snapshot
it has and fails by itself, so the lease never makes a degraded system worse. Cost: one indexed single-row `SELECT` per
node per second under load, none when idle. `LISTEN/NOTIFY` remains the fast path (sub-second propagation, ADR-002); the
lease is the guarantee, the notification the optimisation. The listener also treats `try_recv() == None` (reconnected)
as "notifications were missed" and reloads from the table (the same fix for the Flex registry listener, which clears its
cache).

**`/ready` semantics.** `/ready` is green only if the database answers **and** the node's schema is at the database's
version: it runs `refresh_if_stale()` (compare, reload if behind) bounded by 2 s, so a 200 never comes from a stale node
and a load balancer keeps a node out of rotation until it has caught up. Otherwise `503` within 2 s. The body carries the
version, and `"flex": "available" | "unavailable"` when a Flex database is configured, but a Flex outage does **not**
turn a node unready: taking all nodes out of rotation for a flex outage would take typed collections down with it.
`/health` stays a pure liveness check that never touches the database.

**503, not 500, for an unavailable database.** `ochna_db::is_unavailable(&sqlx::Error)` classifies connection loss
(`Io`, `Tls`, `PoolTimedOut`, `PoolClosed`, `WorkerCrashed`, SQLSTATE class 08, 53300, 57P01-57P03). The error mapper in
every adapter turns those into `503 database_unavailable` with `Retry-After: 1` (REST, GraphQL and SOAP share the
mapper: GraphQL reports it as `extensions.code`/`status` of a resolver error, SOAP as a fault); a bad statement is still a 500. Pool acquire timeout drops from 10 s to 5 s
(`OCHNA_DB_ACQUIRE_TIMEOUT_MS`). A starting node retries an unreachable database with backoff for
`OCHNA_DB_CONNECT_WAIT_SECS` (30) instead of exiting.

**Flex isolation and fail-fast.** The Flex pool is created lazily (`ochna_flex::lazy_pool`), so a node starts with the
Flex database down. Bring-up (migrations, registry listener, repair of an interrupted mirror) runs once at start and,
if it fails, is retried in the background with backoff until it succeeds. `FlexStore` keeps an `available` flag: it is
cleared when a flex statement fails with a connection error and restored by a 1 s health probe; while it is clear,
flex requests answer `503 flex_unavailable` immediately instead of queueing on the pool. Flex acquire timeout is 2 s
(`OCHNA_FLEX_DB_ACQUIRE_TIMEOUT_MS`). Typed collections never touch the flex pool, so they are unaffected.

**Request timeout and shutdown.** Every request but `/mcp` (streaming) is bounded by `OCHNA_REQUEST_TIMEOUT_SECS`
(30, `0` = off) and answers `504 request_timeout`; dropping the handler rolls back an open transaction, and the docs say
a timed-out write has an unknown outcome. SIGTERM stops accepting connections and drains in-flight requests for
`OCHNA_SHUTDOWN_GRACE_SECS` (10) before the process exits regardless.

**The chaos harness is part of the product.** `crates/ochna-chaos` starts real `ochna-server` processes and two real
PostgreSQL instances, drives REST, GraphQL and SOAP load with a ledger of acknowledged writes, injects the five gate
faults (plus SIGTERM), and checks the criteria of the exit gate. It is run on demand and nightly in CI, not per PR.

## Consequences

- A node that was frozen, partitioned from LISTEN, or restarted never serves an old schema; the worst staleness while
  healthy is one lease (default 1 s) when a notification is delayed, normally milliseconds.
- Clients get a retryable status for infrastructure trouble. Their write may still be in an unknown state after a
  `503` on commit or a `504`: the API gives no idempotency keys yet (the harness's ledger records such writes as
  "unknown outcome" and accepts both results for them); that is a known limit, not solved here.
- Each request pays an atomic load; once per lease one extra query per node. With `OCHNA_SCHEMA_LEASE_MS=0` the old
  behaviour (notify + poll) is back.
- `/ready` can now be red because a schema reload fails, not only because the database is down; operators should
  alert on `/ready` flapping, not only on it being red.
- The Flex outage takes flex requests to 503 at the cost of a 1 s probe task per node; the 503 is returned on the first
  failure observed, so up to `OCHNA_FLEX_DB_ACQUIRE_TIMEOUT_MS` of requests can fail slowly before the flag flips.
- A node whose database is gone for a long time still keeps its sockets open and answers 503; it does not exit (an
  orchestrator should use `/ready`, not process death).
- Not addressed: PostgreSQL failover/replication (the harness restarts one instance), network partitions between a node and
  the database that leave the connection half-open (covered only by the request timeout and acquire timeout), clock
  jumps (leases use a monotonic clock), and more than three nodes.

## Alternatives considered

- **Poll faster or reload on every request.** Polling at 100 ms costs a query per node per 100 ms forever and still
  leaves a window after a freeze; reloading the snapshot on every request is a query per request. A lease gives a
  bound at a fraction of that cost.
- **Make `/ready` the only guard (nodes stay in rotation until a load balancer notices).** It protects only deployments
  with an aware load balancer, and not the window between SIGCONT and the next probe. The request-path check does not
  depend on infrastructure.
- **Crash the node when the schema listener drops** so that the orchestrator restarts it. Simple, but a PostgreSQL
  restart would then restart every node at once, and the restarted nodes need a reachable database to boot.
- **Mark `/ready` red while Flex is down.** Honest about degraded state, but it takes the healthy typed collections out
  of rotation; the body reports flex state for monitoring instead.
- **A circuit breaker library for flex.** The available flag with a probe is ~40 lines, has one input (connection
  errors) and no tunables beyond the acquire timeout.
