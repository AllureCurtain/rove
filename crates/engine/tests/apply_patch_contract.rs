use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use rove_core::{CallId, ToolContext, ToolRegistry, ToolResultOutcome};
use rove_foundation::environment::{
    ArtifactSink, BoundedFileRead, EnvironmentError, ExecutionEnvironment, FileMutation,
    InMemoryExecutionEnvironment, LocalExecutionEnvironment, ObservationStore, ProcessHost,
    VersionedFile, WorkspaceCheckpointStore, WorkspaceEntry, WorkspaceEntryKind,
    WorkspaceFileEntry, WorkspaceFileSystem,
};
use rove_foundation::environment_types::{ExecutionCapabilities, ExecutionEnvironmentIdentity};
use rove_foundation::root::Workspace;
use rove_foundation::types::ApprovalPolicy;
use rove_state::memory::paths::MemoryPaths;
use rove_tools::apply_patch::ApplyPatchTool;
use rove_tools::executor::Executor;
use rove_tools::fs::FsReadTool;
use rove_tools::runtime_context::runtime_tool_context_with_environment;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn context(
    workspace: &Workspace,
    environment: Arc<dyn ExecutionEnvironment>,
    policy: ApprovalPolicy,
) -> ToolContext<'static> {
    runtime_tool_context_with_environment(
        CallId::new(),
        workspace,
        MemoryPaths::from_workspace(workspace, 8),
        policy,
        None,
        CancellationToken::new(),
        environment,
    )
}

fn registry(workspace: &Workspace) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FsReadTool::new(workspace.root.clone())));
    registry.register(Box::new(ApplyPatchTool));
    registry
}

async fn observe(registry: &ToolRegistry, ctx: &ToolContext<'_>, path: &str) -> Value {
    let output = registry
        .execute(
            "read_file",
            json!({"path": path, "offset": 0, "limit": 262144}),
            ctx,
        )
        .await
        .unwrap();
    let value: Value = serde_json::from_str(&output.content).unwrap();
    json!({"path": path, "observation_id": value["observation_id"], "version": value["version"]})
}

fn patch_input(body: &str, observations: Vec<Value>) -> Value {
    json!({"patch": format!("*** Begin Patch\n{body}*** End Patch"), "observations": observations})
}

#[tokio::test]
async fn patch_add_update_move_delete_preserves_crlf_in_both_adapters() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    for environment in [
        Arc::new(LocalExecutionEnvironment::new(&workspace)) as Arc<dyn ExecutionEnvironment>,
        Arc::new(InMemoryExecutionEnvironment::new(&workspace)),
    ] {
        for (path, value) in [
            ("edit.txt", "one\r\ntwo\r\n"),
            ("move.txt", "original\n"),
            ("delete.txt", "remove\n"),
        ] {
            environment
                .filesystem()
                .create_utf8(path, value)
                .await
                .unwrap();
        }
        let ctx = context(&workspace, environment.clone(), ApprovalPolicy::Auto);
        let tools = registry(&workspace);
        let mut observations = Vec::new();
        for path in ["edit.txt", "move.txt", "delete.txt"] {
            observations.push(observe(&tools, &ctx, path).await);
        }
        let input = patch_input(
            "*** Add File: new/note.txt\n+created\n*** Update File: edit.txt\n@@\n-two\n+TWO\n*** Update File: move.txt\n*** Move to: moved.txt\n@@\n-original\n+changed\n*** Delete File: delete.txt\n",
            observations,
        );
        let output = Executor::new(&tools)
            .run(&ctx, "apply_patch", input, CallId::new())
            .await
            .unwrap();
        assert_eq!(
            output.envelope.as_ref().unwrap().outcome,
            ToolResultOutcome::Success
        );
        assert_eq!(
            environment
                .filesystem()
                .read_utf8("edit.txt")
                .await
                .unwrap(),
            "one\r\nTWO\r\n"
        );
        assert_eq!(
            environment
                .filesystem()
                .read_utf8("moved.txt")
                .await
                .unwrap(),
            "changed\n"
        );
        assert_eq!(
            environment
                .filesystem()
                .read_utf8("new/note.txt")
                .await
                .unwrap(),
            "created\n"
        );
        assert!(
            environment
                .filesystem()
                .path_kind("move.txt")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            environment
                .filesystem()
                .path_kind("delete.txt")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(output.mutations.len(), 6);
        for mutation in output.mutations {
            assert!(mutation.before_version.is_some() || mutation.after_version.is_some());
            assert!(mutation.diff.is_some());
        }
    }
}

