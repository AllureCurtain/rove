//! Product transcript and Job SSE share one ordered projection. Only the live
//! job snapshot can supply actions, never an approval in the transcript.
use crate::generated::{
    JobStateResponse, JobStreamEvent, PendingInputResponse, PlanApprovalAction,
    ProductTranscriptPartialReasonCode as Reason, ProductTranscriptResponse,
    ProductTranscriptStatus, StreamEvent, TerminationReason,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Notice,
}

#[derive(PartialEq, Eq)]
pub struct Row {
    pub role: Role,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PlanModeOption {
    pub mode: &'static str,
    pub label: &'static str,
}

pub struct Gate {
    pub id: String,
    pub route: &'static str,
    pub details: String,
    pub accept: Option<&'static str>,
    pub accept_mode: Option<&'static str>,
    pub offered_modes: Vec<PlanModeOption>,
    pub revise: bool,
    pub end_discussion: bool,
    pub reject: bool,
}

pub struct Turn {
    pub ordinal: u64,
    pub run: String,
    pub job: String,
    pub rows: Vec<Row>,
    pub cursor: u64,
    pub claimed: Vec<String>,
    pub status: &'static str,
    pub plan_mode: bool,
    rejected: bool,
    streaming: bool,
    finished: bool,
}

impl Turn {
    fn push(&mut self, role: Role, text: String) {
        self.rows.push(Row { role, text });
    }

    fn push_notice(&mut self, text: String) {
        if self.streaming {
            // Keep the provisional streaming assistant row at the tail so
            // subsequent LlmChunk / LlmMessage events still target it.
            let index = self.rows.len().saturating_sub(1);
            self.rows.insert(
                index,
                Row {
                    role: Role::Notice,
                    text,
                },
            );
        } else {
            self.push(Role::Notice, text);
        }
    }

    fn project(&mut self, event: StreamEvent) {
        match event {
            StreamEvent::RunStarted { user_message, .. } => self.push(Role::User, user_message),
            StreamEvent::MessageClaimedSuccessor { id }
            | StreamEvent::MessageAppliedCurrentRun { id, .. } => self.claimed.push(id),
            StreamEvent::PlanModeUpdated { state } => {
                let Some(active) = state.active else {
                    return;
                };
                let notice = if !self.plan_mode && active {
                    Some("已进入计划模式（只读规划，批准前不会修改工作区）".to_string())
                } else if self.plan_mode && !active {
                    if matches!(state.approved_policy, Some(Some(_))) {
                        Some("已退出计划模式，开始执行计划".to_string())
                    } else {
                        Some("已退出计划模式".to_string())
                    }
                } else {
                    None
                };
                self.plan_mode = active;
                if let Some(text) = notice {
                    self.push_notice(text);
                }
            }
            StreamEvent::PlanApprovalResolved {
                action,
                approved_policy,
                ..
            } => {
                let action = action.flatten();
                self.rejected = matches!(action, Some(PlanApprovalAction::Reject))
                    || (action.is_none() && matches!(approved_policy, Some(None)));
            }
            StreamEvent::LlmChunk { delta } => {
                if self.streaming {
                    self.rows
                        .last_mut()
                        .expect("a streaming turn has a provisional row")
                        .text
                        .push_str(&delta);
                } else {
                    self.push(Role::Assistant, delta);
                    self.streaming = true;
                }
            }
            StreamEvent::LlmMessage { full, aborted, .. } => {
                // The canonical message can correct the provisional deltas.
                if self.streaming {
                    self.rows.pop();
                    self.streaming = false;
                }
                if !full.is_empty() {
                    self.push(Role::Assistant, full);
                }
                if aborted == Some(true) {
                    self.push(Role::Notice, "已停止，保留部分回复".into());
                }
            }
            StreamEvent::RunCompleted { reason, output } => {
                if !self.rows.iter().any(|row| row.role == Role::Assistant)
                    && let Some(answer) = output.flatten().filter(|text| !text.is_empty())
                {
                    self.push(Role::Assistant, answer);
                }
                self.finished = true;
                self.status = match reason {
                    TerminationReason::Final => "已完成",
                    TerminationReason::Cancelled => "已停止",
                    TerminationReason::Error if self.rejected => "计划未获批准，任务已结束",
                    TerminationReason::Error => "任务出错",
                    _ => "任务已结束，请核对结果",
                };
            }
            _ => {}
        }
    }

