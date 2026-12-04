use std::io::{BufRead, Write};
use std::sync::Arc;

use async_trait::async_trait;

use rove_core::ToolError;
use rove_foundation::types::{
    ApprovalDecision, PendingToolApproval, ToolApprovalProvider, ToolApprovalRequest,
};

pub struct StdinApprovalProvider;

#[async_trait]
impl ToolApprovalProvider for StdinApprovalProvider {
    async fn begin_approval(
        &self,
        request: ToolApprovalRequest,
    ) -> Result<PendingToolApproval, ToolError> {
        Ok(PendingToolApproval::new(async move {
            let mut stdin = std::io::stdin().lock();
            let mut stderr = std::io::stderr().lock();
            prompt_for_approval(&request, &mut stdin, &mut stderr)
                .unwrap_or(ApprovalDecision::Reject)
        }))
    }
}

pub fn stdin_approval_provider() -> Arc<dyn ToolApprovalProvider> {
    Arc::new(StdinApprovalProvider)
}

fn prompt_for_approval<R: BufRead, W: Write>(
    request: &ToolApprovalRequest,
    reader: &mut R,
    writer: &mut W,
) -> std::io::Result<ApprovalDecision> {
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
    write!(writer, "approve? (y/N/s/p/sc/pc): ")?;
    writer.flush()?;

    let mut input = String::new();
    reader.read_line(&mut input)?;
    if matches!(input.trim(), "s" | "p" | "sc" | "pc") {
        let Some(grant) = &request.rule_grant else {
            return Ok(ApprovalDecision::Reject);
        };
        let scope = if input.trim().starts_with('s') {
            rove_foundation::approval_rules::ApprovalRuleScope::Session
        } else {
            rove_foundation::approval_rules::ApprovalRuleScope::Project
        };
        let command_prefix = if input.trim().ends_with('c') {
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
            Ok(_) => return Ok(ApprovalDecision::Approve),
            Err(error) => {
                writeln!(writer, "{error}")?;
                return Ok(ApprovalDecision::Reject);
            }
        }
    }
    if matches!(input.trim(), "y" | "Y" | "yes" | "YES" | "Yes") {
        Ok(ApprovalDecision::Approve)
    } else {
        Ok(ApprovalDecision::Reject)
    }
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

    use rove_foundation::types::CallId;

    use super::{ApprovalDecision, ToolApprovalRequest, prompt_for_approval};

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

    #[test]
    fn accepts_yes_input() {
        let mut input = Cursor::new(b"y\n".to_vec());
        let mut output = Vec::new();
        let decision = prompt_for_approval(&request(), &mut input, &mut output).unwrap();
        assert_eq!(decision, ApprovalDecision::Approve);
    }

    #[test]
    fn rejects_no_input() {
        let mut input = Cursor::new(b"n\n".to_vec());
        let mut output = Vec::new();
        let decision = prompt_for_approval(&request(), &mut input, &mut output).unwrap();
        assert_eq!(decision, ApprovalDecision::Reject);
    }
}