#[tokio::test]
async fn patch_preflight_refuses_stale_missing_and_incomplete_observations_before_any_write() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let environment = Arc::new(InMemoryExecutionEnvironment::new(&workspace));
    environment.seed_file("edit.txt", "old\n").await;
    let ctx = context(&workspace, environment.clone(), ApprovalPolicy::Auto);
    let tools = registry(&workspace);
    let valid = observe(&tools, &ctx, "edit.txt").await;
    let body = "*** Add File: first.txt\n+first\n*** Update File: edit.txt\n@@\n-old\n+new\n";
    assert!(
        tools
            .execute("apply_patch", patch_input(body, vec![]), &ctx)
            .await
            .is_err()
    );
    let partial = tools
        .execute(
            "read_file",
            json!({"path":"edit.txt", "offset":0, "limit":1}),
            &ctx,
        )
        .await
        .unwrap();
    let partial: Value = serde_json::from_str(&partial.content).unwrap();
    assert!(tools.execute("apply_patch", patch_input(body, vec![json!({"path":"edit.txt", "observation_id":partial["observation_id"], "version":partial["version"]})]), &ctx).await.is_err());
    environment.seed_file("edit.txt", "external\n").await;
    assert!(
        tools
            .execute("apply_patch", patch_input(body, vec![valid]), &ctx)
            .await
            .is_err()
    );
    assert!(
        environment
            .filesystem()
            .path_kind("first.txt")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        environment
            .filesystem()
            .read_utf8("edit.txt")
            .await
            .unwrap(),
        "external\n"
    );
}

#[tokio::test]
async fn patch_accepts_contiguous_observation_ranges_and_rejects_wrong_source() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let environment = Arc::new(InMemoryExecutionEnvironment::new(&workspace));
    environment.seed_file("edit.txt", "old\n").await;
    environment.seed_file("other.txt", "old\n").await;
    let ctx = context(&workspace, environment.clone(), ApprovalPolicy::Auto);
    let tools = registry(&workspace);
    let mut wrong = observe(&tools, &ctx, "other.txt").await;
    wrong["path"] = json!("edit.txt");
    let body = "*** Update File: edit.txt\n@@\n-old\n+new\n";
    assert!(
        tools
            .execute("apply_patch", patch_input(body, vec![wrong]), &ctx)
            .await
            .is_err()
    );
    let mut ranges = Vec::new();
    for offset in [0, 2] {
        let output = tools
            .execute(
                "read_file",
                json!({"path":"edit.txt", "offset":offset, "limit":2}),
                &ctx,
            )
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&output.content).unwrap();
        ranges.push(json!({"path":"edit.txt", "observation_id": value["observation_id"], "version":value["version"]}));
    }
    assert_eq!(
        tools
            .execute("apply_patch", patch_input(body, ranges), &ctx)
            .await
            .unwrap()
            .outcome(),
        ToolResultOutcome::Success
    );
}

#[tokio::test]
async fn patch_rejects_bad_later_context_and_existing_move_destinations_before_writing() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let environment = Arc::new(InMemoryExecutionEnvironment::new(&workspace));
    environment.seed_file("edit.txt", "old\n").await;
    environment.seed_file("occupied.txt", "keep\n").await;
    let ctx = context(&workspace, environment.clone(), ApprovalPolicy::Auto);
    let tools = registry(&workspace);
    let observation = observe(&tools, &ctx, "edit.txt").await;
    for tail in [
        "*** Update File: edit.txt\n@@\n-wrong\n+new\n",
        "*** Update File: edit.txt\n*** Move to: occupied.txt\n@@\n-old\n+new\n",
    ] {
        let body = format!("*** Add File: first.txt\n+first\n{tail}");
        assert!(
            tools
                .execute(
                    "apply_patch",
                    patch_input(&body, vec![observation.clone()]),
                    &ctx
                )
                .await
                .is_err()
        );
        assert!(
            environment
                .filesystem()
                .path_kind("first.txt")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            environment
                .filesystem()
                .read_utf8("occupied.txt")
                .await
                .unwrap(),
            "keep\n"
        );
    }
}

