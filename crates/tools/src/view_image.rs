//! Workspace image reading tool delivering validated raster images to vision-capable models.

use async_trait::async_trait;
use serde_json::Value;

use crate::coding::{map_environment_error, normalize_tool_path};
use crate::runtime_context::runtime_tool_services;
use rove_core::{
    ArtifactTrust, Sensitivity, Tool, ToolArtifactKind, ToolArtifactSource, ToolContext,
    ToolDescriptor, ToolError, ToolOutput, ToolOutputEnvelope,
};
use rove_models::ContentBlock;
use rove_review::is_review_mode;
use rove_state::state::tool_artifacts::ArtifactClaim;

pub const MAX_VIEW_IMAGE_BYTES: usize = 5 * 1024 * 1024;

pub struct ViewImageTool;

impl Default for ViewImageTool {
    fn default() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for ViewImageTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "view_image".to_string(),
            description: "Inspect a local raster image file (PNG, JPEG, WebP, or GIF, up to 5 MiB) inside the workspace by passing it to a vision-capable model. Rejects SVG/HTML and requires an image-capable model.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 4096,
                        "description": "Workspace-relative image file path"
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            destructive: false,
            parallel_safe: true,
            interactive: false,
            capability_id: Some("workspace.fs.read_image".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let services = runtime_tool_services(ctx)?;
        if !services.model_supports_images {
            return Err(ToolError::PermissionDenied {
                reason: "active model/provider does not support image inputs".to_string(),
            });
        }
        let raw_path =
            args.get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs {
                    reason: "Missing required argument: path".to_string(),
                })?;
        let normalized = normalize_tool_path(raw_path)?;
        if normalized
            .to_ascii_lowercase()
            .split('/')
            .any(|segment| matches!(segment, ".git" | ".rove"))
        {
            return Err(ToolError::PermissionDenied {
                reason: "reading protected workspace metadata is not allowed".to_string(),
            });
        }

        let read = services
            .environment
            .filesystem()
            .read_relative_bytes(raw_path, MAX_VIEW_IMAGE_BYTES)
            .await
            .map_err(map_environment_error)?;
        if read.truncated {
            return Err(ToolError::InvalidInput {
                reason: format!("image exceeds the {MAX_VIEW_IMAGE_BYTES} byte limit"),
            });
        }
        let bytes = read.bytes;
        let mime_type = sniff_raster_mime(&bytes).ok_or_else(|| ToolError::InvalidInput {
            reason:
                "unsupported image format; only PNG, JPEG, WebP, and GIF raster images are accepted"
                    .to_string(),
        })?;
        let dimensions = parse_image_dimensions(&bytes, mime_type);
        let byte_length = bytes.len();

        let mut artifact_ref = None;
        let mut artifact_id = None;
        if !is_review_mode(services.run_mode)
            && let Some(store) = services.tool_artifacts.as_ref()
        {
            let source = ToolArtifactSource {
                run_id: store.run_id(),
                call_id: ctx.call_id.to_string(),
                remote_tool_name: Some("view_image".to_string()),
                captured_at: chrono::Utc::now().to_rfc3339(),
                ..ToolArtifactSource::default()
            };
            if let Ok(stored) = store
                .put(
                    ToolArtifactKind::Image,
                    &bytes,
                    source,
                    ArtifactClaim {
                        mime_type: Some(mime_type.to_string()),
                        ..ArtifactClaim::default()
                    },
                    Sensitivity::Normal,
                    ArtifactTrust::LocalTool,
                )
                .await
            {
                artifact_id = Some(stored.artifact_id.to_string());
                artifact_ref = Some(stored);
            }
        }

        let metadata = serde_json::json!({
            "path": normalized,
            "mime_type": mime_type,
            "byte_length": byte_length,
            "width": dimensions.map(|(w, _)| w),
            "height": dimensions.map(|(_, h)| h),
            "artifact_id": artifact_id,
        })
        .to_string();

        let mut envelope = ToolOutputEnvelope::text(metadata);
        if let Some(artifact) = artifact_ref {
            envelope.artifacts.push(artifact);
        }
        let encoded = encode_base64(&bytes);
        Ok(
            ToolOutput::from_envelope(envelope).with_model_media(vec![ContentBlock::Image {
                mime_type: mime_type.to_string(),
                data: encoded,
            }]),
        )
    }
}

fn sniff_raster_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else {
        None
    }
}

fn parse_image_dimensions(bytes: &[u8], mime_type: &str) -> Option<(u32, u32)> {
    match mime_type {
        "image/png" => {
            if bytes.len() >= 24 && &bytes[12..16] == b"IHDR" {
                let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
                let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
                Some((width, height))
            } else {
                None
            }
        }
        "image/gif" => {
            if bytes.len() >= 10 {
                let width = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
                let height = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
                Some((width, height))
            } else {
                None
            }
        }
        "image/jpeg" => parse_jpeg_dimensions(bytes),
        "image/webp" => parse_webp_dimensions(bytes),
        _ => None,
    }
}

