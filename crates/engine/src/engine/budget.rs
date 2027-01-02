//! Shared run-level budget ledger and dual-track active/wall time tracking.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use rove_core::{CallId, ToolExecutionStatus};
use rove_foundation::events::StreamEvent;
use rove_foundation::execution::{
    ExecutionBudgetDimension, ExecutionBudgetLimits, ExecutionBudgetUsage,
};
use rove_foundation::types::Usage;

const MAX_SLEEP_SLICE_MS: u64 = 86_400_000;

/// Thread-safe, cross-subagent execution budget shared across a run and its
/// inline delegated children.
#[derive(Clone, Debug)]
pub(crate) struct SharedRunBudget(Arc<Inner>);

/// RAII guard pausing active execution timing while waiting on user input,
/// tool approval, or plan review.
#[derive(Debug)]
pub(crate) struct UserWait(SharedRunBudget);

#[derive(Debug)]
struct Inner {
    limits: ExecutionBudgetLimits,
    baseline: ExecutionBudgetUsage,
    start: Instant,
    state: Mutex<State>,
    changed: Notify,
}

#[derive(Debug)]
struct State {
    usage: ExecutionBudgetUsage,
    wait_start: Option<Instant>,
    waits: usize,
    waited: Duration,
    hook_call_ids: HashSet<CallId>,
}

impl Default for SharedRunBudget {
    fn default() -> Self {
        Self::new(
            ExecutionBudgetLimits::default(),
            ExecutionBudgetUsage::default(),
        )
    }
}

impl SharedRunBudget {
    pub(crate) fn new(limits: ExecutionBudgetLimits, baseline: ExecutionBudgetUsage) -> Self {
        let state = State {
            usage: baseline.clone(),
            wait_start: None,
            waits: 0,
            waited: Duration::ZERO,
            hook_call_ids: HashSet::new(),
        };
        Self(Arc::new(Inner {
            limits,
            baseline,
            start: Instant::now(),
            state: Mutex::new(state),
            changed: Notify::new(),
        }))
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn snapshot_locked(&self, state: &State) -> ExecutionBudgetUsage {
        let now = Instant::now();
        let wall = now.saturating_duration_since(self.0.start);
        let current_wait = state.wait_start.map_or(Duration::ZERO, |started| {
            now.saturating_duration_since(started)
        });
        let total_wait = state.waited.saturating_add(current_wait).min(wall);
        let active = wall.saturating_sub(total_wait);

        let mut usage = state.usage.clone();
        usage.wall_time_ms = self
            .0
            .baseline
            .wall_time_ms
            .saturating_add(u64::try_from(wall.as_millis()).unwrap_or(u64::MAX));
        usage.user_wait_ms = self
            .0
            .baseline
            .user_wait_ms
            .saturating_add(u64::try_from(total_wait.as_millis()).unwrap_or(u64::MAX));
        usage.active_execution_ms = self
            .0
            .baseline
            .active_execution_ms
            .saturating_add(u64::try_from(active.as_millis()).unwrap_or(u64::MAX));
        usage
    }

    pub(crate) fn waiting(&self) -> UserWait {
        {
            let mut state = self.lock_state();
            state.waits = state.waits.saturating_add(1);
            if state.wait_start.is_none() {
                state.wait_start = Some(Instant::now());
            }
        }
        self.0.changed.notify_waiters();
        UserWait(self.clone())
    }

    pub(crate) fn snapshot(&self) -> ExecutionBudgetUsage {
        let state = self.lock_state();
        self.snapshot_locked(&state)
    }

    pub(crate) fn limits(&self) -> ExecutionBudgetLimits {
        self.0.limits.clone()
    }

    pub(crate) async fn active_deadline(&self) -> u64 {
        let Some(limit) = self.0.limits.max_active_time_ms else {
            return std::future::pending().await;
        };
        loop {
            // Register and enable the waiter before inspecting state so no
            // concurrent UserWait start/drop notification can be lost.
            let notified = self.0.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let (used, waiting) = {
                let state = self.lock_state();
                let usage = self.snapshot_locked(&state);
                (usage.active_execution_ms, state.waits > 0)
            };
            if used >= limit {
                return limit;
            }
            let remaining_ms = limit.saturating_sub(used).min(MAX_SLEEP_SLICE_MS);
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep(Duration::from_millis(remaining_ms)), if !waiting => {}
            }
        }
    }

