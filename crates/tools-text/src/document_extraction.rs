//! Pure, local extraction of readable text from knowledge-tool documents.
//!
//! The caller supplies a filename (used only for format selection) and bytes;
//! this module performs no filesystem or network IO. Markdown, plain text, and
//! source code are preserved as UTF-8. JSON is validated and its original text
//! is preserved, avoiding unbounded pretty-print expansion. CSV/TSV records are
//! parsed before their readable source is returned, HTML is
//! reduced to text without loading subresources, and PDF text is decoded by the
//! pure-Rust `pdf-extract` crate. OCR, external conversion processes, and remote
//! APIs are deliberately out of scope.
//!
//! Input is rejected at [`ExtractionOptions::max_input_bytes`]. Extracted output
//! is cut at a UTF-8 boundary at [`ExtractionOptions::max_output_bytes`], with
//! exact total/returned counts and [`TruncationMetadata`]. Empty and
//! whitespace-only success results are never returned. In particular, a PDF
//! without a text layer (including a scanned or image-only PDF) produces
//! [`ExtractionError::NoExtractableText`] with an OCR-oriented next step.

use std::fmt;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;

use serde::Deserialize;
use serde::Serialize;

/// Default largest accepted input document: 32 MiB.
pub const DEFAULT_MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
/// Default largest returned text: 1 MiB.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 1024 * 1024;

const PDF_NO_TEXT_REASON: &str = "the PDF has no extractable text layer; it may be scanned or image-only. OCR is not supported here, so provide a text-based PDF or transcribe it with an external OCR tool";

/// Supported document formats, selected from the filename extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentFormat {
    Markdown,
    PlainText,
    SourceCode,
    Json,
    Csv,
    Tsv,
    Html,
    Pdf,
    Ipynb,
    Docx,
    Xlsx,
}

impl DocumentFormat {
    /// Stable lowercase format identifier.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::PlainText => "plain_text",
            Self::SourceCode => "source_code",
            Self::Json => "json",
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Html => "html",
            Self::Pdf => "pdf",
            Self::Ipynb => "ipynb",
            Self::Docx => "docx",
            Self::Xlsx => "xlsx",
        }
    }
}

/// The local parser that produced an extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentParser {
    Utf8Passthrough,
    SerdeJson,
    Csv,
    HtmlStrip,
    PdfExtract,
    IpynbJson,
    OoxmlZip,
}

impl DocumentParser {
    /// Stable parser identifier; dependency-backed parsers use their crate name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Utf8Passthrough => "utf8_passthrough",
            Self::SerdeJson => "serde_json",
            Self::Csv => "csv",
            Self::HtmlStrip => "html_strip",
            Self::PdfExtract => "pdf-extract",
            Self::IpynbJson => "ipynb_json",
            Self::OoxmlZip => "ooxml_zip",
        }
    }
}

/// Per-extraction memory and output bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractionOptions {
    /// Reject an input larger than this before invoking a parser.
    pub max_input_bytes: usize,
    /// Keep at most this many UTF-8 bytes of extracted text.
    ///
    /// A zero limit cannot represent a non-empty document and returns
    /// [`ExtractionError::TooLarge`] rather than an empty success.
    pub max_output_bytes: usize,
}

impl Default for ExtractionOptions {
    fn default() -> Self {
        Self {
            max_input_bytes: DEFAULT_MAX_INPUT_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

/// Which configured size limit rejected a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizeLimitKind {
    Input,
    Output,
}

impl fmt::Display for SizeLimitKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input => formatter.write_str("input"),
            Self::Output => formatter.write_str("output"),
        }
    }
}

/// Details about text omitted at the configured output byte limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TruncationMetadata {
    pub max_output_bytes: usize,
    pub omitted_bytes: usize,
    pub omitted_chars: usize,
}

/// Successful, potentially truncated document extraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedDocument {
    /// Text actually returned. It is never empty or whitespace-only.
    pub text: String,
    pub format: DocumentFormat,
    pub parser: DocumentParser,
    /// Original input size, including any UTF-8 BOM.
    pub input_bytes: usize,
    /// Text size before output truncation, excluding an optional UTF-8 BOM.
    pub extracted_bytes: usize,
    /// Unicode scalar count before output truncation.
    pub extracted_chars: usize,
    pub returned_bytes: usize,
    pub returned_chars: usize,
    pub warnings: Vec<String>,
    /// Present exactly when extracted text was omitted by the output bound.
    pub truncation: Option<TruncationMetadata>,
}

/// Stable machine-readable error codes for document extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtractionErrorCode {
    UnsupportedExtension,
    InvalidUtf8,
    MalformedStructuredText,
    EncryptedPdf,
    CorruptPdf,
    NoExtractableText,
    TooLarge,
    ReadFailed,
    ExtractionFailed,
}

impl ExtractionErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedExtension => "unsupported_extension",
            Self::InvalidUtf8 => "invalid_utf8",
            Self::MalformedStructuredText => "malformed_structured_text",
            Self::EncryptedPdf => "encrypted_pdf",
            Self::CorruptPdf => "corrupt_pdf",
            Self::NoExtractableText => "no_extractable_text",
            Self::TooLarge => "too_large",
            Self::ReadFailed => "read_failed",
            Self::ExtractionFailed => "extraction_failed",
        }
    }
}

/// A classified extraction failure. Details are diagnostic; callers should
/// branch on [`Self::code`] or [`Self::error_code`], not display strings.
///
/// This crate does no IO. `ReadFailed` is provided so the knowledge-tool
/// adapter can preserve the same error vocabulary when its local read fails.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ExtractionError {
    #[error("unsupported document extension `{extension}`")]
    UnsupportedExtension { extension: String },
    #[error("document is not valid UTF-8 at byte {valid_up_to}")]
    InvalidUtf8 {
        valid_up_to: usize,
        error_len: Option<usize>,
    },
    #[error("malformed {format:?}: {detail}")]
    MalformedStructuredText {
        format: DocumentFormat,
        detail: String,
    },
    #[error(
        "the PDF is encrypted; provide an unencrypted copy (password extraction is not supported)"
    )]
    EncryptedPdf,
    #[error("the PDF is corrupt or structurally invalid: {detail}")]
    CorruptPdf { detail: String },
    #[error("{format:?} contains no extractable text: {reason}")]
    NoExtractableText {
        format: DocumentFormat,
        reason: String,
    },
    #[error("{kind} size {actual_bytes} bytes exceeds the configured {max_bytes}-byte limit")]
    TooLarge {
        kind: SizeLimitKind,
        actual_bytes: usize,
        max_bytes: usize,
    },
    #[error("local document read failed: {detail}")]
    ReadFailed { detail: String },
    #[error("local document extraction failed: {detail}")]
    ExtractionFailed { detail: String },
}

