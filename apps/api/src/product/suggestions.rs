//! `POST /product/sessions/{session_id}/suggest-followups`.
//!
//! After a turn ends, the console asks the session's own provider for a few
//! short follow-up prompts and renders them as bubbles above the composer.
//! Clicking one fills the draft; nothing here sends.
//!
//! The call is deliberately fail-silent: a missing suggestion is not a failure
//! the reader needs to know about, so a provider error, a timeout, an
//! unconfigured session, or unparseable model output all answer 200 with an
//! empty `suggestions` list. The only typed errors left are the ones a client
//! genuinely cannot recover from by rendering nothing: an unknown session and
//! an unavailable product store.
//!
//! The prediction call burns real tokens, so every bound is explicit: the
//! transcript tail sent to the provider is capped, the output is read under a
//! deadline and a size cap, the parse keeps at most
//! [`PRODUCT_FOLLOWUP_SUGGESTION_MAX`] validated strings, and the usage the
//! provider reported is returned in the response so the cost is honest rather
//! than invisible. It is not recorded as run usage — this is not a run — so the
//! session usage endpoint keeps aggregating only `report.json` facts.

use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use futures::StreamExt;
use rove_models::{Message, ModelClient, ModelEvent, Usage};

use crate::{ApiError, ApiErrorResponse, ApiState, docs};

use super::{
    PRODUCT_FOLLOWUP_SUGGESTION_MAX, PRODUCT_FOLLOWUP_SUGGESTION_MAX_CHARS,
    ProductSessionFollowupSuggestions, ProductSessionId, ProductSessionStatus, ProductUsage,
};

/// How long the whole prediction call may take before the route gives up.
///
/// Suggestions render under a composer the reader is already looking at, so a
/// slow provider degrades to "no bubbles" rather than a spinner.
const SUGGESTION_TIMEOUT: Duration = Duration::from_secs(20);

/// History messages the provider is shown, newest last. Bounded both ways —
/// a long session must not turn a hint into an expensive request.
const SUGGESTION_TAIL_MESSAGES: usize = 8;

/// Characters of one history message the provider is shown.
const SUGGESTION_TAIL_MESSAGE_CHARS: usize = 600;

/// Characters of model output the parser reads. A compliant answer is a short
/// JSON array; anything past this cap is not one, and reading more would only
/// spend time on text that cannot become a suggestion.
const SUGGESTION_OUTPUT_MAX_CHARS: usize = 4_096;

/// The scripted answer the offline `fake`/`fake-raw` selection returns.
///
/// A real JSON array on purpose: the suggestion path must exercise its parse
/// and validation stages exactly the way a provider answer does, so the demo
/// profile proves the whole route rather than bypassing it.
const FAKE_SUGGESTION_SCRIPT: &str = r#"["Explain the last change in more detail","Write a test for the change we just made","What should I look at next?"]"#;

