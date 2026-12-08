//! `/soap`: the SOAP adapter (ADR-007). `POST` takes a SOAP 1.1 or 1.2
//! envelope, `GET ?wsdl` returns the WSDL generated from the live schema.
//!
//! Like the REST handlers this only translates: the envelope is decoded by
//! `ochna-soap` into a [`Call`], the call is executed through the single
//! enforcement point ([`crate::enforce`]) and the result (or the error, with
//! the very same code REST would answer) is rendered back as XML.

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
use ochna_auth::{Accountability, Action};
use ochna_query::Target;
use ochna_soap::{
    Access, Call, Fault, ListArgs, Reply, SoapVersion, decode::decode, encode::response_envelope,
    envelope::parse_envelope, names::parse_operation,
};
use serde_json::Value;

use crate::{
    enforce::{Enforcer, ReadParams, not_found_item},
    error::ApiError,
    extract::{AppAccess, Auth},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new().route("/soap", get(wsdl).post(call))
}

// ------------------------------------------------------------------- WSDL

/// `GET /soap?wsdl`: needs the same access as `GET /schema` (an
/// authenticated role with `app_access`, or an administrator).
async fn wsdl(
    who: Result<AppAccess, ApiError>,
    State(st): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !st.soap.config.enabled {
        return Err(ApiError::not_found("no such route"));
    }
    let wants_wsdl = uri.query().is_some_and(|q| {
        q.split('&').any(|p| {
            p.split('=')
                .next()
                .is_some_and(|k| k.eq_ignore_ascii_case("wsdl"))
        })
    });
    if !wants_wsdl {
        return Err(ApiError::BadRequest(
            "GET /soap?wsdl returns the WSDL; send SOAP requests with POST".into(),
        ));
    }
    who?;
    let endpoint = endpoint_url(&st, &headers);
    let body = st.soap.wsdl(&st.schema.snapshot(), &endpoint);
    Ok(([(header::CONTENT_TYPE, "text/xml; charset=utf-8")], body).into_response())
}

/// The address written into the WSDL: `OCHNA_SOAP_ENDPOINT_URL`, else
/// `http://<Host>/soap`.
fn endpoint_url(st: &AppState, headers: &HeaderMap) -> String {
    if let Some(url) = &st.soap.config.endpoint_url {
        return url.clone();
    }
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .filter(|h| {
            !h.is_empty()
                && h.len() <= 255
                && h.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
        })
        .unwrap_or("localhost");
    format!("http://{host}/soap")
}

// ------------------------------------------------------------------- calls

/// `POST /soap`.
async fn call(
    who: Result<Auth, ApiError>,
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    if !st.soap.config.enabled {
        return Err(ApiError::not_found("no such route"));
    }
    // The dialect of faults that happen before the envelope is understood.
    let hint = version_of_content_type(&headers);
    let outcome = async {
        let who = match who {
            Ok(Auth(who)) => who,
            Err(e) => return Err((api_fault(e).await, None)),
        };
        check_content_type(&headers).map_err(|f| (f, None))?;
        let limits = st.soap.config.limits;
        let bytes = axum::body::to_bytes(body, limits.max_body_bytes)
            .await
            .map_err(|_| {
                (
                    Fault::new(413, "payload_too_large", "the request body is too large"),
                    None,
                )
            })?;
        let env = parse_envelope(&bytes, &limits).map_err(|e| (e.fault, e.version))?;
        let version = env.version;
        run(&st, &who, &env.operation, version)
            .await
            .map_err(|f| (f, Some(version)))
    }
    .await;
    Ok(match outcome {
        Ok((version, xml)) => {
            ([(header::CONTENT_TYPE, version.content_type())], xml).into_response()
        }
        Err((fault, version)) => fault_response(&fault, version.unwrap_or(hint)),
    })
}

/// Authorise, decode, execute, encode.
async fn run(
    st: &AppState,
    who: &Accountability,
    op: &ochna_soap::xml::Element,
    version: SoapVersion,
) -> Result<(SoapVersion, String), Fault> {
    let (verb, collection) = parse_operation(&op.local).ok_or_else(|| {
        Fault::new(
            400,
            "unknown_operation",
            format!(
                "unknown operation '{}'; see the WSDL for the operations",
                op.local
            ),
        )
    })?;
    let enforcer = st.enforcer();
    // Permission first, like REST: what a caller may not touch must not be
    // distinguishable from what does not exist, and malformed input to a
    // collection the caller cannot reach must not reveal its fields.
    let allowed = match verb.access() {
        // Pending draft versions are for those who may update or publish.
        Access::Draft => enforcer.authorize_editor(who, collection),
        a => enforcer.authorize(who, collection, action_of(a)),
    };
    if let Err(e) = allowed {
        return Err(api_fault(e).await);
    }
    let snapshot = st.schema.snapshot();
    let call = decode(&snapshot, verb, collection, op)?;
    let reply = match execute(&enforcer, who, call).await {
        Ok(r) => r,
        Err(e) => return Err(api_fault(e).await),
    };
    Ok((
        version,
        response_envelope(&snapshot, verb, collection, &reply, version),
    ))
}

fn action_of(a: Access) -> Action {
    match a {
        Access::Read => Action::Read,
        Access::Create => Action::Create,
        Access::Update => Action::Update,
        Access::Delete => Action::Delete,
        Access::Publish => Action::Publish,
        // never asked for directly: `run` checks update-or-publish itself
        Access::Draft => Action::Update,
    }
}

