//! Runtime-neutral conversation kernel with pre-dispatch resource limits.

use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use rove_models::{Message, ModelError, Usage};
use tokio_util::sync::CancellationToken;

use crate::model_turn::ModelTurn;
use crate::{Action, SharedToolBudget, ToolCallAction};

/// Independent limits enforced by the runtime-neutral Agent kernel.
#[derive(Debug, Clone, Copy, Default)]
pub struct KernelLimits {
    pub max_model_turns: Option<u32>,
    pub max_tool_calls: Option<u32>,
    pub max_repairs: Option<u32>,
}

/// Mutable conversation state owned by the shared Agent kernel.
#[derive(Debug, Clone, Default)]
pub struct KernelState {
    pub history: Vec<Message>,
    pub usage: Usage,
    pub model_turns: u32,
    pub tool_calls: u32,
    pub repairs: u32,
}

impl KernelState {
    pub fn new(history: Vec<Message>) -> Self {
        Self {
            history,
            ..Self::default()
        }
    }
}

#[derive(Debug)]
pub enum KernelTermination<S> {
    Final { output: String },
    ModelTurnLimit,
    ToolCallLimit,
    RepairLimit,
    Cancelled,
    ModelFailed(ModelError),
    IncompleteBeforeModelTurn,
    IncompleteModelTurn,
    IncompleteToolTurn,
    Extension { reason: S, output: Option<String> },
}

#[derive(Debug)]
pub struct KernelResult<S, O> {
    pub termination: KernelTermination<S>,
    pub state: KernelState,
    pub extension: O,
}

#[derive(Debug)]
pub enum KernelItem<E, S, O> {
    Event(E),
    Finished(KernelResult<S, O>),
}

/// Result of a before/after extension callback.
#[derive(Debug)]
pub enum KernelHook<T, E, S> {
    Continue {
        value: T,
        events: Vec<E>,
    },
    Stop {
        reason: S,
        output: Option<String>,
        events: Vec<E>,
    },
}

impl<T, E, S> KernelHook<T, E, S> {
    pub fn continue_with(value: T) -> Self {
        Self::Continue {
            value,
            events: Vec::new(),
        }
    }

    pub fn continue_with_events(value: T, events: Vec<E>) -> Self {
        Self::Continue { value, events }
    }

    pub fn stop(reason: S, output: Option<String>) -> Self {
        Self::Stop {
            reason,
            output,
            events: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KernelFinalAction {
    Complete,
    Continue,
}

#[derive(Debug, Clone)]
pub enum KernelToolAction {
    Call(ToolCallAction),
    Batch(Vec<ToolCallAction>),
}

impl KernelToolAction {
    pub fn call_count(&self) -> u32 {
        match self {
            Self::Call(_) => 1,
            Self::Batch(calls) => u32::try_from(calls.len()).unwrap_or(u32::MAX),
        }
    }
}

#[derive(Debug)]
pub enum KernelModelTurnItem<E> {
    Event(E),
    Finished(ModelTurn),
    Cancelled(Usage),
    Failed(ModelError, Usage),
}

#[derive(Debug)]
pub enum KernelBeforeModelTurnItem<E, S> {
    Event(E),
    Ready(Vec<Message>),
    Stop { reason: S, output: Option<String> },
}

#[derive(Debug)]
pub enum KernelToolTurnItem<E, T> {
    Event(E),
    Finished(T),
    Cancelled,
}

/// Runtime-neutral extension plane used by embedded and durable execution.
///
/// The kernel owns the multi-turn state machine. Hosts supply context/model
/// preparation, tool execution, event translation, and before/after policy
/// without moving workspace, persistence, approval, input, or UI types into
/// `rove-core`.
pub trait AgentKernelHost: Send {
    type Event: Send;
    type Stop: Send;
    type ToolOutcome: Send;
    type Output: Send;

    fn before_model_turn<'a>(
        &'a mut self,
        state: &'a mut KernelState,
        cancel_token: CancellationToken,
    ) -> BoxStream<'a, KernelBeforeModelTurnItem<Self::Event, Self::Stop>>;

    fn model_turn<'a>(
        &'a mut self,
        messages: Vec<Message>,
        cancel_token: CancellationToken,
    ) -> BoxStream<'a, KernelModelTurnItem<Self::Event>>;

    fn after_model_turn<'a>(
        &'a mut self,
        state: &'a mut KernelState,
        turn: &'a ModelTurn,
        cancel_token: CancellationToken,
    ) -> BoxFuture<'a, KernelHook<(), Self::Event, Self::Stop>>;