#[utoipa::path(
    post,
    path = "/product/sessions/{session_id}/suggest-followups",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("session_id" = String, Path, description = "Product session ULID")),
    responses(
        (status = 200, description = "Model-predicted follow-up prompts for the session. Always a successful envelope — a session that is not idle, has no finished turn, or whose provider cannot answer reports `suggestions: []` rather than an error. `usage` carries the prediction call's token cost when the provider reported it.", body = ProductSessionFollowupSuggestions),
        (status = 404, description = "Product session not found", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse),
    )
)]
pub(crate) async fn suggest_product_session_followups(
    State(state): State<ApiState>,
    Path(session_id): Path<ProductSessionId>,
) -> Result<Json<ProductSessionFollowupSuggestions>, ApiError> {
    let store = state.product_store()?;
    let context = store.get_session_context(&session_id).await?;
    let empty = || ProductSessionFollowupSuggestions {
        product_session_id: session_id.clone(),
        suggestions: Vec::new(),
        usage: None,
    };

    // Only an idle session that has run at least one turn has a boundary worth
    // suggesting from. `runtime_binding` is the committed latest run — the same
    // fact a follow-up turn would resume.
    let Some(binding) = context.session.runtime_binding.clone() else {
        return Ok(Json(empty()));
    };
    if context.session.status != ProductSessionStatus::Idle {
        return Ok(Json(empty()));
    }
    let Ok(model_config) = store.get_session_model_config(&session_id).await else {
        return Ok(Json(empty()));
    };

    // The same resolution a turn or a manual compaction runs: trust, provider
    // profile, credential check. Any failure here — revoked trust, a missing
    // credential, a deleted profile — is a missing suggestion, not an error.
    let Ok((_workspace, config, run_model_snapshot)) = crate::product_session_execution_config(
        &state,
        &context.workspace,
        &store,
        &model_config,
        None,
        false,
    )
    .await
    else {
        return Ok(Json(empty()));
    };
    let state_store = state.product_state_store_for_product_workspace(&context.workspace)?;
    let Ok(task_state) = crate::load_product_resume_state(&state_store, &binding).await else {
        return Ok(Json(empty()));
    };
    let history = task_state
        .replayable_history(&run_model_snapshot.wire_protocol)
        .unwrap_or_else(|_| task_state.history.clone());
    let tail = suggestion_tail(&history);
    if tail.is_empty() {
        return Ok(Json(empty()));
    }

    let model: Box<dyn ModelClient> = match model_config.model.as_str() {
        // The offline profiles answer the scripted array so the whole parse
        // path is exercised without a provider.
        "fake" | "fake-raw" => Box::new(rove_models::fake::FakeModelClient::new(
            FAKE_SUGGESTION_SCRIPT.to_string(),
        )),
        _ => crate::build_model_client_with_health(
            &config,
            model_config.model.clone(),
            state.inner.model_health.clone(),
        ),
    };

    let messages = suggestion_request(&tail);
    let Ok((raw, usage)) = tokio::time::timeout(
        SUGGESTION_TIMEOUT,
        collect_suggestion_text(model.as_ref(), &messages),
    )
    .await
    .map_err(|_| ())
    .and_then(|result| result.map_err(|_| ())) else {
        return Ok(Json(empty()));
    };
    let mut response = empty();
    response.suggestions = parse_suggestions(&raw);
    response.usage = usage.map(|usage| ProductUsage {
        prompt_tokens: usage.prompt_tokens,
        completion_tokens: usage.completion_tokens,
        total_tokens: usage.total_tokens,
        cached_tokens: usage.cached_tokens,
        cache_creation_tokens: usage.cache_creation_tokens,
    });
    if response.usage.is_some() {
        tracing::debug!(
            product_session_id = %session_id,
            total_tokens = response.usage.as_ref().map(|u| u.total_tokens).unwrap_or(0),
            "follow-up suggestion call recorded its token cost"
        );
    }
    Ok(Json(response))
}

/// The bounded tail of conversation the suggestion call is allowed to see.
///
/// User and assistant text only: tool results carry the session's workspace
/// detail a follow-up guess does not need, and dropping them keeps the request
/// cheap. The newest [`SUGGESTION_TAIL_MESSAGES`] turns win, each clipped to
/// [`SUGGESTION_TAIL_MESSAGE_CHARS`].
fn suggestion_tail(history: &[Message]) -> Vec<String> {
    history
        .iter()
        .filter(|message| {
            matches!(
                message.role,
                rove_models::Role::User | rove_models::Role::Assistant
            ) && !message.content.trim().is_empty()
        })
        .rev()
        .take(SUGGESTION_TAIL_MESSAGES)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|message| {
            let role = if message.role == rove_models::Role::User {
                "user"
            } else {
                "assistant"
            };
            let clipped: String = message
                .content
                .chars()
                .take(SUGGESTION_TAIL_MESSAGE_CHARS)
                .collect();
            format!("{role}: {clipped}")
        })
        .collect()
}

/// The one-call request: a system instruction pinning the output contract and
/// a single user message carrying the bounded tail.
fn suggestion_request(tail: &[String]) -> Vec<Message> {
    vec![
        Message::system(
            "You predict follow-up prompts for a coding agent session. Given the \
             tail of a conversation, reply with a JSON array of up to three short \
             prompts the user might send next — each a concrete next step in the \
             user's voice, under 120 characters. Reply with the JSON array only: \
             no prose, no code fence, no numbering. If there is no sensible \
             follow-up, reply with [].",
        ),
        Message::user(format!(
            "Conversation tail (oldest to newest):\n\n{}",
            tail.join("\n\n")
        )),
    ]
}

/// Collect the streamed text and reported usage of one bounded call.
///
/// Reading stops at the output cap: a model that keeps streaming past it is not
/// producing a suggestions array, and the cap keeps the call cheap.
async fn collect_suggestion_text(
    model: &dyn ModelClient,
    messages: &[Message],
) -> Result<(String, Option<Usage>), ()> {
    let mut stream = model.stream(messages, &[]);
    let mut text = String::new();
    let mut usage = None;
    while let Some(item) = stream.next().await {
        match item {
            Ok(ModelEvent::TextDelta { text: delta }) => {
                if text.chars().count() < SUGGESTION_OUTPUT_MAX_CHARS {
                    let remaining = SUGGESTION_OUTPUT_MAX_CHARS - text.chars().count();
                    text.extend(delta.chars().take(remaining));
                }
            }
            Ok(ModelEvent::Usage { usage: reported }) => usage = Some(reported),
            Ok(ModelEvent::Done) | Ok(ModelEvent::StopReason { .. }) => {}
            Ok(_) => {}
            Err(_) => return Err(()),
        }
    }
    if text.trim().is_empty() {
        return Err(());
    }
    Ok((text, usage))
}

