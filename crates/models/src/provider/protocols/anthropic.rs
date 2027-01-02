use std::collections::BTreeMap;

use reqwest::{
    Method, StatusCode,
    header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER},
};

use crate::provider::{
    ANTHROPIC_MESSAGES_PROTOCOL, AuthStyle, Framing, StreamDecoder, WireProtocol, WireProtocolId,
    WireRequest, WireRequestInput,
};
use crate::{
    Message, ModelError, ModelEvent, ModelToolSchema, Role, StopReason, Usage,
    project_provider_messages,
};

use super::classify_http_failure;

const DEFAULT_MAX_TOKENS: u32 = 16_384;
const ANTHROPIC_VERSION: &str = "2023-06-01";

pub struct AnthropicMessagesProtocol {
    id: WireProtocolId,
}

impl AnthropicMessagesProtocol {
    pub fn new() -> Self {
        Self {
            id: WireProtocolId::new(ANTHROPIC_MESSAGES_PROTOCOL)
                .expect("the built-in Anthropic Messages protocol id is valid"),
        }
    }
}

impl Default for AnthropicMessagesProtocol {
    fn default() -> Self {
        Self::new()
    }
}

impl WireProtocol for AnthropicMessagesProtocol {
    fn id(&self) -> &WireProtocolId {
        &self.id
    }

    fn build_request(&self, input: &WireRequestInput<'_>) -> Result<WireRequest, ModelError> {
        let messages = project_provider_messages(input.messages);
        let cache = input
            .protocol_options
            .get("prompt_cache_enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(
                input
                    .turn
                    .is_some_and(|request| request.cache_key_anchor.is_some()),
            );
        let system_count = messages
            .iter()
            .take_while(|message| message.role == Role::System)
            .count();
        let (system_prompt, conversation) = extract_system(&messages);
        let conversation = if cache {
            &messages[system_count..]
        } else {
            conversation
        };
        let system = &messages[..system_count];
        let messages = format_conversation(conversation);
        let mut body = serde_json::json!({
            "model": input.model,
            "max_tokens": input.options.max_tokens_or(DEFAULT_MAX_TOKENS),
            "messages": messages,
            "stream": true,
        });

        insert_float_option(&mut body, "temperature", input.options.temperature);
        insert_float_option(&mut body, "top_p", input.options.top_p);
        if let Some(system) = system_prompt {
            body["system"] = serde_json::Value::String(system);
        }
        if !input.tools.is_empty() {
            body["tools"] =
                serde_json::Value::Array(input.tools.iter().map(format_anthropic_tool).collect());
        }

        if cache {
            let marker = match input.protocol_options.get("prompt_cache_ttl") {
                None => serde_json::json!({"type": "ephemeral"}),
                Some(value) => {
                    let ttl = value
                        .as_str()
                        .filter(|ttl| matches!(*ttl, "5m" | "1h"))
                        .ok_or_else(|| {
                            ModelError::InvalidConfiguration(
                                "prompt_cache_ttl must be 5m or 1h".into(),
                            )
                        })?;
                    serde_json::json!({"type": "ephemeral", "ttl": ttl})
                }
            };
            let texts: Vec<_> = match input.turn {
                Some(turn) if !turn.system_blocks.is_empty() => turn
                    .system_blocks
                    .iter()
                    .filter_map(crate::ContentBlock::text_value)
                    .collect(),
                _ => system
                    .iter()
                    .map(|message| message.content.as_str())
                    .collect(),
            };
            let mut blocks: Vec<_> = texts
                .into_iter()
                .filter(|text| !text.trim().is_empty())
                .map(|text| serde_json::json!({"type": "text", "text": text}))
                .collect();
            if let Some(last) = blocks.last_mut() {
                last["cache_control"] = marker.clone();
                body["system"] = blocks.into();
            } else {
                body.as_object_mut()
                    .expect("request object")
                    .remove("system");
            }
            if let Some(last) = body
                .get_mut("tools")
                .and_then(|tools| tools.as_array_mut()?.last_mut())
            {
                last["cache_control"] = marker.clone();
            }
            if let Some(previous) = body["messages"]
                .as_array_mut()
                .and_then(|items| items.iter_mut().rev().nth(1))
            {
                let content = &mut previous["content"];
                if let Some(text) = content.as_str().filter(|text| !text.is_empty()) {
                    *content = serde_json::json!([{"type":"text", "text":text}]);
                }
                if let Some(last) = content.as_array_mut().and_then(|blocks| blocks.last_mut()) {
                    last["cache_control"] = marker;
                }
            }
        }
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static(ANTHROPIC_VERSION),
        );
        Ok(WireRequest {
            method: Method::POST,
            path: "v1/messages".to_string(),
            headers,
            body,
        })
    }

    fn framing(&self) -> Framing {
        Framing::ServerSentEvents
    }

    fn decoder(&self) -> Box<dyn StreamDecoder> {
        Box::new(AnthropicMessagesDecoder::default())
    }

    fn classify_error(&self, status: StatusCode, headers: &HeaderMap, body: &str) -> ModelError {
        classify_anthropic_error(status, headers, body)
    }

    fn default_auth_style(&self) -> AuthStyle {
        AuthStyle::Header(HeaderName::from_static("x-api-key"))
    }

    fn capabilities(&self) -> crate::ProviderCapabilities {
        crate::ProviderCapabilities {
            streaming: true,
            tool_calls: true,
            parallel_tool_calls: true,
            images: true,
        }
    }
}

