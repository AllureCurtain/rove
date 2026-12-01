//! Content-overlap erasure of prose derivations.
//!
//! Compaction summaries, session notes and session summaries are model-written
//! prose with no attributable link back to the memories they quote, so
//! deletion cannot cascade through a derivation graph. What deletion CAN do is
//! recognize the content itself: any span of those files that byte-matches a
//! distinctive fragment of the deleted memory is a copy, whatever wrote it.
//!
//! The mechanism is shingling over whitespace-normalized text. At deletion
//! time the store records SHA-256 hashes of the deleted content's 64-byte
//! windows — hashes, never content, because the store itself must not become
//! a copy of what erasure removes. The erasure worker then scans the prose
//! stores for matching windows and redacts the matching spans in place.
//!
//! Documented approximation, by design: whitespace normalization collapses
//! formatting differences a copy editor or the model itself may introduce, and
//! windows step word start to word start, so a copied span shorter than about
//! one shingle width can slip between alignments, and redaction extends past
//! each match to cover the unaligned tail — erasure beats precision here
//! because deletion is the operator's erasure primitive. Copies the model
//! paraphrases rather than quotes remain permanently out of scope; no
//! mechanism can attribute them.

use std::collections::HashSet;

use sha2::{Digest, Sha256};

/// Width of one shingle in bytes of normalized text. 64 bytes is long enough
/// that generic phrases ("use tabs for indentation") rarely survive verbatim
/// across independent authorship, and short enough that real quotes match.
pub const SHINGLE_BYTES: usize = 64;

/// Cap on distinct shingle hashes retained per memory. Content is bounded at
/// 64 KiB, so worst-case sliding shingles number in the tens of thousands;
/// the cap keeps the erasure table bounded per deletion. Shingles are
/// collected newest-content-first with early-stop per revision, so the most
/// recent — most quoted — content is always covered fully.
pub const MAX_SHINGLES_PER_MEMORY: usize = 2048;

/// The marker replacing redacted spans. It names what happened without
/// repeating anything the erasure removed.
pub const REDACTION_MARKER: &str = "[memory-derived content redacted]";

/// Largest prose file the scanner rewrites. Session summaries are written
/// bounded at 25,000 bytes; an externally grown file beyond this budget is
/// skipped and counted rather than partially redacted.
pub const MAX_SCAN_FILE_BYTES: u64 = 256 * 1024;

/// Normalize whitespace exactly like the content-identity hash does — every
/// run collapses to one ASCII space, leading and trailing whitespace drops —
/// while recording, for every byte of the normalized text, the byte index in
/// the original text of the character it came from. The mapping is what lets
/// a match in normalized coordinates become a redaction span in original
/// coordinates without losing the surrounding formatting.
pub fn normalize_with_map(text: &str) -> (String, Vec<usize>) {
    let mut normalized = String::new();
    let mut map = Vec::new();
    let mut pending_space: Option<usize> = None;
    for (index, character) in text.char_indices() {
        if character.is_whitespace() {
            if !normalized.is_empty() && pending_space.is_none() {
                pending_space = Some(index);
            }
            continue;
        }
        if let Some(space_index) = pending_space.take() {
            normalized.push(' ');
            map.push(space_index);
        }
        normalized.push(character);
        // The scan works in normalized BYTE coordinates, so every byte of a
        // multi-byte character maps to the character's original byte index —
        // one map entry per normalized byte, never per character.
        for _ in 0..character.len_utf8() {
            map.push(index);
        }
    }
    (normalized, map)
}

fn shingle_hash(window: &[u8]) -> String {
    format!("{:x}", Sha256::digest(window))
}

/// Stride between generation window starts. Generation positions tile the
/// normalized text every stride bytes, so any consecutive run of
/// SHINGLE_BYTES + SHINGLE_STRIDE normalized bytes fully contains one
/// generation window no matter where the run begins — coverage does not
/// depend on word layout, which matters for scripts without spaces. The scan
/// steps byte by byte and finds that window verbatim.
pub const SHINGLE_STRIDE: usize = 32;

