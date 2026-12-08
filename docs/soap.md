# SOAP API

Ochna serves every collection over SOAP 1.1 and SOAP 1.2 as well as REST. The SOAP adapter is a thin
translation layer ([ADR-007](adr/007-soap-adapter.md)): a request is decoded into the same operations REST uses and
runs through the same enforcement point, so permissions (field allow-lists, row filters, presets, validation, the
post-write scope check), validation and error codes are the same as in the [REST API](api-phase1.md). Code:
`crates/ochna-soap` (adapter) and `crates/ochna-server/src/routes/soap.rs` (mount); tests:
`crates/ochna-server/tests/soap.rs`.

Scope: **document/literal (wrapped) over HTTP POST**, a WSDL 1.1 with an embedded XSD generated from the live schema,
SOAP 1.1 and 1.2 bindings on one address. Not supported: WS-Security (including `UsernameToken`), WS-Addressing,
MTOM/attachments, rpc/encoded style, SOAP over other transports, one-way/async messaging. See
[Known limits](#known-limits).

## Endpoints

| Request | Meaning |
| ------- | ------- |
| `GET /soap?wsdl` | The WSDL (with the XSD inline). **Same access as `GET /schema` and `/openapi.json`**: an authenticated caller whose role has `app_access`, or an administrator. Anonymous callers get `401`, others `403` (JSON error body, as the WSDL is fetched by tools, not by SOAP clients). The WSDL describes every collection whatever the caller may do with it; permissions are enforced per call. |
| `POST /soap` | A SOAP 1.1 (`Content-Type: text/xml`) or SOAP 1.2 (`application/soap+xml`) envelope. `application/xml` is accepted as SOAP 1.1 content type. UTF-8 only. The version is taken from the envelope namespace and the answer uses the same version. |

Both are served by every node and follow the live schema: the WSDL is generated lazily and cached **per schema version**
(like `/openapi.json`); after a schema change (on this node or any other, via `NOTIFY`) the next request sees the new
collections, fields and operations without a restart.

The address written into the WSDL is `OCHNA_SOAP_ENDPOINT_URL` or, when unset, `http://<Host header>/soap`. Behind a
TLS-terminating proxy set the variable ([configuration.md](configuration.md#soap-adapter)).

## Authentication

Exactly as REST: the `Authorization` header.

| Header | Principal |
| ------ | --------- |
| none | anonymous: the Public role's permissions apply |
| `Authorization: Bearer <JWT>` | the user the access token was issued for (`POST /auth/login`) |
| `Authorization: Bearer ochna_pat_...` | the user owning the API token |

A header that is not a valid credential is **never** treated as anonymous: it is a fault with code `token_invalid` or
`token_expired` and HTTP status 401 (with `WWW-Authenticate: Bearer realm="ochna"`). A caller who lacks permission gets
`unauthenticated` (anonymous) or `forbidden`.

**WS-Security is not supported.** A `wsse:Security` header (for example `UsernameToken`) is answered with a fault
(`must_understand` when it is marked `mustUnderstand`, otherwise `unsupported_ws_security`), never silently ignored, so a
client cannot believe it authenticated when it did not. Decision and reasoning in ADR-007: a `UsernameToken` check
would need password verification without creating a session, which `ochna-auth` does not offer, and tokens already cover
the use case. Configure your client to send an `Authorization` header (zeep: `Session.headers`; Java/JAX-WS:
`BindingProvider.REQUEST_CONTEXT` with `Map<String, List<String>>` of HTTP headers; .NET: `HttpRequestMessageProperty`).

## Operations

For every collection `c` the WSDL defines seven operations. The operation is the name of the single child of `Body`
(wrapped document/literal); the verb is everything before the first `_`. All elements are in the namespace
`urn:ochna:soap:v1` (`elementFormDefault="qualified"`). SOAPAction is advertised (`urn:ochna:soap:v1#<operation>`) but
ignored: dispatch is by element name.

| Operation | Request elements | Response elements | REST equivalent |
| --------- | ---------------- | ----------------- | --------------- |
| `list_c` | `fields`? (`field`*), `filter`?, `sort`* (`field`, `desc`?), `limit`?, `offset`?, `totalCount`? | `item`*, `totalCount`? | `GET /items/c` |
| `get_c` | `id`, `fields`? | `item` | `GET /items/c/{id}` |
| `create_c` | `item`+ (1 to 1000, all or none) | `item`+ | `POST /items/c` |
| `update_c` | `id`, `data` | `item` | `PATCH /items/c/{id}` |
| `delete_c` | `id` | `deleted` (count) | `DELETE /items/c/{id}` |
| `bulkUpdate_c` | `keys` (`key`*) **or** `filter`, `data` | `item`* | `PATCH /items/c` |
| `bulkDelete_c` | `keys` (`key`*) **or** `filter` | `deleted` (count) | `DELETE /items/c` |

Collections with a [content workflow](content-workflow.md) have three more operations (they do not exist in the WSDL of
other collections): `publish_c` (`id`) -> `item`, `unpublish_c` (`id`, `archive`?) -> `item`, `schedule_c` (`id`,
`publishAt`?, `unpublishAt`?; an `xsi:nil` date clears it) -> `item`. REST equivalents: `POST /items/c/{id}/publish`, `POST
/items/c/{id}/unpublish[?to=archived]`, `PUT /items/c/{id}/schedule`. They need the `publish` permission.

Typed workflow collections also have pending draft versions of published items ([ADR-017](adr/017-content-versions.md)):
`update_c` of a published item saves one, `<version>draft</version>` in `get_c` / `list_c` reads it, `draft_c` (`id`) describes
it and `discard_c` (`id`, `expectedDraftVersion`?) drops it; `update_c` and `publish_c` take `expectedDraftVersion`
(`version_conflict`). See [content-workflow.md](content-workflow.md#content-versions-a-pending-version-of-a-published-item).

Semantics are REST's: `limit` 0 to 1000 (default 100, `limit_exceeded` above), `totalCount` counts matching rows
ignoring `limit`/`offset`, ties are broken by `id`, an empty `keys` list is a no-op that still needs the permission, an
empty or match-everything `filter` target is `invalid_operation`, rows that are missing or outside the caller's row
filter are skipped (bulk) or `not_found` (single), created and updated items are returned with the fields the caller may
**read**, and every write runs in one transaction with its post-write checks.

### Types

Per collection `c` the XSD defines `cRecord` (an item as returned: every element optional, because a role may read only
some fields; `xsi:nil` is NULL), `cInput` (an item to create: a field is required when it is NOT NULL without default;
`id`, `created_at`, `updated_at` are not part of it), `cPatch` (a partial item: absent element = unchanged, `xsi:nil` =
set NULL), `cField` (enumeration of the field names), `cSort` and `cFilter`. Elements are named exactly like the fields.

| Ochna field type | XSD type | Note |
| ---------------- | -------- | ---- |
| `string` | `String255` (`xs:string`, max 255) | |
| `text` | `xs:string` | whitespace is preserved |
| `integer` / `bigint` | `xs:int` / `xs:long` | |
| `boolean` | `xs:boolean` | |
| `decimal` | `Decimal` (`xs:decimal`, no exponent) | exact: `12.50` stays `12.50` |
| `timestamp` | `Timestamp` (`xs:dateTime`) | a time zone (`Z` or an offset) is required |
| `uuid` | `Uuid` (`xs:string` pattern) | |
| `json` | `JsonText` (`xs:string`) | a JSON value written as text, for example `{"a":[1,2]}` |

Unset fields of a response are absent, NULL is `xsi:nil="true"`; elements come in schema order (`id`, `created_at`,
`updated_at`, then the fields as declared).

### Filters

`cFilter` mirrors the JSON [filter language](api-phase1.md#items) one to one. Like the JSON object it
mirrors, each key appears at most once (`xs:all`); to say "also" use `_and`:

```xml
<o:filter>
  <o:views><o:_gte>10</o:_gte><o:_lt>100</o:_lt></o:views>          <!-- one element per field, typed operators -->
  <o:title><o:_in><o:value>a</o:value><o:value>b</o:value></o:_in></o:title>
  <o:created_at><o:_between><o:from>2026-01-01T00:00:00Z</o:from><o:to>2026-12-31T23:59:59Z</o:to></o:_between></o:created_at>
  <o:body><o:_null>true</o:_null></o:body>
  <o:_or>
    <o:filter><o:status><o:_eq>draft</o:_eq></o:status></o:filter>
    <o:filter><o:_not><o:owner><o:_eq>6f0c...</o:_eq></o:owner></o:_not></o:filter>
  </o:_or>
</o:filter>
```

Operators are the JSON ones (`_eq _neq _lt _lte _gt _gte _in _nin _null _nnull _contains _icontains _starts_with
_istarts_with _ends_with _between _empty`), with the same per-type rules as the query compiler (for example `_icontains`
only on text, `_in` not on json). `_eq` and `_neq` accept `xsi:nil` for "is NULL" / "is not NULL". `_in`/`_nin` take
`value` elements (at most 1000), `_between` takes `from` and `to`, `_null`/`_nnull`/`_empty` a boolean. The dynamic
variables (`$CURRENT_USER`, `$NOW`) work in text of the matching type but are not valid against the strict `Uuid` and
`Timestamp` simple types; use them from clients that do not validate (the server accepts them).

### Example

```sh
TOKEN=...   # POST /auth/login, or an ochna_pat_ API token
curl -s localhost:8080/soap \
  -H "authorization: Bearer $TOKEN" -H 'content-type: text/xml; charset=utf-8' --data-binary @- <<'XML'
<?xml version="1.0" encoding="UTF-8"?>
<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" xmlns:o="urn:ochna:soap:v1">
  <soap:Body>
    <o:list_article>
      <o:fields><o:field>title</o:field><o:field>views</o:field></o:fields>
      <o:filter><o:views><o:_gte>1</o:_gte></o:views></o:filter>
      <o:sort><o:field>views</o:field><o:desc>true</o:desc></o:sort>
      <o:limit>2</o:limit>
      <o:totalCount>true</o:totalCount>
    </o:list_article>
  </soap:Body>
</soap:Envelope>
XML
```

```xml
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <s:Body>
    <list_articleResponse xmlns="urn:ochna:soap:v1">
      <item><title>Hello &lt;SOAP&gt; &amp; "zeep"</title><views>3</views></item>
      <item><title>Hello</title><views>3</views></item>
      <totalCount>3</totalCount>
    </list_articleResponse>
  </s:Body>
</s:Envelope>
```

Creating (SOAP 1.2, same operation names):

```sh
curl -s localhost:8080/soap -H "authorization: Bearer $TOKEN" -H 'content-type: application/soap+xml; charset=utf-8' --data-binary @- <<'XML'
<env:Envelope xmlns:env="http://www.w3.org/2003/05/soap-envelope" xmlns:o="urn:ochna:soap:v1" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <env:Body>
    <o:create_article>
      <o:item><o:title>First</o:title><o:views>1</o:views><o:body xsi:nil="true"/></o:item>
      <o:item><o:title>Second</o:title></o:item>
    </o:create_article>
  </env:Body>
</env:Envelope>
XML
```

The WSDL for tools (SoapUI, `wsimport`, `svcutil`, zeep, ...):

```sh
curl -s -H "authorization: Bearer $TOKEN" 'localhost:8080/soap?wsdl' -o ochna.wsdl
python3 -c "import zeep; c = zeep.Client('ochna.wsdl'); c.wsdl.dump()"   # needs a Session with the header to fetch over HTTP, see below
```

With zeep, fetch the WSDL through a `requests.Session` carrying the header and use the same session for calls
(`Transport(session=session)`); a runnable script is `crates/ochna-soap/interop/zeep_client.py`. Two zeep behaviours to
know: a response with a single child element (`get_*`, `update_*`, `delete_*`) is unwrapped into that child, and
repeated `choice` groups are not used, so filters are passed as plain dictionaries, for example
`filter={'views': {'_gte': 1}, '_or': {'filter': [{...}, {...}]}}`.

## Faults

Every error is a SOAP fault carrying the REST error. The part to read is the `OchnaFault` element in the detail:

```xml
<soap:Fault>
  <faultcode>soap:Client</faultcode>
  <faultstring>invalid value for field 'views': expected an integer</faultstring>
  <detail>
    <o:OchnaFault xmlns:o="urn:ochna:soap:v1">
      <o:code>invalid_value</o:code>          <!-- the REST error.code, see api-phase1.md, Errors -->
      <o:message>invalid value for field 'views': expected an integer</o:message>
      <o:status>400</o:status>                <!-- the HTTP status REST answers with -->
      <o:field>views</o:field>                <!-- only when REST has details.field -->
      <o:details>{"field":"views"}</o:details> <!-- REST error.details as JSON text, when present -->
    </o:OchnaFault>
  </detail>
</soap:Fault>
```

| | SOAP 1.1 | SOAP 1.2 |
| - | -------- | -------- |
| caller's fault (REST status below 500) | `faultcode` `soap:Client` | `Code/Value` `env:Sender`, `Subcode/Value` `o:<code>` (for example `o:not_found`) |
| server's fault | `soap:Server` | `env:Receiver` |
| unsupported envelope version | `soap:VersionMismatch` (code `version_mismatch`) | `env:VersionMismatch` |
| unprocessed `mustUnderstand` header | `soap:MustUnderstand` (code `must_understand`) | `env:MustUnderstand` |

**HTTP status of a fault:** 500 for SOAP 1.1 and 400 (sender) / 500 (receiver) for SOAP 1.2, as the HTTP bindings of the
two specifications say, **except** 401 (authentication), 413 (too large) and 429 (throttled), which keep their status so
that proxies and HTTP tooling can see them. The fault body is always an envelope; use `o:status` for the REST status.
`internal_error` carries only `internal error` as message, like REST.

Codes are REST's (`forbidden`, `unauthenticated`, `not_found`, `unknown_collection`, `unknown_field`, `missing_field`,
`invalid_value`, `invalid_filter`, `invalid_operator`, `field_not_allowed`, `validation_failed`, `conflict`,
`limit_exceeded`, `invalid_operation`, `unresolved_variable`, `token_invalid`, `token_expired`, `internal_error`, ...), plus
the codes that only exist because there is an envelope:

| Code | Status | When |
| ---- | ------ | ---- |
| `invalid_request` | 400 | not well-formed XML, not an envelope, wrong `Content-Type` or charset, empty or multiple body elements, an unexpected, duplicated or wrongly namespaced element, a number or boolean that is not one |
| `unknown_operation` | 400 | the body element is not `<verb>_<collection>` with a known verb |
| `version_mismatch`, `must_understand`, `unsupported_ws_security` | 400 | see above |
| `payload_too_large` | 413 | body, nesting depth, element count or attribute count over the [limits](#limits) |

Where the same mistake is a JSON error in REST (a malformed body, a wrong JSON type) the SOAP code is the closest
XML-level one (`invalid_request`, `invalid_value`); everything the query layer or the enforcement point decides is
identical, including order of checks: the permission for `(collection, action)` is checked **before** the body is
interpreted, so a caller without access cannot learn which collections or fields exist.

## Limits

Requests are parsed by a hardened reader (`crates/ochna-soap/src/xml.rs`):

* **No DTDs, no entities.** Any `<!DOCTYPE>` is refused, so external entities (XXE), parameter entities and entity
  expansion ("billion laughs", quadratic blow-up) are impossible, not merely limited. Only the five predefined entities
  and character references are accepted; processing instructions, XML 1.1 and encodings other than UTF-8 are refused.
  The parser cannot read files or URLs at all.
* Body size, nesting depth, number of elements and number of attributes per element are limited and checked while
  reading (`OCHNA_SOAP_MAX_BODY_BYTES`, `OCHNA_SOAP_MAX_DEPTH`, `OCHNA_SOAP_MAX_ELEMENTS`, see
  [configuration.md](configuration.md#soap-adapter); defaults 1 MiB, 64, 50000, 32). The body is read with a hard cap, and
  not at all for a caller that failed authentication.
* Filter depth (16), condition count (500) and `_in` size (1000) are the query layer's.
* Header blocks are never processed: a block marked `mustUnderstand` and any WS-Security header is a fault.

## Known limits

* No WS-Security / `UsernameToken`, no WS-Addressing, no attachments, no SOAP over anything but HTTP POST, no one-way
  messages, no `GET` binding.
* The WSDL describes all collections for everybody with `app_access`; there is no per-role WSDL.
* `json` values travel as JSON text, not as XML structure.
* Relations do not exist yet (REST answers `501 not_supported`); the adapter has no relation traversal either.
* `$CURRENT_USER` / `$NOW` in a client filter value are accepted by the server but fail strict XSD validation of
  `Uuid` / `Timestamp` operands on the client.
* Behind a TLS-terminating proxy the WSDL address is wrong unless `OCHNA_SOAP_ENDPOINT_URL` is set.
