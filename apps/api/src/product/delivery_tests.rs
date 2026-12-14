//! Exercise the product handlers against a real local repository and SQLite.
use std::path::{Path as FsPath, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use rove_app_bootstrap::{AppConfig, ProjectTrustRepository, UserStateRoots};
use rove_foundation::root::Workspace;
use rove_product_store::*;
use serde_json::json;

use super::delivery::*;
use super::delivery_batches::*;
use crate::ApiState;

fn git(root: &FsPath, args: &[&str]) -> String {
    let result = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Local Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap().trim().into()
}

struct Fixture {
    _temp: tempfile::TempDir,
    state: ApiState,
    origin: PathBuf,
    id: String,
}

impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let origin = base.join("project");
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-qb", "main"]);
        std::fs::write(origin.join("README.md"), "initial\n").unwrap();
        std::fs::write(origin.join(".gitignore"), ".rove/\n").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-qm", "initial"]);
        let workspace = Workspace::detect(&origin).unwrap();
        let mut config = AppConfig {
            data_root_override: Some(base.join("data")),
            ..AppConfig::default()
        };
        config.user_state_roots = Some(UserStateRoots::from_root(base.join("data")));
        config.rebase_to_workspace(&origin);
        let authority = Arc::new(ProjectTrustRepository::new(base.join("trust.json")));
        let state = ApiState::with_project_trust_repository(workspace, config, authority).unwrap();
        let workspace = state
            .product_store()
            .unwrap()
            .create_workspace(CreateProductWorkspaceRequest {
                root: origin.clone(),
                kind: ProductWorkspaceKind::Repo,
                display_name: None,
                pinned: false,
            })
            .await
            .unwrap();
        Self {
            _temp: temp,
            state,
            origin,
            id: workspace.id.to_string(),
        }
    }

    fn state(&self) -> State<ApiState> {
        State(self.state.clone())
    }

    async fn isolate(&self, key: &str) -> (StatusCode, DeliveryWorktree) {
        let (status, Json(worktree)) = create_isolated_session(
            self.state(),
            Path(self.id.clone()),
            Ok(Json(CreateIsolatedSessionRequest {
                idempotency_key: key.into(),
                target_branch: "main".into(),
                title: None,
                approval_policy: None,
            })),
        )
        .await
        .unwrap();
        (status, worktree)
    }

    async fn preview(&self, worktree: &DeliveryWorktree) -> DeliveryPreview {
        create_delivery_preview(
            self.state(),
            Path(worktree.id.clone()),
            Ok(Json(CreateDeliveryPreviewRequest {
                check_commands: vec![],
            })),
        )
        .await
        .unwrap()
        .1
        .0
    }
}

fn action(
    key: &str,
) -> Result<Json<DeliveryBatchActionRequest>, axum::extract::rejection::JsonRejection> {
    Ok(Json(DeliveryBatchActionRequest {
        idempotency_key: key.into(),
    }))
}

fn approval(
    preview: &DeliveryPreview,
) -> Result<Json<ApproveDeliveryMergeRequest>, axum::extract::rejection::JsonRejection> {
    Ok(Json(ApproveDeliveryMergeRequest {
        preview_id: preview.id.clone(),
        preview_fingerprint: preview.fingerprint.clone(),
    }))
}