/// Distinct shingle hashes of one content string, stepping the fixed stride
/// across the whitespace-normalized text. Content shorter than one shingle
/// yields nothing — it is too generic to erase by overlap without false
/// positives, which the document limits acknowledge.
pub fn shingle_hashes(content: &str) -> Vec<String> {
    let (normalized, _) = normalize_with_map(content);
    shingle_hashes_of_normalized(normalized.as_bytes())
}

fn shingle_hashes_of_normalized(bytes: &[u8]) -> Vec<String> {
    if bytes.len() < SHINGLE_BYTES {
        return Vec::new();
    }
    let mut hashes = Vec::new();
    let mut seen = HashSet::new();
    let mut start = 0;
    while start + SHINGLE_BYTES <= bytes.len() {
        let hash = shingle_hash(&bytes[start..start + SHINGLE_BYTES]);
        if seen.insert(hash.clone()) {
            hashes.push(hash);
        }
        start += SHINGLE_STRIDE;
    }
    hashes
}

/// Locate redaction spans in `text` for any of the shingle hashes. Returns
/// merged spans in ORIGINAL byte coordinates. Each matched window expands
/// outward to the whole normalized words it touches — never a fixed width —
/// so redaction covers the partial words at a copy's edges without reaching
/// into unrelated prose. Coverage is exact for verbatim copies down to a
/// tight bound: any copied run of SHINGLE_BYTES + SHINGLE_STRIDE normalized
/// bytes fully contains one generation window, and the scan visits every
/// byte position, so byte-identical windows hash identically wherever the
/// run begins. Copies shorter than that escape entirely — the documented
/// lower bound — and partial words at copy edges are recovered by snapping.
pub fn find_redaction_spans(text: &str, hashes: &HashSet<String>) -> Vec<(usize, usize)> {
    if hashes.is_empty() {
        return Vec::new();
    }
    let (normalized, map) = normalize_with_map(text);
    let bytes = normalized.as_bytes();
    if bytes.len() < SHINGLE_BYTES {
        return Vec::new();
    }
    let mut spans: Vec<(usize, usize)> = Vec::new();
    // Scan byte by byte, not word by word: surrounding prose can merge into
    // the copy's first word, so scan-side word starts are unknowable — only
    // byte stepping guarantees the scan visits every position a verbatim
    // window can occupy. Scan budgets bound files at 256 KiB, so the linear
    // hash lookups are trivially cheap.
    for start in 0..=(bytes.len() - SHINGLE_BYTES) {
        if hashes.contains(&shingle_hash(&bytes[start..start + SHINGLE_BYTES])) {
            spans.push(snap_to_word_boundaries(bytes, start, start + SHINGLE_BYTES));
        }
    }

    if spans.is_empty() {
        return Vec::new();
    }
    // Merge overlapping spans — adjacent ones stay separate so the whitespace
    // between two quoted fragments survives instead of widening the redaction.
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (span_start, span_end) in spans {
        if let Some((_, last_end)) = merged.last_mut()
            && span_start <= *last_end
        {
            *last_end = span_end.max(*last_end);
            continue;
        }
        merged.push((span_start, span_end));
    }
    merged
        .into_iter()
        .map(|(span_start, span_end)| {
            let original_start = map[span_start];
            let original_end = if span_end < map.len() {
                map[span_end]
            } else {
                text.len()
            };
            (original_start, original_end)
        })
        .collect()
}

/// Expand a normalized-text span to the boundaries of the words it touches.
/// Normalized text separates words with single ASCII spaces, which cannot
/// appear inside a multi-byte UTF-8 sequence, so byte scanning is exact.
fn snap_to_word_boundaries(bytes: &[u8], start: usize, end: usize) -> (usize, usize) {
    let mut snapped_start = start;
    while snapped_start > 0 && bytes[snapped_start - 1] != b' ' {
        snapped_start -= 1;
    }
    let mut snapped_end = end;
    while snapped_end < bytes.len() && bytes[snapped_end] != b' ' {
        snapped_end += 1;
    }
    (snapped_start, snapped_end)
}

