use std::time::Duration;

use async_stream::stream;
use futures::StreamExt;
use futures::stream::BoxStream;
use tokio_util::sync::CancellationToken;

use rove_core::AgentEvent;

use rove_foundation::events::StreamEvent;
use rove_foundation::types::RunMode;
use rove_models::ModelClient;
use rove_models::ModelError;
use rove_models::{ModelTurnRequest, Usage};

pub(crate) type ModelTurn = rove_core::model_turn::ModelTurn;

/// How long a cancelled model turn keeps draining its in-flight request before
/// the runtime gives up on it and persists what it already had.
///
/// This is the whole abort-salvage policy, and it is deliberately a named
/// constant rather than a configuration knob: it bounds how long a user's stop
/// can take to become a terminal fact, so it belongs to the runtime's cancel
/// contract instead of to a deployment. The window is only ever opened for a
/// turn that has already produced non-empty text, so a stop before the first
/// token — and every tool-path cancellation — stays exactly as fast as before.
pub(crate) const ABORT_SALVAGE_WINDOW: Duration = Duration::from_millis(1_500);

#[derive(Debug)]
pub(crate) enum ModelTurnItem {
    Event(StreamEvent),
    Usage(Usage),
    Finished(ModelTurn),
    Cancelled(Usage),
    Failed(ModelError, Usage),
}

