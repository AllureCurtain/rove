//! Bounded, expiring browser sessions; the operator bearer never enters a cookie.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::{ApiError, ApiState};

const COOKIE: &str = "rove_session";
const LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_SESSIONS: usize = 32;

#[derive(Default)]
pub(crate) struct BrowserSessions {
    entries: HashMap<[u8; 32], BrowserSession>,
}

struct BrowserSession {
    origin: String,
    binding: [u8; 32],
    expires: Instant,
    cancellation: tokio_util::sync::CancellationToken,
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

#[derive(Clone)]
pub(crate) struct SessionLease {
    pub(crate) expires: Instant,
    pub(crate) cancellation: tokio_util::sync::CancellationToken,
}

impl BrowserSessions {
    pub(crate) fn authorize(&mut self, headers: &HeaderMap) -> Option<SessionLease> {
        self.prune();
        let key = cookie_key(headers)?;
        self.entries
            .get(&key)
            .filter(|session| {
                binding_key(headers).is_some_and(|key| bool::from(key.ct_eq(&session.binding)))
                    && super::security::is_same_origin_request(headers, &session.origin)
                    && match headers.get(header::ORIGIN) {
                        Some(origin) => origin.as_bytes() == session.origin.as_bytes(),
                        None => headers
                            .get("sec-fetch-site")
                            .is_some_and(|site| site == "same-origin"),
                    }
            })
            .map(|session| SessionLease {
                expires: session.expires,
                cancellation: session.cancellation.clone(),
            })
    }

    fn prune(&mut self) {
        let now = Instant::now();
        self.entries.retain(|_, session| session.expires > now);
    }
}

fn binding_key(headers: &HeaderMap) -> Option<[u8; 32]> {
    if headers.get_all("x-rove-session-binding").iter().count() != 1 {
        return None;
    }
    let value = headers.get("x-rove-session-binding")?.to_str().ok()?;
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(Sha256::digest(value.as_bytes()).into())
}

fn cookie_name(headers: &HeaderMap) -> Option<String> {
    let binding = binding_key(headers)?;
    let suffix = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&binding[..16]);
    Some(format!("{COOKIE}_{suffix}"))
}

fn cookie_key(headers: &HeaderMap) -> Option<[u8; 32]> {
    let name = cookie_name(headers)?;
    let mut values = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|part| part.trim().split_once('='))
        .filter(|(candidate, _)| *candidate == name)
        .map(|(_, value)| value);
    let value = values.next()?;
    if values.next().is_some() || value.len() != 43 {
        return None;
    }
    Some(Sha256::digest(value.as_bytes()).into())
}

#[utoipa::path(post, path = "/auth/session", tag = "Authentication",
    security(("BearerAuth" = [])),
    params(("X-Rove-Session-Binding" = String, Header, description = "Client-generated 32-byte random binding, encoded as 64 hex characters; required with the session cookie on later requests")),
    responses((status = 204, description = "A 12-hour HttpOnly browser session was created"),
              (status = 401, description = "Invalid bearer token"),
              (status = 403, description = "Same-origin HTTPS or loopback required"),
              (status = 429, description = "Browser session limit reached")))]
