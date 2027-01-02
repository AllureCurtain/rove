//! Pure-Rust, bounded structural symbol outline extractor.
//!
//! Operates strictly in memory with no IO and no external dependencies so
//! workspace tools can surface types, classes, traits, functions, methods, and
//! line numbers without reading full file bodies.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum number of symbols emitted for a single source file.
pub const MAX_SYMBOLS_PER_FILE: usize = 200;

/// Maximum byte length of a normalized declaration signature.
const MAX_SIGNATURE_BYTES: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeLanguage {
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Go,
    C,
    Cpp,
    Java,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Module,
    Struct,
    Enum,
    Trait,
    Interface,
    Class,
    Type,
    Impl,
    Function,
    Method,
    Constant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineSymbol {
    pub line: usize,
    pub kind: SymbolKind,
    pub name: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeOutline {
    pub language: CodeLanguage,
    pub symbols: Vec<OutlineSymbol>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OutlineError {
    #[error("unsupported source language for path: {path}")]
    UnsupportedLanguage { path: String },
}

/// Detect the supported source language from a file path extension.
pub fn detect_code_language(path: &str) -> Option<CodeLanguage> {
    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let (_, ext) = file_name.rsplit_once('.')?;
    match ext.to_ascii_lowercase().as_str() {
        "rs" => Some(CodeLanguage::Rust),
        "ts" | "tsx" | "mts" | "cts" => Some(CodeLanguage::TypeScript),
        "js" | "jsx" | "mjs" | "cjs" => Some(CodeLanguage::JavaScript),
        "py" | "pyi" => Some(CodeLanguage::Python),
        "go" => Some(CodeLanguage::Go),
        "c" | "h" => Some(CodeLanguage::C),
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => Some(CodeLanguage::Cpp),
        "java" => Some(CodeLanguage::Java),
        _ => None,
    }
}

/// Extract a bounded structural outline from UTF-8 source text.
pub fn extract_code_outline(path: &str, source: &str) -> Result<CodeOutline, OutlineError> {
    let language = detect_code_language(path).ok_or_else(|| OutlineError::UnsupportedLanguage {
        path: path.to_string(),
    })?;
    let mut symbols = Vec::new();
    let mut truncated = false;
    match language {
        CodeLanguage::Rust => scan_rust(source, &mut symbols, &mut truncated),
        CodeLanguage::TypeScript | CodeLanguage::JavaScript => {
            scan_ts_js(source, &mut symbols, &mut truncated);
        }
        CodeLanguage::Python => scan_python(source, &mut symbols, &mut truncated),
        CodeLanguage::Go => scan_go(source, &mut symbols, &mut truncated),
        CodeLanguage::C | CodeLanguage::Cpp | CodeLanguage::Java => {
            scan_c_like(source, language, &mut symbols, &mut truncated);
        }
    }
    Ok(CodeOutline {
        language,
        symbols,
        truncated,
    })
}

fn push_symbol(
    symbols: &mut Vec<OutlineSymbol>,
    truncated: &mut bool,
    line: usize,
    kind: SymbolKind,
    name: String,
    raw_signature: &str,
) {
    if name.is_empty() {
        return;
    }
    if symbols.len() >= MAX_SYMBOLS_PER_FILE {
        *truncated = true;
        return;
    }
    symbols.push(OutlineSymbol {
        line,
        kind,
        name,
        signature: normalize_signature(raw_signature),
    });
}

fn normalize_signature(raw: &str) -> String {
    let mut collapsed = String::with_capacity(raw.len().min(MAX_SIGNATURE_BYTES));
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(ch);
            prev_space = false;
        }
    }
    let trimmed = collapsed
        .trim_end_matches(['{', ':', ';', ' ', '\t'])
        .trim();
    truncate_utf8(trimmed, MAX_SIGNATURE_BYTES)
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes.saturating_sub(1);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = text[..end].to_string();
    out.push('…');
    out
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '$'
}

fn read_ident(text: &str) -> Option<&str> {
    let first = text.chars().next()?;
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return None;
    }
    let end = text
        .char_indices()
        .find(|(_, ch)| !is_ident_char(*ch))
        .map_or(text.len(), |(idx, _)| idx);
    Some(&text[..end])
}

fn leading_indent(line: &str) -> usize {
    let mut count = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => count += 1,
            '\t' => count += 4,
            _ => break,
        }
    }
    count
}

