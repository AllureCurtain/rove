//! Bounded disk-backed artifact acceptance for delivery attempts.
//!
//! Local check commands are executed by the API's authorized tool path. This
//! module only verifies files in the managed worktree and combines those
//! externally obtained check results into durable evidence.

use std::collections::BTreeMap;
use std::path::Path;

use rove_foundation::boundary::resolve_workspace_read_path_without_links;
use rove_foundation::environment::{
    ExecutionEnvironment, LocalExecutionEnvironment, WorkspaceEntryKind,
};
use rove_foundation::root::Workspace;
use rove_foundation::secret_patterns::redact_secret_patterns;
use sha2::{Digest, Sha256};

use crate::ProductStoreError;
use crate::delivery::{
    DeliveryArtifactBaseline, DeliveryArtifactResult, DeliveryArtifactRule, DeliveryCheckResult,
    DeliveryValidationReport, DeliveryValidationStatus, delivery_invalid,
};

#[derive(Debug, Clone)]
pub struct DeliveryValidationRequest<'a, Check = DeliveryCheckResult> {
    pub attempt_id: &'a str,
    pub worktree: &'a Path,
    pub artifacts: &'a [DeliveryArtifactRule],
    pub baseline: &'a BTreeMap<String, DeliveryArtifactBaseline>,
    pub checks: &'a [Check],
    pub source_changed: bool,
}

fn check_rule(rule: &DeliveryArtifactRule) -> Result<(), ProductStoreError> {
    crate::validate_relative_path(&rule.path)?;
    if !(1..=crate::MAX_DELIVERY_ARTIFACT_BYTES).contains(&rule.max_bytes) {
        return Err(delivery_invalid("invalid artifact size limit"));
    }
    Ok(())
}

pub async fn capture_artifact_baseline(
    worktree: &Path,
    artifacts: &[DeliveryArtifactRule],
) -> Result<BTreeMap<String, DeliveryArtifactBaseline>, ProductStoreError> {
    let workspace =
        Workspace::open_repo(worktree).map_err(|error| delivery_invalid(error.to_string()))?;
    let environment = LocalExecutionEnvironment::new(&workspace);
    let mut baseline = BTreeMap::new();
    for rule in artifacts {
        check_rule(rule)?;
        match environment.filesystem().path_kind(&rule.path).await {
            Ok(None) => {
                baseline.insert(
                    rule.path.clone(),
                    DeliveryArtifactBaseline {
                        exists: false,
                        sha256: None,
                    },
                );
                continue;
            }
            Ok(Some(WorkspaceEntryKind::File))
                if resolve_workspace_read_path_without_links(&workspace.root, &rule.path)
                    .is_ok() => {}
            _ => {
                return Err(delivery_invalid(
                    "artifact baseline requires a regular workspace file",
                ));
            }
        }
        let read = environment
            .filesystem()
            .read_relative_bytes(&rule.path, rule.max_bytes)
            .await;
        let entry = match read {
            Ok(read) if !read.truncated => DeliveryArtifactBaseline {
                exists: true,
                sha256: Some(format!("{:x}", Sha256::digest(&read.bytes))),
            },
            Ok(_) => DeliveryArtifactBaseline {
                exists: true,
                sha256: None,
            },
            Err(error) => {
                return Err(delivery_invalid(format!(
                    "artifact baseline failed: {error}"
                )));
            }
        };
        baseline.insert(rule.path.clone(), entry);
    }
    Ok(baseline)
}

fn redacted(bytes: &[u8]) -> String {
    let text = rove_foundation::secrets::registry().redact_text(&String::from_utf8_lossy(bytes));
    redact_secret_patterns(text).0
}

pub fn verify_delivery_tree(
    worktree: &Path,
    mut report: DeliveryValidationReport,
) -> Result<DeliveryValidationReport, ProductStoreError> {
    for artifact in &mut report.artifacts {
        let Some(digest) = artifact.sha256.as_deref() else {
            continue;
        };
        if !crate::delivery_git::artifact_matches_tree(
            worktree,
            &report.source_tree,
            &artifact.path,
            digest,
        )? {
            let reason = "artifact is missing or has different bytes in the reviewed Git tree";
            artifact.failure_reasons.push(reason.to_owned());
            report
                .failure_reasons
                .push(format!("{}: {reason}", artifact.path));
            report.no_change = false;
            if report.status == DeliveryValidationStatus::Passed {
                report.status = DeliveryValidationStatus::Failed;
            }
        }
    }
    Ok(report)
}

