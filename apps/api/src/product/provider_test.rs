//! Real, bounded completion probes for saved product provider profiles.
//!
//! Inventory success and configuration save success are deliberately separate
//! from this check. A successful probe proves only that one minimal chat
//! completion reached a terminal stream event; it does not prove tool calls,
//! vision, or reasoning support.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use futures::StreamExt;
use rove_app_bootstrap::{ProviderProfileConfig, default_wire_protocol_registry};
use rove_models::provider::{ProviderClient, Transport, TransportConfig};
use rove_models::{Message, ModelClient, ModelError, ModelEvent, ProviderOptions};

use super::provider_catalog::catalog_id;
use super::routes::product_json;
use super::{
    ProductProviderProfileId, ProductProviderProfileTestResponse, TestProductProviderProfileRequest,
};
use crate::{ApiError, ApiErrorResponse, ApiState, docs};

const TEST_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const TEST_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const TEST_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const TEST_OVERALL_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_TEST_MODEL_BYTES: usize = 1_024;
const MAX_IDEMPOTENCY_KEY_BYTES: usize = 128;

#[utoipa::path(
    post,
    path = "/product/provider-profiles/{profile_id}/test",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("profile_id" = ProductProviderProfileId, Path, description = "Provider profile id")),
    request_body = TestProductProviderProfileRequest,
    responses(
        (status = 200, description = "Minimal completion reached a terminal event; capabilities were not otherwise tested", body = ProductProviderProfileTestResponse),
        (status = 400, description = "Invalid model, idempotency key, or provider request configuration", body = ApiErrorResponse),
        (status = 404, description = "Provider profile not found", body = ApiErrorResponse),
        (status = 429, description = "Provider rate limited the completion", body = ApiErrorResponse),
        (status = 502, description = "Authentication, model availability, upstream, transport, or protocol failure", body = ApiErrorResponse),
        (status = 504, description = "Completion test timed out", body = ApiErrorResponse)
    )
)]
pub(crate) async fn test_saved_provider_profile(
    State(state): State<ApiState>,
    axum::extract::Path(profile_id): axum::extract::Path<ProductProviderProfileId>,
    body: Result<Json<TestProductProviderProfileRequest>, JsonRejection>,
) -> Result<Json<ProductProviderProfileTestResponse>, ApiError> {
    let request = product_json(body)?;
    if request.idempotency_key.as_deref().is_some_and(|key| {
        let key = key.trim();
        key.is_empty() || key.len() > MAX_IDEMPOTENCY_KEY_BYTES || key.chars().any(char::is_control)
    }) {
        return Err(ApiError::bad_request_with_code(
            "provider_invalid_request",
            "idempotency key is invalid",
        ));
    }
    let model_override = request
        .model
        .map(|model| validate_test_model(Some(model)))
        .transpose()?;

    let catalog_profile_id = catalog_id(&profile_id)?;
    let service = state.provider_catalog_service();
    let (profile, credential_root, default_model) = tokio::task::spawn_blocking(move || {
        let catalog = service
            .load()
            .map_err(super::provider_catalog::catalog_error)?;
        let profile = catalog
            .profile_config(&catalog_profile_id)
            .map_err(super::provider_catalog::catalog_error)?
            .clone();
        let default_model = profile.model.clone();
        Ok::<_, ApiError>((profile, service.paths().root.clone(), default_model))
    })
    .await
    .map_err(|_| ApiError::internal("provider catalog operation did not complete"))??;
    let model = model_override.unwrap_or(default_model);
    let mut response = tokio::time::timeout(
        TEST_OVERALL_TIMEOUT,
        execute_completion_test(profile, &credential_root, model),
    )
    .await
    .map_err(|_| {
        ApiError::gateway_timeout_with_code(
            "provider_timeout",
            "provider completion test timed out",
        )
    })??;
    response.profile_id = profile_id;
    Ok(Json(response))
}

fn validate_test_model(model: Option<String>) -> Result<String, ApiError> {
    let model = model.unwrap_or_default().trim().to_string();
    if model.is_empty() || model.len() > MAX_TEST_MODEL_BYTES || model.chars().any(char::is_control)
    {
        return Err(ApiError::bad_request_with_code(
            "provider_invalid_request",
            "test model is empty, too long, or invalid",
        ));
    }
    Ok(model)
}