fn strip_c_comments(line: &str, in_block_comment: &mut bool) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        if *in_block_comment {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(q) = in_quote {
            let ch = line[i..].chars().next().unwrap();
            out.push(ch);
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                let next_ch = line[i + ch.len_utf8()..].chars().next().unwrap();
                out.push(next_ch);
                i += ch.len_utf8() + next_ch.len_utf8();
                continue;
            }
            if bytes[i] == q {
                in_quote = None;
            }
            i += ch.len_utf8();
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            *in_block_comment = true;
            i += 2;
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        if matches!(bytes[i], b'"' | b'\'') {
            // Avoid treating Rust lifetime ticks as char literal openers.
            if bytes[i] == b'\'' {
                let rest = &line[i + 1..];
                let closes_soon = rest.char_indices().nth(1).is_some_and(|(_, c)| c == '\'')
                    || rest.starts_with('\\');
                if closes_soon {
                    in_quote = Some(b'\'');
                }
            } else {
                in_quote = Some(bytes[i]);
            }
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_python_comments_and_docstrings(line: &str, in_triple: &mut Option<u8>) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut in_single_quote: Option<u8> = None;
    while i < bytes.len() {
        if let Some(delim) = *in_triple {
            if i + 2 < bytes.len()
                && bytes[i] == delim
                && bytes[i + 1] == delim
                && bytes[i + 2] == delim
            {
                *in_triple = None;
                i += 3;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(q) = in_single_quote {
            let ch = line[i..].chars().next().unwrap();
            out.push(ch);
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                let next_ch = line[i + ch.len_utf8()..].chars().next().unwrap();
                out.push(next_ch);
                i += ch.len_utf8() + next_ch.len_utf8();
                continue;
            }
            if bytes[i] == q {
                in_single_quote = None;
            }
            i += ch.len_utf8();
            continue;
        }
        if bytes[i] == b'#' {
            break;
        }
        if i + 2 < bytes.len()
            && matches!(bytes[i], b'"' | b'\'')
            && bytes[i + 1] == bytes[i]
            && bytes[i + 2] == bytes[i]
        {
            *in_triple = Some(bytes[i]);
            i += 3;
            continue;
        }
        if matches!(bytes[i], b'"' | b'\'') {
            in_single_quote = Some(bytes[i]);
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn count_brace_delta(text: &str) -> i32 {
    let mut delta = 0i32;
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = in_quote {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'"' | b'\'' => in_quote = Some(bytes[i]),
            b'{' => delta += 1,
            b'}' => delta -= 1,
            _ => {}
        }
        i += 1;
    }
    delta
}

fn strip_leading_keyword<'a>(text: &'a str, kw: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(kw)?;
    if rest.is_empty()
        || rest
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_whitespace())
    {
        Some(rest.trim_start())
    } else {
        None
    }
}

fn strip_rust_visibility(mut s: &str) -> &str {
    if let Some(after) = s.strip_prefix("pub") {
        if let Some(inner) = after.strip_prefix('(') {
            if let Some(close) = inner.find(')') {
                s = inner[close + 1..].trim_start();
            }
        } else if after
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_whitespace())
        {
            s = after.trim_start();
        }
    }
    s
}

fn strip_rust_qualifiers(mut s: &str) -> &str {
    loop {
        if let Some(rest) = strip_leading_keyword(s, "default")
            .or_else(|| strip_leading_keyword(s, "async"))
            .or_else(|| strip_leading_keyword(s, "unsafe"))
            .or_else(|| strip_leading_keyword(s, "const"))
        {
            // Keep `const` when it introduces a constant declaration (`const FOO:`).
            if s.starts_with("const")
                && !strip_leading_keyword(rest, "fn").is_some()
                && !rest.starts_with("unsafe")
                && !rest.starts_with("extern")
            {
                return s;
            }
            s = rest;
            continue;
        }
        if let Some(rest) = strip_leading_keyword(s, "extern") {
            if let Some(after_quote) = rest.strip_prefix('"')
                && let Some(end) = after_quote.find('"')
            {
                s = after_quote[end + 1..].trim_start();
                continue;
            }
            s = rest;
            continue;
        }
        break;
    }
    s
}

fn parse_rust_impl_target(rest: &str) -> Option<String> {
    let mut s = rest.trim_start();
    if s.starts_with('<') {
        let mut depth = 0usize;
        let mut end = None;
        for (idx, ch) in s.char_indices() {
            match ch {
                '<' => depth += 1,
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(idx + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        s = s[end?..].trim_start();
    }
    let header = s
        .split_once("where")
        .map_or(s, |(left, _)| left)
        .split_once('{')
        .map_or(s, |(left, _)| left)
        .trim();
    if let Some((_, right)) = header.split_once(" for ") {
        let clean = right.split('<').next().unwrap_or(right).trim();
        let name = clean.trim_start_matches('&').trim();
        return (!name.is_empty()).then(|| name.to_string());
    }
    let clean = header.split('<').next().unwrap_or(header).trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

fn scan_rust(source: &str, symbols: &mut Vec<OutlineSymbol>, truncated: &mut bool) {
    let mut in_block = false;
    let mut brace_depth = 0i32;
    let mut method_scope_depths: Vec<i32> = Vec::new();
    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let cleaned = strip_c_comments(raw_line, &mut in_block);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() || trimmed.starts_with("#[") {
            brace_depth = (brace_depth + count_brace_delta(&cleaned)).max(0);
            while method_scope_depths.last().is_some_and(|&d| brace_depth < d) {
                method_scope_depths.pop();
            }
            continue;
        }
        let body = strip_rust_qualifiers(strip_rust_visibility(trimmed));
        let in_method_scope = method_scope_depths.last() == Some(&brace_depth);
        let mut opens_method_scope = false;
        if let Some(rest) = strip_leading_keyword(body, "fn") {
            if let Some(name) = read_ident(rest) {
                let kind = if in_method_scope {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                push_symbol(symbols, truncated, line_no, kind, name.to_string(), trimmed);
            }
        } else if let Some(rest) = strip_leading_keyword(body, "struct") {
            if let Some(name) = read_ident(rest) {
                push_symbol(
                    symbols,
                    truncated,
                    line_no,
                    SymbolKind::Struct,
                    name.to_string(),
                    trimmed,
                );
            }
        } else if let Some(rest) = strip_leading_keyword(body, "enum") {
            if let Some(name) = read_ident(rest) {
                push_symbol(
                    symbols,
                    truncated,
                    line_no,
                    SymbolKind::Enum,
                    name.to_string(),
                    trimmed,
                );
            }
        } else if let Some(rest) = strip_leading_keyword(body, "trait") {
            if let Some(name) = read_ident(rest) {
                push_symbol(
                    symbols,
                    truncated,
                    line_no,
                    SymbolKind::Trait,
                    name.to_string(),
                    trimmed,
                );
                opens_method_scope = true;
            }
        } else if let Some(rest) = strip_leading_keyword(body, "type") {
            if let Some(name) = read_ident(rest) {
                push_symbol(
                    symbols,
                    truncated,
                    line_no,
                    SymbolKind::Type,
                    name.to_string(),
                    trimmed,
                );
            }
        } else if let Some(rest) = strip_leading_keyword(body, "mod") {
            if let Some(name) = read_ident(rest) {
                push_symbol(
                    symbols,
                    truncated,
                    line_no,
                    SymbolKind::Module,
                    name.to_string(),
                    trimmed,
                );
            }
        } else if let Some(rest) =
            strip_leading_keyword(body, "const").or_else(|| strip_leading_keyword(body, "static"))
        {
            if brace_depth == 0
                && let Some(name) = read_ident(rest)
            {
                push_symbol(
                    symbols,
                    truncated,
                    line_no,
                    SymbolKind::Constant,
                    name.to_string(),
                    trimmed,
                );
            }
        } else if let Some(rest) = strip_leading_keyword(body, "impl")
            && let Some(target) = parse_rust_impl_target(rest)
        {
            push_symbol(
                symbols,
                truncated,
                line_no,
                SymbolKind::Impl,
                target,
                trimmed,
            );
            opens_method_scope = true;
        }
        let prev_depth = brace_depth;
        brace_depth = (brace_depth + count_brace_delta(&cleaned)).max(0);
        if opens_method_scope && brace_depth > prev_depth {
            method_scope_depths.push(prev_depth + 1);
        }
        while method_scope_depths.last().is_some_and(|&d| brace_depth < d) {
            method_scope_depths.pop();
        }
    }
}

fn is_control_keyword(name: &str) -> bool {
    matches!(
        name,
        "if" | "for" | "while" | "switch" | "catch" | "return" | "else" | "do" | "new" | "super"
    )
}

fn strip_ts_modifiers(mut s: &str) -> &str {
    while let Some(rest) = strip_leading_keyword(s, "export")
        .or_else(|| strip_leading_keyword(s, "default"))
        .or_else(|| strip_leading_keyword(s, "declare"))
        .or_else(|| strip_leading_keyword(s, "abstract"))
        .or_else(|| strip_leading_keyword(s, "async"))
        .or_else(|| strip_leading_keyword(s, "public"))
        .or_else(|| strip_leading_keyword(s, "private"))
        .or_else(|| strip_leading_keyword(s, "protected"))
        .or_else(|| strip_leading_keyword(s, "static"))
        .or_else(|| strip_leading_keyword(s, "readonly"))
        .or_else(|| strip_leading_keyword(s, "override"))
    {
        s = rest;
    }
    s
}

fn scan_ts_js(source: &str, symbols: &mut Vec<OutlineSymbol>, truncated: &mut bool) {
    let mut in_block = false;
    let mut brace_depth = 0i32;
    let mut class_depths: Vec<i32> = Vec::new();
    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let cleaned = strip_c_comments(raw_line, &mut in_block);
        let trimmed = cleaned.trim();
        let prev_depth = brace_depth;
        if !trimmed.is_empty() {
            let body = strip_ts_modifiers(trimmed);
            let in_class = class_depths.last() == Some(&prev_depth);
            let mut opens_class = false;
            if let Some(rest) = strip_leading_keyword(body, "function") {
                let rest = rest.strip_prefix('*').map_or(rest, str::trim_start);
                if let Some(name) = read_ident(rest) {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Function,
                        name.to_string(),
                        trimmed,
                    );
                }
            } else if let Some(rest) = strip_leading_keyword(body, "class") {
                if let Some(name) = read_ident(rest) {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Class,
                        name.to_string(),
                        trimmed,
                    );
                    opens_class = true;
                }
            } else if let Some(rest) = strip_leading_keyword(body, "interface") {
                if let Some(name) = read_ident(rest) {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Interface,
                        name.to_string(),
                        trimmed,
                    );
                }
            } else if let Some(rest) = strip_leading_keyword(body, "type") {
                if let Some(name) = read_ident(rest)
                    && rest[name.len()..].trim_start().starts_with(['=', '<'])
                {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Type,
                        name.to_string(),
                        trimmed,
                    );
                }
            } else if let Some(rest) = strip_leading_keyword(body, "enum") {
                if let Some(name) = read_ident(rest) {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Enum,
                        name.to_string(),
                        trimmed,
                    );
                }
            } else if let Some(rest) = strip_leading_keyword(body, "namespace") {
                if let Some(name) = read_ident(rest) {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Module,
                        name.to_string(),
                        trimmed,
                    );
                }
            } else if let Some(rest) = strip_leading_keyword(body, "const") {
                if prev_depth == 0
                    && let Some(name) = read_ident(rest)
                    && let Some((_, rhs)) = rest[name.len()..].split_once('=')
                    && rhs.contains("=>")
                {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Function,
                        name.to_string(),
                        trimmed,
                    );
                }
            } else if in_class {
                let candidate = strip_leading_keyword(body, "get")
                    .or_else(|| strip_leading_keyword(body, "set"))
                    .unwrap_or(body);
                if let Some(name) = read_ident(candidate)
                    && !is_control_keyword(name)
                    && candidate[name.len()..].trim_start().starts_with(['(', '<'])
                    && (trimmed.ends_with('{') || trimmed.contains("):"))
                {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Method,
                        name.to_string(),
                        trimmed,
                    );
                }
            }
            brace_depth = (brace_depth + count_brace_delta(&cleaned)).max(0);
            if opens_class && brace_depth > prev_depth {
                class_depths.push(prev_depth + 1);
            }
        }
        while class_depths.last().is_some_and(|&d| brace_depth < d) {
            class_depths.pop();
        }
    }
}

