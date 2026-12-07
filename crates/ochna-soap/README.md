# ochna-soap

The SOAP protocol adapter of Ochna CMS ([ADR-007](../../docs/adr/007-soap-adapter.md), user documentation in
[docs/soap.md](../../docs/soap.md)). It turns the live schema into a **WSDL 1.1 + XSD** (document/literal, wrapped,
SOAP 1.1 and 1.2 bindings) and decodes SOAP envelopes into the same operations REST uses. The crate is pure: no HTTP
server, no database. `ochna-server` mounts it (`src/routes/soap.rs`) and runs every decoded call through the single
enforcement point, so SOAP has no authorisation logic of its own.

```text
POST /soap  ->  envelope::parse_envelope  ->  Enforcer::authorize(collection, action)
                                              decode::decode  ->  Call
                                              Enforcer::{read,get,create,update,delete}
                                              encode::response_envelope  /  fault::Fault
GET /soap?wsdl  ->  SoapService::wsdl(snapshot, endpoint)   (cached per schema version)
```

## Modules

| Module | Role |
| ------ | ---- |
| `xml` | Hardened reader on `quick-xml`: no DTD or entity, no PI, UTF-8 and XML 1.0 only, limits on size, depth, elements, attributes. Builds a small `Element` tree. |
| `writer` | Escaping XML writer (compact or pretty). |
| `names` | Namespaces, `SoapVersion`, `Verb`, operation names (`<verb>_<collection>`). |
| `types` | Ochna field type to XSD type, operators allowed per type, text/JSON conversion. |
| `wsdl` | `generate_wsdl(snapshot, endpoint)`: types, messages, port type, both bindings, service. |
| `envelope` | Envelope parsing, version detection, header checks (`mustUnderstand`, WS-Security). |
| `decode` | Body element to `Call`, typed by the snapshot; filters are rebuilt into the query layer's AST and validated by it. |
| `call` | `Call` (the logical operation), `ListArgs`, `Reply`, `Access`. |
| `encode` | `Reply` to response envelope; `Call` to request envelope (used by the parity helper and tests). |
| `fault` | `Fault` (REST code, message, status, details) to a 1.1 or 1.2 fault envelope and back. |
| `client` | `parse_response`: decode a response envelope into a `Reply` or `Fault`. |
| `service` | `SoapService`: configuration plus the per-schema-version WSDL cache. |
| `config` | `SoapConfig` and `Limits` from `OCHNA_SOAP_*` ([docs/configuration.md](../../docs/configuration.md#soap-adapter)). |
| `parity` | Cross-protocol comparison helper, below. |

## Parity helper

`ochna_soap::parity` answers "does REST and SOAP do the same thing for this caller?" and is meant as the building block
of the cross-protocol conformance suite (GraphQL and Flex adapters can add their own `*_request` / `*_outcome` pair).

```text
trait Transport { fn send(&self, HttpRequest) -> impl Future<Output = HttpReply> + Send }   // you bring the HTTP

parity::run(&rest, &soap, &snapshot, &call, SoapVersion::V11).await -> Report
Report { rest: Outcome, soap: Outcome }  ::compare() -> Result<(), String>   ::assert_equal()   // panics with both
Outcome::{ Rows { rows, total_count } | Deleted | Failed { status, code } }

parity::rest_request(&call) -> HttpRequest            parity::rest_outcome(&call, &HttpReply) -> Outcome
parity::soap_request(&snapshot, &call, version)       parity::soap_outcome(&snapshot, &call, &HttpReply)
```

A `Call` is the logical operation (`Call::List { collection, args }`, `Get`, `Create`, `Update`, `Delete`, `BulkUpdate`,
`BulkDelete`). Each transport carries its own credentials, so the same helper compares anonymous, restricted and admin
callers. Rows are compared as full JSON (field restrictions and presets therefore show up), failures by REST error code
and HTTP status, which a SOAP fault carries in `OchnaFault`. Writes run twice (once per protocol): use `rest_outcome` /
`soap_outcome` separately when that matters. `crates/ochna-server/tests/soap.rs` is the reference usage (in-process
router transports; `author` role scenario with field allow-lists, row filters, presets and denied actions).

## Tests

* Unit tests (`cargo test -p ochna-soap`): XML hardening, envelope parsing, WSDL structure, decode of every verb and
  filter operator, encode/decode round trips, fault mapping, parity request/outcome.
* Integration (`crates/ochna-server/tests/soap.rs`, needs `TEST_DATABASE_URL`, see `crates/scripts/test-pg.sh`): WSDL
  access and validity (the XSD and example documents are validated with `xmllint` when it is installed), every
  operation in SOAP 1.1 and 1.2, filters, sorting, paging, permission parity with REST, faults in both dialects,
  authentication, XXE / entity expansion / oversize, configuration, and live schema changes (also seen by a second node).

## Interoperability

`interop/zeep_client.py` drives a running server with [zeep](https://docs.python-zeep.org/) 4.3 (Python): it loads the
WSDL, then runs create, list with a typed filter, get, update, bulk update, delete, a fault and bulk delete through both the
SOAP 1.1 and the 1.2 binding. It works against the real binary (`OCHNA_URL`, `OCHNA_TOKEN`; the WSDL is fetched with the
`Authorization` header, so build the zeep `Session` with it). It is not part of CI (it needs a Python environment and a
running server). Findings with zeep: single-child responses are unwrapped by zeep (a list for `list_*`, the record for
`get_*`, an integer for `delete_*`), and unbounded `choice` groups were not buildable from the WSDL, which is why filters and
operator conditions are `xs:all`. Java/.NET generators were not tried.

## Known gaps

No WS-Security (rejected with a fault, Bearer only), no WS-Addressing, MTOM or non-HTTP transports; WSDL lists every
collection regardless of the caller's permissions; `json` fields travel as JSON text; no relations yet; SOAPAction is
ignored; errors that REST reports at JSON level (malformed body, wrong JSON type) surface as `invalid_request` /
`invalid_value`. Details in [docs/soap.md](../../docs/soap.md#known-limits).
