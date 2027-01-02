//! Command-line parsing and shared execution flags.

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

/// rove — a local-first, stateful, observable agent runtime
#[derive(Parser, Debug)]
#[command(name = "rove", version, about)]
pub struct Args {
    /// The task or question to give the agent.
    #[arg(value_name = "MESSAGE", num_args = 1..)]
    pub message: Vec<String>,

    /// Model to use (overrides ROVE_MODEL env var).
    #[arg(short, long, global = true)]
    pub model: Option<String>,

    /// Maximum steps for this run.
    #[arg(long, global = true)]
    pub max_steps: Option<u32>,

    /// Fully qualified Agent selector, for example `workspace:ops`.
    #[arg(long, global = true, value_name = "SOURCE:ID")]
    pub agent: Option<String>,

    /// Resume a previous task state. Use "latest" for the most recent snapshot.
    #[arg(long, global = true)]
    pub resume: Option<String>,

    /// Tool approval policy.
    #[arg(long, value_enum, default_value_t = CliApprovalPolicy::Ask, global = true)]
    pub approval: CliApprovalPolicy,

    /// Working directory (defaults to current directory).
    #[arg(short = 'C', long, global = true)]
    pub cwd: Option<String>,

    /// Explicitly allow this run to load project config and activate workspace MCP servers.
    #[arg(long, global = true)]
    pub trust_project: bool,

    /// Create or use an isolated standalone task workspace by name.
    #[arg(long, global = true)]
    pub task_workspace: Option<String>,

    /// Base directory for task workspaces. Defaults to <state_dir>/tasks.
    #[arg(long, global = true)]
    pub task_base: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

impl Args {
    pub fn is_sync_fast_path(&self) -> bool {
        matches!(self.command, Some(Command::DumpConfig))
    }

    pub fn is_tui(&self) -> bool {
        matches!(self.command, Some(Command::Tui))
            || (self.command.is_none() && self.message().is_none())
    }