#[tokio::test]
async fn patch_rejects_unsafe_alias_collisions_and_ancestor_paths() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let environment = Arc::new(InMemoryExecutionEnvironment::new(&workspace));
    let ctx = context(&workspace, environment.clone(), ApprovalPolicy::Auto);
    let tools = registry(&workspace);
    for tail in [
        "*** Add File: ../outside\n+x\n",
        "*** Add File: /absolute\n+x\n",
        "*** Add File: C:\\escape\n+x\n",
        "*** Add File: safe:stream\n+x\n",
        "*** Add File: dir/../alias\n+x\n",
        "*** Add File: first.txt\n+x\n",
        "*** Add File: ./first.txt\n+x\n",
        "*** Add File: FIRST.txt\n+x\n",
        "*** Add File: first.txt/child\n+x\n",
    ] {
        let body = format!("*** Add File: first.txt\n+first\n{tail}");
        assert!(
            tools
                .execute("apply_patch", patch_input(&body, vec![]), &ctx)
                .await
                .is_err(),
            "{tail}"
        );
        assert!(
            environment
                .filesystem()
                .path_kind("first.txt")
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn patch_rejects_later_symlink_and_nondirectory_parent_before_first_write() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    std::fs::create_dir(workspace.root.join("real")).unwrap();
    std::os::unix::fs::symlink(workspace.root.join("real"), workspace.root.join("link")).unwrap();
    std::fs::write(workspace.root.join("file"), "keep").unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(workspace.root.join("pipe"))
            .status()
            .unwrap()
            .success()
    );
    let ctx = context(
        &workspace,
        Arc::new(LocalExecutionEnvironment::new(&workspace)),
        ApprovalPolicy::Auto,
    );
    let tools = registry(&workspace);
    for path in ["link/child", "file/child", "pipe"] {
        let body = format!("*** Add File: first.txt\n+first\n*** Add File: {path}\n+x\n");
        assert!(
            tools
                .execute("apply_patch", patch_input(&body, vec![]), &ctx)
                .await
                .is_err()
        );
        assert!(!workspace.root.join("first.txt").exists());
    }
    assert!(!workspace.root.join("real/child").exists());
}

#[tokio::test]
async fn patch_rejects_unicode_aliases_and_reserved_device_names_before_writing() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    for environment in [
        Arc::new(LocalExecutionEnvironment::new(&workspace)) as Arc<dyn ExecutionEnvironment>,
        Arc::new(InMemoryExecutionEnvironment::new(&workspace)),
    ] {
        let ctx = context(&workspace, environment.clone(), ApprovalPolicy::Auto);
        let tools = registry(&workspace);
        for body in [
            "*** Add File: é.txt\n+first\n*** Add File: e\u{301}.txt\n+second\n",
            "*** Add File: σ.txt\n+first\n*** Add File: ς.txt\n+second\n",
            "*** Add File: ß.txt\n+first\n*** Add File: ss.txt\n+second\n",
            "*** Add File: s.txt\n+first\n*** Add File: ſ.txt\n+second\n",
            "*** Add File: first.txt\n+first\n*** Add File: CON.txt\n+device\n",
        ] {
            assert!(
                tools
                    .execute("apply_patch", patch_input(body, vec![]), &ctx)
                    .await
                    .is_err()
            );
        }
        assert!(
            environment
                .filesystem()
                .path_kind("first.txt")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            environment
                .filesystem()
                .path_kind("é.txt")
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn patch_rejects_hardlinked_files_before_any_mutation() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("workspace")).unwrap();
    let workspace = Workspace::detect(&temp.path().join("workspace")).unwrap();
    let external = temp.path().join("external.txt");
    std::fs::write(&external, "old\n").unwrap();
    std::fs::hard_link(&external, workspace.root.join("one.txt")).unwrap();
    let ctx = context(
        &workspace,
        Arc::new(LocalExecutionEnvironment::new(&workspace)),
        ApprovalPolicy::Auto,
    );
    let tools = registry(&workspace);
    let observed = observe(&tools, &ctx, "one.txt").await;
    assert!(
        tools
            .execute(
                "apply_patch",
                patch_input(
                    "*** Add File: first.txt\n+first\n*** Update File: one.txt\n@@\n-old\n+new\n",
                    vec![observed]
                ),
                &ctx
            )
            .await
            .is_err()
    );
    assert!(!workspace.root.join("first.txt").exists());
    assert_eq!(std::fs::read_to_string(external).unwrap(), "old\n");
}

