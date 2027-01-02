//! Bounded multi-language structural code outline tool backed by `rove-tools-text`.

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;

use crate::code_outline::{
    CodeLanguage, OutlineSymbol, detect_code_language, extract_code_outline,
};
use crate::coding::{map_environment_error, normalize_tool_path, readable_services};
use rove_core::{Tool, ToolContext, ToolDescriptor, ToolError, ToolOutput};
use rove_foundation::environment::{WorkspaceEntryKind, WorkspaceTraversalOptions};

const DEFAULT_MAX_FILES: usize = 24;
const MAX_FILES_LIMIT: usize = 64;
const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_TRAVERSAL_ENTRIES: usize = 1024;
const MAX_OUTLINE_OUTPUT_BYTES: usize = 32 * 1024;

pub struct CodeOutlineTool;

#[derive(Serialize)]
struct FileOutlineEntry {
    path: String,
    language: CodeLanguage,
    symbols: Vec<OutlineSymbol>,
    truncated: bool,
}

#[derive(Serialize)]
struct CodeOutlineResponse {
    path: String,
    files: Vec<FileOutlineEntry>,
    truncated: bool,
}

#[async_trait]
impl Tool for CodeOutlineTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "code_outline".to_string(),
            description: "Extract a bounded deterministic structural symbol outline (types, classes, traits, functions, methods, and line numbers) from a source file or directory without reading full implementations.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 4096,
                        "default": "."
                    },
                    "max_files": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_FILES_LIMIT,
                        "default": DEFAULT_MAX_FILES
                    }
                },
                "additionalProperties": false
            }),
            destructive: false,
            parallel_safe: true,
            interactive: false,
            capability_id: Some("workspace.code.outline".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let services = readable_services(ctx)?;
        let raw_path = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let normalized = if raw_path == "." {
            ".".to_string()
        } else {
            let norm = normalize_tool_path(raw_path)?;
            if is_sensitive_outline_path(&norm) {
                return Err(ToolError::PermissionDenied {
                    reason: "outlining protected or sensitive files is not allowed".to_string(),
                });
            }
            norm
        };
        let max_files = args
            .get("max_files")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_MAX_FILES as u64)
            .clamp(1, MAX_FILES_LIMIT as u64) as usize;

        let filesystem = services.environment.filesystem();
        let kind = if normalized == "." {
            WorkspaceEntryKind::Directory
        } else {
            filesystem
                .path_kind(&normalized)
                .await
                .map_err(map_environment_error)?
                .ok_or_else(|| ToolError::ExecutionFailed {
                    reason: "workspace path was not found".to_string(),
                })?
        };

        let mut files = Vec::new();
        let mut truncated = false;

        match kind {
            WorkspaceEntryKind::File => {
                if detect_code_language(&normalized).is_none() {
                    return Err(ToolError::InvalidInput {
                        reason: format!("unsupported source language for path: {normalized}"),
                    });
                }
                let read = filesystem
                    .read_relative_bytes(&normalized, MAX_SOURCE_BYTES)
                    .await
                    .map_err(map_environment_error)?;
                let text = match std::str::from_utf8(&read.bytes) {
                    Ok(value) => value,
                    Err(error) if read.truncated && error.error_len().is_none() => {
                        std::str::from_utf8(&read.bytes[..error.valid_up_to()])
                            .expect("validated UTF-8 prefix")
                    }
                    Err(_) => {
                        return Err(ToolError::InvalidInput {
                            reason: format!("source file is not valid UTF-8: {normalized}"),
                        });
                    }
                };
                let outline = extract_code_outline(&normalized, text).map_err(|error| {
                    ToolError::InvalidInput {
                        reason: error.to_string(),
                    }
                })?;
                truncated |= read.truncated || outline.truncated;
                files.push(FileOutlineEntry {
                    path: normalized.clone(),
                    language: outline.language,
                    symbols: outline.symbols,
                    truncated: read.truncated || outline.truncated,
                });
            }
            WorkspaceEntryKind::Directory => {
                let target = if normalized == "." {
                    None
                } else {
                    Some(normalized.as_str())
                };
                let traversal = filesystem
                    .traverse_entries(
                        target,
                        WorkspaceTraversalOptions {
                            recursive: true,
                            include_ignored: false,
                            include_hidden: false,
                        },
                        MAX_TRAVERSAL_ENTRIES,
                    )
                    .await
                    .map_err(map_environment_error)?;
                let mut candidates: Vec<String> = traversal
                    .entries
                    .into_iter()
                    .filter(|entry| {
                        entry.kind == WorkspaceEntryKind::File
                            && !is_sensitive_outline_path(&entry.relative_path)
                            && detect_code_language(&entry.relative_path).is_some()
                    })
                    .map(|entry| entry.relative_path)
                    .collect();
                candidates.sort();
                let total_candidates = candidates.len();
                truncated |= total_candidates > max_files || traversal.truncated;
                for rel_path in candidates.into_iter().take(max_files) {
                    let Ok(read) = filesystem
                        .read_relative_bytes(&rel_path, MAX_SOURCE_BYTES)
                        .await
                    else {
                        continue;
                    };
                    let text = match std::str::from_utf8(&read.bytes) {
                        Ok(value) => value,
                        Err(error) if read.truncated && error.error_len().is_none() => {
                            std::str::from_utf8(&read.bytes[..error.valid_up_to()])
                                .expect("validated UTF-8 prefix")
                        }
                        Err(_) => continue,
                    };
                    let Ok(outline) = extract_code_outline(&rel_path, text) else {
                        continue;
                    };
                    let file_truncated = read.truncated || outline.truncated;
                    truncated |= file_truncated;
                    files.push(FileOutlineEntry {
                        path: rel_path,
                        language: outline.language,
                        symbols: outline.symbols,
                        truncated: file_truncated,
                    });
                }
            }
        }

        let mut response = CodeOutlineResponse {
            path: normalized,
            files,
            truncated,
        };
        let mut encoded =
            serde_json::to_string(&response).map_err(|error| ToolError::ExecutionFailed {
                reason: error.to_string(),
            })?;
        while encoded.len() > MAX_OUTLINE_OUTPUT_BYTES && !response.files.is_empty() {
            response.files.pop();
            response.truncated = true;
            encoded =
                serde_json::to_string(&response).map_err(|error| ToolError::ExecutionFailed {
                    reason: error.to_string(),
                })?;
        }
        Ok(ToolOutput::text(encoded))
    }
}