fn parse_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    while i + 3 < bytes.len() {
        if bytes[i] != 0xff {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xff {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xd9 || marker == 0xda {
            return None;
        }
        if i + 1 >= bytes.len() {
            return None;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            return None;
        }
        if matches!(marker, 0xc0..=0xc3) && seg_len >= 7 {
            let height = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let width = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            return Some((width, height));
        }
        i += seg_len;
    }
    None
}

fn parse_webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 30 {
        return None;
    }
    match &bytes[12..16] {
        b"VP8X" => {
            let w = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]) + 1;
            let h = u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]) + 1;
            Some((w, h))
        }
        b"VP8L" if bytes[20] == 0x2f => {
            let b0 = bytes[21] as u32;
            let b1 = bytes[22] as u32;
            let b2 = bytes[23] as u32;
            let b3 = bytes[24] as u32;
            let w = 1 + (b0 | ((b1 & 0x3f) << 8));
            let h = 1 + ((b1 >> 6) | (b2 << 2) | ((b3 & 0x0f) << 10));
            Some((w, h))
        }
        b"VP8 " if bytes[23..26] == [0x9d, 0x01, 0x2a] => {
            let w = (u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3fff) as u32;
            let h = (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3fff) as u32;
            Some((w, h))
        }
        _ => None,
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use tokio_util::sync::CancellationToken;

    use super::{MAX_VIEW_IMAGE_BYTES, ViewImageTool};
    use crate::runtime_context::{
        runtime_tool_context, runtime_tool_context_with_mode_and_artifacts,
    };
    use rove_core::{CallId, Tool};
    use rove_foundation::environment::local_environment;
    use rove_foundation::root::Workspace;
    use rove_foundation::types::{ApprovalPolicy, RunMode};
    use rove_models::ContentBlock;
    use rove_state::memory::paths::MemoryPaths;

    fn tiny_png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        bytes
    }

    #[tokio::test]
    async fn view_image_returns_dimensions_and_image_block() {
        let dir = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(dir.path()).unwrap();
        std::fs::write(dir.path().join("shot.png"), tiny_png(64, 32)).unwrap();
        let tool = ViewImageTool;
        let ctx = runtime_tool_context(
            CallId::new(),
            &workspace,
            MemoryPaths::from_workspace(&workspace, 8),
            ApprovalPolicy::Ask,
            None,
            CancellationToken::new(),
        );
        let out = tool
            .execute(serde_json::json!({"path": "shot.png"}), &ctx)
            .await
            .unwrap();
        let meta: serde_json::Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(meta["mime_type"], "image/png");
        assert_eq!(meta["width"], 64);
        assert_eq!(meta["height"], 32);
        assert_eq!(out.model_media.len(), 1);
        assert!(matches!(
            &out.model_media[0],
            ContentBlock::Image { mime_type, .. } if mime_type == "image/png"
        ));
    }

    #[tokio::test]
    async fn view_image_rejects_svg_oversized_and_non_vision_model() {
        let dir = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(dir.path()).unwrap();
        std::fs::write(dir.path().join("icon.svg"), "<svg></svg>").unwrap();
        let mut oversized = tiny_png(1, 1);
        oversized.resize(MAX_VIEW_IMAGE_BYTES + 1, 0);
        std::fs::write(dir.path().join("big.png"), oversized).unwrap();
        std::fs::write(dir.path().join("ok.png"), tiny_png(1, 1)).unwrap();

        let tool = ViewImageTool;
        let ctx = runtime_tool_context(
            CallId::new(),
            &workspace,
            MemoryPaths::from_workspace(&workspace, 8),
            ApprovalPolicy::Ask,
            None,
            CancellationToken::new(),
        );
        assert!(matches!(
            tool.execute(serde_json::json!({"path": "icon.svg"}), &ctx)
                .await
                .unwrap_err(),
            rove_core::ToolError::InvalidInput { .. }
        ));
        assert!(matches!(
            tool.execute(serde_json::json!({"path": "big.png"}), &ctx)
                .await
                .unwrap_err(),
            rove_core::ToolError::InvalidInput { .. }
        ));

        let mut no_vision_services = crate::runtime_context::RuntimeToolServices {
            workspace: workspace.clone(),
            environment: local_environment(&workspace),
            memory_paths: MemoryPaths::from_workspace(&workspace, 8),
            approval_policy: ApprovalPolicy::Ask,
            input_provider: None,
            tool_artifacts: None,
            run_mode: RunMode::Normal,
            model_supports_images: false,
        };
        no_vision_services.model_supports_images = false;
        let no_vision_ctx = rove_core::ToolContext::new(CallId::new(), CancellationToken::new())
            .with_extension(std::sync::Arc::new(no_vision_services));
        assert!(matches!(
            tool.execute(serde_json::json!({"path": "ok.png"}), &no_vision_ctx)
                .await
                .unwrap_err(),
            rove_core::ToolError::PermissionDenied { .. }
        ));
        let _ = runtime_tool_context_with_mode_and_artifacts;
    }
}
