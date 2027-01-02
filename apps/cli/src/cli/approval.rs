use std::io::{BufRead, Write};
use std::sync::Arc;

use async_trait::async_trait;

use rove_core::ToolError;
use rove_foundation::types::{
    ApprovalDecision, ApprovalPolicy, PendingPlanApproval, PendingToolApproval, PlanApprovalAction,
    PlanApprovalDecision, PlanApprovalFeedback, PlanApprovalProvider, PlanApprovalRequest,
    ToolApprovalProvider, ToolApprovalRequest, ToolApprovalResolution,
};

pub struct StdinApprovalProvider;

#[async_trait]
impl ToolApprovalProvider for StdinApprovalProvider {
    async fn begin_approval(
        &self,
        request: ToolApprovalRequest,
    ) -> Result<PendingToolApproval, ToolError> {
        Ok(PendingToolApproval::with_feedback(async move {
            tokio::task::spawn_blocking(move || {
                let mut stdin = std::io::stdin().lock();
                let mut stderr = std::io::stderr().lock();
                prompt_for_approval(&request, &mut stdin, &mut stderr)
                    .unwrap_or_else(|_| ApprovalDecision::Reject.into())
            })
            .await
            .unwrap_or_else(|_| ApprovalDecision::Reject.into())
        }))
    }
}

pub fn stdin_approval_provider() -> Arc<dyn ToolApprovalProvider> {
    Arc::new(StdinApprovalProvider)
}

pub struct StdinPlanApprovalProvider;

#[async_trait]
impl PlanApprovalProvider for StdinPlanApprovalProvider {
    async fn begin_plan_approval(
        &self,
        request: PlanApprovalRequest,
    ) -> Result<PendingPlanApproval, ToolError> {
        let default_decision = fail_closed_plan_decision(&request, None);
        let default_decision_fallback = default_decision.clone();
        Ok(PendingPlanApproval::new(async move {
            tokio::task::spawn_blocking(move || {
                let mut stdin = std::io::stdin().lock();
                let mut stderr = std::io::stderr().lock();
                prompt_for_plan_approval(&request, &mut stdin, &mut stderr)
                    .unwrap_or(default_decision)
            })
            .await
            .unwrap_or(default_decision_fallback)
        }))
    }
}

pub fn stdin_plan_approval_provider() -> Arc<dyn PlanApprovalProvider> {
    Arc::new(StdinPlanApprovalProvider)
}

fn prompt_for_approval<R: BufRead, W: Write>(
    request: &ToolApprovalRequest,
    reader: &mut R,
    writer: &mut W,
) -> std::io::Result<ToolApprovalResolution> {
    writeln!(
        writer,
        "\n[approval needed] {}: {}",
        request.name, request.reason
    )?;
    writeln!(writer, "  args: {}", request.args)?;
    if request.rule_grant.is_some() {
        writeln!(
            writer,
            "s: allow this tool for this session; p: allow this tool for this project"
        )?;
        if request.name == "run_shell" {
            writeln!(
                writer,
                "sc / pc: allow a literal command prefix for this session / project"
            )?;
        }
    }
    write!(writer, "approve? (y/n [reason]/s/p/sc/pc): ")?;
    writer.flush()?;

    let mut input = String::new();
    reader.read_line(&mut input)?;
    let trimmed = input.trim();
    if matches!(trimmed, "s" | "p" | "sc" | "pc") {
        let Some(grant) = &request.rule_grant else {
            return Ok(ApprovalDecision::Reject.into());
        };
        let scope = if trimmed.starts_with('s') {
            rove_foundation::approval_rules::ApprovalRuleScope::Session
        } else {
            rove_foundation::approval_rules::ApprovalRuleScope::Project
        };
        let command_prefix = if trimmed.ends_with('c') {
            write!(writer, "literal command prefix: ")?;
            writer.flush()?;
            let mut prefix = String::new();
            reader.read_line(&mut prefix)?;
            Some(prefix.trim().to_owned())
        } else {
            None
        };
        match grant.grant(&rove_foundation::approval_rules::ApprovalRuleChoice {
            scope,
            command_prefix,
        }) {
            Ok(_) => return Ok(ApprovalDecision::Approve.into()),
            Err(error) => {
                writeln!(writer, "{error}")?;
                return Ok(ApprovalDecision::Reject.into());
            }
        }
    }
    if matches!(trimmed, "y" | "Y" | "yes" | "YES" | "Yes") {
        return Ok(ApprovalDecision::Approve.into());
    }

    let feedback = parse_rejection_feedback(trimmed);
    Ok(ToolApprovalResolution {
        decision: ApprovalDecision::Reject,
        feedback,
    })
}