fn insert_float_option(body: &mut serde_json::Value, key: &str, value: Option<f64>) {
    if let Some(value) = value
        && let Some(number) = serde_json::Number::from_f64(value)
    {
        body[key] = serde_json::Value::Number(number);
    }
}

fn format_anthropic_tool(tool: &ModelToolSchema) -> serde_json::Value {
    serde_json::json!({
        "name": tool.name,
        "description": tool.description,
        "input_schema": tool.parameters,
    })
}

fn format_conversation(conversation: &[Message]) -> Vec<serde_json::Value> {
    let mut formatted = Vec::new();
    let mut messages = conversation.iter().peekable();
    while let Some(message) = messages.next() {
        if message.role != Role::Tool {
            formatted.push(format_anthropic_message(message));
            continue;
        }
        let mut blocks = Vec::new();
        let mut text = Vec::new();
        for result in std::iter::once(message).chain(std::iter::from_fn(|| {
            messages.next_if(|message| message.role == Role::Tool)
        })) {
            let mut wire = format_anthropic_message(result);
            let result = wire["content"]
                .as_array_mut()
                .expect("tool content is an array")
                .remove(0);
            if result["type"] == "tool_result" {
                blocks.push(result);
            } else {
                text.push(result);
            }
        }
        blocks.append(&mut text);
        while let Some(user) =
            messages.next_if(|message| matches!(message.role, Role::User | Role::System))
        {
            let mut wire = format_anthropic_message(user);
            if let Some(content) = wire["content"].as_array_mut() {
                blocks.append(content);
            } else if !user.content.is_empty() {
                blocks.push(serde_json::json!({ "type": "text", "text": user.content }));
            }
        }
        formatted.push(serde_json::json!({ "role": "user", "content": blocks }));
    }
    formatted
}

fn format_anthropic_message(message: &Message) -> serde_json::Value {
    match message.role {
        Role::Assistant if !message.tool_calls.is_empty() => {
            let mut content = Vec::new();
            if !message.content.is_empty() {
                content.push(serde_json::json!({
                    "type": "text",
                    "text": message.content,
                }));
            }
            for tool_call in &message.tool_calls {
                content.push(serde_json::json!({
                    "type": "tool_use",
                    "id": tool_call.id,
                    "name": tool_call.name,
                    "input": tool_call.args,
                }));
            }
            serde_json::json!({
                "role": "assistant",
                "content": content,
            })
        }
        Role::Tool => {
            let block = if let Some(id) = &message.tool_call_id {
                let images = image_blocks(message);
                let content = if images.is_empty() {
                    serde_json::Value::String(message.content.clone())
                } else {
                    let mut parts = Vec::new();
                    if !message.content.is_empty() {
                        parts.push(serde_json::json!({
                            "type": "text",
                            "text": message.content,
                        }));
                    }
                    for (mime_type, data) in images {
                        parts.push(serde_json::json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": mime_type,
                                "data": data,
                            },
                        }));
                    }
                    serde_json::Value::Array(parts)
                };
                let mut block = serde_json::json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    "content": content,
                });
                if matches!(
                    message.tool_result_status,
                    Some(crate::ToolResultStatus::Error | crate::ToolResultStatus::Rejected)
                ) {
                    block["is_error"] = serde_json::Value::Bool(true);
                }
                block
            } else {
                serde_json::json!({
                    "type": "text",
                    "text": message.content,
                })
            };
            serde_json::json!({
                "role": "user",
                "content": [block],
            })
        }
        _ => {
            let images = image_blocks(message);
            if images.is_empty() {
                serde_json::json!({
                    "role": anthropic_role(&message.role),
                    "content": message.content,
                })
            } else {
                let mut content = Vec::new();
                if !message.content.is_empty() {
                    content.push(serde_json::json!({
                        "type": "text",
                        "text": message.content,
                    }));
                }
                for (mime_type, data) in images {
                    content.push(serde_json::json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": mime_type,
                            "data": data,
                        },
                    }));
                }
                serde_json::json!({
                    "role": anthropic_role(&message.role),
                    "content": content,
                })
            }
        }
    }
}

