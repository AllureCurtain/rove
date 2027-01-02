//! One real write_file approval in a temporary Fake workspace.
use crate::generated::{
    JobStateResponse, StreamEvent, TerminationReason, ToolError, ToolExecutionStatus,
};
const UNAVAILABLE: &str = "无法确认任务状态，请检查连接并刷新。";
const UNSUPPORTED: &str = "此任务超出写入样例的范围，请在 Rove 中查看。";

enum WriteResult {
    Written,
    Denied,
    Failed,
}

pub struct ApprovalState {
    job: String,
    run: Option<String>,
    cursor: u64,
    connected: bool,
    pub message: &'static str,
    pub description: String,
    pending: Option<String>,
}

impl ApprovalState {
    pub fn new(job: String) -> Self {
        Self {
            job,
            run: None,
            cursor: 0,
            connected: false,
            message: "正在读取任务…",
            description: String::new(),
            pending: None,
        }
    }

    pub fn can_decide(&self) -> bool {
        self.connected && self.pending.is_some()
    }

    pub fn begin_decision(&mut self) -> Option<String> {
        if !self.can_decide() {
            return None;
        }
        self.connected = false;
        self.message = "正在提交决定…";
        self.pending.take()
    }

    fn disconnect(&mut self, message: &'static str) {
        self.connected = false;
        self.pending = None;
        self.description.clear();
        self.message = message;
    }

    pub fn update(&mut self, action: &str, data: &str) -> String {
        match action {
            "state" => {
                self.disconnect(UNAVAILABLE);
                if let Ok(state) = serde_json::from_str::<JobStateResponse>(data) {
                    return self.restore(state);
                }
            }
            "connected" => {
                self.connected = true;
                if self.pending.is_some() {
                    self.message = "等待审批";
                }
            }
            "event" => match serde_json::from_str::<StreamEvent>(data) {
                Ok(
                    StreamEvent::ToolCallApprovalNeeded { .. }
                    | StreamEvent::ToolCallCompleted { .. }
                    | StreamEvent::ToolCallSkipped { .. }
                    | StreamEvent::ToolCallFailed { .. }
                    | StreamEvent::RunCompleted { .. },
                ) => {
                    self.disconnect("正在核对任务状态…");
                    return "sync".into();
                }
                Ok(_) => return "continue".into(),
                Err(_) => self.disconnect(UNAVAILABLE),
            },
            "retry" => self.disconnect("连接已中断，正在重新核对任务…"),
            "login" => self.disconnect("登录已失效，请返回连接测试页重新登录。"),
            _ => self.disconnect(UNAVAILABLE),
        }
        String::new()
    }

    // Only a matching live pending entry can enable the buttons. Historical
    // events describe what happened, even after a refresh or another decision.
    fn restore(&mut self, state: JobStateResponse) -> String {
        if state.job_id != self.job
            || self.run.as_ref().is_some_and(|run| *run != state.run_id)
            || state.event_count < self.cursor
            || state.event_count != state.events.len() as u64
            || !matches!(state.events.first().map(|item| item.event.as_ref()),
                Some(StreamEvent::RunStarted {job_id, run_id, ..})
                if *job_id == state.job_id && *run_id == state.run_id)
            || state
                .events
                .iter()
                .enumerate()
                .any(|(i, item)| item.seq != i as u64 + 1)
        {
            return String::new();
        }
        self.run = Some(state.run_id);
        self.cursor = state.event_count;
        let mut approval = None;
        let mut outcome = None;
        let mut finished = None;
        for item in &state.events {
            match item.event.as_ref() {
                StreamEvent::ToolCallApprovalNeeded {
                    call_id,
                    name,
                    args,
                    ..
                } => {
                    self.message = UNSUPPORTED;
                    if approval.is_some() || name != "write_file" {
                        return String::new();
                    }
                    let Some(path) = args["path"].as_str() else {
                        return String::new();
                    };
                    if !matches!(path, "gpui-approve.txt" | "gpui-reject.txt")
                        || args.as_object().map(|a| a.len()) != Some(2)
                        || args["content"] != "Rove GPUI"
                    {
                        return String::new();
                    }
                    self.description = format!("write_file　{path}　写入内容为 Rove GPUI");
                    approval = Some((call_id, args));
                }
                StreamEvent::ToolCallCompleted { call_id, result }
                    if approval.map(|a| a.0) == Some(call_id) =>
                {
                    outcome = Some(match &result.metadata {
                        Some(meta) if matches!(meta.status, ToolExecutionStatus::Ok) => {
                            WriteResult::Written
                        }
                        _ => WriteResult::Failed,
                    });
                }
                StreamEvent::ToolCallSkipped { call_id, .. }
                    if approval.map(|a| a.0) == Some(call_id) =>
                {
                    outcome = Some(WriteResult::Denied);
                }
                StreamEvent::ToolCallFailed { call_id, error, .. }
                    if approval.map(|a| a.0) == Some(call_id) =>
                {
                    outcome = Some(match error {
                        ToolError::PermissionDenied { .. } => WriteResult::Denied,
                        _ => WriteResult::Failed,
                    });
                }
                StreamEvent::RunCompleted { reason, .. } => finished = Some(reason),
                _ => {}
            }
        }
        if let Some(reason) = finished {
            self.message = match (reason, state.status.as_str(), outcome) {
                (TerminationReason::Final, "done", Some(WriteResult::Written)) => {
                    "文件已写入，任务已完成"
                }
                (TerminationReason::Error, "error", Some(WriteResult::Denied)) => {
                    "写入被拒绝，任务已结束"
                }
                (TerminationReason::Cancelled, "cancelled", _) => "任务已取消",
                _ => "任务已结束，请在 Rove 中核对结果。",
            };
            return String::new();
        }
        self.message = UNAVAILABLE;
        if state.status != "running" {
            return String::new();
        }
        self.message = match outcome {
            Some(WriteResult::Written) => "文件已写入，正在等待任务结束…",
            Some(WriteResult::Denied) => "写入被拒绝，正在等待任务结束…",
            Some(WriteResult::Failed) => "请核对写入结果",
            None => "正在等待工具结果…",
        };
        if let Some((call, args)) = approval
            && outcome.is_none()
            && let [request] = state.pending_approvals.as_slice()
            && request.call_id == *call
            && request.name == "write_file"
            && serde_json::to_value(&request.args).ok().as_ref() == Some(args)
        {
            self.message = "正在连接任务事件…";
            self.pending = Some(call.clone());
        }
        state.event_count.to_string()
    }
}