fn is_sensitive_outline_path(normalized: &str) -> bool {
    for part in normalized.split('/') {
        let lower = part.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            ".git" | ".rove" | ".env" | "id_rsa" | "id_ed25519"
        ) || lower.starts_with(".env.")
            || lower.ends_with(".pem")
            || lower.ends_with(".key")
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use tokio_util::sync::CancellationToken;

    use super::CodeOutlineTool;
    use crate::runtime_context::runtime_tool_context;
    use rove_core::{CallId, Tool, ToolError};
    use rove_foundation::root::Workspace;
    use rove_foundation::types::ApprovalPolicy;
    use rove_state::memory::paths::MemoryPaths;

    #[tokio::test]
    async fn code_outline_scans_single_file_directory_and_blocks_sensitive_paths() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub struct App;\nimpl App {\n    pub fn start(&self) {}\n}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("helper.py"),
            "class Runner:\n    async def go(self):\n        pass\n",
        )
        .unwrap();
        std::fs::write(dir.path().join(".env"), "SECRET=1\n").unwrap();
        let workspace = Workspace::detect(dir.path()).unwrap();
        let tool = CodeOutlineTool;
        let ctx = runtime_tool_context(
            CallId::new(),
            &workspace,
            MemoryPaths::from_workspace(&workspace, 8),
            ApprovalPolicy::Ask,
            None,
            CancellationToken::new(),
        );

        let single: serde_json::Value = serde_json::from_str(
            &tool
                .execute(serde_json::json!({"path": "src/lib.rs"}), &ctx)
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(single["files"].as_array().unwrap().len(), 1);
        assert_eq!(single["files"][0]["language"], "rust");
        assert_eq!(single["files"][0]["symbols"][0]["name"], "App");

        let directory: serde_json::Value = serde_json::from_str(
            &tool
                .execute(serde_json::json!({"path": "."}), &ctx)
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(directory["files"].as_array().unwrap().len(), 2);

        for denied in [".git/config", ".env"] {
            let err = tool
                .execute(serde_json::json!({"path": denied}), &ctx)
                .await
                .unwrap_err();
            assert!(matches!(err, ToolError::PermissionDenied { .. }));
        }
    }
}