#[tokio::test]
async fn delivery_isolation_sync_review_merge_and_cleanup_preserve_history() {
    let fixture = Fixture::new().await;
    let (created, worktree) = fixture.isolate("first").await;
    assert_eq!(created, StatusCode::CREATED);
    let (replay, existing) = fixture.isolate("first").await;
    assert_eq!(replay, StatusCode::OK);
    assert_eq!(existing.id, worktree.id);
    let session_detail =
        get_session_delivery_worktree(fixture.state(), Path(worktree.product_session_id.clone()))
            .await
            .unwrap()
            .0;
    assert_eq!(session_detail.worktree.id, worktree.id);
    let root = FsPath::new(&worktree.worktree_path);
    std::fs::write(root.join("output.txt"), "first").unwrap();
    let stale = fixture.preview(&worktree).await;
    std::fs::write(root.join("output.txt"), "second").unwrap();
    assert!(
        merge_delivery_worktree(fixture.state(), Path(worktree.id.clone()), approval(&stale))
            .await
            .is_err()
    );
    assert!(!fixture.origin.join("output.txt").exists());
    std::fs::write(fixture.origin.join("upstream"), "new target").unwrap();
    git(&fixture.origin, &["add", "upstream"]);
    git(&fixture.origin, &["commit", "-qm", "advance"]);
    let synced =
        synchronize_delivery_worktree(fixture.state(), Path(worktree.id.clone()), action("sync"))
            .await
            .unwrap()
            .0;
    assert_eq!(
        synced.worktree.base_commit,
        git(&fixture.origin, &["rev-parse", "HEAD"])
    );
    let repeated =
        synchronize_delivery_worktree(fixture.state(), Path(worktree.id.clone()), action("sync"))
            .await
            .unwrap()
            .0;
    assert_eq!(repeated.worktree.revision, synced.worktree.revision);
    std::fs::write(fixture.origin.join("README.md"), "keep these changes").unwrap();
    let preview = fixture.preview(&worktree).await;
    assert_eq!(preview.files.len(), 1);
    let delivered = merge_delivery_worktree(
        fixture.state(),
        Path(worktree.id.clone()),
        approval(&preview),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(delivered.worktree.status, DeliveryWorktreeStatus::Delivered);
    assert_eq!(
        std::fs::read_to_string(fixture.origin.join("output.txt")).unwrap(),
        "second"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.origin.join("README.md")).unwrap(),
        "keep these changes"
    );
    let head = git(&fixture.origin, &["rev-parse", "HEAD"]);
    let recovered = recover_delivery_worktree(
        fixture.state(),
        Path(worktree.id.clone()),
        action("recover"),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(
        recovered.worktree.delivered_commit.as_deref(),
        Some(head.as_str())
    );
    let cleanup = || {
        Ok(Json(CleanupDeliveryWorktreeRequest {
            acknowledge_unmerged_changes: false,
        }))
    };
    std::fs::write(root.join("later.txt"), "preserve me").unwrap();
    assert!(
        cleanup_delivery_worktree(fixture.state(), Path(worktree.id.clone()), cleanup())
            .await
            .is_err()
    );
    std::fs::remove_file(root.join("later.txt")).unwrap();
    let cleaned = cleanup_delivery_worktree(fixture.state(), Path(worktree.id.clone()), cleanup())
        .await
        .unwrap()
        .0;
    assert_eq!(cleaned.worktree.status, DeliveryWorktreeStatus::Cleaned);
    assert!(!root.exists());
    let detail = get_delivery_worktree(fixture.state(), Path(worktree.id.clone()))
        .await
        .unwrap()
        .0;
    assert_eq!(detail.latest_preview.unwrap().id, preview.id);
    let history = get_delivery_preview(fixture.state(), Path((worktree.id.clone(), stale.id)))
        .await
        .unwrap()
        .0;
    assert!(history.diff.contains("first"));
    let replay = merge_delivery_worktree(
        fixture.state(),
        Path(worktree.id.clone()),
        approval(&preview),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(replay.worktree.status, DeliveryWorktreeStatus::Cleaned);
    let workspace = fixture
        .state
        .product_store()
        .unwrap()
        .get_workspace(&worktree.workspace_id.parse().unwrap())
        .await
        .unwrap();
    fixture
        .state
        .product_state_store_for_product_workspace(&workspace)
        .unwrap();
    assert!(crate::open_product_workspace(&workspace).is_err());
    assert!(!root.exists());
    fixture.state.shutdown().await;
}

#[tokio::test]
async fn delivery_discard_requires_acknowledgement_and_keeps_the_other_checkout() {
    let fixture = Fixture::new().await;
    let (_, first) = fixture.isolate("one").await;
    let (_, second) = fixture.isolate("two").await;
    assert_ne!(first.workspace_id, second.workspace_id);
    assert_ne!(first.worktree_branch, second.worktree_branch);
    let root = FsPath::new(&first.worktree_path);
    std::fs::write(root.join("unmerged"), "discard this change").unwrap();
    let discard = |acknowledge_unmerged_changes| {
        Ok(Json(CleanupDeliveryWorktreeRequest {
            acknowledge_unmerged_changes,
        }))
    };
    assert!(
        discard_delivery_worktree(fixture.state(), Path(first.id.clone()), discard(false))
            .await
            .is_err()
    );
    let discarded =
        discard_delivery_worktree(fixture.state(), Path(first.id.clone()), discard(true))
            .await
            .unwrap()
            .0;
    assert_eq!(discarded.worktree.status, DeliveryWorktreeStatus::Discarded);
    assert!(
        discarded
            .latest_preview
            .unwrap()
            .diff
            .contains("discard this change")
    );
    assert!(!root.exists());
    assert!(
        FsPath::new(&second.worktree_path)
            .join("README.md")
            .exists()
    );
    assert!(!fixture.origin.join("unmerged").exists());
    assert!(
        validate_session_can_accept_message(
            &fixture.state,
            &first.product_session_id.parse().unwrap()
        )
        .await
        .is_err()
    );
    let head = git(&fixture.origin, &["rev-parse", "HEAD"]);
    let clean = fixture.preview(&second).await;
    assert!(clean.files.is_empty());
    let delivered = merge_delivery_worktree(fixture.state(), Path(second.id), approval(&clean))
        .await
        .unwrap()
        .0;
    assert_eq!(delivered.worktree.status, DeliveryWorktreeStatus::Delivered);
    assert_eq!(
        delivered.worktree.delivered_commit.as_deref(),
        Some(head.as_str())
    );
    assert_eq!(git(&fixture.origin, &["rev-parse", "HEAD"]), head);
    fixture.state.shutdown().await;
}

#[tokio::test]
async fn delivery_plan_batch_control_retry_and_exports_share_one_attempt_history() {
    let fixture = Fixture::new().await;
    // Keep the real dispatcher idle while driving pending and paused states.
    fixture.state.shutdown().await;
    let mut input: DeliveryPlanInput = serde_json::from_value(json!({
        "name":"Release", "task":"Write {{file}}", "repositories":[{
            "workspace_id":fixture.id, "target_branch":"main", "parameters":{"file":"result.txt"}
        }]
    }))
    .unwrap();
    let first = create_delivery_plan(fixture.state(), Ok(Json(input.clone())))
        .await
        .unwrap()
        .1
        .0;
    assert_eq!(
        list_delivery_plans(fixture.state())
            .await
            .unwrap()
            .plans
            .len(),
        1
    );
    input.expected_revision = Some(first.revision);
    input.name = "New release".into();
    let plan = update_delivery_plan(fixture.state(), Path(first.id.clone()), Ok(Json(input)))
        .await
        .unwrap()
        .0;
    assert_eq!(
        get_delivery_plan(fixture.state(), Path(first.id))
            .await
            .unwrap()
            .revision,
        plan.revision
    );
    let request = CreateDeliveryBatchRequest {
        plan_id: plan.id,
        expected_revision: plan.revision,
        concurrency_limit: 1,
        rollout_policy: DeliveryRolloutPolicy::Manual,
        items: vec![CreateDeliveryBatchItem {
            workspace_id: fixture.id.clone(),
            group: DeliveryGroup::Pilot,
            target_branch: None,
        }],
        idempotency_key: "create-batch".into(),
    };
    let batch = create_delivery_batch(fixture.state(), Ok(Json(request.clone())))
        .await
        .unwrap()
        .1
        .0;
    assert!(batch.rollout_released);
    assert_eq!(
        create_delivery_batch(fixture.state(), Ok(Json(request)))
            .await
            .unwrap()
            .0,
        StatusCode::OK
    );
    assert_eq!(
        list_delivery_batches(fixture.state())
            .await
            .unwrap()
            .batches
            .len(),
        1
    );
    let id = || Path(batch.id.clone());
    let item = &batch.items[0];
    let attempt = &item.attempts[0];
    assert!(
        release_delivery_rollout(fixture.state(), id(), action("release"))
            .await
            .is_err()
    );
    assert!(
        revalidate_delivery_worktree(
            fixture.state(),
            Path(attempt.worktree_id.clone()),
            action("validate")
        )
        .await
        .is_err()
    );
    assert_eq!(
        pause_delivery_batch(fixture.state(), id(), action("pause"))
            .await
            .unwrap()
            .status,
        DeliveryBatchStatus::Paused
    );
    assert_eq!(
        resume_delivery_batch(fixture.state(), id(), action("resume"))
            .await
            .unwrap()
            .status,
        DeliveryBatchStatus::Running
    );
    assert_eq!(
        pause_delivery_batch(fixture.state(), id(), action("pause"))
            .await
            .unwrap()
            .status,
        DeliveryBatchStatus::Running
    );
    let stopped = stop_delivery_item(fixture.state(), Path(item.id.clone()), action("stop"))
        .await
        .unwrap()
        .0;
    assert_eq!(stopped.status, DeliveryItemStatus::Stopped);
    let retry = || {
        Ok(Json(RetryDeliveryItemsRequest {
            item_ids: vec![item.id.clone()],
            idempotency_key: "retry".into(),
        }))
    };
    let retried = retry_delivery_items(fixture.state(), id(), retry())
        .await
        .unwrap()
        .0;
    assert_eq!(retried.items[0].attempts.len(), 2);
    assert_ne!(
        retried.items[0].attempts[1].product_session_id,
        attempt.product_session_id
    );
    let replay = retry_delivery_items(fixture.state(), id(), retry())
        .await
        .unwrap()
        .0;
    assert_eq!(
        replay.items[0].attempts[1].id,
        retried.items[0].attempts[1].id
    );
    assert_eq!(
        get_delivery_batch(fixture.state(), id())
            .await
            .unwrap()
            .items[0]
            .attempts
            .len(),
        2
    );
    let comparison = compare_delivery_batches(
        fixture.state(),
        Query(serde_json::from_value(json!({"left":batch.id,"right":batch.id})).unwrap()),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(comparison.rows.len(), 1);
    for format in ["html", "json"] {
        let response = export_delivery_batch(
            fixture.state(),
            id(),
            Query(serde_json::from_value(json!({"format":format})).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        assert!(std::str::from_utf8(&bytes).unwrap().contains("New release"));
    }
}
