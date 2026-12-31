//! Execution policy, planner, and plan-evaluation helpers.

pub(crate) mod finalizer;
pub(crate) mod plan_evaluator;
pub mod planner;

pub use planner::*;

use futures::StreamExt;
use rove_core::AgentEvent;
use rove_core::model_turn::{ModelTurnItem, run_model_turn};
use rove_models::{Message, ModelClient, ModelTurnRequest, Usage};
use tokio_util::sync::CancellationToken;

/// Keep the latest usage even if parsing fails or the caller cancels a draft.
async fn planning_response(
    model: &dyn ModelClient,
    messages: Vec<Message>,
    max_chars: usize,
    cancel: CancellationToken,
    usage: &mut Usage,
) -> Result<String, String> {
    let mut request = ModelTurnRequest::new(messages, Vec::new());
    request.disable_continuation = true;
    let mut stream = run_model_turn(model, request, cancel);
    let mut chars = 0usize;
    while let Some(item) = stream.next().await {
        match item {
            ModelTurnItem::Usage(latest) => *usage = latest,
            ModelTurnItem::Event(AgentEvent::TextDelta { delta }) => {
                chars = chars.saturating_add(delta.chars().count());
                if chars > max_chars {
                    return Err("response exceeds the planning size bound".into());
                }
            }
            ModelTurnItem::Event(AgentEvent::ModelStatus { status, .. })
                if status == "tool_use_started" =>
            {
                return Err("tool calls are forbidden during planning".into());
            }
            ModelTurnItem::Event(_) => {}
            ModelTurnItem::Finished(turn) => {
                *usage = turn.usage;
                if !turn.assistant_turn.tool_calls.is_empty() {
                    return Err("tool calls are forbidden during planning".into());
                }
                return Ok(turn.full_response);
            }
            ModelTurnItem::Failed(error, latest) => {
                *usage = latest;
                return Err(error.to_string());
            }
            ModelTurnItem::Cancelled(turn) => {
                *usage = turn.usage;
                return Err("planning cancelled".into());
            }
        }
    }
    Err("planning ended without a model outcome".into())
}