/// Drive one model call, salvaging visible text when the run is cancelled.
///
/// Cancellation is observed on the caller's run token, but the turn underneath
/// is stopped through a separate, runtime-owned token. That split is what makes
/// a bounded salvage window possible at all: the cancel signal is acknowledged
/// immediately while the request that is already in flight is still allowed to
/// finish, and nothing else about cancellation moves. A child token could not
/// do this — cancelling the parent cancels the child, so the in-flight request
/// would die at the same instant the cancel was observed.
///
/// The window waits for text only. It never runs a tool, starts a model call,
/// waits for an approval, or dispatches anything: the salvaged message is
/// bookkeeping for what the user has already seen.
///
/// A stop that salvages has three endings, and it reaches the same terminal
/// state in all of them — the run is cancelled, because that is what the user
/// asked for. The request can finish inside the window (its complete message is
/// persisted, `aborted = false`), the window can expire (the accumulated text is
/// persisted, `aborted = true`), or the request can fail inside the window (the
/// accumulated text is still persisted with `aborted = true`; the provider error
/// is incidental to a request the runtime deliberately kept alive past the
/// cancel, so it is dropped instead of overwriting the stop).
pub(crate) fn run_model_turn<'a>(
    model: &'a dyn ModelClient,
    request: ModelTurnRequest,
    cancel_token: CancellationToken,
    deadline_cancel: CancellationToken,
    run_mode: RunMode,
) -> BoxStream<'a, ModelTurnItem> {
    Box::pin(stream! {
        let turn_cancel = CancellationToken::new();
        let mut core_stream =
            rove_core::model_turn::run_model_turn(model, request, turn_cancel.clone());
        // Text this turn has produced, accumulated from the durable projection
        // of the turn (not the raw provider stream). Deltas keep landing here
        // after a stop as well, so a salvaged message holds whatever the turn
        // had when it ended — the same text the other two salvage branches
        // persist — even though those later deltas are never re-published. The
        // entry condition below is evaluated exactly once, in the cancel branch,
        // where this string is still exactly the text the user has been shown:
        // that, and not the raw stream, is what decides whether there is
        // anything worth salvaging, so review turns (whose text is never
        // published) keep the pre-R2b behavior.
        let mut produced = String::new();
        let mut cancel_observed = false;
        // Whether the window below is open, and until when. Both are cleared
        // with the flag so a repeated cancel can never re-arm the same stop.
        let mut salvage_until: Option<tokio::time::Instant> = None;
        // Whether this stop salvages at all: it has text to keep and the window
        // is therefore allowed to open. A stop with nothing on screen must stay
        // exactly as fast, and as silent, as it was before salvage existed.
        let mut salvage_armed = false;

        loop {
            let item = tokio::select! {
                biased;
                // A second cancel after the first only means "still cancelled":
                // the window is not restarted, because a duplicate stop must not
                // write a second partial or a second event.
                _ = deadline_cancel.cancelled(), if !turn_cancel.is_cancelled() => {
                    turn_cancel.cancel();
                    continue;
                }
                _ = cancel_token.cancelled(), if !cancel_observed && !turn_cancel.is_cancelled() => {
                    cancel_observed = true;
                    if produced.trim().is_empty() {
                        // Nothing on screen to keep: stop right now, exactly as
                        // this path behaved before salvage existed.
                        turn_cancel.cancel();
                    } else {
                        salvage_armed = true;
                        salvage_until =
                            Some(tokio::time::Instant::now() + ABORT_SALVAGE_WINDOW);
                    }
                    continue;
                }
                // The window expired without the request finishing. Stop the
                // turn and persist the accumulated partial below.
                _ = async {
                    match salvage_until {
                        Some(until) => tokio::time::sleep_until(until).await,
                        None => std::future::pending::<()>().await,
                    }
                }, if salvage_until.is_some() => {
                    salvage_until = None;
                    turn_cancel.cancel();
                    continue;
                }
                item = core_stream.next() => item,
            };

            let Some(item) = item else {
                // The model-turn contract always ends with a terminal item; a
                // silent end keeps the pre-salvage behavior for that case.
                return;
            };

            match item {
                rove_core::model_turn::ModelTurnItem::Event(event) => {
                    if let Some(durable) = durable_model_event(event, run_mode) {
                        if let StreamEvent::LlmChunk { delta } = &durable {
                            produced.push_str(delta);
                        }
                        // Once a stop is salvaging, the turn's remaining output
                        // is captured for the persisted message but is not
                        // re-published as new stream deltas: cancellation
                        // already told every consumer to stop streaming.
                        if !salvage_armed {
                            yield ModelTurnItem::Event(durable);
                        }
                    }
                }
                rove_core::model_turn::ModelTurnItem::Usage(usage) => {
                    yield ModelTurnItem::Usage(usage);
                }
                rove_core::model_turn::ModelTurnItem::Finished(turn) => {
                    if salvage_armed {
                        // The in-flight request finished inside the window. Its
                        // message is complete, so it is persisted without the
                        // aborted marker — but the run is still cancelled, and
                        // the turn's tool calls are dropped rather than handed
                        // to the kernel: nothing may be dispatched from salvage.
                        let event = salvaged_message(
                            turn.full_response.clone(),
                            turn.assistant_turn.content.clone(),
                            turn.usage.clone(),
                            false,
                            run_mode,
                        );
                        yield ModelTurnItem::Event(event);
                        yield ModelTurnItem::Cancelled(turn.usage);
                        return;
                    }
                    yield ModelTurnItem::Finished(turn);
                    return;
                }
                rove_core::model_turn::ModelTurnItem::Cancelled(cancelled) => {
                    if salvage_armed && !cancelled.partial.trim().is_empty() {
                        let event = salvaged_message(
                            cancelled.partial.clone(),
                            vec![rove_models::ContentBlock::text(cancelled.partial)],
                            cancelled.usage.clone(),
                            true,
                            run_mode,
                        );
                        yield ModelTurnItem::Event(event);
                    }
                    yield ModelTurnItem::Cancelled(cancelled.usage);
                    return;
                }
                rove_core::model_turn::ModelTurnItem::Failed(error, usage) => {
                    if salvage_armed {
                        // A stop wins over the provider error. The request the
                        // window was still waiting on was kept alive *past* the
                        // cancel, so its failure is incidental to what the user
                        // asked for: reporting it would discard text they had
                        // already read and turn an explicit stop into a model
                        // error. Persist the accumulated text as an aborted
                        // message and finish the turn as cancelled, exactly as
                        // the window-expiry branch does.
                        //
                        // The provider error is dropped rather than durably
                        // recorded: the trace persists canonical events only
                        // (`TraceEntry` = history / event / link / meta), so
                        // recording it would mean a new canonical event or
                        // overloading an existing one, for a fact no consumer
                        // acts on.
                        let event = salvaged_message(
                            produced.clone(),
                            vec![rove_models::ContentBlock::text(produced)],
                            usage.clone(),
                            true,
                            run_mode,
                        );
                        yield ModelTurnItem::Event(event);
                        yield ModelTurnItem::Cancelled(usage);
                        return;
                    }
                    yield ModelTurnItem::Failed(error, usage);
                    return;
                }
            }
        }
    })
}