    fn replay(&mut self, events: Vec<JobStreamEvent>, partial: bool) -> Option<()> {
        for item in events {
            if self.finished || item.seq <= self.cursor || (!partial && item.seq != self.cursor + 1)
            {
                return None;
            }
            if let StreamEvent::RunStarted { job_id, run_id, .. } = item.event.as_ref() {
                if item.seq != 1 || *job_id != self.job || *run_id != self.run {
                    return None;
                }
            } else if item.seq == 1 {
                return None;
            }
            self.cursor = item.seq;
            self.project(*item.event);
        }
        Some(())
    }
}

#[derive(Default)]
pub struct Conversation {
    pub turns: Vec<Turn>,
    pub before: Option<u64>,
    pub partial: String,
    pub gate: Option<Gate>,
    pub pending_input: Option<PendingInputResponse>,
}

fn explain(code: Reason) -> &'static str {
    match code {
        Reason::RuntimeStateUnavailable => "运行状态不可用",
        Reason::MissingRunMapping | Reason::RuntimeRunMissing => "缺少运行记录",
        Reason::RuntimeIdentityMismatch => "运行身份不匹配",
        Reason::MissingEventRange => "缺少部分事件",
        Reason::CorruptEvent | Reason::CorruptArtifact => "记录损坏",
        Reason::CleanedHistory => "历史已清理",
        Reason::ResponseLimitReached => "达到响应大小上限",
        Reason::UnknownEventType => "包含当前版本无法读取的事件",
    }
}