fn parse_rejection_feedback(trimmed: &str) -> Option<String> {
    let (keyword, rest) = split_first_token(trimmed);
    if matches!(keyword.to_ascii_lowercase().as_str(), "n" | "no" | "reject") {
        let reason = rest.trim();
        (!reason.is_empty()).then(|| reason.to_string())
    } else {
        None
    }
}

fn prompt_for_plan_approval<R: BufRead, W: Write>(
    request: &PlanApprovalRequest,
    reader: &mut R,
    writer: &mut W,
) -> std::io::Result<PlanApprovalDecision> {
    writeln!(writer, "\n[plan review] {}", request.plan.goal)?;
    for (index, step) in request.plan.steps.iter().enumerate() {
        writeln!(writer, "  {}. [{}] {}", index + 1, step.id, step.title)?;
    }
    let modes = request
        .offered_modes
        .iter()
        .map(|mode| policy_label(*mode))
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(writer, "  offered modes: {modes}")?;
    let actions = request
        .actions
        .iter()
        .map(|action| match action {
            PlanApprovalAction::Approve => "approve [ask|auto|never] [note]",
            PlanApprovalAction::Revise => "revise [feedback]",
            PlanApprovalAction::EndDiscussion => "end [feedback]",
            PlanApprovalAction::Reject => "reject [feedback]",
        })
        .collect::<Vec<_>>()
        .join(" | ");
    writeln!(writer, "  actions: {actions}")?;
    write!(writer, "plan decision: ")?;
    writer.flush()?;

    let mut input = String::new();
    reader.read_line(&mut input)?;
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(fail_closed_plan_decision(request, None));
    }

    let (keyword, rest) = split_first_token(trimmed);
    let keyword_lower = keyword.to_ascii_lowercase();
    match keyword_lower.as_str() {
        "approve" | "y" | "yes" => {
            if !request.actions.contains(&PlanApprovalAction::Approve) {
                return Ok(fail_closed_plan_decision(request, None));
            }
            let (maybe_mode, after_mode) = split_first_token(rest);
            let (policy, note) = if let Some(policy) = parse_policy(maybe_mode) {
                if !request.offered_modes.contains(&policy) {
                    return Ok(fail_closed_plan_decision(request, None));
                }
                (Some(policy), after_mode)
            } else {
                (request.offered_modes.first().copied(), rest)
            };
            let Some(policy) = policy else {
                return Ok(fail_closed_plan_decision(request, None));
            };
            Ok(PlanApprovalDecision::Approve(
                policy,
                plan_feedback_from_str(note),
            ))
        }
        "ask" | "auto" | "never" => {
            if !request.actions.contains(&PlanApprovalAction::Approve) {
                return Ok(fail_closed_plan_decision(request, None));
            }
            let Some(policy) = parse_policy(&keyword_lower) else {
                return Ok(fail_closed_plan_decision(request, None));
            };
            if !request.offered_modes.contains(&policy) {
                return Ok(fail_closed_plan_decision(request, None));
            }
            Ok(PlanApprovalDecision::Approve(
                policy,
                plan_feedback_from_str(rest),
            ))
        }
        "revise" => {
            let feedback = plan_feedback_from_str(rest);
            if request.actions.contains(&PlanApprovalAction::Revise) {
                Ok(PlanApprovalDecision::Revise(feedback))
            } else {
                Ok(fail_closed_plan_decision(request, feedback))
            }
        }
        "end" | "end_discussion" => {
            let feedback = plan_feedback_from_str(rest);
            if request.actions.contains(&PlanApprovalAction::EndDiscussion) {
                Ok(PlanApprovalDecision::EndDiscussion(feedback))
            } else {
                Ok(fail_closed_plan_decision(request, feedback))
            }
        }
        "reject" | "n" | "no" => {
            let feedback = plan_feedback_from_str(rest);
            if request.actions.contains(&PlanApprovalAction::Reject) {
                Ok(PlanApprovalDecision::Reject(feedback))
            } else {
                Ok(fail_closed_plan_decision(request, feedback))
            }
        }
        _ => Ok(fail_closed_plan_decision(request, None)),
    }
}