#[tokio::test]
async fn patch_rejects_mixed_newlines_before_creating_any_file() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    for environment in [
        Arc::new(LocalExecutionEnvironment::new(&workspace)) as Arc<dyn ExecutionEnvironment>,
        Arc::new(InMemoryExecutionEnvironment::new(&workspace)),
    ] {
        let original = "left\r\nx\nright\r\n";
        environment
            .filesystem()
            .write_utf8("mixed.txt", original)
            .await
            .unwrap();
        let ctx = context(&workspace, environment.clone(), ApprovalPolicy::Auto);
        let tools = registry(&workspace);
        let observed = observe(&tools, &ctx, "mixed.txt").await;
        let result = tools
            .execute(
                "apply_patch",
                patch_input(
                    "*** Add File: first.txt\n+first\n*** Update File: mixed.txt\n@@\n-x\n+y\n",
                    vec![observed],
                ),
                &ctx,
            )
            .await;
        assert!(result.is_err());
        assert!(
            environment
                .filesystem()
                .path_kind("first.txt")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            environment
                .filesystem()
                .read_utf8("mixed.txt")
                .await
                .unwrap(),
            original
        );
    }
}

#[tokio::test]
async fn patch_obeys_executor_policy_read_only_capabilities_and_precancel() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let environment = Arc::new(InMemoryExecutionEnvironment::new(&workspace));
    let tools = registry(&workspace);
    let input = patch_input("*** Add File: first.txt\n+first\n", vec![]);
    for policy in [ApprovalPolicy::Ask, ApprovalPolicy::Never] {
        let ctx = context(&workspace, environment.clone(), policy);
        assert!(
            Executor::new(&tools)
                .run(&ctx, "apply_patch", input.clone(), CallId::new())
                .await
                .is_err()
        );
    }
    let ctx = context(
        &workspace,
        Arc::new(LocalExecutionEnvironment::read_only(&workspace)),
        ApprovalPolicy::Auto,
    );
    assert!(
        tools
            .execute("apply_patch", input.clone(), &ctx)
            .await
            .is_err()
    );
    let ctx = context(&workspace, environment.clone(), ApprovalPolicy::Auto);
    ctx.cancel_token.cancel();
    let output = tools.execute("apply_patch", input, &ctx).await.unwrap();
    assert_eq!(output.outcome(), ToolResultOutcome::Cancelled);
    assert!(output.mutations.is_empty());
    assert!(
        environment
            .filesystem()
            .path_kind("first.txt")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn patch_bounds_operations_bytes_and_matching_work_before_mutations() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let environment = Arc::new(InMemoryExecutionEnvironment::new(&workspace));
    let tools = registry(&workspace);
    let ctx = context(&workspace, environment.clone(), ApprovalPolicy::Auto);
    let too_many: String = (0..33)
        .map(|i| format!("*** Add File: file{i}\n+x\n"))
        .collect();
    let too_large = format!("*** Add File: first.txt\n+{}\n", "x".repeat(256 * 1024));
    for body in [too_many, too_large] {
        assert!(
            tools
                .execute("apply_patch", patch_input(&body, vec![]), &ctx)
                .await
                .is_err()
        );
    }
    environment
        .seed_file("edit.txt", "a\n".repeat(60_000))
        .await;
    let observation = observe(&tools, &ctx, "edit.txt").await;
    let body = format!(
        "*** Add File: first.txt\n+first\n*** Update File: edit.txt\n@@\n{}+b\n",
        "-a\n".repeat(1000)
    );
    assert!(
        tools
            .execute("apply_patch", patch_input(&body, vec![observation]), &ctx)
            .await
            .unwrap_err()
            .to_string()
            .contains("matching work")
    );
    environment.seed_file("head.txt", "\n".repeat(10_000)).await;
    let observation = observe(&tools, &ctx, "head.txt").await;
    let body = format!(
        "*** Add File: first.txt\n+first\n*** Update File: head.txt\n@@ {}\n+insert\n",
        "a".repeat(64_000)
    );
    assert!(
        tools
            .execute("apply_patch", patch_input(&body, vec![observation]), &ctx)
            .await
            .unwrap_err()
            .to_string()
            .contains("matching work")
    );
    assert!(
        environment
            .filesystem()
            .path_kind("first.txt")
            .await
            .unwrap()
            .is_none()
    );
}

struct FaultEnvironment {
    inner: InMemoryExecutionEnvironment,
    cancel_after_first: Option<CancellationToken>,
}

impl ExecutionEnvironment for FaultEnvironment {
    fn identity(&self) -> &ExecutionEnvironmentIdentity {
        self.inner.identity()
    }
    fn filesystem(&self) -> &dyn WorkspaceFileSystem {
        self
    }
    fn processes(&self) -> &dyn ProcessHost {
        self.inner.processes()
    }
    fn artifacts(&self) -> Option<&dyn ArtifactSink> {
        self.inner.artifacts()
    }
    fn observations(&self) -> &ObservationStore {
        self.inner.observations()
    }
    fn checkpoints(&self) -> &WorkspaceCheckpointStore {
        self.inner.checkpoints()
    }
    fn capabilities(&self) -> &ExecutionCapabilities {
        self.inner.capabilities()
    }
}