/// Build the canonical `LlmMessage` for a cancelled turn's salvaged text.
///
/// The turn is normalized to text-only with a `cancelled` stop state, whatever
/// the underlying request did: a salvaged message exists only to keep text the
/// user has already seen, and a canonical turn that still carried tool calls
/// could hand a later resume a tool to run after a cancel.
fn salvaged_message(
    full: String,
    content: Vec<rove_models::ContentBlock>,
    usage: rove_models::Usage,
    aborted: bool,
    run_mode: RunMode,
) -> StreamEvent {
    let assistant_turn = rove_models::AssistantTurn {
        content,
        tool_calls: Vec::new(),
        usage: usage.clone(),
        stop_reason: rove_models::StopReason::Cancelled,
        ..rove_models::AssistantTurn::default()
    };
    llm_message_event(
        full,
        usage,
        Vec::new(),
        Some(Box::new(assistant_turn)),
        run_mode,
        aborted,
    )
}

fn durable_model_event(event: AgentEvent, run_mode: RunMode) -> Option<StreamEvent> {
    match event {
        AgentEvent::ModelStatus { status, message } => {
            Some(StreamEvent::ModelStatus { status, message })
        }
        AgentEvent::TextDelta { delta } if run_mode == RunMode::Normal => {
            Some(StreamEvent::LlmChunk { delta })
        }
        AgentEvent::TextDelta { .. } => None,
        // Chain-of-thought rides its own durable stream, redacted under Review
        // for the same reason answer text is: it is still model output.
        AgentEvent::ThinkingDelta { delta } if run_mode == RunMode::Normal => {
            Some(StreamEvent::ThinkingDelta { delta })
        }
        AgentEvent::ThinkingDelta { .. } => None,
        AgentEvent::ModelMessage {
            full,
            usage,
            tool_calls,
            assistant_turn,
        } => Some(llm_message_event(
            full,
            usage,
            tool_calls,
            Some(assistant_turn),
            run_mode,
            false,
        )),
        _ => None,
    }
}

