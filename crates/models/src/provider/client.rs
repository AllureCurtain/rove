use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use thiserror::Error;

use crate::{
    Message, ModelClient, ModelClientId, ModelError, ModelEvent, ModelToolSchema,
    ProviderCapabilities, ProviderOptions,
};

use super::{
    ResolvedAuth, ResolvedHeader, Transport, TransportError, WireProtocol, WireRequestInput,
};

const MAX_CLIENT_NAMESPACE_BYTES: usize = 128;
const MAX_MODEL_ID_BYTES: usize = 1024;

/// Resolved data needed to assemble one provider target.
#[derive(Clone)]
pub struct ProviderClientConfig {
    pub client_namespace: String,
    pub base_url: String,
    pub model: String,
    pub auth: ResolvedAuth,
    pub headers: Vec<ResolvedHeader>,
    pub options: ProviderOptions,
    pub protocol_options: serde_json::Value,
}

pub struct ProviderClient {
    config: ProviderClientConfig,
    protocol: Arc<dyn WireProtocol>,
    transport: Arc<Transport>,
}

impl ProviderClient {
    pub fn new(
        mut config: ProviderClientConfig,
        protocol: Arc<dyn WireProtocol>,
        transport: Arc<Transport>,
    ) -> Result<Self, ProviderClientError> {
        config.client_namespace = config.client_namespace.trim().to_string();
        config.base_url = config.base_url.trim().trim_end_matches('/').to_string();
        config.model = config.model.trim().to_string();
        validate_config(&config)?;
        Transport::validate_base_url(&config.base_url)?;
        Ok(Self {
            config,
            protocol,
            transport,
        })
    }

    fn send(
        &self,
        messages: &[Message],
        tools: &[ModelToolSchema],
        turn: Option<&crate::ModelTurnRequest>,
    ) -> BoxStream<'_, Result<ModelEvent, ModelError>> {
        if let Err(error) = self.protocol.capabilities().validate_tools(tools) {
            return Box::pin(futures::stream::once(async move { Err(error) }));
        }
        if let Err(error) = self.protocol.capabilities().validate_messages(messages) {
            return Box::pin(futures::stream::once(async move { Err(error) }));
        }
        let mut options = self.config.options;
        if let Some(limit) = turn.and_then(|turn| turn.max_output_tokens) {
            options.max_tokens = Some(options.max_tokens.unwrap_or(limit).min(limit));
        }
        let mut headers = self.config.headers.clone();
        if let Some(affinity) = turn.and_then(|request| request.session_affinity.as_deref())
            && self.config.protocol_options["session_affinity"].as_bool() == Some(true)
            && allows_gateway_affinity(&self.config.base_url)
            && !headers
                .iter()
                .any(|header| header.name() == "x-session-affinity")
        {
            match ResolvedHeader::try_new("x-session-affinity", affinity) {
                Ok(header) => headers.push(header),
                Err(_) => {
                    return Box::pin(futures::stream::once(async {
                        Err(ModelError::InvalidConfiguration(
                            "invalid session affinity".into(),
                        ))
                    }));
                }
            }
        }
        self.transport.stream(
            &self.config.base_url,
            &self.config.auth,
            &headers,
            self.protocol.as_ref(),
            WireRequestInput {
                turn,
                model: &self.config.model,
                messages,
                tools,
                options: &options,
                protocol_options: &self.config.protocol_options,
            },
        )
    }

    pub fn protocol(&self) -> &dyn WireProtocol {
        self.protocol.as_ref()
    }

    pub fn config(&self) -> &ProviderClientConfig {
        &self.config
    }
}