    pub(crate) fn check_available(&self) -> Result<(), ExecutionBudgetDimension> {
        let state = self.lock_state();
        self.check_available_locked(&state)
    }

    pub(crate) fn available(&self) -> bool {
        self.check_available().is_ok()
    }

    fn check_available_locked(&self, state: &State) -> Result<(), ExecutionBudgetDimension> {
        let live = self.snapshot_locked(state);
        if self
            .0
            .limits
            .max_model_turns
            .is_some_and(|limit| live.model_turns >= limit)
        {
            return Err(ExecutionBudgetDimension::ModelTurns);
        }
        if self
            .0
            .limits
            .max_total_tokens
            .is_some_and(|limit| live.total_tokens >= limit)
        {
            return Err(ExecutionBudgetDimension::TotalTokens);
        }
        if self
            .0
            .limits
            .max_active_time_ms
            .is_some_and(|limit| live.active_execution_ms >= limit)
        {
            return Err(ExecutionBudgetDimension::ActiveTime);
        }
        if self
            .0
            .limits
            .max_wall_time_ms
            .is_some_and(|limit| live.wall_time_ms >= limit)
        {
            return Err(ExecutionBudgetDimension::WallTime);
        }
        Ok(())
    }

    pub(crate) fn reserve(
        &self,
        child: bool,
        compaction: bool,
    ) -> Result<(), ExecutionBudgetDimension> {
        let mut state = self.lock_state();
        if compaction {
            let live = self.snapshot_locked(&state);
            if self
                .0
                .limits
                .max_total_tokens
                .is_some_and(|limit| live.total_tokens >= limit)
            {
                return Err(ExecutionBudgetDimension::TotalTokens);
            }
            if self
                .0
                .limits
                .max_active_time_ms
                .is_some_and(|limit| live.active_execution_ms >= limit)
            {
                return Err(ExecutionBudgetDimension::ActiveTime);
            }
            if self
                .0
                .limits
                .max_wall_time_ms
                .is_some_and(|limit| live.wall_time_ms >= limit)
            {
                return Err(ExecutionBudgetDimension::WallTime);
            }
            state.usage.model_attempts = state.usage.model_attempts.saturating_add(1);
            state.usage.compaction_turns = state.usage.compaction_turns.saturating_add(1);
            return Ok(());
        }
        self.check_available_locked(&state)?;
        state.usage.model_turns = state.usage.model_turns.saturating_add(1);
        state.usage.model_attempts = state.usage.model_attempts.saturating_add(1);
        state.usage.subagent_turns = state.usage.subagent_turns.saturating_add(u32::from(child));
        Ok(())
    }

    pub(crate) fn charge(&self, usage: &Usage) {
        let mut state = self.lock_state();
        state.usage.accumulate_tokens(usage);
        if usage.total_tokens == 0 && usage.prompt_tokens == 0 && usage.completion_tokens == 0 {
            state.usage.usage_incomplete = true;
        }
        if self.0.limits.max_cost_microunits.is_some() {
            state.usage.cost_unknown = true;
        }
    }

    pub(crate) fn record_requested_tools(&self, count: u32) {
        let mut state = self.lock_state();
        state.usage.requested_tool_calls = state.usage.requested_tool_calls.saturating_add(count);
    }