impl ExtractionError {
    pub fn error_code(&self) -> ExtractionErrorCode {
        match self {
            Self::UnsupportedExtension { .. } => ExtractionErrorCode::UnsupportedExtension,
            Self::InvalidUtf8 { .. } => ExtractionErrorCode::InvalidUtf8,
            Self::MalformedStructuredText { .. } => ExtractionErrorCode::MalformedStructuredText,
            Self::EncryptedPdf => ExtractionErrorCode::EncryptedPdf,
            Self::CorruptPdf { .. } => ExtractionErrorCode::CorruptPdf,
            Self::NoExtractableText { .. } => ExtractionErrorCode::NoExtractableText,
            Self::TooLarge { .. } => ExtractionErrorCode::TooLarge,
            Self::ReadFailed { .. } => ExtractionErrorCode::ReadFailed,
            Self::ExtractionFailed { .. } => ExtractionErrorCode::ExtractionFailed,
        }
    }

    /// Stable snake-case error code suitable for tool results and logs.
    pub fn code(&self) -> &'static str {
        self.error_code().as_str()
    }
}

/// Extract a document using [`ExtractionOptions::default`].
pub fn extract_document(
    file_name: &str,
    bytes: &[u8],
) -> Result<ExtractedDocument, ExtractionError> {
    extract_document_with_options(file_name, bytes, &ExtractionOptions::default())
}

/// Extract a document from local bytes with explicit input/output bounds.
pub fn extract_document_with_options(
    file_name: &str,
    bytes: &[u8],
    options: &ExtractionOptions,
) -> Result<ExtractedDocument, ExtractionError> {
    let format = classify_extension(file_name)?;
    if bytes.len() > options.max_input_bytes {
        return Err(ExtractionError::TooLarge {
            kind: SizeLimitKind::Input,
            actual_bytes: bytes.len(),
            max_bytes: options.max_input_bytes,
        });
    }

    match format {
        DocumentFormat::Markdown | DocumentFormat::PlainText | DocumentFormat::SourceCode => {
            let text = decode_utf8(bytes)?;
            finish_text(
                format,
                DocumentParser::Utf8Passthrough,
                bytes.len(),
                text,
                options,
                Vec::new(),
            )
        }
        DocumentFormat::Json => {
            let text = decode_utf8(bytes)?;
            serde_json::from_str::<serde_json::Value>(text).map_err(|error| {
                ExtractionError::MalformedStructuredText {
                    format,
                    detail: format!(
                        "JSON error at line {}, column {}: {error}",
                        error.line(),
                        error.column()
                    ),
                }
            })?;
            finish_text(
                format,
                DocumentParser::SerdeJson,
                bytes.len(),
                text,
                options,
                Vec::new(),
            )
        }
        DocumentFormat::Csv | DocumentFormat::Tsv => {
            let text = decode_utf8(bytes)?;
            let delimiter = if format == DocumentFormat::Csv {
                b','
            } else {
                b'\t'
            };
            validate_delimited(text, delimiter, format)?;
            finish_text(
                format,
                DocumentParser::Csv,
                bytes.len(),
                text,
                options,
                Vec::new(),
            )
        }
        DocumentFormat::Html => {
            let text = decode_utf8(bytes)?;
            let (text, warnings) = strip_html(text);
            finish_text(
                format,
                DocumentParser::HtmlStrip,
                bytes.len(),
                &text,
                options,
                warnings,
            )
        }
        DocumentFormat::Pdf => extract_pdf(bytes, options),
        DocumentFormat::Ipynb => extract_ipynb(bytes, options),
        DocumentFormat::Docx => extract_docx(bytes, options),
        DocumentFormat::Xlsx => extract_xlsx(bytes, options),
    }
}

fn classify_extension(file_name: &str) -> Result<DocumentFormat, ExtractionError> {
    let extension = file_name
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let format = match extension.as_str() {
        "md" | "markdown" | "mdown" | "mkd" | "mkdn" => DocumentFormat::Markdown,
        "txt" | "text" | "log" => DocumentFormat::PlainText,
        "json" => DocumentFormat::Json,
        "csv" => DocumentFormat::Csv,
        "tsv" | "tab" => DocumentFormat::Tsv,
        "html" | "htm" | "xhtml" => DocumentFormat::Html,
        "pdf" => DocumentFormat::Pdf,
        "ipynb" => DocumentFormat::Ipynb,
        "docx" => DocumentFormat::Docx,
        "xlsx" => DocumentFormat::Xlsx,
        "rs" | "py" | "pyi" | "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "java" | "c" | "h"
        | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "cs" | "go" | "rb" | "php" | "swift"
        | "kt" | "kts" | "scala" | "sc" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat"
        | "cmd" | "sql" | "r" | "lua" | "pl" | "pm" | "ex" | "exs" | "erl" | "hrl" | "hs"
        | "lhs" | "ml" | "mli" | "fs" | "fsi" | "fsx" | "clj" | "cljs" | "cljc" | "dart"
        | "groovy" | "gradle" | "m" | "mm" | "vb" | "zig" | "nim" | "d" | "v" | "css" | "scss"
        | "sass" | "less" | "vue" | "svelte" | "astro" | "xml" | "yaml" | "yml" | "toml"
        | "ini" | "cfg" | "conf" | "proto" | "graphql" | "gql" | "cmake" | "make"
        | "dockerfile" => DocumentFormat::SourceCode,
        _ => {
            return Err(ExtractionError::UnsupportedExtension {
                extension: if extension.is_empty() {
                    "<none>".to_string()
                } else {
                    extension
                },
            });
        }
    };
    Ok(format)
}

fn decode_utf8(bytes: &[u8]) -> Result<&str, ExtractionError> {
    let text = std::str::from_utf8(bytes).map_err(|error| ExtractionError::InvalidUtf8 {
        valid_up_to: error.valid_up_to(),
        error_len: error.error_len(),
    })?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(text))
}

fn validate_delimited(
    text: &str,
    delimiter: u8,
    format: DocumentFormat,
) -> Result<(), ExtractionError> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(false)
        .delimiter(delimiter)
        .from_reader(text.as_bytes());
    for record in reader.records() {
        record.map_err(|error| ExtractionError::MalformedStructuredText {
            format,
            detail: error.to_string(),
        })?;
    }
    Ok(())
}

fn extract_pdf(
    bytes: &[u8],
    options: &ExtractionOptions,
) -> Result<ExtractedDocument, ExtractionError> {
    let mut output = BoundedText::new(options.max_output_bytes);
    let extracted = catch_unwind(AssertUnwindSafe(|| {
        let document = pdf_extract::Document::load_mem(bytes).map_err(map_pdf_load_error)?;
        if document.is_encrypted() {
            return Err(ExtractionError::EncryptedPdf);
        }
        let mut writer = pdf_extract::PlainTextOutput::new(&mut output);
        pdf_extract::output_doc(&document, &mut writer).map_err(map_pdf_output_error)
    }));
    match extracted {
        Ok(result) => result?,
        Err(_) => {
            return Err(ExtractionError::ExtractionFailed {
                detail:
                    "the PDF parser failed unexpectedly; try another local PDF parser or converter"
                        .to_string(),
            });
        }
    }
    output.finish(
        DocumentFormat::Pdf,
        DocumentParser::PdfExtract,
        bytes.len(),
        Vec::new(),
        PDF_NO_TEXT_REASON,
    )
}