#[async_trait]
impl ModelClient for ProviderClient {
    fn stream(
        &self,
        messages: &[Message],
        tools: &[ModelToolSchema],
    ) -> BoxStream<'_, Result<ModelEvent, ModelError>> {
        self.send(messages, tools, None)
    }

    fn stream_request(
        &self,
        request: &crate::ModelTurnRequest,
    ) -> BoxStream<'_, Result<ModelEvent, ModelError>> {
        self.send(&request.messages, &request.tools, Some(request))
    }

    fn model_id(&self) -> &str {
        &self.config.model
    }

    fn client_id(&self) -> ModelClientId {
        ModelClientId::new(
            &self.config.client_namespace,
            &self.config.base_url,
            &self.config.model,
        )
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.protocol.capabilities()
    }

    fn history_protocol(&self) -> String {
        self.protocol.id().as_str().to_string()
    }

    fn requires_terminal_event(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum ProviderClientError {
    #[error("provider client namespace must not be empty")]
    EmptyClientNamespace,
    #[error("provider client namespace exceeds {max} bytes")]
    ClientNamespaceTooLong { max: usize },
    #[error("provider model id must not be empty")]
    EmptyModel,
    #[error("provider model id exceeds {max} bytes")]
    ModelIdTooLong { max: usize },
    #[error(transparent)]
    Transport(#[from] TransportError),
}

fn allows_gateway_affinity(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    ![
        "openai.com",
        "anthropic.com",
        "openai.azure.com",
        "ollama.com",
        "googleapis.com",
    ]
    .iter()
    .any(|domain| {
        host == *domain
            || host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

fn validate_config(config: &ProviderClientConfig) -> Result<(), ProviderClientError> {
    if config.client_namespace.is_empty() {
        return Err(ProviderClientError::EmptyClientNamespace);
    }
    if config.client_namespace.len() > MAX_CLIENT_NAMESPACE_BYTES {
        return Err(ProviderClientError::ClientNamespaceTooLong {
            max: MAX_CLIENT_NAMESPACE_BYTES,
        });
    }
    if config.model.is_empty() {
        return Err(ProviderClientError::EmptyModel);
    }
    if config.model.len() > MAX_MODEL_ID_BYTES {
        return Err(ProviderClientError::ModelIdTooLong {
            max: MAX_MODEL_ID_BYTES,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;
    use reqwest::{Method, StatusCode, header::HeaderMap};

    use super::*;
    use crate::provider::{AuthStyle, Framing, StreamDecoder, WireProtocolId, WireRequest};

    struct NoopDecoder;

    impl StreamDecoder for NoopDecoder {
        fn push(&mut self, _frame: &str) -> Result<Vec<ModelEvent>, ModelError> {
            Ok(Vec::new())
        }
    }

    struct NoopProtocol {
        id: WireProtocolId,
    }

    impl NoopProtocol {
        fn new() -> Self {
            Self {
                id: WireProtocolId::new("test/noop").unwrap(),
            }
        }
    }

    impl WireProtocol for NoopProtocol {
        fn id(&self) -> &WireProtocolId {
            &self.id
        }

        fn build_request(&self, _input: &WireRequestInput<'_>) -> Result<WireRequest, ModelError> {
            Ok(WireRequest {
                method: Method::POST,
                path: "stream".to_string(),
                headers: HeaderMap::new(),
                body: serde_json::json!({}),
            })
        }

        fn framing(&self) -> Framing {
            Framing::JsonLines
        }

        fn decoder(&self) -> Box<dyn StreamDecoder> {
            Box::new(NoopDecoder)
        }

        fn classify_error(
            &self,
            status: StatusCode,
            _headers: &HeaderMap,
            _body: &str,
        ) -> ModelError {
            ModelError::RequestFailed(format!("HTTP {status}"))
        }

        fn default_auth_style(&self) -> AuthStyle {
            AuthStyle::None
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                streaming: true,
                tool_calls: false,
                parallel_tool_calls: false,
                images: false,
            }
        }
    }

    fn config() -> ProviderClientConfig {
        ProviderClientConfig {
            client_namespace: "openai".to_string(),
            base_url: "https://example.test/v1/".to_string(),
            model: "model-a".to_string(),
            auth: ResolvedAuth::none(),
            headers: Vec::new(),
            options: ProviderOptions::default(),
            protocol_options: serde_json::json!({}),
        }
    }

    #[test]
    fn gateway_affinity_excludes_direct_providers() {
        for host in [
            "api.openai.com",
            "api.anthropic.com.",
            "team.openai.azure.com",
            "ollama.com",
        ] {
            assert!(!allows_gateway_affinity(&format!("https://{host}/v1")));
        }
        assert!(allows_gateway_affinity("http://127.0.0.1:8080/v1"));
    }

    #[test]
    fn client_preserves_legacy_target_identity_while_protocol_id_is_independent() {
        let client = ProviderClient::new(
            config(),
            Arc::new(NoopProtocol::new()),
            Arc::new(Transport::new(Default::default()).unwrap()),
        )
        .unwrap();

        assert_eq!(client.model_id(), "model-a");
        assert_eq!(
            client.client_id().as_str(),
            "openai:https://example.test/v1:model-a"
        );
        assert_eq!(client.protocol().id().as_str(), "test/noop");
        assert_eq!(client.config().base_url, "https://example.test/v1");
    }

    #[tokio::test]
    async fn capability_failure_precedes_transport_dispatch() {
        let client = ProviderClient::new(
            config(),
            Arc::new(NoopProtocol::new()),
            Arc::new(Transport::new(Default::default()).unwrap()),
        )
        .unwrap();
        let mut stream = client.stream(
            &[Message::user("hello")],
            &[ModelToolSchema {
                name: "echo".to_string(),
                description: String::new(),
                parameters: serde_json::json!({"type":"object"}),
            }],
        );

        assert!(matches!(
            stream.next().await,
            Some(Err(ModelError::InvalidConfiguration(message)))
                if message.contains("does not support tool calls")
        ));
    }

    #[test]
    fn client_rejects_invalid_identity_model_and_endpoint() {
        let protocol = || Arc::new(NoopProtocol::new()) as Arc<dyn WireProtocol>;
        let transport = || Arc::new(Transport::new(Default::default()).unwrap());

        let mut invalid = config();
        invalid.client_namespace = " ".to_string();
        assert!(matches!(
            ProviderClient::new(invalid, protocol(), transport()),
            Err(ProviderClientError::EmptyClientNamespace)
        ));

        let mut invalid = config();
        invalid.model = String::new();
        assert!(matches!(
            ProviderClient::new(invalid, protocol(), transport()),
            Err(ProviderClientError::EmptyModel)
        ));

        let mut invalid = config();
        invalid.base_url = "file:///tmp/provider".to_string();
        assert!(matches!(
            ProviderClient::new(invalid, protocol(), transport()),
            Err(ProviderClientError::Transport(
                TransportError::UnsupportedEndpointScheme
            ))
        ));
    }

    #[tokio::test]
    async fn session_affinity_header_is_preserved_when_continuation_is_disabled() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 4096];
            let header_end = loop {
                let read = socket.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break request.len();
                }
                request.extend_from_slice(&buffer[..read]);
                if let Some(pos) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let content_length = String::from_utf8_lossy(&request[..header_end])
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(str::to_string)
                })
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while request.len() < header_end + content_length {
                let read = socket.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            let _ = sender.send(request);
            let body = "data: [DONE]\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let client = ProviderClient::new(
            ProviderClientConfig {
                client_namespace: "openai-responses".to_string(),
                base_url: format!("http://{address}/v1"),
                model: "gpt-test".to_string(),
                auth: ResolvedAuth::bearer("test-secret").unwrap(),
                headers: Vec::new(),
                options: ProviderOptions::default(),
                protocol_options: serde_json::json!({ "session_affinity": true }),
            },
            Arc::new(crate::provider::protocols::OpenAiResponsesProtocol::new()),
            Arc::new(Transport::new(Default::default()).unwrap()),
        )
        .unwrap();

        let mut turn = crate::ModelTurnRequest::new(vec![Message::user("hello")], Vec::new());
        turn.disable_continuation = true;
        turn.session_affinity = Some("affinity-key".to_string());
        turn.cache_key_anchor = Some("cache-anchor".to_string());

        let events = client.stream_request(&turn).collect::<Vec<_>>().await;
        server.await.unwrap();

        assert!(events.iter().all(Result::is_ok), "{events:?}");
        let raw_request = receiver.await.unwrap();
        let header_end = raw_request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap();
        let headers_lower =
            String::from_utf8_lossy(&raw_request[..header_end]).to_ascii_lowercase();
        assert!(headers_lower.contains("x-session-affinity: affinity-key"));

        let body: serde_json::Value =
            serde_json::from_slice(&raw_request[header_end + 4..]).unwrap();
        assert_eq!(body["store"], serde_json::Value::Bool(false));
        assert!(body.get("previous_response_id").is_none());
        assert_eq!(body["prompt_cache_key"], "cache-anchor");
    }
}
