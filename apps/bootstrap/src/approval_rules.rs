//! Operator-owned approval rules, outside the writable workspace.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use fs2::FileExt;
use rove_core::ToolError;
use rove_foundation::approval_rules::{
    ApprovalRule, ApprovalRuleChoice, ApprovalRuleGrant, ApprovalRuleScope,
};
use rove_foundation::prompt_metadata::stable_hash;
use rove_foundation::types::{PendingToolApproval, ToolApprovalProvider, ToolApprovalRequest};
use serde::{Deserialize, Serialize};

use crate::{AppConfig, WorkspaceStateLayout};

const MAX_RULES: usize = 256;
const MAX_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone)]
pub struct ApprovalRuleStore {
    layout: WorkspaceStateLayout,
    authority: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    rules: Vec<StoredRule>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRule {
    authority: String,
    rule: ApprovalRule,
}

impl ApprovalRuleStore {
    pub fn for_config(config: &AppConfig) -> Result<Option<Self>, ToolError> {
        let Some(roots) = &config.user_state_roots else {
            return Ok(None);
        };
        let digests = crate::capability_digest_map_with_roots(
            &config.source_summary.workspace_root,
            Some(&config.effective_mcp_config_path()),
            None,
            Some(roots),
        );
        let root = &config.source_summary.workspace_root;
        let kind = if root.join(".git").exists() {
            rove_foundation::root::WorkspaceKind::Repo
        } else {
            rove_foundation::root::WorkspaceKind::Folder
        };
        let authority = serde_json::to_string(&(
            crate::workspace_identity_digest(root, kind),
            &config.tool,
            &config.hooks,
            digests.get(crate::CAP_MCP_PROCESSES),
            digests.get(crate::CAP_HOOKS_EXTENSIONS),
        ))
        .map_err(|_| denied("could not bind approval rule policy"))?;
        Ok(Some(Self {
            layout: roots.workspace_layout(&config.source_summary.workspace_root),
            authority: stable_hash(&authority),
        }))
    }

    fn directory(&self) -> Result<PathBuf, ToolError> {
        self.layout
            .ensure()
            .map_err(|_| denied("approval rule storage is unavailable"))?;
        let directory = self
            .layout
            .workspace_dir
            .canonicalize()
            .map_err(storage_error)?;
        if directory.starts_with(&self.layout.canonical_workspace_root) {
            return Err(denied("approval rules must be outside the workspace"));
        }
        Ok(directory)
    }

    fn with_document<T>(
        &self,
        update: impl FnOnce(&mut Document) -> Result<(T, bool), ToolError>,
    ) -> Result<T, ToolError> {
        let directory = self.directory()?;
        let lock_path = directory.join("approval-rules.lock");
        safe_regular_file(&lock_path)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(storage_error)?;
        safe_regular_file(&lock_path)?;
        lock.try_lock_exclusive()
            .map_err(|_| denied("approval rule storage is busy"))?;
        let path = directory.join("approval-rules.json");
        safe_regular_file(&path)?;
        let mut document = match fs::File::open(&path) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(MAX_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(storage_error)?;
                if bytes.len() as u64 > MAX_BYTES {
                    return Err(denied("approval rules exceed storage limit"));
                }
                serde_json::from_slice::<Document>(&bytes)
                    .map_err(|_| denied("approval rules are invalid"))?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Document {
                version: 1,
                rules: Vec::new(),
            },
            Err(error) => return Err(storage_error(error)),
        };
        if document.version != 1 || document.rules.len() > MAX_RULES {
            return Err(denied("unsupported approval rules"));
        }
        let (result, changed) = update(&mut document)?;
        if changed {
            let bytes = serde_json::to_vec(&document)
                .map_err(|_| denied("could not encode approval rules"))?;
            if bytes.len() as u64 > MAX_BYTES {
                return Err(denied("approval rules exceed storage limit"));
            }
            let mut file = tempfile::NamedTempFile::new_in(&directory).map_err(storage_error)?;
            file.write_all(&bytes)
                .and_then(|_| file.as_file().sync_all())
                .map_err(storage_error)?;
            file.persist(&path)
                .map_err(|error| storage_error(error.error))?;
            #[cfg(unix)]
            fs::File::open(&directory)
                .and_then(|file| file.sync_all())
                .map_err(storage_error)?;
        }
        Ok(result)
    }