/// Run a call through the enforcement point, with the same sequencing as the
/// REST handlers in [`super::items`].
async fn execute(enforcer: &Enforcer, who: &Accountability, call: Call) -> Result<Reply, ApiError> {
    let rows = |rows: Vec<_>| Reply::Rows {
        rows,
        total_count: None,
    };
    Ok(match call {
        Call::List {
            collection,
            args:
                ListArgs {
                    fields,
                    filter,
                    sort,
                    limit,
                    offset,
                    total_count,
                    version,
                },
        } => {
            let out = enforcer
                .read(
                    who,
                    &collection,
                    ReadParams {
                        fields,
                        filter,
                        sort,
                        limit,
                        offset,
                        total_count,
                        version,
                    },
                )
                .await?;
            Reply::Rows {
                rows: out.rows,
                total_count: out.total_count,
            }
        }
        Call::Get {
            collection,
            id,
            fields,
            version,
        } => rows(vec![
            enforcer
                .get_version(who, &collection, id, fields, version)
                .await?,
        ]),
        Call::Draft { collection, id } => {
            Reply::Draft(enforcer.draft_info(who, &collection, id).await?)
        }
        Call::Discard {
            collection,
            id,
            expected_draft_version,
        } => rows(vec![
            enforcer
                .discard_draft(who, &collection, id, expected_draft_version)
                .await?,
        ]),
        Call::Create { collection, items } => rows(enforcer.create(who, &collection, items).await?),
        Call::Update {
            collection,
            id,
            patch,
            expected_draft_version,
        } => {
            let updated = enforcer
                .update_with(
                    who,
                    &collection,
                    Target::Id(id),
                    patch,
                    expected_draft_version,
                )
                .await?;
            rows(vec![
                updated
                    .rows
                    .into_iter()
                    .next()
                    .ok_or_else(not_found_item)?,
            ])
        }
        Call::Delete { collection, id } => {
            let gone = enforcer.delete(who, &collection, Target::Id(id)).await?;
            if gone.is_empty() {
                return Err(not_found_item());
            }
            Reply::Deleted(gone.len() as u64)
        }
        Call::BulkUpdate {
            collection,
            target,
            patch,
        } => match target {
            Some(t) => rows(enforcer.update(who, &collection, t, patch).await?),
            None => {
                enforcer.authorize(who, &collection, Action::Update)?;
                rows(Vec::new())
            }
        },
        Call::Workflow { collection, id, op } => {
            let changed = enforcer
                .workflow(who, &collection, Target::Id(id), op)
                .await?;
            rows(vec![changed.into_iter().next().ok_or_else(not_found_item)?])
        }
        Call::BulkDelete { collection, target } => match target {
            Some(t) => Reply::Deleted(enforcer.delete(who, &collection, t).await?.len() as u64),
            None => {
                enforcer.authorize(who, &collection, Action::Delete)?;
                Reply::Deleted(0)
            }
        },
    })
}

// ------------------------------------------------------------------ faults

/// `ApiError` to the fault carrying the same code, message and details as the
/// REST error body (the REST mapping in [`crate::error`] stays the only
/// place that decides them).
async fn api_fault(e: ApiError) -> Fault {
    let resp = e.into_response();
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let err = &v["error"];
    Fault {
        status,
        code: err["code"].as_str().unwrap_or("internal_error").to_string(),
        message: err["message"]
            .as_str()
            .unwrap_or("internal error")
            .to_string(),
        details: err.get("details").filter(|d| !d.is_null()).cloned(),
    }
}

fn fault_response(fault: &Fault, version: SoapVersion) -> Response {
    let status = StatusCode::from_u16(fault.http_status(version))
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut resp = (
        status,
        [(header::CONTENT_TYPE, version.content_type())],
        fault.to_envelope(version),
    )
        .into_response();
    if status == StatusCode::UNAUTHORIZED {
        resp.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"ochna\""),
        );
    }
    resp
}

fn version_of_content_type(headers: &HeaderMap) -> SoapVersion {
    match media_type(headers).as_deref() {
        Some("application/soap+xml") => SoapVersion::V12,
        _ => SoapVersion::V11,
    }
}

fn media_type(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    Some(raw.split(';').next()?.trim().to_ascii_lowercase())
}

/// `text/xml` (SOAP 1.1), `application/soap+xml` (SOAP 1.2) or
/// `application/xml`, in UTF-8.
fn check_content_type(headers: &HeaderMap) -> Result<(), Fault> {
    match media_type(headers).as_deref() {
        Some("text/xml" | "application/soap+xml" | "application/xml") => {}
        _ => {
            return Err(Fault::invalid_request(
                "Content-Type must be text/xml (SOAP 1.1) or application/soap+xml (SOAP 1.2)",
            ));
        }
    }
    let raw = headers
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default();
    for param in raw.split(';').skip(1) {
        if let Some((k, v)) = param.split_once('=')
            && k.trim().eq_ignore_ascii_case("charset")
            && !v.trim().trim_matches('"').eq_ignore_ascii_case("utf-8")
        {
            return Err(Fault::invalid_request(
                "only the UTF-8 charset is supported",
            ));
        }
    }
    Ok(())
}