fn map_pdf_load_error(error: pdf_extract::Error) -> ExtractionError {
    match error {
        pdf_extract::Error::Decryption(_) => ExtractionError::EncryptedPdf,
        error => ExtractionError::CorruptPdf {
            detail: error.to_string(),
        },
    }
}

fn map_pdf_output_error(error: pdf_extract::OutputError) -> ExtractionError {
    match error {
        pdf_extract::OutputError::PdfError(pdf_extract::Error::Decryption(_)) => {
            ExtractionError::EncryptedPdf
        }
        pdf_extract::OutputError::PdfError(error) => ExtractionError::CorruptPdf {
            detail: error.to_string(),
        },
        pdf_extract::OutputError::FormatError(error) => ExtractionError::ExtractionFailed {
            detail: format!("could not format extracted PDF text: {error}"),
        },
        pdf_extract::OutputError::IoError(error) => ExtractionError::ExtractionFailed {
            detail: format!("could not write extracted PDF text to memory: {error}"),
        },
    }
}

fn finish_text(
    format: DocumentFormat,
    parser: DocumentParser,
    input_bytes: usize,
    text: &str,
    options: &ExtractionOptions,
    warnings: Vec<String>,
) -> Result<ExtractedDocument, ExtractionError> {
    let mut output = BoundedText::new(options.max_output_bytes);
    output.push_str(text);
    output.finish(
        format,
        parser,
        input_bytes,
        warnings,
        "the document contains no non-whitespace text",
    )
}

/// A UTF-8 prefix writer that keeps exact counts while discarding the tail.
/// PDF extraction uses it directly so a large text layer does not require an
/// additional unbounded `String` merely to compute truncation metadata.
struct BoundedText {
    text: String,
    max_bytes: usize,
    total_bytes: usize,
    total_chars: usize,
    returned_chars: usize,
    has_non_whitespace: bool,
    truncated: bool,
}

impl BoundedText {
    fn new(max_bytes: usize) -> Self {
        Self {
            text: String::new(),
            max_bytes,
            total_bytes: 0,
            total_chars: 0,
            returned_chars: 0,
            has_non_whitespace: false,
            truncated: false,
        }
    }

    fn push_str(&mut self, value: &str) {
        self.total_bytes = self.total_bytes.saturating_add(value.len());
        for character in value.chars() {
            self.total_chars = self.total_chars.saturating_add(1);
            self.has_non_whitespace |= !character.is_whitespace();
        }

        if self.truncated {
            return;
        }
        let remaining = self.max_bytes.saturating_sub(self.text.len());
        let kept = if value.len() <= remaining {
            value
        } else {
            // Once any byte is omitted, unused space before a split codepoint
            // must not allow later writes to reappear after the omitted text.
            self.truncated = true;
            let mut end = remaining;
            while !value.is_char_boundary(end) {
                end -= 1;
            }
            &value[..end]
        };
        self.returned_chars = self.returned_chars.saturating_add(kept.chars().count());
        self.text.push_str(kept);
    }

    fn finish(
        self,
        format: DocumentFormat,
        parser: DocumentParser,
        input_bytes: usize,
        mut warnings: Vec<String>,
        no_text_reason: &str,
    ) -> Result<ExtractedDocument, ExtractionError> {
        if !self.has_non_whitespace {
            return Err(ExtractionError::NoExtractableText {
                format,
                reason: no_text_reason.to_string(),
            });
        }
        if self.text.is_empty() {
            return Err(ExtractionError::TooLarge {
                kind: SizeLimitKind::Output,
                actual_bytes: self.total_bytes,
                max_bytes: self.max_bytes,
            });
        }
        if self.text.trim().is_empty() {
            return Err(ExtractionError::NoExtractableText {
                format,
                reason: "the output byte limit retained only whitespace; increase max_output_bytes"
                    .to_string(),
            });
        }

        let truncation = self.truncated.then(|| {
            warnings.push(format!(
                "extracted text was truncated from {} to {} bytes at the configured output limit",
                self.total_bytes,
                self.text.len()
            ));
            TruncationMetadata {
                max_output_bytes: self.max_bytes,
                omitted_bytes: self.total_bytes - self.text.len(),
                omitted_chars: self.total_chars.saturating_sub(self.returned_chars),
            }
        });
        let returned_bytes = self.text.len();
        Ok(ExtractedDocument {
            text: self.text,
            format,
            parser,
            input_bytes,
            extracted_bytes: self.total_bytes,
            extracted_chars: self.total_chars,
            returned_bytes,
            returned_chars: self.returned_chars,
            warnings,
            truncation,
        })
    }
}

impl fmt::Write for BoundedText {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        self.push_str(value);
        Ok(())
    }
}

impl pdf_extract::ConvertToFmt for &mut BoundedText {
    type Writer = Self;

    fn convert(self) -> Self::Writer {
        self
    }
}

fn strip_html(html: &str) -> (String, Vec<String>) {
    let bytes = html.as_bytes();
    let mut raw = String::with_capacity(html.len());
    let mut warnings = Vec::new();
    let mut cursor = 0;

    while cursor < bytes.len() {
        if bytes[cursor] != b'<' {
            let end = bytes[cursor..]
                .iter()
                .position(|byte| *byte == b'<')
                .map_or(bytes.len(), |offset| cursor + offset);
            push_html_text(&mut raw, &html[cursor..end]);
            cursor = end;
            continue;
        }

        if bytes[cursor..].starts_with(b"<!--") {
            if let Some(end) = find_bytes(bytes, cursor + 4, b"-->") {
                cursor = end + 3;
            } else {
                warnings.push(
                    "unterminated HTML comment; the remaining content was omitted".to_string(),
                );
                break;
            }
            continue;
        }
        if bytes[cursor..].starts_with(b"<!") || bytes[cursor..].starts_with(b"<?") {
            if let Some(end) = find_tag_end(bytes, cursor + 2) {
                cursor = end;
            } else {
                push_html_text(&mut raw, &html[cursor..]);
                break;
            }
            continue;
        }

        let tag = match parse_tag(html, cursor) {
            HtmlTagParse::Complete(tag) => tag,
            HtmlTagParse::NotTag => {
                raw.push('<');
                cursor += 1;
                continue;
            }
            HtmlTagParse::Unterminated => {
                // A missing `>` makes every later suffix scan redundant. Keep
                // the ambiguous remainder as literal text instead of dropping
                // it or repeatedly rescanning it for each embedded `<`.
                push_html_text(&mut raw, &html[cursor..]);
                warnings.push(
                    "unterminated HTML tag; the remaining content was preserved as literal text"
                        .to_string(),
                );
                break;
            }
        };
        cursor = tag.end;

        if !tag.closing && (tag.name == "script" || tag.name == "style") {
            if let Some(end) = find_raw_text_close(bytes, cursor, &tag.name) {
                cursor = end;
            } else {
                warnings.push(format!(
                    "unterminated {} element; its remaining content was omitted",
                    tag.name
                ));
                break;
            }
            continue;
        }

        if tag.name == "br" || is_html_block(&tag.name) {
            raw.push('\n');
        } else if tag.name == "td" || tag.name == "th" {
            raw.push('\t');
        }
    }

    (normalize_html_whitespace(&raw), warnings)
}