impl Conversation {
    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.turns.iter().flat_map(|turn| &turn.rows)
    }

    pub fn streaming_row(&self, index: usize) -> bool {
        self.live().is_some_and(|turn| turn.streaming) && index + 1 == self.rows().count()
    }

    pub fn claimed(&self, id: &str) -> bool {
        self.turns
            .iter()
            .any(|turn| turn.claimed.iter().any(|claim| claim == id))
    }

    pub fn live(&self) -> Option<&Turn> {
        self.turns.last().filter(|turn| !turn.finished)
    }

    /// Stage and check the entire page before replacing any displayed turns.
    pub fn restore(
        &mut self,
        workspace: &str,
        session: &str,
        data: &str,
        older: bool,
    ) -> Option<()> {
        self.merge(Self::parse(workspace, session, data)?, older)
    }

    pub(crate) fn parse(workspace: &str, session: &str, data: &str) -> Option<Self> {
        let page: ProductTranscriptResponse = serde_json::from_str(data).ok()?;
        if page.product_session_id != session || page.workspace_id != workspace {
            return None;
        }
        let partial = matches!(page.status, ProductTranscriptStatus::Partial)
            || !page.partial_reasons.is_empty();
        let mut turns = Vec::new();
        for segment in page.segments {
            let binding = segment.binding;
            let inherited = segment.inherited.unwrap_or(false);
            if binding.product_session_id != session
                && !(inherited
                    && segment.source_product_session_id.flatten().as_ref()
                        == Some(&binding.product_session_id))
            {
                return None;
            }
            let mut turn = Turn {
                ordinal: binding.ordinal,
                job: binding.runtime_job_id,
                run: binding.runtime_run_id,
                cursor: 0,
                claimed: Vec::new(),
                rows: Vec::new(),
                plan_mode: false,
                rejected: false,
                streaming: false,
                finished: false,
                status: "正在回复…",
            };
            turn.replay(segment.events, partial)?;
            if !partial
                && (turn.cursor != segment.observed_through_seq
                    || turn.cursor != segment.last_event_seq)
            {
                return None;
            }
            if let Some(summary) = segment
                .fallback
                .flatten()
                .and_then(|fallback| fallback.summary.flatten())
            {
                turn.push(Role::Notice, format!("报告摘要　{summary}"));
            }
            if inherited || segment.run_status != "running" {
                if !turn.finished || (segment.run_status != "done" && turn.status == "已完成") {
                    turn.status = "请核对运行结果";
                }
                turn.finished = true;
            }
            turns.push(turn);
        }
        let before = page.next_before_ordinal.flatten();
        if before == Some(0)
            || before.is_some_and(|cursor| turns.first().map(|turn| turn.ordinal) != Some(cursor))
            || turns
                .windows(2)
                .any(|pair| pair[0].ordinal >= pair[1].ordinal)
        {
            return None;
        }
        let mut result = Self {
            turns,
            before,
            ..Self::default()
        };
        if partial {
            let mut reasons = page
                .partial_reasons
                .into_iter()
                .map(|reason| explain(reason.code))
                .collect::<Vec<_>>();
            reasons.sort_unstable();
            reasons.dedup();
            result.partial = format!("历史记录不完整　{}", reasons.join("、"));
        }
        Some(result)
    }

    /// Merge validated data against the current window, including any pages
    /// prepended while the latest snapshot was being prepared.
    pub(crate) fn merge(&mut self, page: Self, older: bool) -> Option<()> {
        let mut turns = page.turns;
        let before = page.before;
        if older {
            let boundary = self.before?;
            if turns.last()?.ordinal >= boundary {
                return None;
            }
            turns.append(&mut self.turns);
            self.turns = turns;
            self.before = before;
        } else {
            // A refreshed last page overlaps the retained window as new turns arrive.
            let start = turns.first().map(|turn| turn.ordinal);
            let keep = start
                .filter(|first| {
                    before.is_some() && self.turns.iter().any(|old| old.ordinal == *first)
                })
                .map_or(0, |first| {
                    self.turns.partition_point(|old| old.ordinal < first)
                });
            if keep == 0 {
                self.before = before;
                self.partial.clear();
            }
            self.turns.truncate(keep);
            self.turns.extend(turns);
            self.gate = page.gate;
            self.pending_input = page.pending_input;
        }
        if !page.partial.is_empty() {
            self.partial = page.partial;
        }
        Some(())
    }

    /// Reconcile an active run against its own job, including after a gap or EOF.
    pub fn reconcile(&mut self, data: &str) -> Option<u64> {
        let state: JobStateResponse = serde_json::from_str(data).ok()?;
        let turn = self.turns.last_mut()?;
        if turn.finished
            || state.run_id != turn.run
            || state.job_id != turn.job
            || state.event_count < turn.cursor
            || state.events.len() as u64 != state.event_count
            || state
                .events
                .iter()
                .enumerate()
                .any(|(i, item)| item.seq != i as u64 + 1)
            || !matches!(state.events.first()?.event.as_ref(), StreamEvent::RunStarted { job_id, run_id, .. } if job_id == &turn.job && run_id == &turn.run)
        {
            return None;
        }
        if state.status != "running" {
            return Some(0);
        }
        self.gate = pending_gate(&state);
        self.pending_input = state.pending_inputs.into_iter().next();
        // Replay the full live segment, repairing any missing prefix in a partial page.
        turn.rows.clear();
        turn.claimed.clear();
        turn.streaming = false;
        turn.plan_mode = false;
        turn.rejected = false;
        turn.cursor = 0;
        turn.replay(state.events, false)?;
        if turn.finished {
            return None;
        }
        Some(turn.cursor)
    }

    pub fn event(&mut self, seq: u64, data: &str) -> Option<&'static str> {
        let turn = self.turns.last_mut()?;
        if turn.finished || seq != turn.cursor.checked_add(1)? {
            return None;
        }
        let event: StreamEvent = serde_json::from_str(data).ok()?;
        // A delegate can request a decision on the parent job. Its text and
        // terminal events must never advance the parent's own reply or status.
        let decision_event = match &event {
            StreamEvent::SubagentEvent { event, .. } => event.as_ref(),
            event => event,
        };
        let refresh_decisions = match decision_event {
            StreamEvent::ToolCallApprovalNeeded { .. }
            | StreamEvent::PlanApprovalNeeded { .. }
            | StreamEvent::InputNeeded { .. } => true,
            StreamEvent::PlanApprovalResolved {
                approval_id: id, ..
            }
            | StreamEvent::ToolCallCompleted { call_id: id, .. }
            | StreamEvent::ToolCallSkipped { call_id: id, .. }
            | StreamEvent::ToolCallFailed { call_id: id, .. } => {
                self.gate.as_ref().is_some_and(|gate| gate.id == *id)
                    || self
                        .pending_input
                        .as_ref()
                        .is_some_and(|input| input.input_id == *id)
            }
            _ => false,
        };
        let action = match &event {
            StreamEvent::RunStarted { .. } => return None,
            StreamEvent::RunCompleted { .. } => "refresh",
            _ if refresh_decisions => {
                self.gate = None;
                self.pending_input = None;
                "state"
            }
            StreamEvent::LlmChunk { .. } => "chunk",
            StreamEvent::LlmMessage { .. } => "message",
            _ => "continue",
        };
        let prev_rows = turn.rows.len();
        turn.project(event);
        turn.cursor = seq;
        if action == "continue" && turn.rows.len() != prev_rows {
            return Some("message");
        }
        Some(action)
    }
}