    /// Reserve the upper bound of tool invocations, including host-owned hooks.
    fn skipped_tool_event(_call: &ToolCallAction, _reason: &str) -> Option<Self::Event> {
        None
    }

    /// Hosts with a dispatch fence count only events that crossed it.
    fn tool_dispatch(_event: &Self::Event) -> Option<bool> {
        None
    }

    fn tool_call_cost(&self, action: &KernelToolAction) -> u32 {
        action.call_count()
    }

    /// An optional family allowance, in addition to this kernel's own limits.
    fn shared_tool_budget(&self) -> Option<&SharedToolBudget> {
        None
    }

    fn tool_turn<'a>(
        &'a mut self,
        action: KernelToolAction,
        cancel_token: CancellationToken,
    ) -> BoxStream<'a, KernelToolTurnItem<Self::Event, Self::ToolOutcome>>;

    fn tool_history(&mut self, full_response: &str, outcome: &Self::ToolOutcome) -> Vec<Message>;

    fn after_tool_turn<'a>(
        &'a mut self,
        state: &'a mut KernelState,
        outcome: &'a Self::ToolOutcome,
        cancel_token: CancellationToken,
    ) -> BoxFuture<'a, KernelHook<(), Self::Event, Self::Stop>>;

    fn after_final<'a>(
        &'a mut self,
        state: &'a mut KernelState,
        output: &'a str,
        cancel_token: CancellationToken,
    ) -> BoxFuture<'a, KernelHook<KernelFinalAction, Self::Event, Self::Stop>>;

    fn completion_checks<'a>(
        &'a mut self,
        _state: &'a mut KernelState,
        _cancel_token: CancellationToken,
    ) -> BoxStream<'a, KernelToolTurnItem<Self::Event, KernelFinalAction>> {
        Box::pin(futures::stream::empty())
    }

    fn malformed_retry_message(&self, reason: &str) -> String {
        format!("Your previous output could not be parsed: {reason}. Please try again.")
    }

    fn finish_output(&mut self, state: &KernelState) -> Self::Output;
}

