//! Request extractors: the caller's [`Accountability`] and JSON / query
//! parsing that reports problems in the API's error shape.
//!
//! Authorisation extractors ([`Auth`], [`Authed`], [`AppAccess`], [`Admin`],
//! [`HumanAdmin`])
//! run before a body extractor when they come first in a handler's argument
//! list, so an unauthenticated caller gets 401 rather than a body error.

use std::net::SocketAddr;

use axum::{
    Json,
    extract::{
        ConnectInfo, FromRequest, FromRequestParts, Query, Request, rejection::JsonRejection,
    },
    http::{StatusCode, header, request::Parts},
};
use ochna_auth::{Accountability, AuthError, bearer_from_header};
use ochna_core::Error;
use serde::de::DeserializeOwned;

use crate::{error::ApiError, state::AppState};

/// Authenticate a request: no header = anonymous, otherwise the bearer token
/// must be valid (a bad token is never downgraded to anonymous).
pub(crate) async fn authenticate(
    parts: &Parts,
    state: &AppState,
) -> Result<Accountability, ApiError> {
    let ip = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_string());
    let Some(value) = parts.headers.get(header::AUTHORIZATION) else {
        return Ok(Accountability::anonymous().with_ip(ip));
    };
    let token = value
        .to_str()
        .ok()
        .and_then(bearer_from_header)
        .ok_or(AuthError::TokenInvalid)?;
    Ok(state.auth.verify_bearer_from(token, ip.as_deref()).await?)
}

/// Any caller, possibly anonymous.
pub struct Auth(pub Accountability);

impl FromRequestParts<AppState> for Auth {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(Auth(authenticate(parts, state).await?))
    }
}

/// An authenticated caller (any role, or none).
pub struct Authed(pub Accountability);

impl FromRequestParts<AppState> for Authed {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let who = authenticate(parts, state).await?;
        if who.is_anonymous() {
            return Err(ApiError::Unauthenticated);
        }
        Ok(Authed(who))
    }
}

/// An authenticated caller whose role may use the admin app (or is admin).
pub struct AppAccess(pub Accountability);

impl FromRequestParts<AppState> for AppAccess {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let who = authenticate(parts, state).await?;
        if who.is_anonymous() {
            return Err(ApiError::Unauthenticated);
        }
        if !(who.admin || who.app_access) {
            return Err(ApiError::forbidden("app access is required"));
        }
        Ok(AppAccess(who))
    }
}

/// An administrator.
pub struct Admin(pub Accountability);

impl FromRequestParts<AppState> for Admin {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let who = authenticate(parts, state).await?;
        if who.is_anonymous() {
            return Err(ApiError::Unauthenticated);
        }
        who.require_admin()
            .map_err(|_| ApiError::forbidden("administrator access is required"))?;
        Ok(Admin(who))
    }
}

/// An administrator who is a person, not an agent. Used by the endpoints that
/// manage identities, permissions, tokens and agents (ADR-010): even an agent
/// whose owner and cap role are both admin roles may not change who can do
/// what, mint credentials that escape its cap, or manage agents.
pub struct HumanAdmin(pub Accountability);

impl FromRequestParts<AppState> for HumanAdmin {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Admin(who) = Admin::from_request_parts(parts, state).await?;
        if who.is_agent() {
            return Err(ApiError::forbidden(
                "agents cannot manage users, roles, permissions, tokens or agents",
            ));
        }
        Ok(HumanAdmin(who))
    }
}

/// JSON body extractor that reports malformed input in our error shape.
pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(ApiJson(v)),
            Err(rej) => Err(match rej {
                // Well-formed JSON of the wrong shape (unknown field, bad type name, ...)
                JsonRejection::JsonDataError(e) => {
                    ApiError::Domain(Error::Validation(e.body_text()))
                }
                other if other.status() == StatusCode::PAYLOAD_TOO_LARGE => ApiError::http(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "payload_too_large",
                    "request body is too large",
                ),
                other => ApiError::BadRequest(other.body_text()),
            }),
        }
    }
}

/// Query string extractor with our error shape.
pub struct ApiQuery<T>(pub T);

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(v)| ApiQuery(v))
            .map_err(|e| ApiError::BadRequest(e.body_text()))
    }
}

/// Client address and user agent, for throttling and session records. Does
/// not look at the `Authorization` header (login must work with a stale one).
pub struct ClientInfo {
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

impl<S: Send + Sync> FromRequestParts<S> for ClientInfo {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(ClientInfo {
            ip: parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0.ip().to_string()),
            user_agent: parts
                .headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.chars().take(200).collect()),
        })
    }
}