fn scan_python(source: &str, symbols: &mut Vec<OutlineSymbol>, truncated: &mut bool) {
    let mut in_triple: Option<u8> = None;
    let mut active_class_indent: Option<usize> = None;
    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let cleaned = strip_python_comments_and_docstrings(raw_line, &mut in_triple);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() || trimmed.starts_with('@') {
            continue;
        }
        let indent = leading_indent(&cleaned);
        if let Some(class_indent) = active_class_indent
            && indent <= class_indent
        {
            active_class_indent = None;
        }
        if indent > 4 {
            continue;
        }
        if let Some(rest) = strip_leading_keyword(trimmed, "class") {
            if let Some(name) = read_ident(rest) {
                push_symbol(
                    symbols,
                    truncated,
                    line_no,
                    SymbolKind::Class,
                    name.to_string(),
                    trimmed,
                );
                active_class_indent = Some(indent);
            }
        } else {
            let def_rest = strip_leading_keyword(trimmed, "async")
                .and_then(|r| strip_leading_keyword(r, "def"))
                .or_else(|| strip_leading_keyword(trimmed, "def"));
            if let Some(rest) = def_rest
                && let Some(name) = read_ident(rest)
                && rest[name.len()..].trim_start().starts_with('(')
            {
                let kind = if active_class_indent.is_some_and(|ci| indent > ci) {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                push_symbol(symbols, truncated, line_no, kind, name.to_string(), trimmed);
            }
        }
    }
}