/// Drive one complete model/tool conversation through a host-supplied
/// extension plane.
pub fn run_agent_kernel<'a, H>(
    mut host: H,
    mut state: KernelState,
    limits: KernelLimits,
    cancel_token: CancellationToken,
) -> BoxStream<'a, KernelItem<H::Event, H::Stop, H::Output>>
where
    H: AgentKernelHost + 'a,
    H::Event: 'a,
    H::Stop: 'a,
    H::ToolOutcome: 'a,
    H::Output: 'a,
{
    Box::pin(async_stream::stream! {
        let mut truncated_tool_retries: u8 = 0;
        loop {
            if cancel_token.is_cancelled() {
                yield finished_item(&mut host, state, KernelTermination::Cancelled);
                return;
            }
            if host.shared_tool_budget().is_some_and(SharedToolBudget::is_exhausted) {
                yield finished_item(&mut host, state, KernelTermination::ToolCallLimit);
                return;
            }
            if limits
                .max_model_turns
                .is_some_and(|limit| state.model_turns >= limit)
            {
                yield finished_item(&mut host, state, KernelTermination::ModelTurnLimit);
                return;
            }

            let messages = {
                let mut before_model =
                    host.before_model_turn(&mut state, cancel_token.clone());
                loop {
                    let item = tokio::select! {
                        biased;
                        item = before_model.next() => item,
                        _ = cancel_token.cancelled() => None,
                    };
                    // Give a cooperative pre-turn model request one poll to
                    // record already-received usage as cancellation unwinds.
                    if cancel_token.is_cancelled() {
                        drop(before_model);
                        yield finished_item(&mut host, state, KernelTermination::Cancelled);
                        return;
                    };
                    match item {
                        Some(KernelBeforeModelTurnItem::Event(event)) => {
                            yield KernelItem::Event(event);
                        }
                        Some(KernelBeforeModelTurnItem::Ready(messages)) => break messages,
                        Some(KernelBeforeModelTurnItem::Stop { reason, output }) => {
                            drop(before_model);
                            yield finished_item(
                                &mut host,
                                state,
                                KernelTermination::Extension { reason, output },
                            );
                            return;
                        }
                        None => {
                            drop(before_model);
                            yield finished_item(
                                &mut host,
                                state,
                                KernelTermination::IncompleteBeforeModelTurn,
                            );
                            return;
                        }
                    }
                }
            };

            if cancel_token.is_cancelled() {
                yield finished_item(&mut host, state, KernelTermination::Cancelled);
                return;
            }
            state.model_turns = state.model_turns.saturating_add(1);

            let turn = {
                let mut stream = host.model_turn(messages, cancel_token.clone());
                loop {
                    match stream.next().await {
                        Some(KernelModelTurnItem::Event(event)) => {
                            yield KernelItem::Event(event);
                        }
                        Some(KernelModelTurnItem::Finished(turn)) => break turn,
                        Some(KernelModelTurnItem::Cancelled(usage)) => {
                            drop(stream);
                            add_usage(&mut state.usage, &usage);
                            yield finished_item(&mut host, state, KernelTermination::Cancelled);
                            return;
                        }
                        Some(KernelModelTurnItem::Failed(error, usage)) => {
                            drop(stream);
                            add_usage(&mut state.usage, &usage);
                            yield finished_item(
                                &mut host,
                                state,
                                KernelTermination::ModelFailed(error),
                            );
                            return;
                        }
                        None => {
                            drop(stream);
                            yield finished_item(
                                &mut host,
                                state,
                                KernelTermination::IncompleteModelTurn,
                            );
                            return;
                        }
                    }
                }
            };
            add_usage(&mut state.usage, &turn.usage);

            let after_model = tokio::select! {
                biased;
                _ = cancel_token.cancelled() => None,
                result = host.after_model_turn(&mut state, &turn, cancel_token.clone()) => Some(result),
            };
            let Some(after_model) = after_model else {
                yield finished_item(&mut host, state, KernelTermination::Cancelled);
                return;
            };
            match after_model {
                KernelHook::Continue { events, .. } => {
                    for event in events {
                        yield KernelItem::Event(event);
                    }
                }
                KernelHook::Stop {
                    reason,
                    output,
                    events,
                } => {
                    for event in events {
                        yield KernelItem::Event(event);
                    }
                    yield finished_item(
                        &mut host,
                        state,
                        KernelTermination::Extension { reason, output },
                    );
                    return;
                }
            }

            let tool_action = match turn.action.clone() {
                Action::Final { text } => {
                    state.history.push(Message::assistant(text.clone()));
                    let after_final = tokio::select! {
                        biased;
                        _ = cancel_token.cancelled() => None,
                        result = host.after_final(&mut state, &text, cancel_token.clone()) => Some(result),
                    };
                    let Some(after_final) = after_final else {
                        yield finished_item(&mut host, state, KernelTermination::Cancelled);
                        return;
                    };
                    match after_final {
                        KernelHook::Continue { value, events } => {
                            for event in events {
                                yield KernelItem::Event(event);
                            }
                            match value {
                                KernelFinalAction::Complete => {
                                    let next_action = {
                                        let mut checks = host.completion_checks(
                                            &mut state,
                                            cancel_token.clone(),
                                        );
                                        loop {
                                            match checks.next().await {
                                                Some(KernelToolTurnItem::Event(event)) => {
                                                    yield KernelItem::Event(event);
                                                }
                                                Some(KernelToolTurnItem::Cancelled) => {
                                                    drop(checks);
                                                    yield finished_item(
                                                        &mut host,
                                                        state,
                                                        KernelTermination::Cancelled,
                                                    );
                                                    return;
                                                }
                                                Some(KernelToolTurnItem::Finished(action)) => {
                                                    break Some(action);
                                                }
                                                None => break None,
                                            }
                                        }
                                    };
                                    if matches!(next_action, Some(KernelFinalAction::Continue)) {
                                        continue;
                                    }
                                    yield finished_item(
                                        &mut host,
                                        state,
                                        KernelTermination::Final { output: text },
                                    );
                                    return;
                                }
                                KernelFinalAction::Continue => continue,
                            }
                        }
                        KernelHook::Stop {
                            reason,
                            output,
                            events,
                        } => {
                            for event in events {
                                yield KernelItem::Event(event);
                            }
                            yield finished_item(
                                &mut host,
                                state,
                                KernelTermination::Extension { reason, output },
                            );
                            return;
                        }
                    }
                }
                Action::Malformed { reason } => {
                    if limits
                        .max_repairs
                        .is_some_and(|limit| state.repairs >= limit)
                    {
                        yield finished_item(&mut host, state, KernelTermination::RepairLimit);
                        return;
                    }
                    state.repairs = state.repairs.saturating_add(1);
                    state
                        .history
                        .push(Message::assistant(turn.full_response.clone()));
                    state
                        .history
                        .push(Message::user(host.malformed_retry_message(&reason)));
                    continue;
                }
                Action::ToolCall {
                    call_id,
                    tool_use_id,
                    name,
                    args,
                } => KernelToolAction::Call(ToolCallAction {
                        call_id,
                        tool_use_id,
                        name,
                        args,
                    }),
                Action::ToolBatch { calls } => KernelToolAction::Batch(calls),
            };

            if turn.stop_reason == rove_models::StopReason::MaxTokens {
                let reason = "Tool request truncated at the output limit. Reissue complete calls in smaller batches.";
                let (events, history) = skipped_tools::<H>(&tool_action, &turn, reason);
                state.history.extend(history);
                for event in events { yield KernelItem::Event(event); }
                if truncated_tool_retries >= 2 {
                    yield finished_item(&mut host, state, KernelTermination::RepairLimit);
                    return;
                }
                truncated_tool_retries += 1;
                continue;
            }
            let call_count = host.tool_call_cost(&tool_action).max(tool_action.call_count());
            if limits
                .max_tool_calls
                .is_some_and(|limit| state.tool_calls.saturating_add(call_count) > limit)
            {
                let (events, history) = skipped_tools::<H>(&tool_action, &turn, "Tool call limit reached");
                state.history.extend(history);
                for event in events { yield KernelItem::Event(event); }
                yield finished_item(&mut host, state, KernelTermination::ToolCallLimit);
                return;
            }
            // Reserve an entire batch before dispatch so a limit can never
            // leave half of a model-requested batch executed.
            if host.shared_tool_budget().is_some_and(|budget| !budget.try_reserve(call_count)) {
                let (events, history) = skipped_tools::<H>(&tool_action, &turn, "Shared tool call limit reached");
                state.history.extend(history);
                for event in events { yield KernelItem::Event(event); }
                yield finished_item(&mut host, state, KernelTermination::ToolCallLimit);
                return;
            }
            state.tool_calls = state.tool_calls.saturating_add(call_count);

            let mut dispatched = None;
            let outcome = {
                let mut tool_stream = host.tool_turn(tool_action, cancel_token.clone());
                loop {
                    match tool_stream.next().await {
                        Some(KernelToolTurnItem::Event(event)) => {
                            if let Some(started) = H::tool_dispatch(&event) {
                                *dispatched.get_or_insert(0u32) += u32::from(started);
                            }
                            // Approval and input events must be forwarded while
                            // execution is waiting so an interface can resolve
                            // the corresponding live channel.
                            yield KernelItem::Event(event);
                        }
                        Some(KernelToolTurnItem::Finished(outcome)) => break outcome,
                        Some(KernelToolTurnItem::Cancelled) => {
                            drop(tool_stream);
                            let unexecuted = call_count.saturating_sub(dispatched.unwrap_or(0));
                            if unexecuted > 0 {
                                state.tool_calls = state.tool_calls.saturating_sub(unexecuted);
                                if let Some(budget) = host.shared_tool_budget() {
                                    budget.release_unexecuted(unexecuted);
                                }
                            }
                            yield finished_item(
                                &mut host,
                                state,
                                KernelTermination::Cancelled,
                            );
                            return;
                        }
                        None => {
                            drop(tool_stream);
                            yield finished_item(
                                &mut host,
                                state,
                                KernelTermination::IncompleteToolTurn,
                            );
                            return;
                        }
                    }
                }
            };

            if let Some(count) = dispatched {
                let unused = call_count.saturating_sub(count);
                state.tool_calls = state.tool_calls.saturating_sub(unused);
                if let Some(budget) = host.shared_tool_budget() { budget.release_unexecuted(unused); }
            }
            state
                .history
                .extend(host.tool_history(&turn.full_response, &outcome));
            let after_tool = tokio::select! {
                biased;
                _ = cancel_token.cancelled() => None,
                result = host.after_tool_turn(&mut state, &outcome, cancel_token.clone()) => Some(result),
            };
            let Some(after_tool) = after_tool else {
                yield finished_item(&mut host, state, KernelTermination::Cancelled);
                return;
            };
            match after_tool {
                KernelHook::Continue { events, .. } => {
                    for event in events {
                        yield KernelItem::Event(event);
                    }
                }
                KernelHook::Stop {
                    reason,
                    output,
                    events,
                } => {
                    for event in events {
                        yield KernelItem::Event(event);
                    }
                    yield finished_item(
                        &mut host,
                        state,
                        KernelTermination::Extension { reason, output },
                    );
                    return;
                }
            }
        }
    })
}

