# ADR-007: SOAP adapter: generated document/literal WSDL over the Operation IR

- **Status:** Proposed
- **Date:** 2026-12-07
- **Deciders:** TODO

## Context

ADR-003 makes every protocol a thin adapter over one Operation IR and one enforcement point, and the Phase 2 gate
requires the protocols to agree on a conformance suite. SOAP is the first adapter after REST. Its audience is
enterprise integrations that generate clients from a WSDL (Java, .NET, zeep), so what matters is a WSDL that tools accept
and that follows the live schema, not completeness of the WS-* family. The scope is "basic".

## Decision

1. **Style.** Document/literal wrapped, one WSDL 1.1 with the XSD inline, one port type bound to SOAP 1.1 and SOAP 1.2 at
   the same address (`POST /soap`; `GET /soap?wsdl`). Every operation is `<verb>_<collection>` (verbs `list get create
   update delete bulkUpdate bulkDelete`, which contain no underscore, so names cannot clash with collection names, which
   are `[a-z][a-z0-9_]*`). Dispatch is by the name of the body element; SOAPAction is advertised and ignored.
2. **Generated from the snapshot.** The WSDL/XSD is a pure function of the `SchemaSnapshot`: typed record, input and patch
   types per collection (nullable = `nillable`, required on create = NOT NULL without default, always optional on output
   because a role may read only some fields), and a typed filter per collection that mirrors the JSON filter language
   (operators per field type exactly as the query compiler allows them, `_and`/`_or`/`_not`). It is cached per schema
   version and the address is substituted per request, like `openapi.rs`.
3. **Thin adapter.** `ochna-soap` decodes the body element into a `Call` (typed by the snapshot), `ochna-server`
   (`routes/soap.rs`) runs the `Call` through the same `Enforcer` methods the REST handlers use, and the `Reply` is encoded
   back. The permission for `(collection, action)` is checked *before* the body is interpreted, exactly like REST.
4. **Errors.** Every error is a SOAP fault whose detail carries the REST code, message, HTTP status and details (the
   REST error mapping stays the only place that decides them: the adapter reads it from the `ApiError` response). 1.2
   also uses the code as subcode.
5. **Authentication.** The `Authorization` header (Bearer JWT or API token), as REST. **WS-Security `UsernameToken` is not
   supported** and is rejected with a fault instead of being ignored: verifying a password per call needs a
   credential check that creates no session, which `ochna-auth` does not offer, and it would add a second way to
   authenticate with its own throttling and audit questions. API tokens cover the machine-to-machine case.
6. **WSDL access** needs `app_access` or admin, the same as `/schema` and `/openapi.json`: it enumerates the data model.
7. **Hostile input.** A purpose-built XML reader on `quick-xml` (MIT): DTDs and entities are refused (not limited), no
   processing instructions, UTF-8 only, and limits on body size, depth, elements and attributes checked while reading.
8. **Parity helper.** The crate exposes `ochna_soap::parity`, which encodes one logical operation as a REST request and as
   a SOAP request, sends both through caller-supplied transports and compares the outcomes (rows, total count, error
   code and status). It is the building block for the cross-protocol conformance suite.

## Consequences

- A permission change cannot weaken or diverge on SOAP: there is no SOAP-specific authorisation. The REST permission
  matrix scenario is replayed over REST and SOAP 1.1/1.2 in `crates/ochna-server/tests/soap.rs` and compared.
- Clients generated from the WSDL see new collections and fields after regenerating the proxies; nothing is restarted.
- The WSDL grows linearly with the number of collections (seven operations and about nine types each, twice in the
  bindings). Acceptable for the intended sizes; a large model will want per-request filtering or `?collections=`, TODO.
- `json` fields are text (JSON in an element), `decimal` and `timestamp` are the strict XSD subtypes; clients that validate
  against the XSD reject `$CURRENT_USER` / `$NOW` in typed operands even though the server accepts them.
- The typed filter has `xs:all` semantics (each key once) because that is what the JSON object it mirrors can say and what
  client generators handle best (zeep, JAXB); repeated conditions are written through `_and`.
- No WS-Security, WS-Addressing, MTOM or other transports. Adding `UsernameToken` later means a credential-check API in
  `ochna-auth` plus an ADR.
- SOAP 1.1 faults are HTTP 500 per the specification, except 401/413/429, which keep their status; this is a deliberate
  deviation so that HTTP tooling sees authentication and size problems.

## Alternatives considered

- **rpc/literal or rpc/encoded.** Less friendly to code generators and WS-I Basic Profile discourages encoded. Rejected.
- **A generic `execute(json)` operation.** Trivial to build and parity-proof, but untyped: it defeats the point of a WSDL.
  Rejected.
- **One operation per collection with an action argument.** Fewer elements but weaker typing of request and response and
  an awkward permission story per operation. Rejected.
- **A general-purpose XML or SOAP crate.** The maintained Rust options either resolve DTDs, are server-side only for one
  version, or pull large dependency trees; a small reader on `quick-xml` that refuses DTDs outright is simpler to audit.
- **`UsernameToken` now.** See decision 5.
- **Per-role WSDL.** Would hide operations a role cannot use but needs a WSDL cache per role and invalidation on every
  permission change. Not needed for "basic"; permissions are enforced per call.