/// Apply redaction spans to a text, replacing each with the marker. Spans
/// must be sorted, non-overlapping original byte ranges on char boundaries —
/// exactly what `find_redaction_spans` returns.
pub fn apply_redactions(text: &str, spans: &[(usize, usize)]) -> String {
    if spans.is_empty() {
        return text.to_string();
    }
    let mut result = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end) in spans {
        result.push_str(&text[cursor..*start]);
        result.push_str(REDACTION_MARKER);
        cursor = *end;
    }
    result.push_str(&text[cursor..]);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash_set(content: &str) -> HashSet<String> {
        shingle_hashes(content).into_iter().collect()
    }

    #[test]
    fn normalization_matches_content_identity_semantics() {
        let (normalized, _) = normalize_with_map("  alpha\t beta\n\ngamma  ");
        assert_eq!(normalized, "alpha beta gamma");
        // The collapsed interior whitespace maps to the original position of
        // its first whitespace byte, so redaction spans cover the original
        // formatting exactly.
        let (_, map) = normalize_with_map("ab  cd");
        assert_eq!(map[2], 2, "the collapsed space maps into the original run");
        assert_eq!(map[3], 4, "the next word starts at its original offset");
    }

    #[test]
    fn verbatim_copies_redact_across_formatting_differences() {
        let memory = "Use Aurora database for every service in this project because it scales horizontally across regions";
        let hashes = hash_set(memory);
        // A session note quotes the fact with different line wrapping.
        let note = "# Session Summary\n\n- decided: use  aurora   database for every service in this project\n  because it scales horizontally across regions\n- unrelated note here\n";
        let spans = find_redaction_spans(note, &hashes);
        assert!(!spans.is_empty(), "the copied span must match");
        let redacted = apply_redactions(note, &spans);
        assert!(redacted.contains(REDACTION_MARKER));
        assert!(
            !redacted.contains("scales horizontally"),
            "the copied tail is covered by the extension: {redacted}"
        );
        assert!(
            redacted.contains("unrelated note here"),
            "unrelated prose survives: {redacted}"
        );
    }

    #[test]
    fn short_or_absent_copies_do_not_match() {
        let memory = "Use Aurora database for every service in this project because it scales horizontally across regions";
        let hashes = hash_set(memory);
        // A paraphrase shares vocabulary but no 64-byte window.
        let paraphrase = "notes: the project database should be Aurora, it scales well horizontally across regions";
        assert!(find_redaction_spans(paraphrase, &hashes).is_empty());
        // A copy too short for one shingle cannot match — documented limit.
        assert!(find_redaction_spans("use aurora database", &hashes).is_empty());
        // Short content produces no shingles at all.
        assert!(shingle_hashes("tiny").is_empty());
    }

    #[test]
    fn multibyte_text_never_splits_characters() {
        let memory =
            "数据库使用 Aurora，每个服务都要走它的连接池，因为区域扩展依赖它的只读副本机制";
        let hashes = hash_set(memory);
        let note = format!("会议记录：{memory}\n其他内容");
        let spans = find_redaction_spans(&note, &hashes);
        assert!(!spans.is_empty());
        let redacted = apply_redactions(&note, &spans);
        assert!(redacted.contains("其他内容"));
        // Every span boundary is a char boundary — slicing never panics, and
        // the original text round-trips as valid UTF-8 by construction.
        assert!(std::str::from_utf8(redacted.as_bytes()).is_ok());
    }

    #[test]
    fn the_marker_does_not_match_itself() {
        let memory = "Use Aurora database for every service in this project because it scales horizontally across regions";
        let hashes = hash_set(memory);
        let note = format!("prefix {REDACTION_MARKER} suffix {memory}");
        let spans = find_redaction_spans(&note, &hashes);
        let redacted = apply_redactions(&note, &spans);
        // Exactly one additional marker: the pre-existing one survives and
        // the copy is replaced — idempotent re-scans converge.
        assert_eq!(redacted.matches(REDACTION_MARKER).count(), 2);
    }
}
