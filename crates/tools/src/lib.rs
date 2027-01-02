//! Built-in tools, tool executor pipeline, hooks, and input registration.
//!
//! Extracted from the runtime crate (the historic `runtime/src/tools/` tree).

/// Pure local code-outline parsing shared by product tools without exposing
/// the lower-level text-kernel crate directly to application shells.
pub mod code_outline {
    pub use rove_tools_text::{
        CodeLanguage, CodeOutline, MAX_SYMBOLS_PER_FILE, OutlineError, OutlineSymbol, SymbolKind,
        detect_code_language, extract_code_outline,
    };
}

/// Pure local document parsing shared by product tools without exposing the
/// lower-level text-kernel crate directly to application shells.
pub mod document_extraction {
    pub use rove_tools_text::{
        DEFAULT_MAX_INPUT_BYTES, DEFAULT_MAX_OUTPUT_BYTES, DocumentFormat, DocumentParser,
        ExtractedDocument, ExtractionError, ExtractionErrorCode, ExtractionOptions, SizeLimitKind,
        TruncationMetadata, extract_document, extract_document_with_options,
    };
}

pub mod acp_client;
pub mod apply_patch;
pub mod coding;
pub mod collaboration;
pub mod delegate;
pub mod diagnostics;
pub mod document;
pub mod echo;
pub mod executor;
pub mod file_reads;
pub mod fs;
pub mod git;
pub mod history;
pub mod hooks;
pub mod mcp;
pub mod mcp_config;
pub mod mcp_proxy;
pub mod memory;
pub mod outline;
mod patch_preflight;
pub mod plan_mode;
pub mod repository;
pub mod request_input;
pub mod review;
pub mod runtime_context;
pub mod search;
pub mod session_evidence;
pub mod shell;
#[doc(hidden)]
pub mod tool_input;
pub mod view_image;
pub mod web_fetch;
pub mod web_search;

pub use executor::Executor;
