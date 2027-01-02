//! Workspace document reading tool backed by pure-Rust `rove-tools-text`.

use async_trait::async_trait;
use serde_json::Value;

use crate::coding::{map_environment_error, normalize_tool_path};
use crate::runtime_context::runtime_tool_services;
use rove_core::{Tool, ToolContext, ToolDescriptor, ToolError, ToolOutput};

const DEFAULT_PAGE_LIMIT_BYTES: usize = 64 * 1024;
const MAX_PAGE_LIMIT_BYTES: usize = 256 * 1024;
const MAX_OFFSET_BYTES: usize = 16 * 1024 * 1024;

pub struct ReadDocumentTool;

impl Default for ReadDocumentTool {
    fn default() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for ReadDocumentTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "read_document".to_string(),
            description: "Extract readable UTF-8 text from a local workspace document (.pdf, .docx, .xlsx, .ipynb, .csv, .tsv, .html, .json, .md, .txt, or source files) with byte pagination. Does not modify files or execute document content.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 4096,
                        "description": "Workspace-relative document path"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_OFFSET_BYTES,
                        "default": 0,
                        "description": "Zero-based UTF-8 byte offset into the extracted text"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_LIMIT_BYTES,
                        "default": DEFAULT_PAGE_LIMIT_BYTES,
                        "description": "Maximum UTF-8 bytes returned in this page"
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            destructive: false,
            parallel_safe: true,
            interactive: false,
            capability_id: Some("workspace.fs.read_document".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let raw_path =
            args.get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs {
                    reason: "Missing required argument: path".to_string(),
                })?;
        let normalized = normalize_tool_path(raw_path)?;
        if is_sensitive_document_path(&normalized) {
            return Err(ToolError::PermissionDenied {
                reason: "reading protected or sensitive files is not allowed".to_string(),
            });
        }
        let offset = args
            .get("offset")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(MAX_OFFSET_BYTES as u64) as usize;
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_PAGE_LIMIT_BYTES as u64)
            .clamp(1, MAX_PAGE_LIMIT_BYTES as u64) as usize;

        let services = runtime_tool_services(ctx)?;
        let read = services
            .environment
            .filesystem()
            .read_relative_bytes(raw_path, rove_tools_text::DEFAULT_MAX_INPUT_BYTES)
            .await
            .map_err(map_environment_error)?;
        if read.truncated {
            return Err(ToolError::InvalidInput {
                reason: format!(
                    "document exceeds the {} byte input limit",
                    rove_tools_text::DEFAULT_MAX_INPUT_BYTES
                ),
            });
        }
        if ctx.cancel_token.is_cancelled() {
            return Err(ToolError::ExecutionFailed {
                reason: "document extraction cancelled".to_string(),
            });
        }

        let file_name = normalized.clone();
        let bytes = read.bytes;
        let extracted = tokio::task::spawn_blocking(move || {
            rove_tools_text::extract_document(&file_name, &bytes)
        })
        .await
        .map_err(|error| ToolError::ExecutionFailed {
            reason: format!("document extraction task failed: {error}"),
        })?
        .map_err(|error| ToolError::InvalidInput {
            reason: format!("{}: {error}", error.code()),
        })?;

        let total = extracted.text.len();
        let start = extracted.text.floor_char_boundary(offset.min(total));
        let end = extracted
            .text
            .floor_char_boundary(start.saturating_add(limit).min(total));
        let page = &extracted.text[start..end];
        let truncated = end < total || extracted.truncation.is_some();
        let next_offset = (end < total).then_some(end);

        Ok(ToolOutput::text(
            serde_json::json!({
                "path": normalized,
                "format": extracted.format.as_str(),
                "parser": extracted.parser.as_str(),
                "content": page,
                "offset": start,
                "end": end,
                "total_extracted_bytes": total,
                "next_offset": next_offset,
                "truncated": truncated,
                "warnings": extracted.warnings,
            })
            .to_string(),
        ))
    }
}