/// The `(media type, base64 data)` pairs of one message's image content, in
/// the order the sender listed them.
fn image_blocks(message: &Message) -> Vec<(&str, &str)> {
    message
        .content_blocks
        .iter()
        .filter_map(|block| match block {
            crate::ContentBlock::Image { mime_type, data } => {
                Some((mime_type.as_str(), data.as_str()))
            }
            _ => None,
        })
        .collect()
}

fn extract_system(messages: &[Message]) -> (Option<String>, &[Message]) {
    if let Some(first) = messages.first()
        && first.role == Role::System
    {
        return (Some(first.content.clone()), &messages[1..]);
    }
    (None, messages)
}

fn anthropic_role(role: &Role) -> &'static str {
    match role {
        Role::User | Role::System | Role::Tool => "user",
        Role::Assistant => "assistant",
    }
}

fn parse_retry_after_ms(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .parse::<u64>()
        .ok()
        .map(|seconds| seconds.saturating_mul(1000))
}

fn classify_anthropic_error(status: StatusCode, headers: &HeaderMap, body: &str) -> ModelError {
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return ModelError::AuthFailed;
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return ModelError::RateLimited {
            // `None` when the 429 carried no usable `Retry-After`: the wait is
            // then the retry budget's own exponential, jittered delay.
            retry_after_ms: parse_retry_after_ms(headers),
        };
    }
    let error_type = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|json| json.get("error")?.get("type")?.as_str().map(str::to_string));
    if error_type.as_deref() == Some("invalid_request_error") && body.contains("token") {
        return ModelError::ContextLengthExceeded { used: 0, max: 0 };
    }
    classify_http_failure(status, body)
}

#[derive(Debug, Default)]
struct AnthropicMessagesDecoder {
    blocks: BTreeMap<u64, AnthropicPartialToolUse>,
    usage: Usage,
    uncached_input_tokens: u32,
}

#[derive(Debug, Default)]
struct AnthropicPartialToolUse {
    id: String,
    name: String,
    input_json: String,
}

impl AnthropicMessagesDecoder {
    fn update_usage(&mut self, usage: &serde_json::Value) {
        fn update(value: &mut u32, usage: &serde_json::Value, field: &str) {
            if let Some(count) = usage[field].as_u64() {
                *value = u32::try_from(count).unwrap_or(u32::MAX);
            }
        }
        update(&mut self.uncached_input_tokens, usage, "input_tokens");
        update(
            &mut self.usage.cached_tokens,
            usage,
            "cache_read_input_tokens",
        );
        update(
            &mut self.usage.cache_creation_tokens,
            usage,
            "cache_creation_input_tokens",
        );
        update(&mut self.usage.completion_tokens, usage, "output_tokens");
        self.usage.prompt_tokens = self
            .uncached_input_tokens
            .saturating_add(self.usage.cached_tokens)
            .saturating_add(self.usage.cache_creation_tokens);
        self.usage.total_tokens = self
            .usage
            .prompt_tokens
            .saturating_add(self.usage.completion_tokens);
    }
}

impl StreamDecoder for AnthropicMessagesDecoder {
    fn push(&mut self, frame: &str) -> Result<Vec<ModelEvent>, ModelError> {
        let json = serde_json::from_str::<serde_json::Value>(frame).map_err(|_| {
            ModelError::StreamInterrupted(
                "Anthropic Messages stream frame is invalid JSON".to_string(),
            )
        })?;
        if json.get("type").and_then(|value| value.as_str()) == Some("error") {
            return Err(ModelError::RequestFailed(
                "Anthropic Messages stream reported failure".to_string(),
            ));
        }
        Ok(normalize_anthropic_value(self, &json))
    }
}