#[async_trait]
impl WorkspaceFileSystem for FaultEnvironment {
    fn root(&self) -> &Path {
        self.inner.filesystem().root()
    }
    async fn validate_write_path(&self, path: &str) -> Result<(), EnvironmentError> {
        self.inner.filesystem().validate_write_path(path).await
    }
    async fn read_utf8(&self, path: &str) -> Result<String, EnvironmentError> {
        self.inner.filesystem().read_utf8(path).await
    }
    async fn write_utf8(
        &self,
        path: &str,
        content: &str,
    ) -> Result<FileMutation, EnvironmentError> {
        self.inner.filesystem().write_utf8(path, content).await
    }
    async fn create_utf8(
        &self,
        path: &str,
        content: &str,
    ) -> Result<FileMutation, EnvironmentError> {
        if path == "second.txt" && self.cancel_after_first.is_none() {
            self.inner.filesystem().create_utf8(path, "partial").await?;
            return Err(EnvironmentError::Host(
                "injected after-write failure".into(),
            ));
        }
        let result = self.inner.filesystem().create_utf8(path, content).await;
        if let Some(token) = &self.cancel_after_first {
            token.cancel();
        }
        result
    }
    async fn list_files(
        &self,
        path: Option<&str>,
        max: usize,
    ) -> Result<Vec<WorkspaceFileEntry>, EnvironmentError> {
        self.inner.filesystem().list_files(path, max).await
    }
    async fn read_relative_bytes(
        &self,
        path: &str,
        max: usize,
    ) -> Result<BoundedFileRead, EnvironmentError> {
        self.inner.filesystem().read_relative_bytes(path, max).await
    }
    async fn read_versioned(
        &self,
        path: &str,
        max: usize,
    ) -> Result<VersionedFile, EnvironmentError> {
        self.inner.filesystem().read_versioned(path, max).await
    }
    async fn path_kind(&self, path: &str) -> Result<Option<WorkspaceEntryKind>, EnvironmentError> {
        self.inner.filesystem().path_kind(path).await
    }
    async fn list_entries(
        &self,
        path: Option<&str>,
        recursive: bool,
        max: usize,
    ) -> Result<Vec<WorkspaceEntry>, EnvironmentError> {
        self.inner
            .filesystem()
            .list_entries(path, recursive, max)
            .await
    }
    async fn delete_path(&self, path: &str, recursive: bool) -> Result<(), EnvironmentError> {
        self.inner.filesystem().delete_path(path, recursive).await
    }
    async fn move_path(
        &self,
        from: &str,
        to: &str,
        overwrite: bool,
    ) -> Result<(), EnvironmentError> {
        self.inner.filesystem().move_path(from, to, overwrite).await
    }
}

#[tokio::test]
async fn patch_keeps_confirmed_mutations_and_reports_mid_write_failure_or_cancel() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let tools = registry(&workspace);
    for cancel in [false, true] {
        let token = CancellationToken::new();
        let environment = Arc::new(FaultEnvironment {
            inner: InMemoryExecutionEnvironment::new(&workspace),
            cancel_after_first: cancel.then(|| token.clone()),
        });
        let mut ctx = context(&workspace, environment.clone(), ApprovalPolicy::Auto);
        ctx.cancel_token = token;
        let output = tools.execute("apply_patch", patch_input("*** Add File: first.txt\n+first\n*** Add File: second.txt\n+second\n*** Add File: third.txt\n+third\n", vec![]), &ctx).await.unwrap();
        assert_eq!(
            output.outcome(),
            if cancel {
                ToolResultOutcome::Cancelled
            } else {
                ToolResultOutcome::Indeterminate
            }
        );
        assert_eq!(output.mutations.len(), 1);
        assert_eq!(output.mutations[0].path, "first.txt");
        assert_eq!(
            environment
                .filesystem()
                .read_utf8("first.txt")
                .await
                .unwrap(),
            "first\n"
        );
        assert!(
            environment
                .filesystem()
                .path_kind("third.txt")
                .await
                .unwrap()
                .is_none()
        );
        assert!(output.content.contains("second.txt"));
        if !cancel {
            assert_eq!(
                environment
                    .filesystem()
                    .read_utf8("second.txt")
                    .await
                    .unwrap(),
                "partial"
            );
        }
    }
}