enum HtmlTagParse {
    Complete(HtmlTag),
    NotTag,
    Unterminated,
}

struct HtmlTag {
    name: String,
    closing: bool,
    end: usize,
}

fn parse_tag(html: &str, start: usize) -> HtmlTagParse {
    let bytes = html.as_bytes();
    let mut cursor = start + 1;
    let closing = bytes.get(cursor) == Some(&b'/');
    if closing {
        cursor += 1;
    }
    while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
        cursor += 1;
    }
    let name_start = cursor;
    while bytes
        .get(cursor)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b':' | b'-' | b'_'))
    {
        cursor += 1;
    }
    if cursor == name_start {
        return HtmlTagParse::NotTag;
    }
    let Some(end) = find_tag_end(bytes, cursor) else {
        return HtmlTagParse::Unterminated;
    };
    HtmlTagParse::Complete(HtmlTag {
        name: html[name_start..cursor].to_ascii_lowercase(),
        closing,
        end,
    })
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut quote = None;
    for (offset, byte) in bytes[start..].iter().copied().enumerate() {
        match quote {
            Some(delimiter) if byte == delimiter => quote = None,
            Some(_) => {}
            None if byte == b'\'' || byte == b'"' => quote = Some(byte),
            None if byte == b'>' => return Some(start + offset + 1),
            None => {}
        }
    }
    None
}

fn find_raw_text_close(bytes: &[u8], mut start: usize, name: &str) -> Option<usize> {
    let needle = format!("</{name}");
    while let Some(found) = find_ascii_case_insensitive(bytes, start, needle.as_bytes()) {
        let after_name = found + needle.len();
        if bytes
            .get(after_name)
            .is_some_and(|byte| *byte == b'>' || byte.is_ascii_whitespace())
        {
            // A plausible closing tag without `>` makes the raw-text remainder
            // malformed. Return after this one scan so the caller can omit it
            // with a warning instead of rescanning every later candidate.
            return find_tag_end(bytes, after_name);
        }
        start = found + 2;
    }
    None
}

fn find_ascii_case_insensitive(haystack: &[u8], start: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || start > haystack.len() {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle))
        .map(|offset| start + offset)
}

fn find_bytes(haystack: &[u8], start: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || start > haystack.len() {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| start + offset)
}

fn push_html_text(output: &mut String, text: &str) {
    output.push_str(&html_escape::decode_html_entities(text));
}

fn is_html_block(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
            | "caption"
            | "dd"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "head"
            | "header"
            | "hr"
            | "html"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "tfoot"
            | "thead"
            | "tr"
            | "ul"
    )
}

fn normalize_html_whitespace(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len());
    let mut characters = raw.chars().peekable();
    let mut pending_space = false;
    let mut pending_newlines = 0_usize;

    while let Some(character) = characters.next() {
        if character == '\r' || character == '\n' {
            if character == '\r' && characters.peek() == Some(&'\n') {
                characters.next();
            }
            pending_newlines = pending_newlines.saturating_add(1);
            pending_space = false;
        } else if character.is_whitespace() {
            if pending_newlines == 0 {
                pending_space = true;
            }
        } else {
            if pending_newlines > 0 && !output.is_empty() {
                output.push('\n');
                if pending_newlines > 1 {
                    output.push('\n');
                }
            } else if pending_space && !output.is_empty() {
                output.push(' ');
            }
            output.push(character);
            pending_space = false;
            pending_newlines = 0;
        }
    }
    output
}

const MAX_OOXML_ENTRY_BYTES: usize = 16 * 1024 * 1024;
const MAX_XLSX_SHARED_STRINGS: usize = 200_000;
const MAX_XLSX_SHEETS: usize = 64;