fn normalize_anthropic_value(
    state: &mut AnthropicMessagesDecoder,
    json: &serde_json::Value,
) -> Vec<ModelEvent> {
    let mut events = Vec::new();
    let event_type = json.get("type").and_then(|value| value.as_str());

    match event_type {
        Some("content_block_start")
            if json
                .get("content_block")
                .and_then(|block| block.get("type"))
                .and_then(|value| value.as_str())
                == Some("tool_use") =>
        {
            let index = json
                .get("index")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            let block = json
                .get("content_block")
                .unwrap_or(&serde_json::Value::Null);
            let id = block
                .get("id")
                .and_then(|value| value.as_str())
                .unwrap_or("toolu_unknown")
                .to_string();
            let name = block
                .get("name")
                .and_then(|value| value.as_str())
                .unwrap_or("tool")
                .to_string();
            let input_json = block
                .get("input")
                .filter(|value| !value.as_object().is_some_and(|object| object.is_empty()))
                .map(serde_json::Value::to_string)
                .unwrap_or_default();
            state.blocks.insert(
                index,
                AnthropicPartialToolUse {
                    id: id.clone(),
                    name: name.clone(),
                    input_json,
                },
            );
            events.push(ModelEvent::ToolUseStart { id, name });
        }
        Some("content_block_delta") => {
            let delta = json.get("delta").unwrap_or(&serde_json::Value::Null);
            if let Some(text) = delta.get("text").and_then(|value| value.as_str())
                && !text.is_empty()
            {
                events.push(ModelEvent::TextDelta {
                    text: text.to_string(),
                });
            }
            if delta.get("type").and_then(|value| value.as_str()) == Some("input_json_delta") {
                let index = json
                    .get("index")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                if let Some(partial_json) =
                    delta.get("partial_json").and_then(|value| value.as_str())
                    && let Some(partial) = state.blocks.get_mut(&index)
                {
                    partial.input_json.push_str(partial_json);
                    events.push(ModelEvent::ToolUseDelta {
                        id: partial.id.clone(),
                        args_delta: partial_json.to_string(),
                    });
                }
            }
        }
        Some("content_block_stop") => {
            let index = json
                .get("index")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            if let Some(partial) = state.blocks.remove(&index) {
                let args = serde_json::from_str::<serde_json::Value>(&partial.input_json)
                    .unwrap_or_else(|_| serde_json::Value::String(partial.input_json.clone()));
                events.push(ModelEvent::ToolUseDone {
                    id: partial.id,
                    name: partial.name,
                    args,
                });
            }
        }
        Some("message_start") => {
            if let Some(usage) = json.get("message").and_then(|message| message.get("usage")) {
                state.update_usage(usage);
                events.push(ModelEvent::Usage {
                    usage: state.usage.clone(),
                });
            }
        }
        Some("message_delta") => {
            if let Some(stop_reason) = json
                .get("delta")
                .and_then(|delta| delta.get("stop_reason"))
                .and_then(|value| value.as_str())
            {
                events.push(ModelEvent::StopReason {
                    reason: anthropic_stop_reason(stop_reason),
                });
            }
            if let Some(usage) = json.get("usage") {
                state.update_usage(usage);
                events.push(ModelEvent::Usage {
                    usage: state.usage.clone(),
                });
            }
        }
        Some("message_stop") => events.push(ModelEvent::Done),
        _ => {}
    }

    events
}