pub async fn validate_delivery_attempt(
    request: DeliveryValidationRequest<'_>,
) -> Result<DeliveryValidationReport, ProductStoreError> {
    let started_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let workspace = Workspace::open_repo(request.worktree).map_err(|error| {
        delivery_invalid(format!("validation workspace is unavailable: {error}"))
    })?;
    let environment = LocalExecutionEnvironment::new(&workspace);
    let mut artifacts = Vec::new();
    let mut failures = Vec::new();
    let mut all_unchanged = true;

    for rule in request.artifacts {
        check_rule(rule)?;
        let baseline = request
            .baseline
            .get(&rule.path)
            .ok_or_else(|| delivery_invalid("artifact is missing its recorded baseline"))?;
        let kind = environment.filesystem().path_kind(&rule.path).await;
        let exists = matches!(kind, Ok(Some(_)));
        let regular_file = matches!(kind, Ok(Some(WorkspaceEntryKind::File)))
            && resolve_workspace_read_path_without_links(&workspace.root, &rule.path).is_ok();
        let mut result = DeliveryArtifactResult {
            path: rule.path.clone(),
            exists,
            regular_file,
            byte_length: 0,
            sha256: None,
            changed_from_baseline: false,
            missing_required_text: Vec::new(),
            content: None,
            content_truncated: false,
            failure_reasons: Vec::new(),
        };

        if !exists {
            result
                .failure_reasons
                .push("artifact does not exist in this worktree".into());
        } else if !regular_file {
            result
                .failure_reasons
                .push("artifact is not a regular workspace file".into());
        } else {
            match environment
                .filesystem()
                .read_relative_bytes(&rule.path, rule.max_bytes)
                .await
            {
                Ok(read) => {
                    result.byte_length = read.bytes.len() as u64;
                    result.content_truncated = read.truncated;
                    if read.truncated {
                        result.failure_reasons.push(format!(
                            "artifact exceeds the {} byte limit",
                            rule.max_bytes
                        ));
                    } else {
                        let digest = format!("{:x}", Sha256::digest(&read.bytes));
                        result.changed_from_baseline = !baseline.exists
                            || baseline
                                .sha256
                                .as_ref()
                                .is_some_and(|previous| *previous != digest);
                        result.sha256 = Some(digest);
                        match std::str::from_utf8(&read.bytes) {
                            Ok(text) => {
                                for required in &rule.required_text {
                                    if !text.contains(required) {
                                        result.missing_required_text.push(required.clone());
                                    }
                                }
                                result.content = Some(redacted(&read.bytes));
                            }
                            Err(_) if !rule.required_text.is_empty() => {
                                result.failure_reasons.push(
                                    "artifact is not UTF-8 but required_text is configured".into(),
                                )
                            }
                            Err(_) => {}
                        }
                        if !result.missing_required_text.is_empty() {
                            result.failure_reasons.push(
                                "artifact content does not match repository-specific requirements"
                                    .into(),
                            );
                        }
                        if rule.must_change && !result.changed_from_baseline {
                            result
                                .failure_reasons
                                .push("artifact is unchanged from this attempt's baseline".into());
                        }
                    }
                }
                Err(error) => result
                    .failure_reasons
                    .push(format!("artifact read failed: {error}")),
            }
        }

        all_unchanged &= !result.changed_from_baseline;
        failures.extend(
            result
                .failure_reasons
                .iter()
                .map(|reason| format!("{}: {reason}", rule.path)),
        );
        artifacts.push(result);
    }

    let checks_need_review = request.checks.iter().any(|check| check.exit_code.is_none());
    for check in request.checks {
        if let Some(reason) = &check.failure_reason {
            failures.push(format!("check `{}`: {reason}", check.command));
        } else if check.exit_code != Some(0) {
            failures.push(format!(
                "check `{}` has no successful exit status",
                check.command
            ));
        }
    }

    let no_change = failures.is_empty()
        && !request.source_changed
        && all_unchanged
        && request.artifacts.iter().all(|rule| !rule.must_change);
    let status = if checks_need_review {
        DeliveryValidationStatus::NeedsReview
    } else if failures.is_empty() {
        DeliveryValidationStatus::Passed
    } else {
        DeliveryValidationStatus::Failed
    };

    Ok(DeliveryValidationReport {
        id: ulid::Ulid::new().to_string(),
        attempt_id: request.attempt_id.to_string(),
        status,
        artifacts,
        checks: request.checks.to_vec(),
        failure_reasons: failures,
        no_change,
        target_commit: String::new(),
        worktree_head: String::new(),
        source_tree: String::new(),
        started_at,
        finished_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn repository() -> (TempDir, std::path::PathBuf) {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        std::fs::create_dir(repo.join(".git")).unwrap();
        std::fs::write(repo.join("output.txt"), "old repo-a\n").unwrap();
        (temp, repo)
    }

    #[tokio::test]
    async fn stale_artifact_fails_even_when_model_claimed_completion() {
        let (_temp, repo) = repository();
        let artifacts = vec![DeliveryArtifactRule {
            path: "output.txt".into(),
            required_text: vec!["repo-a".into()],
            must_change: true,
            max_bytes: 1024,
        }];
        let baseline = capture_artifact_baseline(&repo, &artifacts).await.unwrap();
        let checks = Vec::new();
        let result = validate_delivery_attempt(DeliveryValidationRequest {
            attempt_id: "attempt-1",
            worktree: &repo,
            artifacts: &artifacts,
            baseline: &baseline,
            checks: &checks,
            source_changed: true,
        })
        .await
        .unwrap();
        assert_eq!(result.status, DeliveryValidationStatus::Failed);
        assert!(!result.artifacts[0].changed_from_baseline);
        assert!(
            result
                .failure_reasons
                .iter()
                .any(|reason| reason.contains("unchanged"))
        );
    }

    #[tokio::test]
    async fn unavailable_local_check_requires_review_and_never_passes() {
        let (_temp, repo) = repository();
        let checks = vec![DeliveryCheckResult {
            command: "cargo test".into(),
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            truncated: false,
            duration_ms: 0,
            failure_reason: Some("no authorized execution result".into()),
        }];
        let result = validate_delivery_attempt(DeliveryValidationRequest {
            attempt_id: "attempt-2",
            worktree: &repo,
            artifacts: &[],
            baseline: &BTreeMap::new(),
            checks: &checks,
            source_changed: true,
        })
        .await
        .unwrap();
        assert_eq!(result.status, DeliveryValidationStatus::NeedsReview);
        assert!(!result.no_change);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn new_artifact_must_be_written_at_the_declared_path() {
        let (_temp, repo) = repository();
        let artifacts = [DeliveryArtifactRule {
            path: "result.txt".into(),
            required_text: vec!["repo-a".into()],
            must_change: true,
            max_bytes: 1024,
        }];
        let baseline = capture_artifact_baseline(&repo, &artifacts).await.unwrap();
        let request = DeliveryValidationRequest {
            attempt_id: "attempt-3",
            worktree: &repo,
            artifacts: &artifacts,
            baseline: &baseline,
            checks: &[],
            source_changed: true,
        };
        let result_path = repo.join("result.txt");
        std::os::unix::fs::symlink("output.txt", &result_path).unwrap();
        assert!(capture_artifact_baseline(&repo, &artifacts).await.is_err());
        let linked = validate_delivery_attempt(request.clone()).await.unwrap();
        assert_eq!(linked.status, DeliveryValidationStatus::Failed);
        assert!(!linked.artifacts[0].regular_file);
        assert!(linked.artifacts[0].content.is_none());

        std::fs::remove_file(&result_path).unwrap();
        std::fs::write(result_path, "new repo-a").unwrap();
        let written = validate_delivery_attempt(request).await.unwrap();
        assert_eq!(written.status, DeliveryValidationStatus::Passed);
        assert!(written.artifacts[0].changed_from_baseline);
    }
}