    pub fn message(&self) -> Option<String> {
        let message = self.message.join(" ").trim().to_string();
        if message.is_empty() {
            None
        } else {
            Some(message)
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum CliApprovalPolicy {
    Ask,
    Auto,
    Never,
}

#[derive(Clone, Debug, Subcommand)]
pub enum Command {
    /// Preview or apply a completed turn's durable workspace rollback.
    Revert {
        run_id: String,
        /// Apply only the exact fingerprint returned by preview.
        #[arg(long, value_name = "FINGERPRINT")]
        apply: Option<String>,
    },
    /// Inspect or discard retained workspace snapshots.
    Checkpoints {
        #[command(subcommand)]
        command: CheckpointCommand,
    },
    /// Start a new conversation from a verified completed run and execute a prompt.
    Fork {
        run_id: String,
        #[arg(long)]
        json: bool,
        #[arg(value_name = "MESSAGE", num_args = 1.., required = true)]
        message: Vec<String>,
    },
    /// Inspect or revoke operator-owned scoped allow rules.
    ApprovalRules {
        #[command(subcommand)]
        command: ApprovalRulesCommand,
    },
    /// Print the effective runtime configuration.
    DumpConfig,
    /// Start the full-screen terminal interface.
    Tui,
    /// Start the line-oriented terminal REPL.
    Repl,
    /// Start the Agent Client Protocol (ACP v1) JSON-RPC 2.0 server over stdio.
    Acp,
    /// Run a prompt non-interactively and exit.
    Exec {
        /// Emit one redacted canonical StreamEvent per stdout line.
        #[arg(long)]
        json: bool,
        /// The task or question to give the agent.
        #[arg(value_name = "MESSAGE", num_args = 1.., required = true)]
        message: Vec<String>,
    },
    /// Review the current Git target without permitting workspace mutations.
    Review {
        /// Compare the working tree against a base revision.
        #[arg(long, conflicts_with = "commit", value_name = "REV")]
        base: Option<String>,
        /// Review the changes introduced by one commit.
        #[arg(long, conflicts_with = "base", value_name = "REV")]
        commit: Option<String>,
        /// Output format.
        #[arg(long, value_enum, default_value_t = ReviewFormat::Text)]
        format: ReviewFormat,
    },
    /// List resumable local task states.
    Sessions,
    /// Maintain the local state index.
    State {
        #[command(subcommand)]
        command: StateCommand,
    },
    /// Inspect or explicitly migrate durable memory storage.
    Memory {
        /// Operate on the operator's user-level memory store shared across
        /// all workspaces instead of the selected workspace's store.
        #[arg(long, global = true)]
        user: bool,
        #[command(subcommand)]
        command: MemoryCommand,
    },
    /// Query or change durable Project Trust for the selected workspace.
    Trust {
        #[command(subcommand)]
        command: TrustCommand,
    },
    /// Inspect or migrate legacy Provider configuration.
    Provider {
        #[command(subcommand)]
        command: ProviderCommand,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum CheckpointCommand {
    List,
    /// Discard one snapshot without changing workspace files or run history.
    Discard {
        run_id: String,
        /// Acknowledge inspection of incomplete or interrupted rollback effects.
        #[arg(long)]
        acknowledge_incomplete: bool,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum MemoryCommand {
    /// Inspect revision provenance without returning memory or source text (SQLite only).
    Provenance {
        topic: String,
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=20))]
        limit: u8,
        /// Resolve the revision visible at this RFC3339 instant instead of
        /// listing recent revisions; metadata only, never topic content.
        #[arg(long)]
        as_of: Option<String>,
    },
    /// Inspect workspace memory permissions (SQLite only).
    Permissions,
    /// Replace workspace permissions using the inspected revision (operator only).
    SetPermissions {
        #[arg(long)]
        expected_revision: u64,
        #[arg(long, action = clap::ArgAction::Set, required = true)]
        automatic_recall: bool,
        #[arg(long, action = clap::ArgAction::Set, required = true)]
        tool_retrieval: bool,
        #[arg(long, action = clap::ArgAction::Set, required = true)]
        model_proposals: bool,
        /// Authorize only the current session's model evidence tools; omission preserves it.
        #[arg(long, action = clap::ArgAction::Set)]
        session_retrieval: Option<bool>,
        /// Authorize background extraction of candidate memories from completed sessions; omission preserves it.
        #[arg(long, action = clap::ArgAction::Set)]
        background_extraction: Option<bool>,
    },
    /// Preview Markdown to SQLite conversion; stop other rove processes before applying.
    Migrate {
        /// Switch this workspace's memory authority to SQLite (one-way).
        #[arg(long)]
        apply: bool,
    },
    /// Show the storage backend and bounded SQLite counters without memory content.
    Status,
    /// Retry pending derived Markdown views from the authoritative database.
    Repair,
    /// Run one bounded memory worker pass: drain due erasure jobs and execute due extraction.
    Worker {
        /// Return dead-lettered jobs to pending before the pass, after clearing what blocked them.
        #[arg(long)]
        redrive_dead: bool,
    },
    /// List procedure candidates as lifecycle metadata, candidates first; never distilled content (SQLite only).
    Procedures,
    /// Inspect one procedure candidate in full, including the distilled body and evidence exactly as promotion would publish them (SQLite only).
    ProcedureShow {
        /// Procedure candidate slug, for example `build.fix-clippy`.
        slug: String,
    },
    /// Publish one procedure candidate into the workspace `procedures/` root as file authority (operator only).
    ProcedurePromote {
        /// Procedure candidate slug, for example `build.fix-clippy`.
        slug: String,
    },
    /// Retire one procedure candidate terminally; the row stops learning (operator only).
    ProcedureRetire {
        /// Procedure candidate slug, for example `build.fix-clippy`.
        slug: String,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum ReviewFormat {
    Text,
    Json,
    Jsonl,
}

#[derive(Clone, Debug, Subcommand)]
pub enum ProviderCommand {
    /// Add and verify a Provider profile, using a masked keyring prompt by default.
    Add {
        /// Stable profile identifier.
        #[arg(value_name = "PROFILE")]
        profile: String,
        /// Human-readable profile label.
        #[arg(long)]
        label: Option<String>,
        /// Provider protocol type.
        #[arg(long, value_name = "TYPE")]
        provider: String,
        /// Provider API base URL.
        #[arg(long, value_name = "URL")]
        base_url: String,
        /// Default model identifier.
        #[arg(long)]
        model: String,
        /// Store an environment-variable reference instead of prompting for a key.
        #[arg(long, conflicts_with_all = ["secret_file", "no_credential"])]
        secret_env: Option<String>,
        /// Store a file reference instead of prompting for a key.
        #[arg(long, value_name = "PATH", conflicts_with_all = ["secret_env", "no_credential"])]
        secret_file: Option<PathBuf>,
        /// Configure a Provider that does not require a credential (for example Ollama).
        #[arg(long, conflicts_with_all = ["secret_env", "secret_file"])]
        no_credential: bool,
        /// Do not make this profile the catalog default.
        #[arg(long)]
        no_use: bool,
        /// Expected catalog revision for compare-and-swap publication.
        #[arg(long)]
        expected_revision: Option<String>,
    },
    /// Test credential resolution and model inventory for a configured profile.
    Test {
        #[arg(value_name = "PROFILE")]
        profile: String,
        #[arg(long)]
        model: Option<String>,
    },
    /// Select a configured profile and model as the catalog default.
    Use {
        #[arg(value_name = "PROFILE")]
        profile: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        expected_revision: Option<String>,
    },
    /// List configured profiles using secret-free metadata.
    List,
    /// Import legacy Provider profiles into the user catalog (dry-run by default).
    Migrate {
        /// Apply the migration. Without this flag no files or databases are changed.
        #[arg(long)]
        apply: bool,
        /// Rewrite the trusted workspace config to selection-only Provider fields.
        #[arg(long, requires = "apply")]
        rewrite_workspace_config: bool,
        /// Legacy API ProductStore to inspect. Defaults to <cwd>/.rove/product.sqlite.
        #[arg(long, value_name = "PATH")]
        product_store: Option<PathBuf>,
        /// Resolve a conflict as SOURCE:PROFILE=NEW_PROFILE (repeatable).
        #[arg(long, value_name = "SOURCE:PROFILE=NEW_PROFILE")]
        rename: Vec<String>,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum StateCommand {
    /// Rebuild missing SQLite index rows from local artifacts.
    Repair,
    /// Remove expired state rows and run artifacts.
    Cleanup,
    /// Print resolved user state paths and workspace identity as JSON.
    Paths,
    /// Plan or apply migration of legacy project-local `.rove/` state into
    /// the user data directory (dry-run by default).
    Migrate {
        /// Apply the migration. Without this flag nothing is written.
        #[arg(long)]
        apply: bool,
        /// Move differing target files into the migration conflict
        /// directory before copying the source. The default keeps targets.
        #[arg(long, value_enum)]
        on_conflict: Option<CliStateConflictPolicy>,
        /// Delete legacy files after a fully successful apply (never
        /// project configuration). Requires --apply.
        #[arg(long, requires = "apply")]
        prune_legacy: bool,
        /// Override the migration size budget in bytes.
        #[arg(long, value_name = "BYTES")]
        max_bytes: Option<u64>,
        /// Explicit user data root override (absolute). Defaults to
        /// ROVE_DATA_ROOT or the platform convention.
        #[arg(long, value_name = "PATH")]
        data_root: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum CliStateConflictPolicy {
    KeepTarget,
    BackupTarget,
}

#[derive(Clone, Debug, Subcommand)]
pub enum ApprovalRulesCommand {
    List,
    Revoke { id: String },
}

#[derive(Clone, Debug, Subcommand)]
pub enum TrustCommand {
    /// Query durable trust without applying temporary --trust-project grants.
    Query {
        #[arg(long, value_enum)]
        capability: Vec<CliProjectTrustCapability>,
    },
    /// Persist grants for all or selected capabilities.
    Grant {
        #[arg(long, value_enum)]
        capability: Vec<CliProjectTrustCapability>,
    },
    /// Persist a denial for all or selected capabilities.
    Deny {
        #[arg(long, value_enum)]
        capability: Vec<CliProjectTrustCapability>,
    },
    /// Revoke all or selected durable capability grants.
    Revoke {
        #[arg(long, value_enum)]
        capability: Vec<CliProjectTrustCapability>,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum CliProjectTrustCapability {
    #[value(name = "project_configuration", alias = "project-configuration")]
    ProjectConfiguration,
    #[value(name = "workspace_instructions", alias = "workspace-instructions")]
    WorkspaceInstructions,
    #[value(name = "mcp_processes", alias = "mcp-processes")]
    McpProcesses,
    #[value(name = "hooks_extensions", alias = "hooks-extensions")]
    HooksExtensions,
    #[value(name = "provider_credentials", alias = "provider-credentials")]
    ProviderCredentials,
    #[value(name = "external_paths", alias = "external-paths")]
    ExternalPaths,
}

impl CliProjectTrustCapability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProjectConfiguration => "project_configuration",
            Self::WorkspaceInstructions => "workspace_instructions",
            Self::McpProcesses => "mcp_processes",
            Self::HooksExtensions => "hooks_extensions",
            Self::ProviderCredentials => "provider_credentials",
            Self::ExternalPaths => "external_paths",
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::Parser;

    use super::{
        Args, CliApprovalPolicy, CliProjectTrustCapability, Command, ProviderCommand, TrustCommand,
    };

    #[test]
    fn approval_defaults_to_ask() {
        let args = Args::parse_from(["rove", "inspect"]);
        assert!(matches!(args.approval, CliApprovalPolicy::Ask));
    }

    #[test]
    fn qualified_agent_selector_parses_as_a_global_option() {
        let args = Args::parse_from(["rove", "exec", "--agent", "workspace:ops", "inspect"]);

        assert_eq!(args.agent.as_deref(), Some("workspace:ops"));
    }

    #[test]
    fn trust_project_is_explicit_and_global() {
        let default = Args::parse_from(["rove", "inspect"]);
        let trusted = Args::parse_from(["rove", "exec", "--trust-project", "inspect"]);

        assert!(!default.trust_project);
        assert!(trusted.trust_project);
    }

    #[test]
    fn sessions_subcommand_parses_without_message() {
        let args = Args::parse_from(["rove", "sessions"]);

        assert!(args.message().is_none());
        assert!(matches!(args.command, Some(Command::Sessions)));
    }

    #[test]
    fn dump_config_subcommand_parses_without_message() {
        let args = Args::parse_from(["rove", "dump-config"]);

        assert!(args.message().is_none());
        assert!(matches!(args.command, Some(Command::DumpConfig)));
    }

    #[test]
    fn dump_config_is_a_sync_fast_path() {
        let args = Args::parse_from(["rove", "dump-config"]);

        assert!(args.is_sync_fast_path());
    }

    #[test]
    fn provider_migrate_is_dry_run_by_default_and_accepts_explicit_apply() {
        let dry_run = Args::parse_from(["rove", "provider", "migrate"]);
        assert!(matches!(
            dry_run.command,
            Some(Command::Provider {
                command: ProviderCommand::Migrate { apply: false, .. }
            })
        ));
        assert!(!dry_run.is_sync_fast_path());

        let apply = Args::parse_from([
            "rove",
            "--trust-project",
            "provider",
            "migrate",
            "--apply",
            "--rewrite-workspace-config",
        ]);
        assert!(matches!(
            apply.command,
            Some(Command::Provider {
                command: ProviderCommand::Migrate {
                    apply: true,
                    rewrite_workspace_config: true,
                    ..
                }
            })
        ));
    }

    #[test]
    fn provider_real_use_commands_parse_secret_references_without_values() {
        let add = Args::parse_from([
            "rove",
            "provider",
            "add",
            "siliconflow",
            "--provider",
            "openai",
            "--base-url",
            "https://api.siliconflow.cn/v1",
            "--model",
            "deepseek-ai/DeepSeek-V3.2",
            "--secret-env",
            "SILICONFLOW_API_KEY",
        ]);
        assert!(matches!(
            add.command,
            Some(Command::Provider {
                command: ProviderCommand::Add {
                    secret_env: Some(ref name),
                    ..
                }
            }) if name == "SILICONFLOW_API_KEY"
        ));

        for command in ["test", "use"] {
            let parsed = Args::parse_from(["rove", "provider", command, "siliconflow"]);
            assert!(matches!(parsed.command, Some(Command::Provider { .. })));
        }
        let list = Args::parse_from(["rove", "provider", "list"]);
        assert!(matches!(
            list.command,
            Some(Command::Provider {
                command: ProviderCommand::List
            })
        ));
    }

    #[test]
    fn no_args_selects_tui_async_path() {
        let args = Args::parse_from(["rove"]);

        assert!(args.message().is_none());
        assert!(args.command.is_none());
        assert!(!args.is_sync_fast_path());
        assert!(args.is_tui());
    }

    #[test]
    fn tui_subcommand_accepts_global_runtime_options() {
        let args = Args::parse_from(["rove", "tui", "--model", "fake", "--approval", "never"]);

        assert!(args.is_tui());
        assert!(matches!(args.command, Some(Command::Tui)));
        assert_eq!(args.model.as_deref(), Some("fake"));
        assert!(matches!(args.approval, CliApprovalPolicy::Never));
        assert!(args.message().is_none());
    }

    #[test]
    fn repl_subcommand_selects_line_oriented_interface() {
        let args = Args::parse_from(["rove", "repl", "--model", "fake"]);

        assert!(matches!(args.command, Some(Command::Repl)));
        assert_eq!(args.model.as_deref(), Some("fake"));
        assert!(!args.is_tui());
        assert!(args.message().is_none());
    }

    #[test]
    fn quoted_task_parses_as_initial_prompt() {
        let args = Args::parse_from(["rove", "analyze this project"]);

        assert_eq!(args.message().as_deref(), Some("analyze this project"));
        assert!(args.command.is_none());
    }

    #[test]
    fn unquoted_multi_word_task_parses_as_initial_prompt() {
        let args = Args::try_parse_from(["rove", "analyze", "this", "project"]).unwrap();

        assert_eq!(args.message().as_deref(), Some("analyze this project"));
        assert!(args.command.is_none());
    }

    #[test]
    fn exec_subcommand_parses_noninteractive_message() {
        let args = Args::parse_from(["rove", "exec", "analyze this project"]);

        assert!(args.message().is_none());
        match args.command {
            Some(Command::Exec { message, .. }) => {
                assert_eq!(message, vec!["analyze this project".to_string()]);
            }
            other => panic!("expected exec subcommand, got {other:?}"),
        }
    }

    #[test]
    fn exec_subcommand_joins_unquoted_multi_word_message() {
        let args = Args::parse_from(["rove", "exec", "analyze", "this", "project"]);

        assert!(args.message().is_none());
        match args.command {
            Some(Command::Exec { message, .. }) => {
                assert_eq!(message.join(" "), "analyze this project".to_string());
            }
            other => panic!("expected exec subcommand, got {other:?}"),
        }
    }

    #[test]
    fn exec_subcommand_requires_message() {
        let err = Args::try_parse_from(["rove", "exec"]).unwrap_err();

        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn runtime_flags_parse_after_exec_subcommand() {
        let args = Args::parse_from([
            "rove",
            "exec",
            "--model",
            "fake",
            "--approval",
            "never",
            "hello",
        ]);

        assert_eq!(args.model.as_deref(), Some("fake"));
        assert!(matches!(args.approval, CliApprovalPolicy::Never));
        match args.command {
            Some(Command::Exec { message, .. }) => assert_eq!(message, vec!["hello".to_string()]),
            other => panic!("expected exec subcommand, got {other:?}"),
        }
    }

    #[test]
    fn state_repair_subcommand_parses_without_message() {
        let args = Args::parse_from(["rove", "state", "repair"]);

        assert!(args.message().is_none());
        assert!(matches!(
            args.command,
            Some(Command::State {
                command: super::StateCommand::Repair
            })
        ));
    }

    #[test]
    fn state_cleanup_subcommand_parses_without_message() {
        let args = Args::parse_from(["rove", "state", "cleanup"]);

        assert!(args.message().is_none());
        assert!(matches!(
            args.command,
            Some(Command::State {
                command: super::StateCommand::Cleanup
            })
        ));
    }

    #[test]
    fn task_workspace_options_parse_for_standalone_runs() {
        let args = Args::parse_from([
            "rove",
            "--task-workspace",
            "standalone",
            "--task-base",
            "D:/rove-tasks",
            "do work",
        ]);

        assert_eq!(args.task_workspace.as_deref(), Some("standalone"));
        assert_eq!(args.task_base, Some(PathBuf::from("D:/rove-tasks")));
    }

    #[test]
    fn trust_subcommands_parse_capability_scoped_operations() {
        let args = Args::parse_from([
            "rove",
            "trust",
            "grant",
            "--capability",
            "provider_credentials",
            "--capability",
            "mcp-processes",
        ]);

        assert!(matches!(
            args.command,
            Some(Command::Trust {
                command: TrustCommand::Grant { capability }
            }) if capability == vec![
                CliProjectTrustCapability::ProviderCredentials,
                CliProjectTrustCapability::McpProcesses,
            ]
        ));
        assert!(!args.trust_project);
    }
}
