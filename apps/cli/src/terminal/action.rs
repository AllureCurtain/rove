use rove_foundation::types::{ApprovalPolicy, CallId, PlanApprovalAction};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalAction {
    SubmitPrompt(String),
    CancelRun,
    ApproveTool {
        call_id: CallId,
    },
    AllowScopedTool {
        call_id: CallId,
        scope: rove_foundation::approval_rules::ApprovalRuleScope,
        command_prefix: bool,
    },
    RejectTool {
        call_id: CallId,
        feedback: Option<String>,
    },
    SubmitInput {
        input_id: CallId,
        answer: String,
    },
    ResolvePlanApproval {
        approval_id: CallId,
        action: PlanApprovalAction,
        policy: Option<ApprovalPolicy>,
        feedback: Option<String>,
    },
    ResumeLatest,
    ResumeRun(String),
    ShowStatus,
    ShowSessions,
    Compact,
    Clear,
    Help,
    Exit,
    Unknown(String),
}

#[cfg(test)]
mod tests {
    use crate::terminal::action::TerminalAction;

    #[test]
    fn terminal_action_keeps_resume_target() {
        assert_eq!(
            TerminalAction::ResumeRun("01ABC".to_string()),
            TerminalAction::ResumeRun("01ABC".to_string())
        );
    }
}