fn extract_ipynb(
    bytes: &[u8],
    options: &ExtractionOptions,
) -> Result<ExtractedDocument, ExtractionError> {
    let text = decode_utf8(bytes)?;
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|error| ExtractionError::MalformedStructuredText {
            format: DocumentFormat::Ipynb,
            detail: format!("invalid notebook JSON: {error}"),
        })?;
    let cells = value
        .get("cells")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| ExtractionError::MalformedStructuredText {
            format: DocumentFormat::Ipynb,
            detail: "notebook JSON is missing a 'cells' array".to_string(),
        })?;
    let mut rendered = String::new();
    for (idx, cell) in cells.iter().enumerate() {
        let cell_type = cell
            .get("cell_type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        if !rendered.is_empty() {
            rendered.push_str("\n\n");
        }
        rendered.push_str(&format!("### Cell {} [{cell_type}]\n", idx + 1));
        if let Some(source) = cell.get("source") {
            let source_text = json_string_or_lines(source);
            if !source_text.is_empty() {
                rendered.push_str(&source_text);
                if !source_text.ends_with('\n') {
                    rendered.push('\n');
                }
            }
        }
        if cell_type == "code"
            && let Some(outputs) = cell.get("outputs").and_then(serde_json::Value::as_array)
        {
            for output in outputs {
                let output_type = output
                    .get("output_type")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                match output_type {
                    "stream" => {
                        if let Some(text) = output.get("text") {
                            let body = json_string_or_lines(text);
                            if !body.is_empty() {
                                rendered.push_str("Output:\n");
                                rendered.push_str(&body);
                                if !body.ends_with('\n') {
                                    rendered.push('\n');
                                }
                            }
                        }
                    }
                    "execute_result" | "display_data" => {
                        if let Some(plain) =
                            output.get("data").and_then(|data| data.get("text/plain"))
                        {
                            let body = json_string_or_lines(plain);
                            if !body.is_empty() {
                                rendered.push_str("Output:\n");
                                rendered.push_str(&body);
                                if !body.ends_with('\n') {
                                    rendered.push('\n');
                                }
                            }
                        } else if output.get("data").is_some() {
                            rendered.push_str("Output: [binary output omitted]\n");
                        }
                    }
                    "error" => {
                        let ename = output
                            .get("ename")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("Error");
                        let evalue = output
                            .get("evalue")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("");
                        rendered.push_str(&format!("Error: {ename}: {evalue}\n"));
                        if let Some(tb) = output.get("traceback") {
                            let body = json_string_or_lines(tb);
                            if !body.is_empty() {
                                rendered.push_str(&body);
                                if !body.ends_with('\n') {
                                    rendered.push('\n');
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    finish_text(
        DocumentFormat::Ipynb,
        DocumentParser::IpynbJson,
        bytes.len(),
        &rendered,
        options,
        Vec::new(),
    )
}

fn json_string_or_lines(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect::<String>(),
        _ => String::new(),
    }
}

fn open_ooxml_archive(
    bytes: &[u8],
) -> Result<zip::ZipArchive<std::io::Cursor<&[u8]>>, ExtractionError> {
    let archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|error| {
        ExtractionError::ExtractionFailed {
            detail: format!("invalid Office archive: {error}"),
        }
    })?;
    for i in 0..archive.len() {
        if let Some(name) = archive.name_for_index(i)
            && name.eq_ignore_ascii_case("EncryptedPackage")
        {
            return Err(ExtractionError::ExtractionFailed {
                detail: "encrypted Office documents are not supported".to_string(),
            });
        }
    }
    Ok(archive)
}

fn read_zip_entry_bounded(
    archive: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>,
    entry_name: &str,
) -> Result<Option<String>, ExtractionError> {
    use std::io::Read;
    let file = match archive.by_name(entry_name) {
        Ok(file) => file,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(error) => {
            return Err(ExtractionError::ExtractionFailed {
                detail: format!("failed to read archive entry {entry_name}: {error}"),
            });
        }
    };
    let mut buf = Vec::new();
    file.take(MAX_OOXML_ENTRY_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|error| ExtractionError::ExtractionFailed {
            detail: format!("failed to decompress archive entry {entry_name}: {error}"),
        })?;
    if buf.len() > MAX_OOXML_ENTRY_BYTES {
        return Err(ExtractionError::TooLarge {
            kind: SizeLimitKind::Input,
            actual_bytes: buf.len(),
            max_bytes: MAX_OOXML_ENTRY_BYTES,
        });
    }
    let text = String::from_utf8(buf).map_err(|error| ExtractionError::InvalidUtf8 {
        valid_up_to: error.utf8_error().valid_up_to(),
        error_len: error.utf8_error().error_len(),
    })?;
    Ok(Some(text))
}

fn extract_docx(
    bytes: &[u8],
    options: &ExtractionOptions,
) -> Result<ExtractedDocument, ExtractionError> {
    let mut archive = open_ooxml_archive(bytes)?;
    let xml = read_zip_entry_bounded(&mut archive, "word/document.xml")?.ok_or_else(|| {
        ExtractionError::ExtractionFailed {
            detail: "DOCX archive is missing word/document.xml".to_string(),
        }
    })?;
    let mut raw = String::new();
    let mut cursor = 0usize;
    let mut in_text = false;
    let mut in_instr = false;
    let mut in_table_cell = false;
    let xml_bytes = xml.as_bytes();
    while cursor < xml_bytes.len() {
        let Some(rel_lt) = xml_bytes[cursor..].iter().position(|&b| b == b'<') else {
            if in_text && !in_instr {
                raw.push_str(&html_escape::decode_html_entities(&xml[cursor..]));
            }
            break;
        };
        let lt = cursor + rel_lt;
        if in_text && !in_instr && lt > cursor {
            raw.push_str(&html_escape::decode_html_entities(&xml[cursor..lt]));
        }
        let Some(rel_gt) = xml_bytes[lt..].iter().position(|&b| b == b'>') else {
            break;
        };
        let tag_raw = &xml[lt + 1..lt + rel_gt];
        cursor = lt + rel_gt + 1;
        let trimmed = tag_raw.trim();
        let closing = trimmed.starts_with('/');
        let name_part = trimmed.strip_prefix('/').unwrap_or(trimmed);
        let name = name_part
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        match (closing, name) {
            (false, "w:t") => in_text = true,
            (true, "w:t") => in_text = false,
            (false, "w:instrText") => in_instr = true,
            (true, "w:instrText") => in_instr = false,
            (false, "w:tc") => in_table_cell = true,
            (true, "w:tc") => {
                in_table_cell = false;
                while raw.ends_with(' ') || raw.ends_with('\n') {
                    raw.pop();
                }
                raw.push('\t');
            }
            (true, "w:tr") => {
                while raw.ends_with('\t') || raw.ends_with(' ') {
                    raw.pop();
                }
                raw.push('\n');
            }
            (true, "w:p") => {
                if in_table_cell {
                    if !raw.is_empty() && !raw.ends_with([' ', '\n', '\t']) {
                        raw.push(' ');
                    }
                } else {
                    raw.push('\n');
                }
            }
            (false, "w:br") => raw.push('\n'),
            (false, "w:tab") => raw.push('\t'),
            _ => {}
        }
    }
    let normalized = raw
        .lines()
        .map(|line| line.trim_matches([' ', '\t']))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    finish_text(
        DocumentFormat::Docx,
        DocumentParser::OoxmlZip,
        bytes.len(),
        &normalized,
        options,
        Vec::new(),
    )
}

fn extract_xlsx(
    bytes: &[u8],
    options: &ExtractionOptions,
) -> Result<ExtractedDocument, ExtractionError> {
    let mut archive = open_ooxml_archive(bytes)?;
    let shared_strings = match read_zip_entry_bounded(&mut archive, "xl/sharedStrings.xml")? {
        Some(xml) => parse_xlsx_shared_strings(&xml),
        None => Vec::new(),
    };
    let mut sheet_names = Vec::new();
    if let Some(workbook_xml) = read_zip_entry_bounded(&mut archive, "xl/workbook.xml")? {
        sheet_names = parse_xlsx_sheet_names(&workbook_xml);
    }
    let mut sheet_entries: Vec<String> = (0..archive.len())
        .filter_map(|i| archive.name_for_index(i).map(str::to_string))
        .filter(|name| name.starts_with("xl/worksheets/") && name.ends_with(".xml"))
        .collect();
    sheet_entries.sort();
    sheet_entries.truncate(MAX_XLSX_SHEETS);

    let mut rendered = String::new();
    for (idx, entry_name) in sheet_entries.iter().enumerate() {
        let Some(sheet_xml) = read_zip_entry_bounded(&mut archive, entry_name)? else {
            continue;
        };
        let label = sheet_names
            .get(idx)
            .cloned()
            .unwrap_or_else(|| format!("Sheet{}", idx + 1));
        if !rendered.is_empty() {
            rendered.push_str("\n\n");
        }
        rendered.push_str(&format!("## Sheet: {label}\n"));
        let rows = parse_xlsx_sheet_rows(&sheet_xml, &shared_strings);
        for row in rows {
            if !row.is_empty() {
                rendered.push_str(&row.join("\t"));
                rendered.push('\n');
            }
        }
    }
    finish_text(
        DocumentFormat::Xlsx,
        DocumentParser::OoxmlZip,
        bytes.len(),
        &rendered,
        options,
        Vec::new(),
    )
}

fn parse_xlsx_shared_strings(xml: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut cursor = 0usize;
    let bytes = xml.as_bytes();
    while items.len() < MAX_XLSX_SHARED_STRINGS {
        let Some(si_rel) = xml[cursor..].find("<si") else {
            break;
        };
        let si_start = cursor + si_rel;
        let Some(end_rel) = xml[si_start..].find("</si>") else {
            break;
        };
        let si_block = &xml[si_start..si_start + end_rel];
        cursor = si_start + end_rel + 5;
        let mut combined = String::new();
        let mut inner = 0usize;
        while let Some(t_rel) = si_block[inner..].find("<t") {
            let t_start = inner + t_rel;
            let after_t = t_start + 2;
            let next_byte = si_block.as_bytes().get(after_t).copied();
            if !matches!(next_byte, Some(b'>') | Some(b' ')) {
                inner = after_t;
                continue;
            }
            let Some(gt_rel) = si_block[t_start..].find('>') else {
                break;
            };
            let content_start = t_start + gt_rel + 1;
            let Some(close_rel) = si_block[content_start..].find("</t>") else {
                break;
            };
            combined.push_str(&html_escape::decode_html_entities(
                &si_block[content_start..content_start + close_rel],
            ));
            inner = content_start + close_rel + 4;
        }
        items.push(combined);
        let _ = bytes;
    }
    items
}

fn parse_xlsx_sheet_names(workbook_xml: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut cursor = 0usize;
    while names.len() < MAX_XLSX_SHEETS {
        let Some(rel) = workbook_xml[cursor..].find("<sheet ") else {
            break;
        };
        let start = cursor + rel;
        let Some(gt_rel) = workbook_xml[start..].find('>') else {
            break;
        };
        let tag = &workbook_xml[start..start + gt_rel];
        cursor = start + gt_rel + 1;
        if let Some(name) = extract_xml_attr(tag, "name") {
            names.push(html_escape::decode_html_entities(name).into_owned());
        }
    }
    names
}

fn parse_xlsx_sheet_rows(xml: &str, shared_strings: &[String]) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut cursor = 0usize;
    while let Some(row_rel) = xml[cursor..].find("<row") {
        let row_start = cursor + row_rel;
        let after_row = row_start + 4;
        if !matches!(xml.as_bytes().get(after_row), Some(b'>') | Some(b' ')) {
            cursor = after_row;
            continue;
        }
        let Some(row_end_rel) = xml[row_start..].find("</row>") else {
            break;
        };
        let row_block = &xml[row_start..row_start + row_end_rel];
        cursor = row_start + row_end_rel + 6;
        let mut cells = Vec::new();
        let mut cell_cursor = 0usize;
        while let Some(c_rel) = row_block[cell_cursor..].find("<c") {
            let c_start = cell_cursor + c_rel;
            let after_c = c_start + 2;
            if !matches!(row_block.as_bytes().get(after_c), Some(b'>') | Some(b' ')) {
                cell_cursor = after_c;
                continue;
            }
            let Some(gt_rel) = row_block[c_start..].find('>') else {
                break;
            };
            let open_tag = &row_block[c_start..c_start + gt_rel];
            if open_tag.ends_with('/') {
                cell_cursor = c_start + gt_rel + 1;
                continue;
            }
            let body_start = c_start + gt_rel + 1;
            let Some(c_end_rel) = row_block[body_start..].find("</c>") else {
                break;
            };
            let body = &row_block[body_start..body_start + c_end_rel];
            cell_cursor = body_start + c_end_rel + 4;
            let cell_type = extract_xml_attr(open_tag, "t").unwrap_or("");
            let value = if cell_type == "inlineStr" {
                extract_tag_inner_decoded(body, "t")
            } else {
                let raw = extract_tag_inner_decoded(body, "v");
                if cell_type == "s" {
                    raw.trim()
                        .parse::<usize>()
                        .ok()
                        .and_then(|idx| shared_strings.get(idx))
                        .cloned()
                        .unwrap_or_default()
                } else {
                    raw
                }
            };
            cells.push(value);
        }
        if cells.iter().any(|cell| !cell.is_empty()) {
            rows.push(cells);
        }
    }
    rows
}

fn extract_xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let pattern = format!("{name}=\"");
    let idx = tag.find(&pattern)?;
    let start = idx + pattern.len();
    let end = tag[start..].find('"')?;
    Some(&tag[start..start + end])
}

fn extract_tag_inner_decoded(xml: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let Some(start_idx) = xml.find(&open) else {
        return String::new();
    };
    let Some(gt_rel) = xml[start_idx..].find('>') else {
        return String::new();
    };
    let content_start = start_idx + gt_rel + 1;
    let Some(close_rel) = xml[content_start..].find(&close) else {
        return String::new();
    };
    html_escape::decode_html_entities(&xml[content_start..content_start + close_rel]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(max_input_bytes: usize, max_output_bytes: usize) -> ExtractionOptions {
        ExtractionOptions {
            max_input_bytes,
            max_output_bytes,
        }
    }

    #[test]
    fn preserves_markdown_text_and_source() {
        for (name, format) in [
            ("README.md", DocumentFormat::Markdown),
            ("notes.TXT", DocumentFormat::PlainText),
            ("main.rs", DocumentFormat::SourceCode),
        ] {
            let result = extract_document(name, b"# Title\nhello\n").unwrap();
            assert_eq!(result.text, "# Title\nhello\n");
            assert_eq!(result.format, format);
            assert_eq!(result.parser, DocumentParser::Utf8Passthrough);
            assert_eq!(result.input_bytes, 14);
            assert_eq!(result.extracted_bytes, 14);
            assert_eq!(result.extracted_chars, 14);
            assert_eq!(result.returned_bytes, 14);
            assert!(result.truncation.is_none());
            assert!(result.warnings.is_empty());
        }
    }

    #[test]
    fn strips_utf8_bom_without_losing_count_accuracy() {
        let result = extract_document("notes.txt", b"\xef\xbb\xbfhello").unwrap();
        assert_eq!(result.text, "hello");
        assert_eq!(result.input_bytes, 8);
        assert_eq!(result.extracted_bytes, 5);
    }

    #[test]
    fn rejects_unknown_extensions_and_invalid_utf8() {
        let unsupported = extract_document("archive.zip", b"contents").unwrap_err();
        assert_eq!(unsupported.code(), "unsupported_extension");
        assert_eq!(
            unsupported.error_code(),
            ExtractionErrorCode::UnsupportedExtension
        );

        for name in ["bad.txt", "bad.json", "bad.csv", "bad.html"] {
            let error = extract_document(name, b"valid\xffinvalid").unwrap_err();
            assert_eq!(error.code(), "invalid_utf8", "{name}");
            assert_eq!(
                error,
                ExtractionError::InvalidUtf8 {
                    valid_up_to: 5,
                    error_len: Some(1),
                }
            );
        }
    }

    #[test]
    fn validates_and_preserves_json_source() {
        let source = "{ \"b\" : [1, true], \"a\" : \"x\" }";
        let result = extract_document("data.json", source.as_bytes()).unwrap();
        assert_eq!(result.parser, DocumentParser::SerdeJson);
        assert_eq!(result.format, DocumentFormat::Json);
        assert_eq!(result.text, source);

        let error = extract_document("data.json", br#"{"missing": }"#).unwrap_err();
        assert_eq!(error.code(), "malformed_structured_text");
        assert!(matches!(
            error,
            ExtractionError::MalformedStructuredText {
                format: DocumentFormat::Json,
                ..
            }
        ));
    }

    #[test]
    fn json_output_is_bounded_without_pretty_print_expansion() {
        let source = "{ \"a\" : [ 1, true ] }";
        let result =
            extract_document_with_options("data.json", source.as_bytes(), &options(1_024, 5))
                .unwrap();
        assert_eq!(result.text, "{ \"a\"");
        assert_eq!(result.extracted_bytes, source.len());
        assert_eq!(result.returned_bytes, 5);
        assert!(result.truncation.is_some());
    }

    #[test]
    fn parses_quoted_csv_and_tsv_without_destroying_readable_source() {
        let csv_source = "name,notes\r\n\"Doe, Jane\",\"said \"\"hello\"\"\r\nnext line\"\r\n";
        let result = extract_document("people.csv", csv_source.as_bytes()).unwrap();
        assert_eq!(result.text, csv_source);
        assert_eq!(result.parser, DocumentParser::Csv);

        let tsv_source = "name\tnotes\nJane\t\"two\tcolumns\"\n";
        let result = extract_document("people.tsv", tsv_source.as_bytes()).unwrap();
        assert_eq!(result.format, DocumentFormat::Tsv);
        assert_eq!(result.text, tsv_source);
    }

    #[test]
    fn rejects_inconsistent_delimited_records() {
        let error = extract_document("bad.csv", b"a,b\nonly-one\n").unwrap_err();
        assert_eq!(error.code(), "malformed_structured_text");
        assert!(matches!(
            error,
            ExtractionError::MalformedStructuredText {
                format: DocumentFormat::Csv,
                ..
            }
        ));
    }

    #[test]
    fn html_omits_executable_and_style_content_and_decodes_entities() {
        let html = r#"<!doctype html>
            <html><head><title>A &amp; B</title>
            <script>fetch("https://example.invalid/secret");</script>
            <style>.hidden { content: "not visible"; }</style></head>
            <body><p>Hello&nbsp;<strong>world</strong> &lt;safe&gt;.</p>
            <!-- hidden comment --><img src="https://example.invalid/a.png">
            <table><tr><td>one</td><td>two</td></tr></table></body></html>"#;
        let result = extract_document("page.HTML", html.as_bytes()).unwrap();
        assert_eq!(result.format, DocumentFormat::Html);
        assert_eq!(result.parser, DocumentParser::HtmlStrip);
        assert!(result.text.contains("A & B"));
        assert!(result.text.contains("Hello world <safe>."));
        assert!(result.text.contains("one\ntwo") || result.text.contains("one two"));
        assert!(!result.text.contains("fetch"));
        assert!(!result.text.contains("not visible"));
        assert!(!result.text.contains("example.invalid"));
        assert!(!result.text.contains("hidden comment"));
    }

    #[test]
    fn html_handles_raw_text_case_and_tag_quotes() {
        let result = extract_document(
            "page.html",
            br#"<div data-x="1 > 0">before</div><SCRIPT>1 < 2; "still script"</SCRIPT><p>after</p>"#,
        )
        .unwrap();
        assert_eq!(result.text, "before\n\nafter");
    }

    #[test]
    fn unterminated_html_tag_does_not_trigger_quadratic_suffix_rescans() {
        let remainder = "<a".repeat(16_384);
        let html = format!("<p>before</p>{remainder}&amp;");
        let result = extract_document("unterminated.html", html.as_bytes()).unwrap();
        assert_eq!(result.text, format!("before\n{remainder}&"));
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains("preserved as literal text"));
    }

    #[test]
    fn malformed_raw_text_close_does_not_trigger_quadratic_suffix_rescans() {
        for name in ["script", "style"] {
            let candidates = format!("</{name} ").repeat(16_384);
            let html = format!("<p>before</p><{name}>private text {candidates}");
            let result = extract_document("malformed.html", html.as_bytes()).unwrap();
            assert_eq!(result.text, "before", "{name}");
            assert!(!result.text.contains("private text"), "{name}");
            assert_eq!(result.warnings.len(), 1, "{name}");
            assert!(
                result.warnings[0].contains(&format!("unterminated {name} element")),
                "{name}"
            );
        }
    }

    #[test]
    fn empty_and_whitespace_only_documents_are_not_successes() {
        for (name, bytes) in [
            ("empty.txt", &b""[..]),
            ("blank.md", &b" \n\t"[..]),
            ("empty.csv", &b""[..]),
            ("script.html", &b"<script>only_code()</script>"[..]),
        ] {
            let error = extract_document(name, bytes).unwrap_err();
            assert_eq!(error.code(), "no_extractable_text", "{name}");
        }
    }

    #[test]
    fn enforces_input_bound_before_parsing() {
        let error = extract_document_with_options(
            "broken.json",
            b"not json",
            &options(3, DEFAULT_MAX_OUTPUT_BYTES),
        )
        .unwrap_err();
        assert_eq!(
            error,
            ExtractionError::TooLarge {
                kind: SizeLimitKind::Input,
                actual_bytes: 8,
                max_bytes: 3,
            }
        );
        assert_eq!(error.code(), "too_large");
    }

    #[test]
    fn truncates_at_utf8_boundaries_with_exact_metadata() {
        let result =
            extract_document_with_options("unicode.txt", "Aé🦀Z".as_bytes(), &options(100, 6))
                .unwrap();
        assert_eq!(result.text, "Aé");
        assert_eq!(result.input_bytes, 8);
        assert_eq!(result.extracted_bytes, 8);
        assert_eq!(result.extracted_chars, 4);
        assert_eq!(result.returned_bytes, 3);
        assert_eq!(result.returned_chars, 2);
        assert_eq!(
            result.truncation,
            Some(TruncationMetadata {
                max_output_bytes: 6,
                omitted_bytes: 5,
                omitted_chars: 2,
            })
        );
        assert_eq!(result.warnings.len(), 1);
    }

    #[test]
    fn bounded_stream_latches_truncation_at_a_split_utf8_character() {
        let mut output = BoundedText::new(2);
        for part in ["A", "é", "Z"] {
            output.push_str(part);
        }
        let result = output
            .finish(
                DocumentFormat::PlainText,
                DocumentParser::Utf8Passthrough,
                4,
                Vec::new(),
                "no text",
            )
            .unwrap();
        assert_eq!(result.text, "A");
        assert_eq!(result.extracted_bytes, 4);
        assert_eq!(result.extracted_chars, 3);
        assert_eq!(result.returned_bytes, 1);
        assert_eq!(result.returned_chars, 1);
        assert_eq!(
            result.truncation,
            Some(TruncationMetadata {
                max_output_bytes: 2,
                omitted_bytes: 3,
                omitted_chars: 2,
            })
        );
    }

    #[test]
    fn zero_output_bound_cannot_create_empty_success() {
        let error =
            extract_document_with_options("note.txt", b"text", &options(100, 0)).unwrap_err();
        assert_eq!(error.code(), "too_large");
        assert!(matches!(
            error,
            ExtractionError::TooLarge {
                kind: SizeLimitKind::Output,
                ..
            }
        ));
    }

    #[test]
    fn read_and_internal_extraction_codes_are_stable() {
        assert_eq!(
            ExtractionError::ReadFailed {
                detail: "test read failure".to_string(),
            }
            .code(),
            "read_failed"
        );
        assert_eq!(
            ExtractionError::ExtractionFailed {
                detail: "test extraction failure".to_string(),
            }
            .code(),
            "extraction_failed"
        );
    }

    #[test]
    fn extracts_text_from_synthetic_pdf() {
        let pdf = synthetic_pdf(Some("BT /F1 12 Tf 72 720 Td (Hello, PDF!) Tj ET"), false);
        let result = extract_document("hello.pdf", &pdf).unwrap();
        assert_eq!(result.format, DocumentFormat::Pdf);
        assert_eq!(result.parser, DocumentParser::PdfExtract);
        assert!(result.text.contains("Hello, PDF!"), "{:?}", result.text);
        assert_eq!(result.input_bytes, pdf.len());
        assert!(result.extracted_bytes >= result.returned_bytes);
    }

    #[test]
    fn bounds_synthetic_pdf_output() {
        let pdf = synthetic_pdf(
            Some("BT /F1 12 Tf 72 720 Td (A much longer PDF text layer) Tj ET"),
            false,
        );
        let result =
            extract_document_with_options("hello.pdf", &pdf, &options(100_000, 5)).unwrap();
        assert_eq!(result.returned_bytes, 5);
        assert!(result.extracted_bytes > 5);
        assert!(result.truncation.is_some());
    }

    #[test]
    fn classifies_corrupt_pdf() {
        let error = extract_document("bad.pdf", b"%PDF-1.7\nthis is not a PDF").unwrap_err();
        assert_eq!(error.code(), "corrupt_pdf", "{error}");
    }

    #[test]
    fn classifies_encrypted_pdf_before_trying_to_decrypt() {
        let pdf = synthetic_pdf(Some("BT /F1 12 Tf 72 720 Td (secret) Tj ET"), true);
        let error = extract_document("encrypted.pdf", &pdf).unwrap_err();
        assert_eq!(error.code(), "encrypted_pdf", "{error}");
    }

    #[test]
    fn image_only_pdf_has_actionable_no_text_error() {
        let pdf = synthetic_pdf(Some("q 100 0 0 100 0 0 cm /Im0 Do Q"), false);
        let error = extract_document("scan.pdf", &pdf).unwrap_err();
        assert_eq!(error.code(), "no_extractable_text", "{error}");
        match error {
            ExtractionError::NoExtractableText { reason, .. } => {
                assert!(reason.contains("scanned or image-only"));
                assert!(reason.contains("OCR"));
                assert!(reason.contains("text-based PDF"));
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn ipynb_renders_markdown_code_and_outputs() {
        let nb = serde_json::json!({
            "cells": [
                {"cell_type": "markdown", "source": ["# Heading\n", "Body text"]},
                {
                    "cell_type": "code",
                    "source": ["x = 42\n", "print(x)"],
                    "outputs": [
                        {"output_type": "stream", "text": ["42\n"]},
                        {"output_type": "display_data", "data": {"image/png": "AAAA"}},
                        {"output_type": "error", "ename": "ValueError", "evalue": "bad", "traceback": ["line 1"]}
                    ]
                }
            ]
        });
        let doc = extract_document("analysis.ipynb", nb.to_string().as_bytes()).unwrap();
        assert_eq!(doc.format, DocumentFormat::Ipynb);
        assert_eq!(doc.parser, DocumentParser::IpynbJson);
        assert!(doc.text.contains("### Cell 1 [markdown]"));
        assert!(doc.text.contains("# Heading"));
        assert!(doc.text.contains("### Cell 2 [code]"));
        assert!(doc.text.contains("x = 42"));
        assert!(doc.text.contains("42"));
        assert!(doc.text.contains("[binary output omitted]"));
        assert!(doc.text.contains("ValueError: bad"));
    }

    #[test]
    fn docx_extracts_paragraphs_tables_and_rejects_corrupt_archive() {
        use std::io::Write;
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("word/document.xml", opts).unwrap();
            zip.write_all(
                br#"<w:document><w:body><w:p><w:r><w:instrText>TOC</w:instrText><w:t>Hello &amp; Welcome</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>A1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B1</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:body></w:document>"#,
            )
            .unwrap();
            zip.finish().unwrap();
        }
        let doc = extract_document("spec.docx", cursor.get_ref()).unwrap();
        assert_eq!(doc.format, DocumentFormat::Docx);
        assert_eq!(doc.parser, DocumentParser::OoxmlZip);
        assert!(doc.text.contains("Hello & Welcome"));
        assert!(!doc.text.contains("TOC"));
        assert!(doc.text.contains("A1\tB1"));

        let err = extract_document("broken.docx", b"not a zip").unwrap_err();
        assert_eq!(err.code(), "extraction_failed");
    }

    #[test]
    fn xlsx_extracts_shared_strings_inline_strings_and_numbers() {
        use std::io::Write;
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("xl/workbook.xml", opts).unwrap();
            zip.write_all(
                br#"<workbook><sheets><sheet name="Summary" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            )
            .unwrap();
            zip.start_file("xl/sharedStrings.xml", opts).unwrap();
            zip.write_all(br#"<sst><si><t>Item &amp; Name</t></si><si><t>Count</t></si></sst>"#)
                .unwrap();
            zip.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
            zip.write_all(
                br#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>Apples</t></is></c><c r="B2"><v>42</v></c></row></sheetData></worksheet>"#,
            )
            .unwrap();
            zip.finish().unwrap();
        }
        let doc = extract_document("metrics.xlsx", cursor.get_ref()).unwrap();
        assert_eq!(doc.format, DocumentFormat::Xlsx);
        assert_eq!(doc.parser, DocumentParser::OoxmlZip);
        assert!(doc.text.contains("## Sheet: Summary"));
        assert!(doc.text.contains("Item & Name\tCount"));
        assert!(doc.text.contains("Apples\t42"));
    }

    /// Builds a small, xref-correct PDF in memory. No binary fixture is needed.
    fn synthetic_pdf(content: Option<&str>, encrypted: bool) -> Vec<u8> {
        let content = content.unwrap_or_default();
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> /XObject << /Im0 6 0 R >> >> /Contents 5 0 R >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), content),
            "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\0\nendstream".to_string(),
        ];
        let encryption = "<< /Filter /Standard /V 1 /R 2 /Length 40 /O <0000000000000000000000000000000000000000000000000000000000000000> /U <0000000000000000000000000000000000000000000000000000000000000000> /P -1 >>";

        let mut pdf = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, object).as_bytes());
        }
        if encrypted {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("7 0 obj\n{encryption}\nendobj\n").as_bytes());
        }

        let xref_offset = pdf.len();
        let object_count = offsets.len() + 1;
        pdf.extend_from_slice(format!("xref\n0 {object_count}\n").as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(b"trailer\n");
        pdf.extend_from_slice(format!("<< /Size {object_count} /Root 1 0 R").as_bytes());
        if encrypted {
            pdf.extend_from_slice(b" /Encrypt 7 0 R");
        }
        pdf.extend_from_slice(format!(" >>\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes());
        pdf
    }
}