fn fail_closed_plan_decision(
    request: &PlanApprovalRequest,
    feedback: Option<PlanApprovalFeedback>,
) -> PlanApprovalDecision {
    if request.actions.contains(&PlanApprovalAction::EndDiscussion) {
        PlanApprovalDecision::EndDiscussion(feedback)
    } else {
        PlanApprovalDecision::Reject(feedback)
    }
}

fn split_first_token(input: &str) -> (&str, &str) {
    let trimmed = input.trim_start();
    match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim_start()),
        None => (trimmed, ""),
    }
}

fn parse_policy(token: &str) -> Option<ApprovalPolicy> {
    match token.to_ascii_lowercase().as_str() {
        "ask" => Some(ApprovalPolicy::Ask),
        "auto" => Some(ApprovalPolicy::Auto),
        "never" => Some(ApprovalPolicy::Never),
        _ => None,
    }
}

fn policy_label(policy: ApprovalPolicy) -> &'static str {
    match policy {
        ApprovalPolicy::Ask => "ask",
        ApprovalPolicy::Auto => "auto",
        ApprovalPolicy::Never => "never",
    }
}

fn plan_feedback_from_str(text: &str) -> Option<PlanApprovalFeedback> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| PlanApprovalFeedback {
        feedback: Some(trimmed.to_string()),
        step_comments: Vec::new(),
    })
}