    pub(crate) fn observe(&self, mut event: &StreamEvent) {
        while let StreamEvent::SubagentEvent { event: inner, .. } = event {
            event = inner.as_ref();
        }
        let mut state = self.lock_state();
        match event {
            StreamEvent::ProviderRetry { .. } => {
                state.usage.model_attempts = state.usage.model_attempts.saturating_add(1);
            }
            StreamEvent::ToolCallStarted { hook, call_id, .. } => {
                if hook.is_some() {
                    state.hook_call_ids.insert(*call_id);
                } else {
                    state.usage.dispatched_tool_calls =
                        state.usage.dispatched_tool_calls.saturating_add(1);
                }
            }
            StreamEvent::ToolCallSkipped { hook, .. } => {
                if hook.is_none() {
                    state.usage.skipped_tool_calls =
                        state.usage.skipped_tool_calls.saturating_add(1);
                }
            }
            StreamEvent::ToolCallCompleted { call_id, result } => {
                if state.hook_call_ids.remove(call_id) {
                    return;
                }
                if result.metadata.status == ToolExecutionStatus::Ok {
                    state.usage.succeeded_tool_calls =
                        state.usage.succeeded_tool_calls.saturating_add(1);
                } else {
                    state.usage.failed_tool_calls = state.usage.failed_tool_calls.saturating_add(1);
                }
            }
            StreamEvent::ToolCallFailed { call_id, .. } => {
                if !state.hook_call_ids.remove(call_id) {
                    state.usage.failed_tool_calls = state.usage.failed_tool_calls.saturating_add(1);
                }
            }
            _ => {}
        }
    }
}

impl Drop for UserWait {
    fn drop(&mut self) {
        {
            let mut state = self.0.lock_state();
            state.waits = state.waits.saturating_sub(1);
            if state.waits == 0
                && let Some(wait_start) = state.wait_start.take()
            {
                state.waited = state.waited.saturating_add(wait_start.elapsed());
            }
        }
        self.0.0.changed.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::SharedRunBudget;
    use rove_core::{CallId, ToolError, ToolExecutionMetadata, ToolExecutionStatus, ToolResult};
    use rove_foundation::events::{
        CommandHookInvocation, CommandHookPhase, StreamEvent, ToolSkipStatus,
    };
    use rove_foundation::execution::{
        ExecutionBudgetDimension, ExecutionBudgetLimits, ExecutionBudgetUsage,
    };
    use rove_foundation::types::Usage;
    use std::time::Duration;

    #[test]
    fn parent_and_child_share_reservations_and_token_charges() {
        let baseline = ExecutionBudgetUsage {
            model_turns: 1,
            model_attempts: 1,
            total_tokens: 50,
            ..ExecutionBudgetUsage::default()
        };
        let limits = ExecutionBudgetLimits {
            max_model_turns: Some(3),
            max_total_tokens: Some(500),
            ..ExecutionBudgetLimits::default()
        };
        let parent = SharedRunBudget::new(limits, baseline);
        let child = parent.clone();

        parent.reserve(false, false).unwrap();
        child.reserve(true, false).unwrap();
        parent.reserve(false, true).unwrap();

        child.charge(&Usage {
            prompt_tokens: 80,
            completion_tokens: 20,
            total_tokens: 100,
            ..Usage::default()
        });

        let snap = parent.snapshot();
        assert_eq!(snap.model_turns, 3);
        assert_eq!(snap.model_attempts, 4);
        assert_eq!(snap.subagent_turns, 1);
        assert_eq!(snap.compaction_turns, 1);
        assert_eq!(snap.total_tokens, 150);
        assert!(!snap.usage_incomplete);
        assert!(!snap.cost_unknown);
        assert!(!parent.available());
        assert_eq!(
            child.reserve(true, false),
            Err(ExecutionBudgetDimension::ModelTurns)
        );
    }

    #[tokio::test]
    async fn user_wait_pauses_active_deadline_across_concurrent_waiters() {
        let limits = ExecutionBudgetLimits {
            max_active_time_ms: Some(70),
            ..ExecutionBudgetLimits::default()
        };
        let budget = SharedRunBudget::new(limits, ExecutionBudgetUsage::default());

        let wait_a = budget.waiting();
        let wait_b = budget.waiting();

        let deadline = tokio::spawn({
            let budget = budget.clone();
            async move { budget.active_deadline().await }
        });

        // Hold both waits longer than max_active_time_ms; deadline must stay pending.
        tokio::time::sleep(Duration::from_millis(60)).await;
        drop(wait_a);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            !deadline.is_finished(),
            "active_deadline must stay paused while wait_b is still active"
        );

        drop(wait_b);
        let limit = tokio::time::timeout(Duration::from_secs(2), deadline)
            .await
            .expect("active_deadline should complete once waits drop")
            .unwrap();
        assert_eq!(limit, 70);

        let snap = budget.snapshot();
        assert!(snap.user_wait_ms >= 90);
        assert!(snap.active_execution_ms >= 70);
    }