pub(crate) async fn create_session(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !super::security::valid_bearer(&state, &headers) {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    }
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .filter(|origin| super::security::is_same_origin_request(&headers, origin))
        .ok_or_else(|| {
            ApiError::forbidden_with_code(
                "browser_origin_required",
                "same-origin browser login required",
            )
        })?;
    let binding = binding_key(&headers).ok_or_else(|| {
        ApiError::bad_request_with_code(
            "browser_binding_required",
            "a browser session binding is required",
        )
    })?;
    let secure = origin.starts_with("https://");
    let loopback = state
        .inner
        .config
        .api
        .bind_addr
        .parse::<std::net::SocketAddr>()
        .is_ok_and(|addr| addr.ip().is_loopback());
    if !secure && !loopback {
        return Err(ApiError::forbidden_with_code(
            "browser_https_required",
            "HTTPS is required for remote browser login",
        ));
    }
    let mut sessions = state.inner.browser_sessions.lock().await;
    sessions.prune();
    let previous = cookie_key(&headers).filter(|key| sessions.entries.contains_key(key));
    if previous.is_none() && sessions.entries.len() >= MAX_SESSIONS {
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            "browser session limit reached",
        )
            .into_response());
    }
    let mut random = [0u8; 32];
    rand::rngs::OsRng
        .try_fill_bytes(&mut random)
        .map_err(|_| ApiError::internal("browser session could not be created"))?;
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random);
    rove_foundation::secrets::registry().register_value(&token);
    if let Some(value) = headers
        .get("x-rove-session-binding")
        .and_then(|value| value.to_str().ok())
    {
        rove_foundation::secrets::registry().register_value(value);
    }
    if let Some(previous) = previous {
        sessions.entries.remove(&previous);
    }
    sessions.entries.insert(
        Sha256::digest(token.as_bytes()).into(),
        BrowserSession {
            origin: origin.to_owned(),
            binding,
            expires: Instant::now() + LIFETIME,
            cancellation: tokio_util::sync::CancellationToken::new(),
        },
    );
    let name = cookie_name(&headers)
        .ok_or_else(|| ApiError::internal("browser session could not be created"))?;
    let cookie = format!(
        "{name}={token}; Path=/api; HttpOnly; SameSite=Strict; Max-Age={}{}",
        LIFETIME.as_secs(),
        if secure { "; Secure" } else { "" }
    );
    Ok((
        StatusCode::NO_CONTENT,
        [
            (
                header::SET_COOKIE,
                HeaderValue::from_str(&cookie)
                    .map_err(|_| ApiError::internal("browser session could not be created"))?,
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
    )
        .into_response())
}

#[utoipa::path(delete, path = "/auth/session", tag = "Authentication",
    responses((status = 204, description = "The current browser session was revoked"),
              (status = 401, description = "Invalid authentication")))]