    pub fn list(&self) -> Result<Vec<ApprovalRule>, ToolError> {
        self.with_document(|document| {
            Ok((
                document
                    .rules
                    .iter()
                    .map(|entry| {
                        let mut rule = entry.rule.clone();
                        rule.active = entry.authority == self.authority;
                        rule
                    })
                    .collect(),
                false,
            ))
        })
    }

    pub fn revoke(&self, id: &str) -> Result<bool, ToolError> {
        if id.len() > 128 {
            return Err(denied("invalid approval rule id"));
        }
        self.with_document(|document| {
            let old = document.rules.len();
            document.rules.retain(|entry| entry.rule.id != id);
            let removed = old != document.rules.len();
            Ok((removed, removed))
        })
    }

    pub fn grant(
        &self,
        request: &ToolApprovalRequest,
        choice: &ApprovalRuleChoice,
    ) -> Result<String, ToolError> {
        validate_choice(request, choice)?;
        let session_id = match choice.scope {
            ApprovalRuleScope::Project => None,
            ApprovalRuleScope::Session => Some(
                request
                    .session_id
                    .ok_or_else(|| denied("session identity unavailable"))?
                    .to_string(),
            ),
        };
        let prefix = choice
            .command_prefix
            .as_ref()
            .map(|value| value.split_whitespace().collect::<Vec<_>>().join(" "));
        let identity = serde_json::to_string(&(
            &self.authority,
            &request.name,
            choice.scope,
            &session_id,
            &prefix,
        ))
        .map_err(|_| denied("could not bind approval rule"))?;
        let id = stable_hash(&identity);
        self.with_document(|document| {
            if document.rules.iter().any(|entry| entry.rule.id == id) {
                return Ok((id.clone(), false));
            }
            if document.rules.len() >= MAX_RULES {
                return Err(denied("approval rule limit reached; revoke unused rules"));
            }
            document.rules.push(StoredRule {
                authority: self.authority.clone(),
                rule: ApprovalRule {
                    active: true,
                    id: id.clone(),
                    tool: request.name.clone(),
                    scope: choice.scope,
                    session_id,
                    command_prefix: prefix,
                },
            });
            Ok((id, true))
        })
    }

    fn matching(&self, request: &ToolApprovalRequest) -> Result<Option<String>, ToolError> {
        Ok(self
            .list()?
            .into_iter()
            .find(|rule| {
                rule.active
                    && rule.tool == request.name
                    && (rule.scope == ApprovalRuleScope::Project
                        || rule.session_id == request.session_id.map(|id| id.to_string()))
                    && rule
                        .command_prefix
                        .as_ref()
                        .is_none_or(|prefix| command_matches(request, prefix))
            })
            .map(|rule| rule.id))
    }
}

fn safe_regular_file(path: &Path) -> Result<(), ToolError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                return Err(denied("approval rule storage must be regular files"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if metadata.nlink() != 1 {
                    return Err(denied("approval rule storage must not be hard linked"));
                }
            }
            #[cfg(windows)]
            {
                let file = fs::File::open(path).map_err(storage_error)?;
                if winapi_util::file::information(&file)
                    .map_err(storage_error)?
                    .number_of_links()
                    != 1
                {
                    return Err(denied("approval rule storage must not be hard linked"));
                }
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(storage_error(error)),
    }
}

fn denied(reason: &str) -> ToolError {
    ToolError::PermissionDenied {
        reason: reason.into(),
    }
}
fn storage_error(_: std::io::Error) -> ToolError {
    denied("approval rule storage failed")
}

/// A deliberately narrow grammar: literal argv words, never shell syntax.
fn literal_words(command: &str) -> Option<Vec<&str>> {
    if command.is_empty()
        || command.len() > 512
        || command
            .bytes()
            .any(|byte| !(byte.is_ascii_alphanumeric() || b" _-./:=,+@".contains(&byte)))
    {
        return None;
    }
    let words: Vec<_> = command.split_ascii_whitespace().collect();
    if words.is_empty() || words.len() > 64 || words[0].contains('=') {
        return None;
    }
    Some(words)
}

fn command_matches(request: &ToolApprovalRequest, prefix: &str) -> bool {
    request.name == "run_shell"
        && literal_words(prefix)
            .zip(
                request
                    .args
                    .get("command")
                    .and_then(|value| value.as_str())
                    .and_then(literal_words),
            )
            .is_some_and(|(prefix, command)| command.starts_with(&prefix))
}

fn validate_choice(
    request: &ToolApprovalRequest,
    choice: &ApprovalRuleChoice,
) -> Result<(), ToolError> {
    if request.name.is_empty()
        || request.name.len() > 135
        || !request
            .name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err(denied("invalid approval tool name"));
    }
    if let Some(prefix) = &choice.command_prefix {
        if !command_matches(request, prefix) {
            return Err(denied(
                "command prefix must match literal words in the pending shell command",
            ));
        }
        if rove_foundation::secrets::registry()
            .redact_text_with_count(prefix)
            .1
            > 0
        {
            return Err(denied("approval rules cannot contain credentials"));
        }
    }
    Ok(())
}

