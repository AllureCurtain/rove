//! Authentication, origin isolation and request limits for the API.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, AUTHORIZATION, HOST, ORIGIN,
    RETRY_AFTER, VARY, WWW_AUTHENTICATE,
};
use axum::http::{HeaderValue, Method, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use futures::StreamExt;

use super::ApiState;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub(crate) async fn api_security(
    State(state): State<ApiState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let headers = request.headers().clone();
    if state
        .inner
        .config
        .api
        .bind_addr
        .parse::<std::net::SocketAddr>()
        .map_or(true, |address| address.ip().is_loopback())
        && !has_loopback_authority(&request)
    {
        return (StatusCode::FORBIDDEN, "request host not allowed").into_response();
    }
    if headers.get_all(ORIGIN).iter().count() > 1
        || (headers.contains_key(ORIGIN)
            && headers
                .get(ORIGIN)
                .and_then(|value| value.to_str().ok())
                .is_none())
    {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    // A browser posting to the same origin that served its page still sends
    // an Origin header; that is not a cross-origin request, so the CORS
    // allowlist does not apply. This is what lets the API host the console
    // itself (router_with_web) without any origin configuration.
    let origin = headers
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .filter(|origin| !is_same_origin_request(&headers, origin));

    if let Some(origin) = origin.as_deref()
        && let Some(response) = disallowed_origin_response(&state, origin)
    {
        return response;
    }

    if request.method() == Method::OPTIONS
        && let Some(origin) = origin.as_deref()
        && is_origin_allowed(&state, origin)
    {
        let mut response = StatusCode::NO_CONTENT.into_response();
        apply_cors_headers(response.headers_mut(), origin);
        return response;
    }

    let session = match authenticate(&state, &headers, origin.as_deref()).await {
        Ok(session) => session,
        Err(response) => return *response,
    };

    if let Some(response) = ensure_rate_limit(&state, origin.as_deref()).await {
        return response;
    }

    let mut response = next.run(request).await;
    if let Some(session) = session {
        let (parts, body) = response.into_parts();
        let stream = body.into_data_stream().take_until(async move {
            tokio::select! {
                () = session.cancellation.cancelled() => {},
                () = tokio::time::sleep_until(session.expires.into()) => {},
            }
        });
        response = Response::from_parts(parts, Body::from_stream(stream));
    }
    if let Some(origin) = origin.as_deref()
        && is_origin_allowed(&state, origin)
    {
        apply_cors_headers(response.headers_mut(), origin);
    }
    response
        .headers_mut()
        .insert(VARY, HeaderValue::from_static("origin"));
    response
}

fn has_loopback_authority(request: &Request<Body>) -> bool {
    let hosts = request.headers().get_all(HOST);
    if hosts.iter().count() > 1 {
        return false;
    }
    if let Some(host) = hosts.iter().next() {
        let Ok(host) = host.to_str() else {
            return false;
        };
        if !is_loopback_authority(host) {
            return false;
        }
    }
    if let Some(authority) = request.uri().authority() {
        if !is_loopback_authority(authority.as_str()) {
            return false;
        }
        if let Some(host) = hosts.iter().next()
            && !host
                .to_str()
                .is_ok_and(|host| host.eq_ignore_ascii_case(authority.as_str()))
        {
            return false;
        }
    }
    // In-process router callers may use relative URIs without an HTTP Host.
    // Browsers always supply an authority; an Origin without one fails closed.
    !request.headers().contains_key(ORIGIN)
        || hosts.iter().next().is_some()
        || request.uri().authority().is_some()
}

fn is_loopback_authority(value: &str) -> bool {
    let Ok(authority) = value.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    if value.contains('@') {
        return false;
    }
    let host = authority.host();
    let suffix = &value[host.len()..];
    if !suffix.is_empty()
        && !suffix.strip_prefix(':').is_some_and(|port| {
            !port.is_empty()
                && port.bytes().all(|byte| byte.is_ascii_digit())
                && port.parse::<u16>().is_ok()
        })
    {
        return false;
    }
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

fn disallowed_origin_response(state: &ApiState, origin: &str) -> Option<Response> {
    if is_origin_allowed(state, origin) {
        return None;
    }

    Some((StatusCode::FORBIDDEN, "origin not allowed").into_response())
}

pub(crate) fn valid_bearer(state: &ApiState, headers: &axum::http::HeaderMap) -> bool {
    let Some(expected) = state.inner.config.api.token_auth.as_deref() else {
        return false;
    };
    headers.get_all(AUTHORIZATION).iter().count() == 1
        && headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_bearer_token)
            .is_some_and(|provided| {
                bool::from(
                    Sha256::digest(provided.as_bytes()).ct_eq(&Sha256::digest(expected.as_bytes())),
                )
            })
}

async fn authenticate(
    state: &ApiState,
    headers: &axum::http::HeaderMap,
    origin: Option<&str>,
) -> Result<Option<super::auth_session::SessionLease>, Box<Response>> {
    if state.inner.config.api.token_auth.is_none() || valid_bearer(state, headers) {
        return Ok(None);
    }
    if !headers.contains_key(AUTHORIZATION)
        && let Some(session) = state.inner.browser_sessions.lock().await.authorize(headers)
    {
        return Ok(Some(session));
    }
    let mut response = (
        StatusCode::UNAUTHORIZED,
        [(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
        "missing or invalid bearer token",
    )
        .into_response();
    apply_optional_cors_headers(response.headers_mut(), state, origin);
    Err(Box::new(response))
}

async fn ensure_rate_limit(state: &ApiState, origin: Option<&str>) -> Option<Response> {
    let limit_per_minute = state.inner.config.api.rate_limit_per_minute?;

    let now = Instant::now();
    let mut rate_limit = state.inner.rate_limit.lock().await;
    match rate_limit.window_started_at {
        Some(window_started_at)
            if now.duration_since(window_started_at) >= Duration::from_secs(60) =>
        {
            rate_limit.window_started_at = Some(now);
            rate_limit.requests_in_window = 1;
        }
        Some(_) => {
            rate_limit.requests_in_window = rate_limit.requests_in_window.saturating_add(1);
        }
        None => {
            rate_limit.window_started_at = Some(now);
            rate_limit.requests_in_window = 1;
        }
    }

    if rate_limit.requests_in_window <= limit_per_minute {
        return None;
    }

    let retry_after = rate_limit
        .window_started_at
        .and_then(|started_at| started_at.checked_add(Duration::from_secs(60)))
        .and_then(|expires_at| expires_at.checked_duration_since(now))
        .map(|remaining| remaining.as_secs().max(1).to_string())
        .unwrap_or_else(|| "60".to_string());

    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        [(
            RETRY_AFTER,
            HeaderValue::from_str(&retry_after).unwrap_or(HeaderValue::from_static("60")),
        )],
        "rate limit exceeded",
    )
        .into_response();
    apply_optional_cors_headers(response.headers_mut(), state, origin);
    Some(response)
}

fn apply_optional_cors_headers(
    headers: &mut axum::http::HeaderMap,
    state: &ApiState,
    origin: Option<&str>,
) {
    if let Some(origin) = origin
        && is_origin_allowed(state, origin)
    {
        apply_cors_headers(headers, origin);
    }
}

fn apply_cors_headers(headers: &mut axum::http::HeaderMap, origin: &str) {
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_str(origin).unwrap_or(HeaderValue::from_static("*")),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("authorization, content-type"),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
    );
    headers.insert(VARY, HeaderValue::from_static("origin"));
}

/// An Origin counts as same-origin when its authority matches the Host the
/// request was addressed to. The scheme is deliberately not compared: this
/// server only speaks plain HTTP, and a page served from it shares the scheme.
pub(crate) fn is_same_origin_request(headers: &axum::http::HeaderMap, origin: &str) -> bool {
    let Some(host) = headers.get(HOST).and_then(|value| value.to_str().ok()) else {
        return false;
    };
    origin_authority(origin).is_some_and(|authority| authority.eq_ignore_ascii_case(host.trim()))
}

fn origin_authority(origin: &str) -> Option<&str> {
    let (scheme, authority) = origin.split_once("://")?;
    if !matches!(scheme, "http" | "https") || authority.contains(['/', '?', '#', '@']) {
        return None;
    }
    authority.parse::<axum::http::uri::Authority>().ok()?;
    Some(authority)
}

fn is_origin_allowed(state: &ApiState, origin: &str) -> bool {
    let origins = &state.inner.config.api.cors_origins;
    !origins.is_empty() && origins.iter().any(|allowed| allowed == origin)
}

fn parse_bearer_token(header: &str) -> Option<&str> {
    let value = header.trim();
    value
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|token| !token.is_empty())
}