fn is_sensitive_document_path(normalized: &str) -> bool {
    let lower = normalized.to_ascii_lowercase();
    let components: Vec<&str> = lower.split('/').collect();
    if components
        .iter()
        .any(|component| matches!(*component, ".git" | ".rove"))
    {
        return true;
    }
    let Some(file_name) = components.last().copied() else {
        return false;
    };
    file_name == ".env"
        || file_name.starts_with(".env.")
        || file_name.ends_with(".pem")
        || file_name.ends_with(".key")
}

#[cfg(test)]
mod tests {
    use tokio_util::sync::CancellationToken;

    use super::ReadDocumentTool;
    use crate::runtime_context::runtime_tool_context;
    use rove_core::{CallId, Tool};
    use rove_foundation::root::Workspace;
    use rove_foundation::types::ApprovalPolicy;
    use rove_state::memory::paths::MemoryPaths;

    #[tokio::test]
    async fn read_document_extracts_ipynb_csv_and_paginates() {
        let dir = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(dir.path()).unwrap();

        let ipynb = serde_json::json!({
            "cells": [
                {"cell_type": "markdown", "source": ["# Demo Notebook\n"]},
                {
                    "cell_type": "code",
                    "source": ["print(1 + 1)"],
                    "outputs": [{"output_type": "stream", "text": ["2\n"]}]
                }
            ]
        });
        std::fs::write(dir.path().join("demo.ipynb"), ipynb.to_string()).unwrap();
        std::fs::write(dir.path().join("data.csv"), "a,b\n1,2\n").unwrap();

        let tool = ReadDocumentTool;
        let ctx = runtime_tool_context(
            CallId::new(),
            &workspace,
            MemoryPaths::from_workspace(&workspace, 8),
            ApprovalPolicy::Ask,
            None,
            CancellationToken::new(),
        );

        let nb_out: serde_json::Value = serde_json::from_str(
            &tool
                .execute(serde_json::json!({"path": "demo.ipynb"}), &ctx)
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(nb_out["format"], "ipynb");
        assert!(
            nb_out["content"]
                .as_str()
                .unwrap()
                .contains("Demo Notebook")
        );
        assert!(nb_out["content"].as_str().unwrap().contains("2"));

        let page1: serde_json::Value = serde_json::from_str(
            &tool
                .execute(
                    serde_json::json!({"path": "demo.ipynb", "offset": 0, "limit": 20}),
                    &ctx,
                )
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(page1["truncated"], true);
        let next = page1["next_offset"].as_u64().unwrap();
        assert!(next > 0);

        let csv_out: serde_json::Value = serde_json::from_str(
            &tool
                .execute(serde_json::json!({"path": "data.csv"}), &ctx)
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(csv_out["format"], "csv");
        assert!(csv_out["content"].as_str().unwrap().contains("1,2"));
    }

    #[tokio::test]
    async fn read_document_blocks_sensitive_and_outside_paths() {
        let dir = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(dir.path()).unwrap();
        std::fs::write(dir.path().join(".env"), "SECRET=1\n").unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join(".git/config"), "[core]\n").unwrap();
        let tool = ReadDocumentTool;
        let ctx = runtime_tool_context(
            CallId::new(),
            &workspace,
            MemoryPaths::from_workspace(&workspace, 8),
            ApprovalPolicy::Ask,
            None,
            CancellationToken::new(),
        );

        for blocked in [
            ".env",
            ".env.local",
            ".git/config",
            ".rove/config.toml",
            "server.key",
            "../../etc/passwd",
        ] {
            let err = tool
                .execute(serde_json::json!({"path": blocked}), &ctx)
                .await
                .unwrap_err();
            assert!(
                matches!(err, rove_core::ToolError::PermissionDenied { .. }),
                "expected PermissionDenied for {blocked}, got {err:?}"
            );
        }
    }
}