async fn execute_completion_test(
    profile: ProviderProfileConfig,
    credential_root: &Path,
    model: String,
) -> Result<ProductProviderProfileTestResponse, ApiError> {
    if profile.provider_type == "fake" {
        return Err(ApiError::bad_request_with_code(
            "provider_invalid_request",
            "the local demo provider cannot be tested as a remote model",
        ));
    }
    if profile.provider_type != "ollama" {
        Transport::validate_base_url(profile.base_url.trim()).map_err(|_| {
            ApiError::bad_request_with_code("provider_transport", "provider API address is invalid")
        })?;
    }

    let mut resolved = profile
        .resolve(credential_root, true, Some(&model))
        .map_err(|_| {
            ApiError::bad_gateway_with_code(
                "provider_authentication",
                "saved provider credential or custom header could not be resolved",
            )
        })?;
    // Keep the wire protocol and endpoint configuration, but make the probe as
    // small and deterministic as possible. No tools or conversation history.
    resolved.options = ProviderOptions {
        max_tokens: Some(16),
        temperature: None,
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
    };
    let protocol = default_wire_protocol_registry()
        .get(&resolved.protocol_id)
        .map_err(|_| {
            ApiError::bad_request_with_code(
                "provider_invalid_request",
                "provider wire protocol is unavailable",
            )
        })?;
    let transport = Transport::new(TransportConfig {
        connect_timeout: TEST_CONNECT_TIMEOUT,
        request_timeout: TEST_REQUEST_TIMEOUT,
        stream_idle_timeout: TEST_STREAM_IDLE_TIMEOUT,
        ..TransportConfig::default()
    })
    .map_err(|_| {
        ApiError::bad_gateway_with_code(
            "provider_transport",
            "provider test transport could not be initialized",
        )
    })?;
    let client = ProviderClient::new(
        resolved.into_client_config("rove-provider-test"),
        protocol,
        Arc::new(transport),
    )
    .map_err(|_| {
        ApiError::bad_request_with_code(
            "provider_invalid_request",
            "provider test configuration is invalid",
        )
    })?;

    let started = Instant::now();
    let messages = [Message::user("Reply with the single word OK.")];
    let mut stream = Box::pin(client.stream(&messages, &[]));
    let mut terminal_event = false;
    let consume = async {
        while let Some(event) = stream.next().await {
            match event {
                Ok(ModelEvent::Done) => {
                    terminal_event = true;
                    return Ok(());
                }
                Ok(_) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ModelError::StreamInterrupted(
            "provider stream ended without a terminal event".to_string(),
        ))
    };
    tokio::time::timeout(TEST_REQUEST_TIMEOUT, consume)
        .await
        .map_err(|_| {
            ApiError::gateway_timeout_with_code(
                "provider_timeout",
                "provider completion test timed out",
            )
        })?
        .map_err(classify_completion_error)?;

    if !terminal_event {
        return Err(ApiError::bad_gateway_with_code(
            "provider_upstream",
            "provider completion ended without a terminal event",
        ));
    }
    Ok(ProductProviderProfileTestResponse {
        profile_id: ProductProviderProfileId::new(),
        model,
        basic_completion: true,
        terminal_event,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        not_tested: vec![
            "tool_calls".to_string(),
            "vision".to_string(),
            "reasoning".to_string(),
        ],
    })
}

fn classify_completion_error(error: ModelError) -> ApiError {
    match error {
        ModelError::AuthFailed => provider_failure(
            StatusCode::BAD_GATEWAY,
            "provider_authentication",
            "provider rejected the configured credentials",
        ),
        ModelError::RateLimited { .. } => provider_failure(
            StatusCode::TOO_MANY_REQUESTS,
            "provider_rate_limited",
            "provider rate limited the completion test",
        ),
        ModelError::ContextLengthExceeded { .. } => provider_failure(
            StatusCode::BAD_GATEWAY,
            "provider_invalid_request",
            "provider rejected even the minimal test prompt for its context configuration",
        ),
        ModelError::InvalidConfiguration(message) => {
            let lower = message.to_ascii_lowercase();
            if lower.contains("endpoint")
                || lower.contains("base_url")
                || lower.contains("base url")
                || lower.contains("url")
            {
                provider_failure(
                    StatusCode::BAD_REQUEST,
                    "provider_transport",
                    "provider API address is invalid",
                )
            } else {
                provider_failure(
                    StatusCode::BAD_REQUEST,
                    "provider_invalid_request",
                    "provider test request configuration is invalid",
                )
            }
        }
        ModelError::RequestRejected(message) => classify_rejection(&message),
        ModelError::RequestFailed(message) => classify_request_failure(&message),
        ModelError::StreamInterrupted(message) => {
            let lower = message.to_ascii_lowercase();
            if lower.contains("timeout") || lower.contains("timed out") {
                provider_failure(
                    StatusCode::GATEWAY_TIMEOUT,
                    "provider_timeout",
                    "provider completion test timed out",
                )
            } else if lower.contains("framing") || lower.contains("decoder") {
                provider_failure(
                    StatusCode::BAD_GATEWAY,
                    "provider_protocol_mismatch",
                    "provider returned an incompatible completion stream",
                )
            } else {
                provider_failure(
                    StatusCode::BAD_GATEWAY,
                    "provider_upstream",
                    "provider completion stream ended before it completed",
                )
            }
        }
    }
}

fn classify_rejection(message: &str) -> ApiError {
    let lower = message.to_ascii_lowercase();
    let model_related = lower.contains("model")
        || lower.contains("deployment")
        || lower.contains("not_found")
        || lower.contains("not found")
        || lower.contains("does not exist")
        || lower.contains("unknown");
    if model_related
        && (lower.contains("404")
            || lower.contains("not found")
            || lower.contains("does not exist")
            || lower.contains("unknown")
            || lower.contains("no such"))
    {
        return provider_failure(
            StatusCode::BAD_GATEWAY,
            "provider_model_not_found",
            "provider could not find the selected model; correct the model id",
        );
    }
    if lower.contains("408") || lower.contains("timeout") {
        return provider_failure(
            StatusCode::GATEWAY_TIMEOUT,
            "provider_timeout",
            "provider timed out while processing the completion test",
        );
    }
    provider_failure(
        StatusCode::BAD_GATEWAY,
        "provider_invalid_request",
        "provider rejected the minimal completion request; check the model, type, and API address",
    )
}

fn classify_request_failure(message: &str) -> ApiError {
    let lower = message.to_ascii_lowercase();
    if lower.contains("timeout") || lower.contains("timed out") {
        return provider_failure(
            StatusCode::GATEWAY_TIMEOUT,
            "provider_timeout",
            "provider completion test timed out",
        );
    }
    if lower.contains("http 401") || lower.contains("http 403") {
        return provider_failure(
            StatusCode::BAD_GATEWAY,
            "provider_authentication",
            "provider rejected the configured credentials",
        );
    }
    if lower.contains("http 404") {
        return classify_rejection(message);
    }
    if lower.contains("http 429") {
        return provider_failure(
            StatusCode::TOO_MANY_REQUESTS,
            "provider_rate_limited",
            "provider rate limited the completion test",
        );
    }
    if lower.contains("http 4") {
        return provider_failure(
            StatusCode::BAD_GATEWAY,
            "provider_invalid_request",
            "provider rejected the completion request; check the model, type, and API address",
        );
    }
    if lower.contains("http 5") || lower.contains("upstream") {
        return provider_failure(
            StatusCode::BAD_GATEWAY,
            "provider_upstream",
            "provider service failed during the completion test",
        );
    }
    provider_failure(
        StatusCode::BAD_GATEWAY,
        "provider_transport",
        "could not connect to the provider address; check the URL, DNS, proxy, and network",
    )
}

fn provider_failure(status: StatusCode, code: &'static str, message: &str) -> ApiError {
    ApiError {
        status,
        code,
        message: message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_errors_have_stable_codes_and_never_echo_upstream_body() {
        let secret_body = "upstream-canary-secret-body";
        let cases = [
            (ModelError::AuthFailed, "provider_authentication"),
            (
                ModelError::RateLimited {
                    retry_after_ms: None,
                },
                "provider_rate_limited",
            ),
            (
                ModelError::RequestFailed("provider request timed out".to_string()),
                "provider_timeout",
            ),
            (
                ModelError::RequestFailed("HTTP 503: sensitive upstream body".to_string()),
                "provider_upstream",
            ),
            (
                ModelError::RequestFailed("provider connection failed".to_string()),
                "provider_transport",
            ),
            (
                ModelError::RequestRejected(format!(
                    "HTTP 404: model does not exist: {secret_body}"
                )),
                "provider_model_not_found",
            ),
            (
                ModelError::RequestRejected(format!("HTTP 400: {secret_body}")),
                "provider_invalid_request",
            ),
        ];
        for (error, code) in cases {
            let api_error = classify_completion_error(error);
            assert_eq!(api_error.code, code);
            assert!(!api_error.message.contains(secret_body));
        }
    }

    #[tokio::test]
    async fn completion_probe_consumes_terminal_event_without_tools() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                let header_end = request
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                    .map(|position| position + 4);
                if let Some(header_end) = header_end {
                    let content_length = String::from_utf8_lossy(&request[..header_end])
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if request.len() >= header_end + content_length {
                        break;
                    }
                }
            }
            let frames = format!(
                "data: {}\n\ndata: [DONE]\n\n",
                serde_json::json!({"choices":[{"delta":{"content":"OK"}}]})
            );
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                frames.len(),
                frames
            )
            .unwrap();
            stream.flush().unwrap();
            String::from_utf8(request).unwrap()
        });

        let profile = ProviderProfileConfig {
            label: Some("local test".to_string()),
            provider_type: "openai".to_string(),
            base_url: format!("http://{address}/v1"),
            model: "model-a".to_string(),
            auth: rove_app_bootstrap::ProviderAuthConfig::None,
            headers: Default::default(),
            options: ProviderOptions::default(),
            protocol_options: serde_json::json!({}),
        };
        let response = execute_completion_test(profile, Path::new("."), "model-a".to_string())
            .await
            .unwrap();
        let request = server.join().unwrap();
        assert!(response.basic_completion);
        assert!(response.terminal_event);
        assert!(response.not_tested.contains(&"tool_calls".to_string()));
        assert!(!request.contains("\"tools\""));
        assert!(request.contains("\"model\":\"model-a\""));
    }

    #[test]
    fn test_model_and_idempotency_inputs_are_bounded() {
        assert_eq!(
            validate_test_model(Some("  model-a  ".to_string())).unwrap(),
            "model-a"
        );
        assert!(validate_test_model(Some(String::new())).is_err());
        assert!(validate_test_model(Some("bad\nmodel".to_string())).is_err());
        assert!(validate_test_model(Some("x".repeat(1_025))).is_err());
    }
}