fn anthropic_stop_reason(value: &str) -> StopReason {
    match value {
        "end_turn" | "stop_sequence" | "pause_turn" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" | "model_context_window_exceeded" => StopReason::MaxTokens,
        "refusal" => StopReason::ContentFilter,
        other => StopReason::Other(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use crate::ContentBlock;

    #[test]
    fn a_user_message_with_an_image_projects_a_base64_source_block() {
        let mut message = Message::user("look at this".to_string());
        message.content_blocks = vec![ContentBlock::Image {
            mime_type: "image/png".to_string(),
            data: "aW1hZ2U=".to_string(),
        }];
        let formatted = format_anthropic_message(&message);
        let content = formatted["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["source"]["type"], "base64");
        assert_eq!(content[1]["source"]["media_type"], "image/png");
        assert_eq!(content[1]["source"]["data"], "aW1hZ2U=");
    }

    #[test]
    fn a_tool_result_with_an_image_projects_nested_content_blocks() {
        let mut tool = Message::tool_with_status(
            "{\"width\":1}".to_string(),
            Some("toolu_1".to_string()),
            None,
            Some("view_image".to_string()),
            crate::ToolResultStatus::Ok,
        );
        tool.content_blocks = vec![ContentBlock::Image {
            mime_type: "image/png".to_string(),
            data: "aW1hZ2U=".to_string(),
        }];
        let formatted = format_anthropic_message(&tool);
        let result = &formatted["content"][0];
        assert_eq!(result["type"], "tool_result");
        let parts = result["content"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[1]["type"], "image");
        assert_eq!(parts[1]["source"]["media_type"], "image/png");
    }

    use std::{sync::Arc, time::Duration};

    use futures::StreamExt;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        time::sleep,
    };

    use super::*;
    use crate::anthropic::{
        AnthropicClient, AnthropicToolUseState,
        classify_anthropic_error as legacy_classify_anthropic_error,
        normalize_anthropic_event as legacy_normalize_anthropic_event,
    };
    use crate::provider::{
        ProviderClient, ProviderClientConfig, ResolvedAuth, Transport, TransportConfig,
    };
    use crate::{ModelClient, ProviderOptions, ToolCallRef};

    /// A silent-turn recovery request must be a body Anthropic accepts: the
    /// Messages API rejects a message with empty content unless it is the
    /// optional final assistant prefill, and the runtime's silent turn is not
    /// final because the nudge and the current user message follow it.
    #[test]
    fn recovery_shaped_request_carries_no_empty_message() {
        let messages = crate::protocol::recovery_shaped_conversation();
        let request = AnthropicMessagesProtocol::new()
            .build_request(&WireRequestInput {
                turn: None,
                model: "claude-test",
                messages: &messages,
                tools: &[],
                options: &ProviderOptions::default(),
                protocol_options: &serde_json::json!({}),
            })
            .unwrap();

        assert_eq!(request.body["system"], "You are a test agent.");
        let body_messages = request.body["messages"].as_array().unwrap();
        assert_eq!(
            body_messages.len(),
            3,
            "prior user turn, tool-call turn, and results followed by text: {body_messages:?}"
        );
        for message in body_messages {
            assert!(
                matches!(message["role"].as_str(), Some("user" | "assistant")),
                "an Anthropic conversation has only user/assistant roles: {message}"
            );
            match &message["content"] {
                serde_json::Value::String(text) => assert!(
                    !text.trim().is_empty(),
                    "Anthropic rejects an empty non-final message: {message}"
                ),
                serde_json::Value::Array(blocks) => assert!(
                    !blocks.is_empty(),
                    "a content-block message needs at least one block: {message}"
                ),
                other => panic!("unexpected Anthropic content {other:?}"),
            }
        }
        assert!(
            body_messages.iter().any(|message| message["content"]
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_use"))),
            "an empty-text tool-call turn must survive as a tool_use block"
        );
        assert!(
            body_messages.iter().any(|message| message["role"] == "user"
                && message["content"].as_array().is_some_and(|blocks| blocks
                    .first()
                    .is_some_and(|block| block["type"] == "tool_result")
                    && blocks.iter().any(|block| block["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("no visible response"))))),
            "the recovery nudge must follow the tool result in the same user turn"
        );
        assert!(
            !body_messages
                .iter()
                .any(|message| message["content"].as_str() == Some("")),
            "the silent turn must not be serialized as an empty assistant message"
        );
    }

    #[test]
    fn maps_anthropic_stop_reasons() {
        let mut decoder = AnthropicMessagesProtocol::new().decoder();
        let events = decoder
            .push(
                &serde_json::json!({
                    "type": "message_delta",
                    "delta": {"stop_reason": "max_tokens"},
                    "usage": {"output_tokens": 4}
                })
                .to_string(),
            )
            .unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            ModelEvent::StopReason {
                reason: StopReason::MaxTokens
            }
        )));
    }

    fn messages() -> Vec<Message> {
        vec![
            Message::system("You are helpful."),
            Message::user("inspect"),
            Message::assistant_with_tool_calls(
                "checking".to_string(),
                vec![ToolCallRef {
                    id: "toolu_1".to_string(),
                    name: "read_file".to_string(),
                    args: serde_json::json!({"path":"Cargo.toml"}),
                }],
            ),
            Message::tool("contents", Some("toolu_1".to_string())),
            Message::tool("legacy output", None),
        ]
    }

    fn tools() -> Vec<ModelToolSchema> {
        vec![ModelToolSchema {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }),
        }]
    }

    fn options() -> ProviderOptions {
        ProviderOptions {
            max_tokens: Some(8192),
            temperature: Some(0.7),
            top_p: Some(0.95),
            ..Default::default()
        }
    }

    fn frames() -> Vec<String> {
        vec![
            serde_json::json!({
                "type": "message_start",
                "message": {"usage": {"input_tokens": 10}}
            })
            .to_string(),
            serde_json::json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": "hello"}
            })
            .to_string(),
            serde_json::json!({
                "type": "content_block_start",
                "index": 1,
                "content_block": {
                    "type": "tool_use",
                    "id": "toolu_1",
                    "name": "read_file",
                    "input": {}
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "content_block_delta",
                "index": 1,
                "delta": {
                    "type": "input_json_delta",
                    "partial_json": "{\"path\":\"Cargo.toml\"}"
                }
            })
            .to_string(),
            serde_json::json!({"type":"content_block_stop","index":1}).to_string(),
            serde_json::json!({
                "type": "message_delta",
                "usage": {"output_tokens": 5}
            })
            .to_string(),
            serde_json::json!({"type":"message_stop"}).to_string(),
        ]
    }

    #[test]
    fn request_body_and_headers_match_legacy_anthropic_client() {
        let messages = messages();
        let tools = tools();
        let options = options();
        let mut legacy = AnthropicClient::new(
            "https://api.anthropic.com".to_string(),
            "test-secret".to_string(),
            "claude-test".to_string(),
        );
        legacy.apply_options(&options);
        let mut legacy_body = legacy.build_request_body(&messages, &tools);
        let old_messages = legacy_body["messages"].as_array_mut().unwrap();
        let text = old_messages.pop().unwrap();
        old_messages[2]["content"]
            .as_array_mut()
            .unwrap()
            .push(text["content"][0].clone());
        let request = AnthropicMessagesProtocol::new()
            .build_request(&WireRequestInput {
                turn: None,
                model: "claude-test",
                messages: &messages,
                tools: &tools,
                options: &options,
                protocol_options: &serde_json::json!({}),
            })
            .unwrap();

        assert_eq!(request.path, "v1/messages");
        assert_eq!(request.body, legacy_body);
        assert_eq!(
            request.headers.get("anthropic-version").unwrap(),
            ANTHROPIC_VERSION
        );
        assert_eq!(
            AnthropicMessagesProtocol::new().default_auth_style(),
            AuthStyle::Header(HeaderName::from_static("x-api-key"))
        );
    }

    #[test]
    fn decoder_events_match_legacy_anthropic_client() {
        let frames = frames();
        let mut legacy_state = AnthropicToolUseState::default();
        let mut migrated_decoder = AnthropicMessagesProtocol::new().decoder();
        let mut legacy_events = Vec::new();
        let mut migrated_events = Vec::new();

        for frame in &frames {
            legacy_events
                .extend(legacy_normalize_anthropic_event(&mut legacy_state, frame).unwrap());
            migrated_events.extend(migrated_decoder.push(frame).unwrap());
        }

        assert_eq!(
            migrated_events.first(),
            Some(&ModelEvent::Usage {
                usage: Usage {
                    prompt_tokens: 10,
                    total_tokens: 10,
                    ..Usage::default()
                },
            })
        );
        assert_eq!(migrated_events[1..], legacy_events);
        assert!(
            migrated_events
                .iter()
                .any(|event| matches!(event, ModelEvent::TextDelta { text } if text == "hello"))
        );
        assert!(migrated_events.iter().any(|event| matches!(event, ModelEvent::ToolUseDone { id, name, args } if id == "toolu_1" && name == "read_file" && args["path"] == "Cargo.toml")));
        assert!(
            migrated_events.iter().any(
                |event| matches!(event, ModelEvent::Usage { usage } if usage.total_tokens == 15)
            )
        );
        assert!(
            migrated_events
                .iter()
                .any(|event| matches!(event, ModelEvent::Done))
        );
    }

    #[test]
    fn anchored_request_marks_static_blocks_and_previous_turn_only() {
        let mut history = messages();
        history.insert(1, Message::system("workspace"));
        let turn = crate::ModelTurnRequest::new(history, tools())
            .with_cache_anchor(Some("session".into()));
        let protocol = AnthropicMessagesProtocol::new();
        let build = |ttl: &str| {
            protocol.build_request(&WireRequestInput {
                turn: Some(&turn),
                model: "claude-test",
                messages: &turn.messages,
                tools: &turn.tools,
                options: &ProviderOptions::default(),
                protocol_options: &serde_json::json!({"prompt_cache_ttl":ttl}),
            })
        };
        let default_body = protocol
            .build_request(&WireRequestInput {
                turn: Some(&turn),
                model: "claude-test",
                messages: &turn.messages,
                tools: &turn.tools,
                options: &ProviderOptions::default(),
                protocol_options: &serde_json::json!({}),
            })
            .unwrap()
            .body;
        let expected_default = serde_json::json!({"type": "ephemeral"});
        assert_eq!(default_body["max_tokens"], 16384);
        assert_eq!(default_body["system"][1]["text"], "workspace");
        assert_eq!(default_body["system"][1]["cache_control"], expected_default);
        assert_eq!(default_body["tools"][0]["cache_control"], expected_default);
        assert_eq!(
            default_body["messages"][1]["content"][1]["cache_control"],
            expected_default
        );
        assert!(
            default_body["system"][1]["cache_control"]
                .get("ttl")
                .is_none()
        );
        assert_eq!(default_body.to_string().matches("cache_control").count(), 3);

        for ttl in ["5m", "1h"] {
            let body = build(ttl).unwrap().body;
            assert_eq!(body["max_tokens"], 16384);
            assert_eq!(body["system"][1]["text"], "workspace");
            assert_eq!(body["system"][1]["cache_control"]["ttl"], ttl);
            assert_eq!(body["tools"][0]["cache_control"]["ttl"], ttl);
            assert_eq!(
                body["messages"][1]["content"][1]["cache_control"]["ttl"],
                ttl
            );
            assert_eq!(body.to_string().matches("cache_control").count(), 3);
        }
        assert!(build("invalid").is_err());
    }

    #[test]
    fn tool_result_sets_is_error_only_for_error_and_rejected() {
        for (status, expect_is_error) in [
            (Some(crate::ToolResultStatus::Error), true),
            (Some(crate::ToolResultStatus::Rejected), true),
            (Some(crate::ToolResultStatus::Ok), false),
            (None, false),
        ] {
            let message = match status {
                Some(status) => Message::tool_with_status(
                    "output",
                    Some("toolu_1".to_string()),
                    None,
                    None,
                    status,
                ),
                None => Message::tool("output", Some("toolu_1".to_string())),
            };
            let formatted = format_anthropic_message(&message);
            let block = &formatted["content"][0];
            assert_eq!(block["type"], "tool_result");
            assert_eq!(block["tool_use_id"], "toolu_1");
            if expect_is_error {
                assert_eq!(block.get("is_error"), Some(&serde_json::json!(true)));
            } else {
                assert!(block.get("is_error").is_none());
            }
        }
    }

    #[test]
    fn parallel_results_share_one_user_message_before_text() {
        let mut history = messages();
        history[2].tool_calls.push(ToolCallRef {
            id: "toolu_2".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path": "README.md"}),
        });
        history.push(Message::tool("readme", Some("toolu_2".into())));
        history.push(Message::user("continue"));
        let wire = format_conversation(&history[1..]);
        assert_eq!(wire.len(), 3);
        assert_eq!(
            wire[2],
            serde_json::json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "contents"},
                {"type": "tool_result", "tool_use_id": "toolu_2", "content": "readme"},
                {"type": "text", "text": "legacy output"},
                {"type": "text", "text": "continue"}
            ]})
        );
    }

    #[test]
    fn reports_all_input_tokens_and_merges_cumulative_usage_frames() {
        let mut decoder = AnthropicMessagesProtocol::new().decoder();
        let initial = decoder.push(r#"{"type":"message_start","message":{"usage":{"input_tokens":11,"cache_read_input_tokens":17,"cache_creation_input_tokens":23,"output_tokens":1}}}"#).unwrap();
        let final_usage = decoder
            .push(r#"{"type":"message_delta","usage":{"output_tokens":7}}"#)
            .unwrap();
        for (events, completion) in [(initial, 1), (final_usage, 7)] {
            assert!(events.contains(&ModelEvent::Usage {
                usage: Usage {
                    prompt_tokens: 51,
                    completion_tokens: completion,
                    total_tokens: 51 + completion,
                    cached_tokens: 17,
                    cache_creation_tokens: 23,
                }
            }));
        }
    }

    #[test]
    fn http_error_classification_matches_legacy_anthropic_client() {
        let mut rate_limit_headers = HeaderMap::new();
        rate_limit_headers.insert(RETRY_AFTER, HeaderValue::from_static("5"));
        let context_body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 100000 tokens > 200000 token limit"}}"#;
        let cases = [
            (StatusCode::UNAUTHORIZED, HeaderMap::new(), "bad key"),
            (
                StatusCode::TOO_MANY_REQUESTS,
                rate_limit_headers,
                "slow down",
            ),
            // A 429 without the header is not a provider instruction.
            (
                StatusCode::TOO_MANY_REQUESTS,
                HeaderMap::new(),
                "slow down, no header",
            ),
            (StatusCode::BAD_REQUEST, HeaderMap::new(), context_body),
            // A client error that is not a context-length condition is a
            // definitive rejection, not a transient transport failure.
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                HeaderMap::new(),
                "invalid request",
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                HeaderMap::new(),
                "temporarily unavailable",
            ),
        ];

        for (status, headers, body) in cases {
            let legacy = legacy_classify_anthropic_error(status, &headers, body);
            let migrated = AnthropicMessagesProtocol::new().classify_error(status, &headers, body);
            assert_model_error_parity(migrated, legacy);
        }
    }

    fn assert_model_error_parity(migrated: ModelError, legacy: ModelError) {
        match (migrated, legacy) {
            (ModelError::AuthFailed, ModelError::AuthFailed) => {}
            (
                ModelError::RateLimited {
                    retry_after_ms: migrated,
                },
                ModelError::RateLimited {
                    retry_after_ms: legacy,
                },
            ) => assert_eq!(migrated, legacy),
            (
                ModelError::ContextLengthExceeded {
                    used: migrated_used,
                    max: migrated_max,
                },
                ModelError::ContextLengthExceeded {
                    used: legacy_used,
                    max: legacy_max,
                },
            ) => assert_eq!((migrated_used, migrated_max), (legacy_used, legacy_max)),
            (ModelError::RequestFailed(migrated), ModelError::RequestFailed(legacy))
            | (ModelError::RequestRejected(migrated), ModelError::RequestRejected(legacy))
            | (ModelError::StreamInterrupted(migrated), ModelError::StreamInterrupted(legacy))
            | (
                ModelError::InvalidConfiguration(migrated),
                ModelError::InvalidConfiguration(legacy),
            ) => assert_eq!(migrated, legacy),
            (migrated, legacy) => {
                panic!("error classification differs: migrated={migrated:?}, legacy={legacy:?}")
            }
        }
    }

    #[test]
    fn stream_errors_are_typed_without_echoing_provider_text() {
        let frame = serde_json::json!({
            "type": "error",
            "error": {"message": "anthropic-stream-secret"}
        })
        .to_string();
        let error = AnthropicMessagesProtocol::new()
            .decoder()
            .push(&frame)
            .unwrap_err();
        assert!(matches!(error, ModelError::RequestFailed(_)));
        assert!(!error.to_string().contains("anthropic-stream-secret"));
    }

    async fn mock_anthropic_server() -> (
        String,
        tokio::sync::oneshot::Receiver<Vec<u8>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let body = frames()
            .into_iter()
            .map(|frame| format!("data: {frame}\n\n"))
            .collect::<String>();
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let _ = sender.send(request);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(header.as_bytes()).await.unwrap();
            for chunk in body.as_bytes().chunks(11) {
                socket.write_all(chunk).await.unwrap();
                socket.flush().await.unwrap();
                sleep(Duration::from_millis(1)).await;
            }
        });
        (format!("http://{address}"), receiver, handle)
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> Vec<u8> {
        let mut request = Vec::new();
        let mut buffer = [0_u8; 4096];
        let header_end = loop {
            let read = socket.read(&mut buffer).await.unwrap();
            if read == 0 {
                return request;
            }
            request.extend_from_slice(&buffer[..read]);
            if let Some(position) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                break position + 4;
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
        request
    }

    #[tokio::test]
    async fn provider_client_streams_anthropic_with_native_auth_and_identity() {
        let (base_url, request_receiver, server) = mock_anthropic_server().await;
        let client = ProviderClient::new(
            ProviderClientConfig {
                client_namespace: "anthropic".to_string(),
                base_url,
                model: "claude-test".to_string(),
                auth: ResolvedAuth::header(HeaderName::from_static("x-api-key"), "test-secret")
                    .unwrap(),
                headers: Vec::new(),
                options: options(),
                protocol_options: serde_json::json!({}),
            },
            Arc::new(AnthropicMessagesProtocol::new()),
            Arc::new(Transport::new(TransportConfig::default()).unwrap()),
        )
        .unwrap();
        let events = client
            .stream(&messages(), &tools())
            .collect::<Vec<_>>()
            .await;
        server.await.unwrap();

        let request = String::from_utf8(request_receiver.await.unwrap()).unwrap();
        let request_lower = request.to_ascii_lowercase();
        assert!(request_lower.contains("post /v1/messages http/1.1"));
        assert!(request_lower.contains("x-api-key: test-secret"));
        assert!(request_lower.contains("anthropic-version: 2023-06-01"));
        let legacy = AnthropicClient::new(
            client.config().base_url.clone(),
            "test-secret".to_string(),
            "claude-test".to_string(),
        );
        assert_eq!(client.client_id(), legacy.client_id());
        assert!(events.iter().all(Result::is_ok), "{events:?}");
        let events = events.into_iter().map(Result::unwrap).collect::<Vec<_>>();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ModelEvent::TextDelta { text } if text == "hello"))
        );
        assert!(events.iter().any(|event| matches!(event, ModelEvent::ToolUseDone { args, .. } if args["path"] == "Cargo.toml")));
        assert!(events.iter().any(|event| matches!(event, ModelEvent::Done)));
    }
}