/// Rules are created only from a pending approval; this command only inspects or revokes.
pub fn manage_rules(
    cwd: Option<String>,
    command: crate::cli::args::ApprovalRulesCommand,
) -> anyhow::Result<()> {
    let cwd = cwd
        .map(std::path::PathBuf::from)
        .unwrap_or(std::env::current_dir()?);
    let config = rove_app_bootstrap::AppConfig::load(&cwd, Default::default())?;
    let store = rove_app_bootstrap::approval_rules::ApprovalRuleStore::for_config(&config)?
        .ok_or_else(|| anyhow::anyhow!("operator approval rule storage unavailable"))?;
    match command {
        crate::cli::args::ApprovalRulesCommand::List => {
            println!("{}", serde_json::to_string_pretty(&store.list()?)?)
        }
        crate::cli::args::ApprovalRulesCommand::Revoke { id } => println!("{}", store.revoke(&id)?),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use rove_foundation::types::{
        ApprovalPolicy, CallId, PlanApprovalAction, PlanApprovalDecision, PlanApprovalFeedback,
        PlanApprovalRequest, PlanStep, TaskPlan,
    };

    use super::{
        ApprovalDecision, ToolApprovalRequest, prompt_for_approval, prompt_for_plan_approval,
    };

    fn request() -> ToolApprovalRequest {
        ToolApprovalRequest {
            session_id: None,
            rule_grant: None,
            call_id: CallId::new(),
            name: "write_file".to_string(),
            args: serde_json::json!({"path":"approved.txt"}),
            reason: "destructive tool requires explicit approval".to_string(),
        }
    }

    fn plan_request(actions: Vec<PlanApprovalAction>) -> PlanApprovalRequest {
        PlanApprovalRequest {
            approval_id: CallId::new(),
            plan: TaskPlan {
                goal: "Refactor CLI wiring".to_string(),
                steps: vec![
                    PlanStep {
                        id: "step-1".to_string(),
                        title: "Inspect files".to_string(),
                        done: false,
                    },
                    PlanStep {
                        id: "step-2".to_string(),
                        title: "Run tests".to_string(),
                        done: false,
                    },
                ],
                current_step: 0,
            },
            offered_modes: vec![
                ApprovalPolicy::Ask,
                ApprovalPolicy::Auto,
                ApprovalPolicy::Never,
            ],
            actions,
        }
    }

    #[test]
    fn accepts_yes_input() {
        let mut input = Cursor::new(b"y\n".to_vec());
        let mut output = Vec::new();
        let resolution = prompt_for_approval(&request(), &mut input, &mut output).unwrap();
        assert_eq!(resolution.decision, ApprovalDecision::Approve);
        assert_eq!(resolution.feedback, None);
    }

    #[test]
    fn rejects_no_input() {
        let mut input = Cursor::new(b"n\n".to_vec());
        let mut output = Vec::new();
        let resolution = prompt_for_approval(&request(), &mut input, &mut output).unwrap();
        assert_eq!(resolution.decision, ApprovalDecision::Reject);
        assert_eq!(resolution.feedback, None);
    }

    #[test]
    fn rejects_with_optional_reason_and_eof() {
        let mut input = Cursor::new(b"n use read_file first\n".to_vec());
        let mut output = Vec::new();
        let resolution = prompt_for_approval(&request(), &mut input, &mut output).unwrap();
        assert_eq!(resolution.decision, ApprovalDecision::Reject);
        assert_eq!(resolution.feedback.as_deref(), Some("use read_file first"));

        let mut reject_input = Cursor::new(b"reject wrong target path\n".to_vec());
        let mut reject_output = Vec::new();
        let resolution =
            prompt_for_approval(&request(), &mut reject_input, &mut reject_output).unwrap();
        assert_eq!(resolution.decision, ApprovalDecision::Reject);
        assert_eq!(resolution.feedback.as_deref(), Some("wrong target path"));

        let mut eof_input = Cursor::new(Vec::new());
        let mut eof_output = Vec::new();
        let resolution = prompt_for_approval(&request(), &mut eof_input, &mut eof_output).unwrap();
        assert_eq!(resolution.decision, ApprovalDecision::Reject);
        assert_eq!(resolution.feedback, None);
    }

    #[test]
    fn plan_approval_parses_all_actions_feedback_and_eof() {
        let shared = plan_request(PlanApprovalAction::shared_plan_actions());

        let mut output = Vec::new();
        let mut input = Cursor::new(b"approve auto run tests carefully\n".to_vec());
        assert_eq!(
            prompt_for_plan_approval(&shared, &mut input, &mut output).unwrap(),
            PlanApprovalDecision::Approve(
                ApprovalPolicy::Auto,
                Some(PlanApprovalFeedback {
                    feedback: Some("run tests carefully".to_string()),
                    step_comments: Vec::new(),
                }),
            )
        );
        let rendered = String::from_utf8(output).unwrap();
        assert!(rendered.contains("Refactor CLI wiring"));
        assert!(rendered.contains("1. [step-1] Inspect files"));
        assert!(rendered.contains("offered modes: ask, auto, never"));

        let mut output = Vec::new();
        let mut input = Cursor::new(b"never\n".to_vec());
        assert_eq!(
            prompt_for_plan_approval(&shared, &mut input, &mut output).unwrap(),
            PlanApprovalDecision::Approve(ApprovalPolicy::Never, None)
        );

        let mut output = Vec::new();
        let mut input = Cursor::new(b"revise add rollback step\n".to_vec());
        assert_eq!(
            prompt_for_plan_approval(&shared, &mut input, &mut output).unwrap(),
            PlanApprovalDecision::Revise(Some(PlanApprovalFeedback {
                feedback: Some("add rollback step".to_string()),
                step_comments: Vec::new(),
            }))
        );

        let mut output = Vec::new();
        let mut input = Cursor::new(b"end_discussion done planning\n".to_vec());
        assert_eq!(
            prompt_for_plan_approval(&shared, &mut input, &mut output).unwrap(),
            PlanApprovalDecision::EndDiscussion(Some(PlanApprovalFeedback {
                feedback: Some("done planning".to_string()),
                step_comments: Vec::new(),
            }))
        );

        let mut output = Vec::new();
        let mut eof = Cursor::new(Vec::new());
        assert_eq!(
            prompt_for_plan_approval(&shared, &mut eof, &mut output).unwrap(),
            PlanApprovalDecision::EndDiscussion(None)
        );

        let legacy = plan_request(PlanApprovalAction::legacy_actions());
        let mut output = Vec::new();
        let mut input = Cursor::new(b"reject too broad\n".to_vec());
        assert_eq!(
            prompt_for_plan_approval(&legacy, &mut input, &mut output).unwrap(),
            PlanApprovalDecision::Reject(Some(PlanApprovalFeedback {
                feedback: Some("too broad".to_string()),
                step_comments: Vec::new(),
            }))
        );

        let mut output = Vec::new();
        let mut eof = Cursor::new(Vec::new());
        assert_eq!(
            prompt_for_plan_approval(&legacy, &mut eof, &mut output).unwrap(),
            PlanApprovalDecision::Reject(None)
        );
    }
}