fn scan_go(source: &str, symbols: &mut Vec<OutlineSymbol>, truncated: &mut bool) {
    let mut in_block = false;
    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let cleaned = strip_c_comments(raw_line, &mut in_block);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = strip_leading_keyword(trimmed, "package") {
            if let Some(name) = read_ident(rest) {
                push_symbol(
                    symbols,
                    truncated,
                    line_no,
                    SymbolKind::Module,
                    name.to_string(),
                    trimmed,
                );
            }
        } else if let Some(rest) = strip_leading_keyword(trimmed, "func") {
            if let Some(after_paren) = rest.strip_prefix('(') {
                if let Some(close) = after_paren.find(')') {
                    let after_recv = after_paren[close + 1..].trim_start();
                    if let Some(name) = read_ident(after_recv) {
                        push_symbol(
                            symbols,
                            truncated,
                            line_no,
                            SymbolKind::Method,
                            name.to_string(),
                            trimmed,
                        );
                    }
                }
            } else if let Some(name) = read_ident(rest) {
                push_symbol(
                    symbols,
                    truncated,
                    line_no,
                    SymbolKind::Function,
                    name.to_string(),
                    trimmed,
                );
            }
        } else if let Some(rest) = strip_leading_keyword(trimmed, "type")
            && let Some(name) = read_ident(rest)
        {
            let tail = rest[name.len()..].trim_start();
            let kind = if strip_leading_keyword(tail, "struct").is_some() {
                SymbolKind::Struct
            } else if strip_leading_keyword(tail, "interface").is_some() {
                SymbolKind::Interface
            } else {
                SymbolKind::Type
            };
            push_symbol(symbols, truncated, line_no, kind, name.to_string(), trimmed);
        }
    }
}