    #[test]
    fn exact_exhaustion_dimensions_for_turns_tokens_active_time_and_wall_time() {
        let turns_budget = SharedRunBudget::new(
            ExecutionBudgetLimits {
                max_model_turns: Some(1),
                ..ExecutionBudgetLimits::default()
            },
            ExecutionBudgetUsage::default(),
        );
        assert!(turns_budget.reserve(false, false).is_ok());
        assert_eq!(
            turns_budget.reserve(false, false),
            Err(ExecutionBudgetDimension::ModelTurns)
        );
        assert!(!turns_budget.available());

        let tokens_budget = SharedRunBudget::new(
            ExecutionBudgetLimits {
                max_total_tokens: Some(100),
                ..ExecutionBudgetLimits::default()
            },
            ExecutionBudgetUsage::default(),
        );
        tokens_budget.charge(&Usage {
            prompt_tokens: 60,
            completion_tokens: 40,
            total_tokens: 100,
            ..Usage::default()
        });
        assert_eq!(
            tokens_budget.reserve(false, false),
            Err(ExecutionBudgetDimension::TotalTokens)
        );
        assert!(!tokens_budget.available());

        let active_budget = SharedRunBudget::new(
            ExecutionBudgetLimits {
                max_active_time_ms: Some(100),
                ..ExecutionBudgetLimits::default()
            },
            ExecutionBudgetUsage {
                active_execution_ms: 100,
                ..ExecutionBudgetUsage::default()
            },
        );
        assert_eq!(
            active_budget.reserve(false, false),
            Err(ExecutionBudgetDimension::ActiveTime)
        );
        assert!(!active_budget.available());

        let wall_budget = SharedRunBudget::new(
            ExecutionBudgetLimits {
                max_wall_time_ms: Some(100),
                ..ExecutionBudgetLimits::default()
            },
            ExecutionBudgetUsage {
                wall_time_ms: 100,
                ..ExecutionBudgetUsage::default()
            },
        );
        assert_eq!(
            wall_budget.reserve(false, false),
            Err(ExecutionBudgetDimension::WallTime)
        );
        assert!(!wall_budget.available());
    }