fn skipped_tools<H: AgentKernelHost>(
    action: &KernelToolAction,
    turn: &ModelTurn,
    reason: &str,
) -> (Vec<H::Event>, Vec<Message>) {
    let calls = match action {
        KernelToolAction::Call(call) => std::slice::from_ref(call),
        KernelToolAction::Batch(calls) => calls.as_slice(),
    };
    let mut history = vec![Message::assistant_with_tool_calls(
        turn.full_response.clone(),
        turn.tool_calls.clone(),
    )];
    let mut events = Vec::new();
    for call in calls {
        events.extend(H::skipped_tool_event(call, reason));
        history.push(Message::tool_with_status(
            format!("Error: {reason}"),
            call.tool_use_id.clone(),
            rove_models::InternalCallId::new(call.call_id.to_string()).ok(),
            Some(call.name.clone()),
            rove_models::ToolResultStatus::Error,
        ));
    }
    (events, history)
}

fn finished_item<H: AgentKernelHost>(
    host: &mut H,
    state: KernelState,
    termination: KernelTermination<H::Stop>,
) -> KernelItem<H::Event, H::Stop, H::Output> {
    let extension = host.finish_output(&state);
    KernelItem::Finished(KernelResult {
        termination,
        state,
        extension,
    })
}

fn add_usage(total: &mut Usage, current: &Usage) {
    total.accumulate(current);
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::CallId;
    use rove_models::{AssistantTurn, StopReason, ToolCallRef};

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum TestEvent {
        Dispatched(String),
        Skipped(String),
        CheckRan(String),
    }

    struct StubHost {
        turns: VecDeque<ModelTurn>,
        tool_stream_items: Vec<Vec<KernelToolTurnItem<TestEvent, ()>>>,
        completion_check_items: VecDeque<Vec<KernelToolTurnItem<TestEvent, KernelFinalAction>>>,
        shared_budget: Option<SharedToolBudget>,
        executed_tools: u32,
    }

    impl StubHost {
        fn new(turns: Vec<ModelTurn>) -> Self {
            Self {
                turns: turns.into(),
                tool_stream_items: Vec::new(),
                completion_check_items: VecDeque::new(),
                shared_budget: None,
                executed_tools: 0,
            }
        }
    }

    impl AgentKernelHost for StubHost {
        type Event = TestEvent;
        type Stop = ();
        type ToolOutcome = ();
        type Output = u32;

        fn before_model_turn<'a>(
            &'a mut self,
            state: &'a mut KernelState,
            _cancel_token: CancellationToken,
        ) -> BoxStream<'a, KernelBeforeModelTurnItem<Self::Event, Self::Stop>> {
            let messages = state.history.clone();
            Box::pin(futures::stream::once(async move {
                KernelBeforeModelTurnItem::Ready(messages)
            }))
        }

        fn model_turn<'a>(
            &'a mut self,
            _messages: Vec<Message>,
            _cancel_token: CancellationToken,
        ) -> BoxStream<'a, KernelModelTurnItem<Self::Event>> {
            let turn = self.turns.pop_front().expect("unexpected model turn");
            Box::pin(futures::stream::once(async move {
                KernelModelTurnItem::Finished(turn)
            }))
        }

        fn after_model_turn<'a>(
            &'a mut self,
            _state: &'a mut KernelState,
            _turn: &'a ModelTurn,
            _cancel_token: CancellationToken,
        ) -> BoxFuture<'a, KernelHook<(), Self::Event, Self::Stop>> {
            Box::pin(async { KernelHook::continue_with(()) })
        }

        fn skipped_tool_event(call: &ToolCallAction, _reason: &str) -> Option<Self::Event> {
            Some(TestEvent::Skipped(call.name.clone()))
        }

        fn tool_dispatch(event: &Self::Event) -> Option<bool> {
            matches!(event, TestEvent::Dispatched(_)).then_some(true)
        }

        fn shared_tool_budget(&self) -> Option<&SharedToolBudget> {
            self.shared_budget.as_ref()
        }

        fn tool_turn<'a>(
            &'a mut self,
            _action: KernelToolAction,
            _cancel_token: CancellationToken,
        ) -> BoxStream<'a, KernelToolTurnItem<Self::Event, Self::ToolOutcome>> {
            self.executed_tools += 1;
            let items = if self.tool_stream_items.is_empty() {
                vec![KernelToolTurnItem::Finished(())]
            } else {
                self.tool_stream_items.remove(0)
            };
            Box::pin(futures::stream::iter(items))
        }

        fn tool_history(
            &mut self,
            _full_response: &str,
            _outcome: &Self::ToolOutcome,
        ) -> Vec<Message> {
            Vec::new()
        }

        fn after_tool_turn<'a>(
            &'a mut self,
            _state: &'a mut KernelState,
            _outcome: &'a Self::ToolOutcome,
            _cancel_token: CancellationToken,
        ) -> BoxFuture<'a, KernelHook<(), Self::Event, Self::Stop>> {
            Box::pin(async { KernelHook::continue_with(()) })
        }

        fn after_final<'a>(
            &'a mut self,
            _state: &'a mut KernelState,
            _output: &'a str,
            _cancel_token: CancellationToken,
        ) -> BoxFuture<'a, KernelHook<KernelFinalAction, Self::Event, Self::Stop>> {
            Box::pin(async { KernelHook::continue_with(KernelFinalAction::Complete) })
        }

        fn completion_checks<'a>(
            &'a mut self,
            _state: &'a mut KernelState,
            _cancel_token: CancellationToken,
        ) -> BoxStream<'a, KernelToolTurnItem<Self::Event, KernelFinalAction>> {
            let items = self.completion_check_items.pop_front().unwrap_or_default();
            Box::pin(futures::stream::iter(items))
        }

        fn finish_output(&mut self, _state: &KernelState) -> Self::Output {
            self.executed_tools
        }
    }

    fn truncated_tool_turn(name: &str) -> ModelTurn {
        let call_id = CallId::new();
        ModelTurn {
            full_response: String::new(),
            action: Action::ToolCall {
                call_id,
                tool_use_id: Some("tu-1".to_string()),
                name: name.to_string(),
                args: serde_json::json!({}),
            },
            usage: Usage::default(),
            tool_calls: vec![ToolCallRef {
                id: "tu-1".to_string(),
                name: name.to_string(),
                args: serde_json::json!({}),
            }],
            assistant_turn: Box::new(AssistantTurn::default()),
            stop_reason: StopReason::MaxTokens,
        }
    }

    fn final_turn(text: &str) -> ModelTurn {
        ModelTurn {
            full_response: text.to_string(),
            action: Action::Final {
                text: text.to_string(),
            },
            usage: Usage::default(),
            tool_calls: Vec::new(),
            assistant_turn: Box::new(AssistantTurn::default()),
            stop_reason: StopReason::EndTurn,
        }
    }

    #[tokio::test]
    async fn max_tokens_tool_calls_allow_two_retries_without_charging_repairs() {
        let host = StubHost::new(vec![
            truncated_tool_turn("read_file"),
            truncated_tool_turn("read_file"),
            truncated_tool_turn("read_file"),
        ]);
        let limits = KernelLimits {
            max_repairs: Some(1),
            ..KernelLimits::default()
        };
        let items: Vec<_> = run_agent_kernel(
            host,
            KernelState::new(vec![Message::user("hi")]),
            limits,
            CancellationToken::new(),
        )
        .collect()
        .await;

        let skipped_count = items
            .iter()
            .filter(|item| matches!(item, KernelItem::Event(TestEvent::Skipped(_))))
            .count();
        assert_eq!(skipped_count, 3);

        let finished = items
            .into_iter()
            .find_map(|item| match item {
                KernelItem::Finished(result) => Some(result),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            finished.termination,
            KernelTermination::RepairLimit
        ));
        assert_eq!(finished.state.model_turns, 3);
        assert_eq!(finished.state.repairs, 0);
        assert_eq!(finished.extension, 0);
    }

    #[tokio::test]
    async fn cancelled_tool_turn_refunds_unexecuted_reserved_tool_calls() {
        let calls = (0..3)
            .map(|idx| ToolCallAction {
                call_id: CallId::new(),
                tool_use_id: Some(format!("tu-{idx}")),
                name: format!("tool_{idx}"),
                args: serde_json::json!({}),
            })
            .collect();
        let turn = ModelTurn {
            full_response: String::new(),
            action: Action::ToolBatch { calls },
            usage: Usage::default(),
            tool_calls: Vec::new(),
            assistant_turn: Box::new(AssistantTurn::default()),
            stop_reason: StopReason::ToolUse,
        };
        let shared = SharedToolBudget::new(Some(10));
        let mut host = StubHost::new(vec![turn]);
        host.shared_budget = Some(shared.clone());
        host.tool_stream_items.push(vec![
            KernelToolTurnItem::Event(TestEvent::Dispatched("tool_0".to_string())),
            KernelToolTurnItem::Cancelled,
        ]);

        let items: Vec<_> = run_agent_kernel(
            host,
            KernelState::new(vec![Message::user("run batch")]),
            KernelLimits::default(),
            CancellationToken::new(),
        )
        .collect()
        .await;

        let finished = items
            .into_iter()
            .find_map(|item| match item {
                KernelItem::Finished(result) => Some(result),
                _ => None,
            })
            .unwrap();
        assert!(matches!(finished.termination, KernelTermination::Cancelled));
        assert_eq!(finished.state.tool_calls, 1);
        assert_eq!(shared.consumed(), 1);
    }

    #[tokio::test]
    async fn completion_checks_can_continue_then_complete() {
        let mut host = StubHost::new(vec![final_turn("draft 1"), final_turn("final answer")]);
        host.completion_check_items.push_back(vec![
            KernelToolTurnItem::Event(TestEvent::CheckRan("stop-hook-continue".to_string())),
            KernelToolTurnItem::Finished(KernelFinalAction::Continue),
        ]);
        host.completion_check_items.push_back(vec![
            KernelToolTurnItem::Event(TestEvent::CheckRan("stop-hook-pass".to_string())),
            KernelToolTurnItem::Finished(KernelFinalAction::Complete),
        ]);

        let items: Vec<_> = run_agent_kernel(
            host,
            KernelState::new(vec![Message::user("go")]),
            KernelLimits::default(),
            CancellationToken::new(),
        )
        .collect()
        .await;

        let checks: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                KernelItem::Event(TestEvent::CheckRan(label)) => Some(label.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(checks, vec!["stop-hook-continue", "stop-hook-pass"]);

        let finished = items
            .into_iter()
            .find_map(|item| match item {
                KernelItem::Finished(result) => Some(result),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            finished.termination,
            KernelTermination::Final { ref output } if output == "final answer"
        ));
        assert_eq!(finished.state.model_turns, 2);
    }
}