/// Parse the model's answer into validated suggestion strings.
///
/// The contract the prompt asked for is a JSON array of strings. Anything else
/// — prose around the array, a code fence, no array at all — is tolerated when
/// a plausible `[...]` span exists and dropped when it does not. Each string is
/// trimmed, stripped of control characters, capped at
/// [`PRODUCT_FOLLOWUP_SUGGESTION_MAX_CHARS`], deduplicated, and the list is
/// capped at [`PRODUCT_FOLLOWUP_SUGGESTION_MAX`].
fn parse_suggestions(raw: &str) -> Vec<String> {
    let start = raw.find('[');
    let end = raw.rfind(']');
    let Some(span) = start.zip(end).filter(|(start, end)| end > start) else {
        return Vec::new();
    };
    let Ok(values) = serde_json::from_str::<Vec<serde_json::Value>>(&raw[span.0..=span.1]) else {
        return Vec::new();
    };
    let mut suggestions = Vec::new();
    for value in values {
        let Some(text) = value.as_str() else {
            continue;
        };
        let cleaned: String = text
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .chars()
            .take(PRODUCT_FOLLOWUP_SUGGESTION_MAX_CHARS)
            .collect();
        if cleaned.is_empty() || suggestions.iter().any(|s| s == &cleaned) {
            continue;
        }
        suggestions.push(cleaned);
        if suggestions.len() >= PRODUCT_FOLLOWUP_SUGGESTION_MAX {
            break;
        }
    }
    suggestions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_plain_json_array() {
        let suggestions =
            parse_suggestions(r#"["Run the tests","Fix the failing test","Explain the diff"]"#);
        assert_eq!(
            suggestions,
            vec!["Run the tests", "Fix the failing test", "Explain the diff"]
        );
    }

    #[test]
    fn tolerates_prose_and_fences_around_the_array() {
        let fenced = "Here are some ideas:\n```json\n[\"one\",\"two\"]\n```\nHope that helps.";
        assert_eq!(parse_suggestions(fenced), vec!["one", "two"]);
    }

    #[test]
    fn caps_at_three_and_validates_entries() {
        let raw = r#"["a","b","c","d","a","  ",null,42,"with\u0000control"]"#;
        let suggestions = parse_suggestions(raw);
        assert_eq!(suggestions.len(), PRODUCT_FOLLOWUP_SUGGESTION_MAX);
        assert_eq!(suggestions, vec!["a", "b", "c"]);
        assert!(
            suggestions
                .iter()
                .all(|s| !s.chars().any(|c| c.is_control()))
        );
    }

    #[test]
    fn truncates_an_overlong_suggestion() {
        let long = "x".repeat(PRODUCT_FOLLOWUP_SUGGESTION_MAX_CHARS + 50);
        let raw = format!(r#"["{long}"]"#);
        let suggestions = parse_suggestions(&raw);
        assert_eq!(suggestions.len(), 1);
        assert_eq!(
            suggestions[0].chars().count(),
            PRODUCT_FOLLOWUP_SUGGESTION_MAX_CHARS
        );
    }

    #[test]
    fn non_array_output_is_empty() {
        // No array span at all, an empty array, an object, a non-string array,
        // and a whitespace-only entry all produce no suggestions.
        for raw in ["", "no ideas", "[]", "{\"a\":1}", "[1,2,3]", "[\"  \"]"] {
            assert!(
                parse_suggestions(raw).is_empty(),
                "{raw:?} must produce no suggestions"
            );
        }
    }

    #[test]
    fn tail_is_bounded_and_roles_only() {
        let mut history = Vec::new();
        for index in 0..(SUGGESTION_TAIL_MESSAGES + 5) {
            history.push(Message::user(format!("u{index}")));
            history.push(Message::assistant(format!("a{index}")));
            history.push(Message::tool("tool result".to_string(), None));
        }
        let tail = suggestion_tail(&history);
        assert_eq!(tail.len(), SUGGESTION_TAIL_MESSAGES);
        assert!(tail.iter().all(|entry| !entry.contains("tool result")));
        // Newest turns win: the last assistant turn (index 12) is the tail end.
        assert!(tail.last().unwrap().ends_with("a12"));
    }
}