pub(crate) async fn delete_session(State(state): State<ApiState>, headers: HeaderMap) -> Response {
    if let Some(key) = cookie_key(&headers) {
        state
            .inner
            .browser_sessions
            .lock()
            .await
            .entries
            .remove(&key);
    }
    let Some(name) = cookie_name(&headers) else {
        return StatusCode::NO_CONTENT.into_response();
    };
    (
        StatusCode::NO_CONTENT,
        [
            (
                header::SET_COOKIE,
                format!("{name}=; Path=/api; HttpOnly; SameSite=Strict; Max-Age=0"),
            ),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn default_authentication_login_revocation_and_restart_are_enforced() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = rove_foundation::root::Workspace::detect(temp.path()).unwrap();
        let config = rove_app_bootstrap::AppConfig::default();
        let state = ApiState::new(workspace.clone(), config.clone()).unwrap();
        let token = state.inner.config.api.token_auth.clone().unwrap();
        let path = super::super::auth_token::token_path(&state.inner.product_store_path).unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), token);
        assert!(rove_foundation::secrets::registry().is_known_value(&token));
        let app = super::super::router(state.clone());
        let request = |method: &str, path: &str| {
            Request::builder()
                .method(method)
                .uri(path)
                // Login registers the binding for process-wide redaction. A
                // distinctive fixture must not match other tests' file data.
                .header("x-rove-session-binding", "0123456789abcdef".repeat(4))
                .header(header::HOST, "localhost:8787")
                .header(header::ORIGIN, "http://localhost:8787")
        };
        for auth in [None, Some("Bearer invalid".to_owned())] {
            let mut req = request("GET", "/product/preferences");
            if let Some(auth) = auth {
                req = req.header(header::AUTHORIZATION, auth);
            }
            let response = app
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let duplicate = request("GET", "/product/preferences")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::AUTHORIZATION, "Bearer invalid");
        assert_eq!(
            app.clone()
                .oneshot(duplicate.body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let cross = Request::builder()
            .method("POST")
            .uri("/auth/session")
            .header(header::HOST, "localhost:8787")
            .header(header::ORIGIN, "http://localhost:9999")
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        assert_eq!(
            app.clone()
                .oneshot(cross.body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let login = request("POST", "/auth/session")
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let response = app
            .clone()
            .oneshot(login.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let cookie_header = response.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie_header.contains("HttpOnly; SameSite=Strict; Max-Age=43200"));
        assert!(!cookie_header.contains(&token));
        let cookie = cookie_header.split(';').next().unwrap().to_owned();
        let session_token = cookie.split_once('=').unwrap().1;
        assert!(rove_foundation::secrets::registry().is_known_value(session_token));
        let response = app
            .clone()
            .oneshot(
                request("GET", "/product/preferences")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&body).contains(&token));
        let forged = Request::builder()
            .uri("/product/preferences")
            .header(header::HOST, "localhost:9999")
            .header("sec-fetch-site", "same-origin")
            .header(header::COOKIE, &cookie);
        assert_eq!(
            app.clone()
                .oneshot(forged.body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let mut stolen = request("GET", "/product/preferences")
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap();
        stolen.headers_mut().remove("x-rove-session-binding");
        assert_eq!(
            app.clone().oneshot(stolen).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let stream = app
            .clone()
            .oneshot(
                request("GET", "/product/events")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stream.status(), StatusCode::OK);
        let response = app
            .clone()
            .oneshot(
                request("DELETE", "/auth/session")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        tokio::time::timeout(
            Duration::from_secs(1),
            axum::body::to_bytes(stream.into_body(), 65536),
        )
        .await
        .expect("revocation must close an existing stream")
        .unwrap();

        assert_eq!(
            app.clone()
                .oneshot(
                    request("GET", "/product/preferences")
                        .header(header::COOKIE, &cookie)
                        .body(Body::empty())
                        .unwrap()
                )
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let response = app
            .clone()
            .oneshot(
                request("POST", "/auth/session")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let restart_cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        state.shutdown().await;
        drop(app);
        drop(state);
        let restarted = ApiState::new(workspace, config).unwrap();
        assert_eq!(
            restarted.inner.config.api.token_auth.as_deref(),
            Some(token.as_str())
        );
        let response = super::super::router(restarted.clone())
            .oneshot(
                request("GET", "/product/preferences")
                    .header(header::COOKIE, restart_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        restarted.shutdown().await;
    }

    #[test]
    fn expired_duplicate_and_cross_port_cookies_are_denied() {
        let token = "a".repeat(43);
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-rove-session-binding",
            "0123456789abcdef".repeat(4).parse().unwrap(),
        );
        headers.insert(header::HOST, "localhost:8787".parse().unwrap());
        headers.insert("sec-fetch-site", "same-origin".parse().unwrap());
        headers.insert(
            header::COOKIE,
            format!("{}={token}", cookie_name(&headers).unwrap())
                .parse()
                .unwrap(),
        );
        let key = cookie_key(&headers).unwrap();
        let mut sessions = BrowserSessions::default();
        sessions.entries.insert(
            key,
            BrowserSession {
                origin: "http://localhost:8787".into(),
                binding: binding_key(&headers).unwrap(),
                expires: Instant::now() + LIFETIME,
                cancellation: tokio_util::sync::CancellationToken::new(),
            },
        );
        assert!(sessions.authorize(&headers).is_some());
        headers.insert(header::ORIGIN, "http://localhost:9999".parse().unwrap());
        assert!(!sessions.authorize(&headers).is_some());
        headers.remove(header::ORIGIN);
        headers.insert("sec-fetch-site", "same-site".parse().unwrap());
        assert!(!sessions.authorize(&headers).is_some());
        headers.insert("sec-fetch-site", "same-origin".parse().unwrap());
        headers.append(
            header::COOKIE,
            format!("{}={token}", cookie_name(&headers).unwrap())
                .parse()
                .unwrap(),
        );
        assert!(!sessions.authorize(&headers).is_some());
        headers.insert(
            header::COOKIE,
            format!("{}={token}", cookie_name(&headers).unwrap())
                .parse()
                .unwrap(),
        );
        sessions.entries.get_mut(&key).unwrap().expires = Instant::now();
        assert!(!sessions.authorize(&headers).is_some());
        assert!(sessions.entries.is_empty());
    }
}