fn scan_c_like(
    source: &str,
    language: CodeLanguage,
    symbols: &mut Vec<OutlineSymbol>,
    truncated: &mut bool,
) {
    let mut in_block = false;
    let mut brace_depth = 0i32;
    let mut class_depths: Vec<i32> = Vec::new();
    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let cleaned = strip_c_comments(raw_line, &mut in_block);
        let trimmed = cleaned.trim();
        let prev_depth = brace_depth;
        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            let body = strip_ts_modifiers(trimmed);
            let in_class = class_depths.last() == Some(&prev_depth);
            let mut opens_class = false;
            if let Some(rest) = strip_leading_keyword(body, "namespace") {
                if let Some(name) = read_ident(rest) {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Module,
                        name.to_string(),
                        trimmed,
                    );
                }
            } else if let Some(rest) = strip_leading_keyword(body, "class") {
                if let Some(name) = read_ident(rest) {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Class,
                        name.to_string(),
                        trimmed,
                    );
                    opens_class = true;
                }
            } else if let Some(rest) = strip_leading_keyword(body, "interface") {
                if let Some(name) = read_ident(rest) {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Interface,
                        name.to_string(),
                        trimmed,
                    );
                    opens_class = true;
                }
            } else if let Some(rest) = strip_leading_keyword(body, "struct") {
                if let Some(name) = read_ident(rest) {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Struct,
                        name.to_string(),
                        trimmed,
                    );
                    if language == CodeLanguage::Cpp {
                        opens_class = true;
                    }
                }
            } else if let Some(rest) = strip_leading_keyword(body, "enum") {
                let rest = strip_leading_keyword(rest, "class").unwrap_or(rest);
                if let Some(name) = read_ident(rest) {
                    push_symbol(
                        symbols,
                        truncated,
                        line_no,
                        SymbolKind::Enum,
                        name.to_string(),
                        trimmed,
                    );
                }
            } else if (prev_depth == 0 || in_class)
                && let Some(paren_idx) = body.find('(')
                && body.contains(')')
                && body.trim_end().ends_with('{')
            {
                let before_paren = body[..paren_idx].trim_end();
                if let Some(name) = before_paren
                    .rsplit(|c: char| !is_ident_char(c))
                    .next()
                    .filter(|name| !name.is_empty() && !is_control_keyword(name))
                    && before_paren.len() > name.len()
                {
                    let kind = if in_class {
                        SymbolKind::Method
                    } else {
                        SymbolKind::Function
                    };
                    push_symbol(symbols, truncated, line_no, kind, name.to_string(), trimmed);
                }
            }
            brace_depth = (brace_depth + count_brace_delta(&cleaned)).max(0);
            if opens_class && brace_depth > prev_depth {
                class_depths.push(prev_depth + 1);
            }
        }
        while class_depths.last().is_some_and(|&d| brace_depth < d) {
            class_depths.pop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_outline_extracts_types_impls_methods_and_ignores_block_comments() {
        let src = r#"
/*
pub fn ignored_in_comment() {}
*/
pub mod core;
pub struct Engine {
    count: usize,
}
impl Engine {
    pub async fn run(&self) -> Result<(), ()> {
        Ok(())
    }
}
pub fn helper() {}
"#;
        let outline = extract_code_outline("src/engine.rs", src).unwrap();
        assert_eq!(outline.language, CodeLanguage::Rust);
        assert!(!outline.truncated);
        let pairs: Vec<(SymbolKind, &str)> = outline
            .symbols
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                (SymbolKind::Module, "core"),
                (SymbolKind::Struct, "Engine"),
                (SymbolKind::Impl, "Engine"),
                (SymbolKind::Method, "run"),
                (SymbolKind::Function, "helper"),
            ]
        );
    }

    #[test]
    fn typescript_outline_extracts_interfaces_classes_methods_and_arrow_exports() {
        let src = r#"
export interface ClientOptions {
    url: string;
}
export class Client {
    async fetchData(id: string): Promise<void> {
        if (id) {}
    }
}
export const buildClient = (opts: ClientOptions) => new Client();
"#;
        let outline = extract_code_outline("src/client.ts", src).unwrap();
        assert_eq!(outline.language, CodeLanguage::TypeScript);
        let pairs: Vec<(SymbolKind, &str)> = outline
            .symbols
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                (SymbolKind::Interface, "ClientOptions"),
                (SymbolKind::Class, "Client"),
                (SymbolKind::Method, "fetchData"),
                (SymbolKind::Function, "buildClient"),
            ]
        );
    }

    #[test]
    fn python_outline_ignores_docstrings_and_classifies_methods() {
        let src = r#"
"""
def fake_in_docstring():
    pass
"""
class Worker:
    async def run(self):
        return 1

def standalone():
    pass
"#;
        let outline = extract_code_outline("worker.py", src).unwrap();
        assert_eq!(outline.language, CodeLanguage::Python);
        let pairs: Vec<(SymbolKind, &str)> = outline
            .symbols
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                (SymbolKind::Class, "Worker"),
                (SymbolKind::Method, "run"),
                (SymbolKind::Function, "standalone"),
            ]
        );
    }

    #[test]
    fn go_outline_extracts_package_struct_receiver_method_and_function() {
        let src = r#"
package server

type Srv struct {
    addr string
}

func (s *Srv) Run() error {
    return nil
}

func New() *Srv {
    return &Srv{}
}
"#;
        let outline = extract_code_outline("server.go", src).unwrap();
        assert_eq!(outline.language, CodeLanguage::Go);
        let pairs: Vec<(SymbolKind, &str)> = outline
            .symbols
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                (SymbolKind::Module, "server"),
                (SymbolKind::Struct, "Srv"),
                (SymbolKind::Method, "Run"),
                (SymbolKind::Function, "New"),
            ]
        );
    }
}