    #[test]
    fn hook_calls_excluded_from_tool_stats_and_retries_increment_attempts() {
        let budget = SharedRunBudget::default();
        budget.record_requested_tools(3);

        let parent_call = CallId::new();
        let hook_ok_call = CallId::new();
        let hook_fail_call = CallId::new();
        let tool_ok_call = CallId::new();
        let tool_err_call = CallId::new();
        let tool_fail_call = CallId::new();

        // Hook start + completed must not affect tool counters.
        budget.observe(&StreamEvent::ToolCallStarted {
            hook: Some(CommandHookInvocation {
                parent_call_id: parent_call,
                phase: CommandHookPhase::PreTool,
            }),
            call_id: hook_ok_call,
            tool_use_id: None,
            name: "run_shell".into(),
            args: serde_json::json!({"command": "echo ok"}),
        });
        budget.observe(&StreamEvent::ToolCallCompleted {
            call_id: hook_ok_call,
            result: ToolResult {
                call_id: hook_ok_call,
                output: "ok".into(),
                mutations: Vec::new(),
                metadata: ToolExecutionMetadata {
                    status: ToolExecutionStatus::Ok,
                    ..ToolExecutionMetadata::default()
                },
                envelope: None,
            },
        });

        // Hook skipped + hook failed must not affect tool counters.
        budget.observe(&StreamEvent::ToolCallSkipped {
            call_id: CallId::new(),
            tool_use_id: None,
            name: "run_shell".into(),
            reason: "blocked".into(),
            status: ToolSkipStatus::Blocked,
            hook: Some(CommandHookInvocation {
                parent_call_id: parent_call,
                phase: CommandHookPhase::PostTool,
            }),
        });
        budget.observe(&StreamEvent::ToolCallStarted {
            hook: Some(CommandHookInvocation {
                parent_call_id: parent_call,
                phase: CommandHookPhase::Stop,
            }),
            call_id: hook_fail_call,
            tool_use_id: None,
            name: "run_shell".into(),
            args: serde_json::json!({"command": "false"}),
        });
        budget.observe(&StreamEvent::ToolCallFailed {
            call_id: hook_fail_call,
            error: ToolError::ExecutionFailed {
                reason: "boom".into(),
            },
            metadata: ToolExecutionMetadata::default(),
        });

        // Real tool calls (including nested SubagentEvent) are counted accurately.
        budget.observe(&StreamEvent::ToolCallStarted {
            hook: None,
            call_id: tool_ok_call,
            tool_use_id: None,
            name: "read_file".into(),
            args: serde_json::json!({"path": "a.rs"}),
        });
        budget.observe(&StreamEvent::ToolCallCompleted {
            call_id: tool_ok_call,
            result: ToolResult {
                call_id: tool_ok_call,
                output: "content".into(),
                mutations: Vec::new(),
                metadata: ToolExecutionMetadata {
                    status: ToolExecutionStatus::Ok,
                    ..ToolExecutionMetadata::default()
                },
                envelope: None,
            },
        });
        budget.observe(&StreamEvent::SubagentEvent {
            parent_call_id: parent_call,
            event: Box::new(StreamEvent::ToolCallStarted {
                hook: None,
                call_id: tool_err_call,
                tool_use_id: None,
                name: "edit_file".into(),
                args: serde_json::json!({}),
            }),
        });
        budget.observe(&StreamEvent::SubagentEvent {
            parent_call_id: parent_call,
            event: Box::new(StreamEvent::ToolCallCompleted {
                call_id: tool_err_call,
                result: ToolResult {
                    call_id: tool_err_call,
                    output: "partial".into(),
                    mutations: Vec::new(),
                    metadata: ToolExecutionMetadata {
                        status: ToolExecutionStatus::Error,
                        ..ToolExecutionMetadata::default()
                    },
                    envelope: None,
                },
            }),
        });
        budget.observe(&StreamEvent::ToolCallStarted {
            hook: None,
            call_id: tool_fail_call,
            tool_use_id: None,
            name: "write_file".into(),
            args: serde_json::json!({}),
        });
        budget.observe(&StreamEvent::ToolCallFailed {
            call_id: tool_fail_call,
            error: ToolError::PermissionDenied {
                reason: "denied".into(),
            },
            metadata: ToolExecutionMetadata::default(),
        });
        budget.observe(&StreamEvent::ToolCallSkipped {
            call_id: CallId::new(),
            tool_use_id: None,
            name: "write_file".into(),
            reason: "rejected".into(),
            status: ToolSkipStatus::Rejected,
            hook: None,
        });

        // ProviderRetry increments model_attempts (including from subagents).
        budget.observe(&StreamEvent::ProviderRetry {
            attempt: 2,
            max_attempts: 4,
            delay_ms: 10,
            reason: "rate_limited".into(),
            phase: "model_call".into(),
        });
        budget.observe(&StreamEvent::SubagentEvent {
            parent_call_id: parent_call,
            event: Box::new(StreamEvent::ProviderRetry {
                attempt: 2,
                max_attempts: 4,
                delay_ms: 10,
                reason: "transient:reset".into(),
                phase: "model_call".into(),
            }),
        });

        let snap = budget.snapshot();
        assert_eq!(snap.requested_tool_calls, 3);
        assert_eq!(snap.dispatched_tool_calls, 3);
        assert_eq!(snap.skipped_tool_calls, 1);
        assert_eq!(snap.succeeded_tool_calls, 1);
        assert_eq!(snap.failed_tool_calls, 2);
        assert_eq!(snap.model_attempts, 2);
    }

    #[test]
    fn zero_usage_marks_incomplete_and_cost_limit_marks_unknown() {
        let budget = SharedRunBudget::new(
            ExecutionBudgetLimits {
                max_cost_microunits: Some(10_000),
                ..ExecutionBudgetLimits::default()
            },
            ExecutionBudgetUsage::default(),
        );
        budget.charge(&Usage::default());
        let snap = budget.snapshot();
        assert!(snap.usage_incomplete);
        assert!(snap.cost_unknown);
    }
}