#[derive(Debug)]
struct RequestGrant {
    request: ToolApprovalRequest,
    choice: Weak<Mutex<Option<ApprovalRuleChoice>>>,
}
impl ApprovalRuleGrant for RequestGrant {
    fn grant(&self, choice: &ApprovalRuleChoice) -> Result<String, ToolError> {
        validate_choice(&self.request, choice)?;
        if choice.scope == ApprovalRuleScope::Session && self.request.session_id.is_none() {
            return Err(denied("session identity unavailable"));
        }
        let pending = self
            .choice
            .upgrade()
            .ok_or_else(|| denied("approval expired"))?;
        let mut staged = pending.lock().map_err(|_| denied("approval unavailable"))?;
        if staged.is_some() {
            return Err(denied("approval choice already submitted"));
        }
        *staged = Some(choice.clone());
        Ok(self.request.call_id.to_string())
    }
}

pub struct RuleApprovalProvider {
    pub store: ApprovalRuleStore,
    pub inner: Arc<dyn ToolApprovalProvider>,
}
#[async_trait]
impl ToolApprovalProvider for RuleApprovalProvider {
    async fn begin_approval(
        &self,
        mut request: ToolApprovalRequest,
    ) -> Result<PendingToolApproval, ToolError> {
        request.rule_grant = None;
        if let Some(id) = self.store.matching(&request)? {
            return Ok(PendingToolApproval::approved_by_rule(id));
        }
        let original = request.clone();
        let choice = Arc::new(Mutex::new(None));
        request.rule_grant = Some(Arc::new(RequestGrant {
            request: original.clone(),
            choice: Arc::downgrade(&choice),
        }));
        let pending = self.inner.begin_approval(request).await?;
        let store = self.store.clone();
        Ok(PendingToolApproval::with_feedback(async move {
            use rove_foundation::types::{ApprovalDecision, ToolApprovalResolution};
            let resolution = pending.resolution().await;
            // This future owns the only durable-grant authority. Dropping the
            // pending response (cancel, failed API persistence, closed UI) drops
            // its staged choice without touching disk. No await separates the
            // accepted response, rule commit, and returned approval.
            let staged = match choice.lock() {
                Ok(mut staged) => staged.take(),
                Err(_) => return ToolApprovalResolution::from(ApprovalDecision::Reject),
            };
            if resolution.decision == ApprovalDecision::Approve
                && let Some(staged) = staged
                && store.grant(&original, &staged).is_err()
            {
                return ToolApprovalResolution::from(ApprovalDecision::Reject);
            }
            resolution
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_foundation::types::{ApprovalDecision, CallId, SessionId};

    fn fixture() -> (
        tempfile::TempDir,
        AppConfig,
        ApprovalRuleStore,
        ToolApprovalRequest,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let mut config = AppConfig::default();
        config.source_summary.workspace_root = workspace.canonicalize().unwrap();
        config.user_state_roots = Some(crate::UserStateRoots::from_root(temp.path().join("user")));
        let store = ApprovalRuleStore::for_config(&config).unwrap().unwrap();
        let request = ToolApprovalRequest {
            call_id: CallId::new(),
            name: "run_shell".into(),
            args: serde_json::json!({"command":"cargo test --lib"}),
            reason: "test".into(),
            session_id: Some(SessionId::new()),
            rule_grant: None,
        };
        (temp, config, store, request)
    }

    #[test]
    fn rules_survive_restart_isolate_sessions_and_revoke() {
        let (_temp, config, store, mut request) = fixture();
        let choice = ApprovalRuleChoice {
            scope: ApprovalRuleScope::Session,
            command_prefix: Some("cargo test".into()),
        };
        let id = store.grant(&request, &choice).unwrap();
        assert_eq!(store.grant(&request, &choice).unwrap(), id);
        let reopened = ApprovalRuleStore::for_config(&config).unwrap().unwrap();
        assert_eq!(reopened.matching(&request).unwrap(), Some(id.clone()));
        request.session_id = Some(SessionId::new());
        assert!(reopened.matching(&request).unwrap().is_none());
        assert!(reopened.revoke(&id).unwrap());
        assert!(!reopened.revoke(&id).unwrap());
        assert!(reopened.list().unwrap().is_empty());
    }

    #[test]
    fn prefix_matching_refuses_shell_syntax_and_token_prefix_confusion() {
        let (_temp, _, store, mut request) = fixture();
        store
            .grant(
                &request,
                &ApprovalRuleChoice {
                    scope: ApprovalRuleScope::Project,
                    command_prefix: Some("cargo test".into()),
                },
            )
            .unwrap();
        for command in [
            "cargo testing",
            "cargo test; echo escaped",
            "cargo test && echo escaped",
            "cargo test | sh",
            "cargo test $(echo escaped)",
            "cargo test `echo escaped`",
            "cargo test > out",
            "cargo test\nwhoami",
            "cargo test %COMSPEC%",
            "cargo test *.rs",
            "cargo test \"arg\"",
            "X=y cargo test",
        ] {
            request.args = serde_json::json!({"command":command});
            assert!(store.matching(&request).unwrap().is_none(), "{command}");
        }
        request.args = serde_json::json!({"command":"cargo test --lib extra"});
        assert!(store.matching(&request).unwrap().is_some());
        request.name = "run_shell_pty".into();
        assert!(store.matching(&request).unwrap().is_none());
    }

    #[test]
    fn rules_are_workspace_isolated_and_policy_changes_invalidate_them() {
        let (_temp, mut config, store, request) = fixture();
        store
            .grant(
                &request,
                &ApprovalRuleChoice {
                    scope: ApprovalRuleScope::Project,
                    command_prefix: None,
                },
            )
            .unwrap();
        config.tool.web_fetch.enabled = !config.tool.web_fetch.enabled;
        let changed = ApprovalRuleStore::for_config(&config).unwrap().unwrap();
        assert!(changed.matching(&request).unwrap().is_none());
        assert!(!changed.list().unwrap()[0].active);
        let other = config.source_summary.workspace_root.with_file_name("other");
        fs::create_dir(&other).unwrap();
        config.source_summary.workspace_root = other;
        assert!(
            ApprovalRuleStore::for_config(&config)
                .unwrap()
                .unwrap()
                .list()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn default_mcp_catalog_changes_invalidate_rules() {
        for user_catalog in [false, true] {
            let (_temp, mut config, _, request) = fixture();
            config.tool.mcp_config_path.clear();
            let path = if user_catalog {
                let layout = config
                    .user_state_roots
                    .as_ref()
                    .unwrap()
                    .workspace_layout(&config.source_summary.workspace_root);
                layout.ensure().unwrap();
                layout.mcp_catalog
            } else {
                config
                    .source_summary
                    .workspace_root
                    .join(".rove/mcp_servers.json")
            };
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, r#"{"mcpServers":{"test":{"command":"old-server"}}}"#).unwrap();
            assert_eq!(config.effective_mcp_config_path(), path);
            let store = ApprovalRuleStore::for_config(&config).unwrap().unwrap();
            store
                .grant(
                    &request,
                    &ApprovalRuleChoice {
                        scope: ApprovalRuleScope::Project,
                        command_prefix: None,
                    },
                )
                .unwrap();
            fs::write(&path, r#"{"mcpServers":{"test":{"command":"new-server"}}}"#).unwrap();
            let changed = ApprovalRuleStore::for_config(&config).unwrap().unwrap();
            assert!(changed.matching(&request).unwrap().is_none());
            assert!(!changed.list().unwrap()[0].active);
        }
    }

    #[test]
    fn replacing_workspace_at_same_path_invalidates_rules_but_editing_does_not() {
        let (_temp, config, store, request) = fixture();
        store
            .grant(
                &request,
                &ApprovalRuleChoice {
                    scope: ApprovalRuleScope::Project,
                    command_prefix: None,
                },
            )
            .unwrap();
        let root = &config.source_summary.workspace_root;
        fs::write(root.join("source.rs"), "edit").unwrap();
        assert!(
            ApprovalRuleStore::for_config(&config)
                .unwrap()
                .unwrap()
                .matching(&request)
                .unwrap()
                .is_some()
        );
        fs::rename(root, root.with_file_name("old-workspace")).unwrap();
        fs::create_dir(root).unwrap();
        assert!(
            ApprovalRuleStore::for_config(&config)
                .unwrap()
                .unwrap()
                .matching(&request)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn maximum_mcp_identity_can_be_granted() {
        let (_temp, _, store, mut request) = fixture();
        request.name = format!("mcp__{}__{}", "s".repeat(64), "t".repeat(64));
        assert_eq!(request.name.len(), 135);
        store
            .grant(
                &request,
                &ApprovalRuleChoice {
                    scope: ApprovalRuleScope::Project,
                    command_prefix: None,
                },
            )
            .unwrap();
        assert!(store.matching(&request).unwrap().is_some());
    }

    struct Capture {
        request: Mutex<Option<ToolApprovalRequest>>,
        response: Mutex<Option<tokio::sync::oneshot::Receiver<ApprovalDecision>>>,
    }
    #[async_trait]
    impl ToolApprovalProvider for Capture {
        async fn begin_approval(
            &self,
            request: ToolApprovalRequest,
        ) -> Result<PendingToolApproval, ToolError> {
            *self.request.lock().unwrap() = Some(request);
            let response = self.response.lock().unwrap().take().unwrap();
            Ok(PendingToolApproval::new(async {
                response.await.unwrap_or(ApprovalDecision::Reject)
            }))
        }
    }

    #[tokio::test]
    async fn scoped_choices_commit_only_after_live_approval_and_expire_without_polling() {
        for outcome in ["approve", "reject", "drop", "closed", "storage-failed"] {
            let (_temp, _, store, request) = fixture();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let inner = Arc::new(Capture {
                request: Mutex::new(None),
                response: Mutex::new(Some(rx)),
            });
            let provider = RuleApprovalProvider {
                store: store.clone(),
                inner: inner.clone(),
            };
            let pending = provider.begin_approval(request).await.unwrap();
            let grant = inner
                .request
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .rule_grant
                .clone()
                .unwrap();
            let choice = ApprovalRuleChoice {
                scope: ApprovalRuleScope::Project,
                command_prefix: None,
            };
            grant.grant(&choice).unwrap();
            assert!(grant.grant(&choice).is_err(), "choice must be single-use");
            assert!(store.list().unwrap().is_empty(), "staging must not persist");
            match outcome {
                "drop" => drop(pending),
                "closed" => {
                    drop(tx);
                    assert_eq!(pending.resolve().await, ApprovalDecision::Reject);
                }
                _ => {
                    if outcome == "storage-failed" {
                        fs::write(
                            store.directory().unwrap().join("approval-rules.json"),
                            "invalid",
                        )
                        .unwrap();
                    }
                    let decision = if outcome == "reject" {
                        ApprovalDecision::Reject
                    } else {
                        ApprovalDecision::Approve
                    };
                    tx.send(decision).unwrap();
                    let expected = if outcome == "storage-failed" {
                        ApprovalDecision::Reject
                    } else {
                        decision
                    };
                    assert_eq!(pending.resolve().await, expected);
                }
            }
            assert!(
                grant.grant(&choice).is_err(),
                "resolved/dropped handle must expire"
            );
            if outcome != "storage-failed" {
                assert_eq!(
                    store.list().unwrap().len(),
                    usize::from(outcome == "approve")
                );
            }
        }
    }

    #[test]
    fn storage_is_bounded_and_fails_closed_on_corruption_or_workspace_location() {
        let (_temp, mut config, store, request) = fixture();
        let directory = store.directory().unwrap();
        fs::write(directory.join("approval-rules.json"), "corrupt").unwrap();
        assert!(store.matching(&request).is_err());
        fs::write(
            directory.join("approval-rules.json"),
            vec![b'x'; MAX_BYTES as usize + 1],
        )
        .unwrap();
        assert!(store.list().is_err());
        config.user_state_roots = Some(crate::UserStateRoots::from_root(
            config.source_summary.workspace_root.join("data"),
        ));
        assert!(
            ApprovalRuleStore::for_config(&config)
                .unwrap()
                .unwrap()
                .list()
                .is_err()
        );
    }

    struct Reject;
    #[async_trait]
    impl ToolApprovalProvider for Reject {
        async fn begin_approval(
            &self,
            request: ToolApprovalRequest,
        ) -> Result<PendingToolApproval, ToolError> {
            assert!(request.rule_grant.is_some());
            Ok(PendingToolApproval::new(async { ApprovalDecision::Reject }))
        }
    }

    #[tokio::test]
    async fn only_explicit_grants_skip_the_interactive_provider() {
        let (_temp, _, store, request) = fixture();
        let provider = RuleApprovalProvider {
            store: store.clone(),
            inner: Arc::new(Reject),
        };
        assert_eq!(
            provider
                .begin_approval(request.clone())
                .await
                .unwrap()
                .resolve()
                .await,
            ApprovalDecision::Reject
        );
        assert!(store.list().unwrap().is_empty());
        store
            .grant(
                &request,
                &ApprovalRuleChoice {
                    scope: ApprovalRuleScope::Project,
                    command_prefix: None,
                },
            )
            .unwrap();
        let pending = provider.begin_approval(request).await.unwrap();
        assert!(pending.rule_id().is_some());
        assert_eq!(pending.resolve().await, ApprovalDecision::Approve);
    }

    #[tokio::test]
    async fn rule_provider_preserves_rejection_feedback_from_inner_provider() {
        struct RejectWithFeedback;
        #[async_trait]
        impl ToolApprovalProvider for RejectWithFeedback {
            async fn begin_approval(
                &self,
                _request: ToolApprovalRequest,
            ) -> Result<PendingToolApproval, ToolError> {
                Ok(PendingToolApproval::with_feedback(async {
                    rove_foundation::types::ToolApprovalResolution {
                        decision: ApprovalDecision::Reject,
                        feedback: Some("keep public API unchanged".to_string()),
                    }
                }))
            }
        }

        let (_temp, _, store, request) = fixture();
        let provider = RuleApprovalProvider {
            store,
            inner: Arc::new(RejectWithFeedback),
        };
        let resolution = provider
            .begin_approval(request)
            .await
            .unwrap()
            .resolution()
            .await;
        assert_eq!(resolution.decision, ApprovalDecision::Reject);
        assert_eq!(
            resolution.feedback.as_deref(),
            Some("keep public API unchanged")
        );
    }
}