/// The one place a canonical `LlmMessage` event is built.
///
/// Both the completed-turn path and the salvage path go through it, so review
/// redaction is applied identically and cannot be forgotten by one of them.
fn llm_message_event(
    mut full: String,
    usage: rove_models::Usage,
    mut tool_calls: Vec<rove_models::ToolCallRef>,
    mut assistant_turn: Option<Box<rove_models::AssistantTurn>>,
    run_mode: RunMode,
    aborted: bool,
) -> StreamEvent {
    if run_mode == RunMode::Review {
        full = "[review model output omitted]".to_string();
        for call in &mut tool_calls {
            call.args = serde_json::json!({"redacted": true});
        }
        if let Some(turn) = assistant_turn.as_mut() {
            for call in &mut turn.tool_calls {
                call.arguments = serde_json::json!({"redacted": true});
            }
            if !turn.content.is_empty() {
                turn.content = vec![rove_models::ContentBlock::text(
                    "[review model output omitted]",
                )];
            }
        }
    }
    StreamEvent::LlmMessage {
        full,
        usage,
        tool_calls,
        assistant_turn,
        aborted,
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use futures::StreamExt;
    use futures::stream::BoxStream;
    use tokio_util::sync::CancellationToken;

    use rove_models::{
        Message, ModelClient, ModelError, ModelEvent, ModelToolSchema, ModelTurnRequest,
        StopReason, Usage,
    };

    use super::{ModelTurnItem, run_model_turn};
    use rove_foundation::events::StreamEvent;
    use rove_foundation::types::RunMode;

    /// Emits one reasoning delta ahead of the answer, the DeepSeek
    /// `reasoning_content` shape after normalization.
    struct ThinkingModel;

    #[async_trait]
    impl ModelClient for ThinkingModel {
        fn stream(
            &self,
            _messages: &[Message],
            _tools: &[ModelToolSchema],
        ) -> BoxStream<'_, Result<ModelEvent, ModelError>> {
            Box::pin(futures::stream::iter([
                Ok(ModelEvent::ThinkingDelta {
                    text: "chain of thought".to_string(),
                }),
                Ok(ModelEvent::TextDelta {
                    text: "the answer".to_string(),
                }),
                Ok(ModelEvent::Usage {
                    usage: Usage::default(),
                }),
                Ok(ModelEvent::StopReason {
                    reason: StopReason::EndTurn,
                }),
                Ok(ModelEvent::Done),
            ]))
        }

        fn model_id(&self) -> &str {
            "thinking"
        }

        fn requires_terminal_event(&self) -> bool {
            true
        }
    }

    /// Reasoning reaches consumers on its own stream and never contaminates
    /// the answer the turn persists.
    #[tokio::test]
    async fn thinking_reaches_the_stream_but_stays_out_of_the_answer() {
        let mut stream = run_model_turn(
            &ThinkingModel,
            ModelTurnRequest::new(vec![Message::user("hello")], Vec::new()),
            CancellationToken::new(),
            CancellationToken::new(),
            RunMode::Normal,
        );

        let mut thinking = String::new();
        let mut chunk = String::new();
        let mut finished = None;
        while let Some(item) = stream.next().await {
            match item {
                ModelTurnItem::Event(StreamEvent::ThinkingDelta { delta }) => {
                    thinking.push_str(&delta);
                }
                ModelTurnItem::Event(StreamEvent::LlmChunk { delta }) => {
                    chunk.push_str(&delta);
                }
                ModelTurnItem::Event(StreamEvent::LlmMessage {
                    full,
                    assistant_turn,
                    ..
                }) => {
                    assert_eq!(full, "the answer");
                    assert!(
                        !full.contains("chain of thought"),
                        "persisted answer text must exclude reasoning: {full}"
                    );
                    let turn = assistant_turn.expect("the message carries its canonical turn");
                    let persisted: String = turn
                        .content
                        .iter()
                        .filter_map(|block| block.text_value())
                        .collect();
                    assert_eq!(persisted, "the answer");
                }
                ModelTurnItem::Finished(turn) => finished = Some(turn),
                _ => {}
            }
        }

        assert_eq!(thinking, "chain of thought");
        assert_eq!(chunk, "the answer");
        let turn = finished.expect("the turn completes");
        assert_eq!(turn.full_response, "the answer");
    }

    /// Review redacts model output — reasoning is model output, so it is
    /// suppressed at the same boundary `llm_chunk` is.
    #[tokio::test]
    async fn review_turns_publish_no_thinking_deltas() {
        let mut stream = run_model_turn(
            &ThinkingModel,
            ModelTurnRequest::new(vec![Message::user("hello")], Vec::new()),
            CancellationToken::new(),
            CancellationToken::new(),
            RunMode::Review,
        );

        while let Some(item) = stream.next().await {
            assert!(
                !matches!(
                    item,
                    ModelTurnItem::Event(StreamEvent::ThinkingDelta { .. })
                ),
                "review must not publish reasoning: {item:?}"
            );
            assert!(
                !matches!(item, ModelTurnItem::Event(StreamEvent::LlmChunk { .. })),
                "review must not publish answer chunks either: {item:?}"
            );
        }
    }
}
