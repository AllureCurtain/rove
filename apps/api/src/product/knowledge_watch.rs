//! Explicit watch-directory discovery for linked Knowledge sources.
//!
//! No directory is watched by default. Scanning is bounded and conservative:
//! supported regular files only, no symlink/secret/internal/dependency/build-tree
//! traversal, and no deletion unless a complete scan plus an exact NotFound check
//! agree. Read, permission, metadata, and incomplete-scan errors never prove that
//! a source disappeared.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use rove_product_store::{ProductWorkspace, ProductWorkspaceId};
use rove_state::knowledge::{
    WikiSource, WikiSourceMediaKind, WikiSourceStorageKind, validate_workspace_relative_path,
};
use rove_state::knowledge_store::{KnowledgeStore, WikiLinkedSourceImport, WikiSourceDescription};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use utoipa::ToSchema;

use super::{ApiError, ApiState, fingerprint, read_workspace_source, wiki_api_error};
use crate::error::json_body;
use crate::product::knowledge::workspace_knowledge_store;

const MAX_WATCH_DIRECTORIES: usize = 64;
const MAX_WATCH_SCAN_ENTRIES: usize = 2_048;
const MAX_WATCH_SCAN_BYTES: u64 = 128 * 1024 * 1024;
const MAX_WATCH_DEPTH: usize = 64;
const WATCH_GROUP: &str = "watched";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct KnowledgeDiscoveryIssue {
    pub path: Option<String>,
    pub source_id: Option<String>,
    pub code: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct KnowledgeDiscoveryReport {
    pub new_source_ids: Vec<String>,
    pub changed_source_ids: Vec<String>,
    pub deleted_source_ids: Vec<String>,
    pub diagnostics: Vec<KnowledgeDiscoveryIssue>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeWatchDirectoriesResponse {
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetKnowledgeWatchDirectoriesRequest {
    pub paths: Vec<String>,
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/knowledge/watch-directories",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id")),
    responses(
        (status = 200, description = "Explicit sorted watch-directory set; empty disables discovery", body = KnowledgeWatchDirectoriesResponse),
        (status = 404, description = "Workspace not found", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn get_knowledge_watch_directories(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
) -> Result<Json<KnowledgeWatchDirectoriesResponse>, ApiError> {
    let (_workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let paths = store
        .list_watch_directories()
        .await
        .map_err(wiki_api_error)?;
    Ok(Json(KnowledgeWatchDirectoriesResponse { paths }))
}

#[utoipa::path(
    put,
    path = "/product/workspaces/{workspace_id}/knowledge/watch-directories",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id")),
    request_body = SetKnowledgeWatchDirectoriesRequest,
    responses(
        (status = 200, description = "Whole watch set replaced transactionally; paths are sorted and deduplicated", body = KnowledgeWatchDirectoriesResponse),
        (status = 400, description = "Unsafe path, trailing separator, or more than 64 entries", body = crate::ApiErrorResponse),
        (status = 404, description = "Workspace not found", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn set_knowledge_watch_directories(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
    body: Result<
        Json<SetKnowledgeWatchDirectoriesRequest>,
        axum::extract::rejection::JsonRejection,
    >,
) -> Result<Json<KnowledgeWatchDirectoriesResponse>, ApiError> {
    let request = json_body(
        body,
        "knowledge_invalid_request",
        "invalid or unknown field in watch-directory request",
    )?;
    validate_watch_directory_input(&request.paths)?;
    let (_workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let paths = store
        .set_watch_directories(request.paths)
        .await
        .map_err(wiki_api_error)?;
    state.notify_product_events();
    Ok(Json(KnowledgeWatchDirectoriesResponse { paths }))
}

fn validate_watch_directory_input(paths: &[String]) -> Result<(), ApiError> {
    if paths.len() > MAX_WATCH_DIRECTORIES {
        return Err(ApiError::bad_request_with_code(
            "knowledge_invalid_request",
            "watch-directory set exceeds 64 entries",
        ));
    }
    for path in paths {
        validate_watch_directory(path).map_err(wiki_api_error)?;
    }
    Ok(())
}

fn validate_watch_directory(path: &str) -> Result<(), rove_state::knowledge::WikiError> {
    validate_workspace_relative_path(path)?;
    if path.split('/').any(excluded_component) {
        return Err(rove_state::knowledge::WikiError::new(
            "wiki_invalid_path",
            "watch directory contains a secret, internal, dependency, or build component",
        ));
    }
    Ok(())
}

fn excluded_component(component: &str) -> bool {
    [".git", ".rove", "target", "node_modules"]
        .iter()
        .any(|excluded| component.eq_ignore_ascii_case(excluded))
        || crate::product::files::is_secret_filename(component)
}

fn supported_source_file(path: &str) -> bool {
    let extension = Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        extension.as_str(),
        "md" | "markdown"
            | "mdown"
            | "mkd"
            | "mkdn"
            | "txt"
            | "text"
            | "log"
            | "json"
            | "csv"
            | "tsv"
            | "tab"
            | "html"
            | "htm"
            | "xhtml"
            | "pdf"
            | "rs"
            | "py"
            | "pyi"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "ts"
            | "tsx"
            | "java"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "cxx"
            | "hpp"
            | "hh"
            | "hxx"
            | "cs"
            | "go"
            | "rb"
            | "php"
            | "swift"
            | "kt"
            | "kts"
            | "scala"
            | "sc"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "ps1"
            | "bat"
            | "cmd"
            | "sql"
            | "r"
            | "lua"
            | "pl"
            | "pm"
            | "ex"
            | "exs"
            | "erl"
            | "hrl"
            | "hs"
            | "lhs"
            | "ml"
            | "mli"
            | "fs"
            | "fsi"
            | "fsx"
            | "clj"
            | "cljs"
            | "cljc"
            | "dart"
            | "groovy"
            | "gradle"
            | "m"
            | "mm"
            | "vb"
            | "zig"
            | "nim"
            | "d"
            | "v"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "vue"
            | "svelte"
            | "astro"
            | "xml"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "cfg"
            | "conf"
            | "proto"
            | "graphql"
            | "gql"
            | "cmake"
            | "make"
            | "dockerfile"
    )
}

fn eligible_watched_file(path: &str) -> bool {
    validate_workspace_relative_path(path).is_ok()
        && supported_source_file(path)
        && !path.split('/').any(excluded_component)
}

fn inside_watch_directory(path: &str, directory: &str) -> bool {
    path.strip_prefix(directory)
        .is_some_and(|suffix| suffix.starts_with('/'))
}

#[derive(Debug)]
struct ScanFile {
    relative: String,
}

#[derive(Debug, Default)]
struct ScanOutput {
    files: Vec<ScanFile>,
    complete: bool,
    diagnostics: Vec<KnowledgeDiscoveryIssue>,
}

struct SyncScan<'a> {
    root: &'a Path,
    output: ScanOutput,
    visited_entries: usize,
    total_bytes: u64,
    seen_real_paths: BTreeSet<PathBuf>,
    shutdown: &'a CancellationToken,
}

impl<'a> SyncScan<'a> {
    fn new(root: &'a Path, shutdown: &'a CancellationToken) -> Self {
        Self {
            root,
            output: ScanOutput {
                complete: true,
                ..ScanOutput::default()
            },
            visited_entries: 0,
            total_bytes: 0,
            seen_real_paths: BTreeSet::new(),
            shutdown,
        }
    }

    fn issue(&mut self, path: Option<String>, code: &str, reason: &str) {
        self.output.complete = false;
        self.output.diagnostics.push(KnowledgeDiscoveryIssue {
            path,
            source_id: None,
            code: code.to_string(),
            reason: reason.to_string(),
        });
    }

    fn scan(mut self, directories: &[String]) -> ScanOutput {
        for directory in directories {
            if self.shutdown.is_cancelled() {
                self.issue(
                    None,
                    "knowledge_scan_cancelled",
                    "scan was cancelled; no deletion decision is allowed",
                );
                break;
            }
            if let Err(code) = reject_symlink_components(self.root, directory) {
                self.issue(
                    Some(directory.clone()),
                    code,
                    "watch directory contains a symbolic link; no deletion is allowed",
                );
                continue;
            }
            let path = match self.root.join(directory).canonicalize() {
                Ok(path) => path,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    // A missing watch root is a complete empty scan. Every existing
                    // source still gets a second exact NotFound check before delete.
                    continue;
                }
                Err(_) => {
                    self.issue(
                        Some(directory.clone()),
                        "knowledge_watch_directory_unavailable",
                        "watch directory could not be resolved; no deletion is allowed",
                    );
                    continue;
                }
            };
            if !path.starts_with(self.root) {
                self.issue(
                    Some(directory.clone()),
                    "knowledge_watch_boundary",
                    "watch directory escapes the workspace",
                );
                continue;
            }
            self.scan_directory(&path, directory, 0, true);
        }
        self.output
    }

    fn scan_directory(&mut self, absolute: &Path, relative: &str, depth: usize, is_root: bool) {
        if self.shutdown.is_cancelled() {
            self.issue(
                Some(relative.to_string()),
                "knowledge_scan_cancelled",
                "scan was cancelled; no deletion decision is allowed",
            );
            return;
        }
        if depth > MAX_WATCH_DEPTH {
            self.issue(
                Some(relative.to_string()),
                "knowledge_scan_limit",
                "watch directory depth exceeds its bound",
            );
            return;
        }
        let read = match std::fs::read_dir(absolute) {
            Ok(read) => read,
            Err(error) if is_root && error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {
                self.issue(
                    Some(relative.to_string()),
                    "knowledge_scan_read_failed",
                    "directory scan failed; no deletion is allowed",
                );
                return;
            }
        };
        let mut entries = Vec::new();
        for entry in read {
            if self.visited_entries >= MAX_WATCH_SCAN_ENTRIES {
                self.issue(
                    Some(relative.to_string()),
                    "knowledge_scan_limit",
                    "watch scan entry limit was reached; no deletion is allowed",
                );
                break;
            }
            self.visited_entries += 1;
            match entry {
                Ok(entry) => entries.push(entry),
                Err(_) => {
                    self.issue(
                        Some(relative.to_string()),
                        "knowledge_scan_entry_failed",
                        "a directory entry could not be read; no deletion is allowed",
                    );
                    break;
                }
            }
        }
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            if self.shutdown.is_cancelled() {
                self.issue(
                    Some(relative.to_string()),
                    "knowledge_scan_cancelled",
                    "scan was cancelled; no deletion decision is allowed",
                );
                return;
            }
            let path = entry.path();
            let Ok(relative_path) = path.strip_prefix(self.root) else {
                self.issue(
                    Some(relative.to_string()),
                    "knowledge_watch_boundary",
                    "scan entry escaped the workspace",
                );
                continue;
            };
            let Some(relative_text) = relative_path.to_str().map(|value| value.replace('\\', "/"))
            else {
                self.issue(
                    Some(relative.to_string()),
                    "knowledge_scan_invalid_path",
                    "non-UTF-8 path makes the scan incomplete; no deletion is allowed",
                );
                continue;
            };
            if relative_text.split('/').any(excluded_component) {
                continue;
            }
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => {
                    self.issue(
                        Some(relative_text),
                        "knowledge_scan_metadata_failed",
                        "file metadata could not be read; no deletion is allowed",
                    );
                    continue;
                }
            };
            if metadata.file_type().is_symlink() {
                self.issue(
                    Some(relative_text),
                    "knowledge_scan_symlink",
                    "symbolic links are not traversed; no deletion is allowed",
                );
                continue;
            }
            if metadata.is_dir() {
                self.scan_directory(&path, &relative_text, depth + 1, false);
                continue;
            }
            if !metadata.is_file() || !supported_source_file(&relative_text) {
                continue;
            }
            if self.total_bytes.saturating_add(metadata.len()) > MAX_WATCH_SCAN_BYTES {
                self.issue(
                    Some(relative_text),
                    "knowledge_scan_limit",
                    "watch scan byte budget was reached; no deletion is allowed",
                );
                continue;
            }
            self.total_bytes = self.total_bytes.saturating_add(metadata.len());
            // With every symlink component rejected, canonicalization is a
            // containment check and overlap deduplication, not permission to follow.
            let canonical = match path.canonicalize() {
                Ok(path) if path.starts_with(self.root) => path,
                _ => {
                    self.issue(
                        Some(relative_text),
                        "knowledge_watch_boundary",
                        "file canonicalization failed or escaped; no deletion is allowed",
                    );
                    continue;
                }
            };
            if !self.seen_real_paths.insert(canonical) {
                continue;
            }
            self.output.files.push(ScanFile {
                relative: relative_text,
            });
        }
    }
}

fn reject_symlink_components(root: &Path, relative: &str) -> Result<(), &'static str> {
    let mut current = root.to_path_buf();
    for component in relative.split('/') {
        current.push(component);
        let metadata = match std::fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err("knowledge_watch_directory_unavailable"),
        };
        if metadata.file_type().is_symlink() {
            return Err("knowledge_scan_symlink");
        }
    }
    Ok(())
}

/// Discover new/changed/deleted linked sources before dirty-job planning. New and
/// changed work continues after item-local errors; all deletion is suppressed for
/// an incomplete scan. No workspace file is ever deleted by this function.
pub(crate) async fn discover_watched_sources(
    workspace: &ProductWorkspace,
    store: &KnowledgeStore,
    shutdown: &CancellationToken,
) -> Result<KnowledgeDiscoveryReport, ApiError> {
    let directories = store
        .list_watch_directories()
        .await
        .map_err(wiki_api_error)?;
    let mut report = KnowledgeDiscoveryReport::default();
    if directories.is_empty() {
        return Ok(report);
    }
    for path in &directories {
        validate_watch_directory(path).map_err(wiki_api_error)?;
    }
    let existing_sources = store
        .list_sources(
            workspace.id.as_str(),
            None,
            false,
            super::MAX_KNOWLEDGE_SOURCES,
        )
        .await
        .map_err(wiki_api_error)?;
    let mut linked = Vec::new();
    for source in existing_sources
        .into_iter()
        .filter(|source| source.storage_kind == WikiSourceStorageKind::Linked)
    {
        match store.read_linked_source_path(&source.source_id).await {
            Ok(Some(path)) => linked.push((source, path)),
            Ok(None) => {}
            Err(error) => {
                report.diagnostics.push(KnowledgeDiscoveryIssue {
                    path: None,
                    source_id: Some(source.source_id),
                    code: error.code,
                    reason:
                        "linked source metadata is corrupt; discovery made no deletion decision"
                            .to_string(),
                });
            }
        }
    }
    if !report.diagnostics.is_empty() {
        return Ok(report);
    }
    let root = tokio::fs::canonicalize(&workspace.canonical_root)
        .await
        .map_err(|_| ApiError::not_found("workspace root"))?;
    let root_for_scan = root.clone();
    let shutdown_for_scan = shutdown.clone();
    let directories_for_scan = directories.clone();
    let scan = tokio::task::spawn_blocking(move || {
        SyncScan::new(&root_for_scan, &shutdown_for_scan).scan(&directories_for_scan)
    })
    .await
    .map_err(|_| ApiError::internal("Knowledge watch scan task failed"))?;
    report.diagnostics.extend(scan.diagnostics);
    let mut scan_complete = scan.complete;
    let mut by_path: BTreeMap<String, Vec<WikiSource>> = BTreeMap::new();
    for (source, path) in &linked {
        by_path
            .entry(path.clone())
            .or_default()
            .push(source.clone());
    }
    let mut seen_sources = BTreeSet::new();
    let mut watched_group_ready = false;
    for file in scan.files {
        if shutdown.is_cancelled() {
            scan_complete = false;
            break;
        }
        let bytes = match read_workspace_source(workspace, &file.relative).await {
            Ok(bytes) => bytes,
            Err(error) => {
                scan_complete = false;
                report.diagnostics.push(KnowledgeDiscoveryIssue {
                    path: Some(file.relative),
                    source_id: None,
                    code: error.code.to_string(),
                    reason: "watched file could not be read; no deletion is allowed".to_string(),
                });
                continue;
            }
        };
        let observed = fingerprint(&bytes);
        if let Some(sources) = by_path.get(&file.relative) {
            for source in sources {
                seen_sources.insert(source.source_id.clone());
                if source.current_hash == observed.current_hash
                    && source.sha256 == observed.sha256
                    && source.byte_size == observed.byte_size
                {
                    continue;
                }
                match store
                    .mark_source_fingerprint(&source.source_id, observed.clone())
                    .await
                {
                    Ok(_) => report.changed_source_ids.push(source.source_id.clone()),
                    Err(error) => {
                        scan_complete = false;
                        report.diagnostics.push(KnowledgeDiscoveryIssue {
                            path: Some(file.relative.clone()),
                            source_id: Some(source.source_id.clone()),
                            code: error.code,
                            reason: "changed fingerprint was not persisted; no deletion is allowed"
                                .to_string(),
                        });
                    }
                }
            }
            continue;
        }
        if !watched_group_ready {
            store
                .upsert_source_group(workspace.id.as_str(), WATCH_GROUP, "Watched files")
                .await
                .map_err(wiki_api_error)?;
            watched_group_ready = true;
        }
        let display_name = Path::new(&file.relative)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&file.relative)
            .to_string();
        match store
            .link_source(WikiLinkedSourceImport {
                source: WikiSourceDescription {
                    workspace_id: workspace.id.to_string(),
                    group_name: WATCH_GROUP.to_string(),
                    display_name,
                    path: file.relative.clone(),
                    format: super::source_format(&file.relative),
                    media_kind: WikiSourceMediaKind::Document,
                },
                workspace_path: file.relative.clone(),
                fingerprint: observed,
            })
            .await
        {
            Ok(source) => {
                seen_sources.insert(source.source_id.clone());
                report.new_source_ids.push(source.source_id);
            }
            Err(error) => {
                scan_complete = false;
                report.diagnostics.push(KnowledgeDiscoveryIssue {
                    path: Some(file.relative),
                    source_id: None,
                    code: error.code,
                    reason: "new watched source could not be linked; other files continue"
                        .to_string(),
                });
            }
        }
    }

    if scan_complete && !shutdown.is_cancelled() {
        for (source, path) in &linked {
            if seen_sources.contains(&source.source_id)
                || !eligible_watched_file(path)
                || !directories
                    .iter()
                    .any(|directory| inside_watch_directory(path, directory))
            {
                continue;
            }
            let candidate = root.join(path);
            match std::fs::symlink_metadata(&candidate) {
                Ok(_) => continue,
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    report.diagnostics.push(KnowledgeDiscoveryIssue {
                        path: Some(path.clone()),
                        source_id: Some(source.source_id.clone()),
                        code: "knowledge_delete_check_failed".to_string(),
                        reason: "existence check failed; source and pages were preserved"
                            .to_string(),
                    });
                    continue;
                }
                Err(_) => {}
            }
            match store.delete_source(&source.source_id).await {
                Ok(true) => report.deleted_source_ids.push(source.source_id.clone()),
                Ok(false) => {}
                Err(error) => report.diagnostics.push(KnowledgeDiscoveryIssue {
                    path: Some(path.clone()),
                    source_id: Some(source.source_id.clone()),
                    code: error.code,
                    reason: "source catalog deletion failed; workspace file was never touched"
                        .to_string(),
                }),
            }
        }
    }
    report.new_source_ids.sort();
    report.changed_source_ids.sort();
    report.deleted_source_ids.sort();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use rove_product_store::ProductWorkspaceKind;
    use rove_state::knowledge::WikiSourceStatus;
    use rove_state::state::index::StateIndex;
    use tempfile::TempDir;

    use super::*;

    struct Harness {
        _temp: TempDir,
        workspace: ProductWorkspace,
        store: KnowledgeStore,
        root: PathBuf,
    }

    async fn harness() -> Harness {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(root.join("docs/sub")).unwrap();
        let index = StateIndex::new(&temp.path().join("state"));
        index.initialize().unwrap();
        let store = KnowledgeStore::from_state_index(&index);
        let id = ProductWorkspaceId::new();
        let now = Utc::now().to_rfc3339();
        let workspace = ProductWorkspace {
            id,
            canonical_root: root.clone(),
            kind: ProductWorkspaceKind::Folder,
            display_name: "Watch test".to_string(),
            pinned: false,
            last_opened_at: now.clone(),
            created_at: now.clone(),
            updated_at: now,
        };
        Harness {
            _temp: temp,
            workspace,
            store,
            root,
        }
    }

    async fn discover(harness: &Harness) -> KnowledgeDiscoveryReport {
        discover_watched_sources(
            &harness.workspace,
            &harness.store,
            &CancellationToken::new(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn explicit_watch_discovers_new_changed_deleted_and_true_noop() {
        let harness = harness().await;
        std::fs::write(harness.root.join("docs/ignored.bin"), b"ignored").unwrap();
        assert!(discover(&harness).await.new_source_ids.is_empty());
        std::fs::write(harness.root.join("docs/new.md"), b"first").unwrap();
        assert!(discover(&harness).await.new_source_ids.is_empty());

        harness
            .store
            .set_watch_directories(vec!["docs".to_string()])
            .await
            .unwrap();
        let discovered = discover(&harness).await;
        assert_eq!(discovered.new_source_ids.len(), 1);
        assert!(discovered.diagnostics.is_empty());
        let source_id = discovered.new_source_ids[0].clone();
        let source = harness.store.get_source(&source_id).await.unwrap().unwrap();
        assert_eq!(source.group_name, WATCH_GROUP);
        assert_eq!(source.current_revision, 1);

        let noop = discover(&harness).await;
        assert_eq!(noop, KnowledgeDiscoveryReport::default());
        let unchanged = harness.store.get_source(&source_id).await.unwrap().unwrap();
        assert_eq!(unchanged.updated_at, source.updated_at);
        assert_eq!(unchanged.current_revision, source.current_revision);

        std::fs::write(harness.root.join("docs/new.md"), b"second").unwrap();
        let changed = discover(&harness).await;
        assert_eq!(changed.changed_source_ids, vec![source_id.clone()]);
        let source = harness.store.get_source(&source_id).await.unwrap().unwrap();
        assert_eq!(source.current_revision, 2);

        std::fs::remove_file(harness.root.join("docs/new.md")).unwrap();
        let deleted = discover(&harness).await;
        assert_eq!(deleted.deleted_source_ids, vec![source_id.clone()]);
        assert_eq!(
            harness
                .store
                .get_source(&source_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            WikiSourceStatus::Deleted
        );
        assert!(discover(&harness).await.deleted_source_ids.is_empty());
    }

    #[tokio::test]
    async fn overlapping_watches_reuse_real_paths() {
        let harness = harness().await;
        std::fs::write(harness.root.join("docs/sub/one.json"), b"{}").unwrap();
        harness
            .store
            .set_watch_directories(vec!["docs/sub".to_string(), "docs".to_string()])
            .await
            .unwrap();
        let first = discover(&harness).await;
        assert_eq!(first.new_source_ids.len(), 1);
        assert_eq!(
            discover(&harness).await,
            KnowledgeDiscoveryReport::default()
        );
        let sources = harness
            .store
            .list_sources(harness.workspace.id.as_str(), None, false, 10)
            .await
            .unwrap();
        assert_eq!(sources.len(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_escape_and_incomplete_scan_never_create_or_delete() {
        let harness = harness().await;
        std::fs::write(harness.root.join("docs/linked.md"), b"linked").unwrap();
        harness
            .store
            .set_watch_directories(vec!["docs".to_string()])
            .await
            .unwrap();
        let discovered = discover(&harness).await;
        let source_id = discovered.new_source_ids[0].clone();
        std::fs::remove_file(harness.root.join("docs/linked.md")).unwrap();
        let outside = harness.root.parent().unwrap().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.md"), b"outside").unwrap();
        std::os::unix::fs::symlink(&outside, harness.root.join("docs/escape")).unwrap();

        let result = discover(&harness).await;
        assert!(result.new_source_ids.is_empty());
        assert!(result.deleted_source_ids.is_empty());
        assert!(!result.diagnostics.is_empty());
        assert_ne!(
            harness
                .store
                .get_source(&source_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            WikiSourceStatus::Deleted
        );
        let sources = harness
            .store
            .list_sources(harness.workspace.id.as_str(), None, false, 10)
            .await
            .unwrap();
        assert_eq!(sources.len(), 1);
    }
}