fn plan_mode_option(mode: &str) -> Option<PlanModeOption> {
    match mode {
        "ask" => Some(PlanModeOption {
            mode: "ask",
            label: "按需询问并执行",
        }),
        "auto" => Some(PlanModeOption {
            mode: "auto",
            label: "自动执行",
        }),
        "never" => Some(PlanModeOption {
            mode: "never",
            label: "仅允许只读操作",
        }),
        _ => None,
    }
}

fn pending_gate(state: &JobStateResponse) -> Option<Gate> {
    if let Some(plan) = state
        .pending_plan_approvals
        .as_deref()
        .unwrap_or_default()
        .first()
    {
        let steps = plan
            .plan
            .steps
            .iter()
            .map(|step| format!("• {}", step.title))
            .collect::<Vec<_>>();
        let actions = plan.actions.as_deref().unwrap_or_default();
        let (approve, revise, end_discussion, reject) = if actions.is_empty() {
            // Legacy 2-action plan gates omit `actions` or send an empty list.
            (true, false, false, true)
        } else {
            (
                actions
                    .iter()
                    .any(|item| matches!(item, PlanApprovalAction::Approve)),
                actions
                    .iter()
                    .any(|item| matches!(item, PlanApprovalAction::Revise)),
                actions
                    .iter()
                    .any(|item| matches!(item, PlanApprovalAction::EndDiscussion)),
                actions
                    .iter()
                    .any(|item| matches!(item, PlanApprovalAction::Reject)),
            )
        };
        let offered_modes = if approve {
            plan.offered_modes
                .iter()
                .filter_map(|mode| plan_mode_option(mode))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let first = offered_modes.first().copied();
        return Some(Gate {
            id: plan.approval_id.clone(),
            route: "plan-approvals",
            details: format!("执行计划　{}\n{}", plan.plan.goal, steps.join("\n")),
            accept: first.map(|option| option.label),
            accept_mode: first.map(|option| option.mode),
            offered_modes,
            revise,
            end_discussion,
            reject,
        });
    }
    let tool = state.pending_approvals.first()?;
    let args = serde_json::to_string_pretty(&tool.args).ok()?;
    Some(Gate {
        id: tool.call_id.clone(),
        route: "approvals",
        details: format!("工具请求　{}\n{}\n{args}", tool.name, tool.reason),
        accept: Some("允许一次"),
        accept_mode: None,
        offered_modes: Vec::new(),
        revise: false,
        end_discussion: false,
        reject: true,
    })
}

#[cfg(test)]
mod tests;
