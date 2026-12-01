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
    // End-aligned coverage window: stride windows never reach the tail bytes
    // after the last multiple-of-stride start, so a full verbatim copy would
    // keep its final up-to-stride-minus-one bytes unredacted. Anchoring one
    // window flush against the content end makes every byte of a complete
    // copy match some generation window — the coverage theorem extends from
    // detection to full-copy erasure.
    let tail_start = bytes.len() - SHINGLE_BYTES;
    if !tail_start.is_multiple_of(SHINGLE_STRIDE) {
        let hash = shingle_hash(&bytes[tail_start..]);
        if seen.insert(hash.clone()) {
            hashes.push(hash);
        }
    }
    hashes
}

/// Every 64-byte window hash of one content string at EVERY byte position —
/// the scan-consistent coverage set. Generation positions tile the source
/// text at a fixed stride, so deciding whether live content covers a staged
/// shingle by the same stride positions would miss exactly the windows the
/// scan itself would match: generation windows land at arbitrary offsets
/// inside a copy. Attestation shelter therefore slides byte by byte,
/// precisely what the scan does. Cost is bounded by the memory-content size
/// limit per record, but it is paid where the ACTIVE SET is computed — at
/// every guard-snapshot capture once any deletion is outstanding (run starts
/// and epoch-bump recaptures), not at write time. Confirmed records are
/// operator-paced and small, so realistic catalogs cost microseconds; a
/// pathological catalog of dozens of maximum-size topics costs on the order
/// of a hundred milliseconds per capture — the documented price of dynamic
/// coverage, accepted because the static alternatives proved irreversible.
/// The fast path closes entirely when no deletion is outstanding: zero
/// staged rows skip the coverage computation before it starts.
pub fn coverage_shingle_hashes(content: &str) -> HashSet<String> {
    let (normalized, _) = normalize_with_map(content);
    let bytes = normalized.as_bytes();
    let mut hashes = HashSet::new();
    if bytes.len() < SHINGLE_BYTES {
        return hashes;
    }
    for start in 0..=(bytes.len() - SHINGLE_BYTES) {
        hashes.insert(shingle_hash(&bytes[start..start + SHINGLE_BYTES]));
    }
    hashes
}

/// Locate redaction spans in `text` for any of the shingle hashes. Returns
/// merged spans in ORIGINAL byte coordinates. Coverage geometry, stated
/// precisely: a copied run of SHINGLE_BYTES + SHINGLE_STRIDE normalized
/// bytes fully contains one generation window, and the scan visits every
/// byte position, so byte-identical windows hash identically wherever the
/// run begins — a FULL copy of the memory matches end to end. A copied
/// FRAGMENT matches only the generation windows fully inside it: up to
/// SHINGLE_STRIDE-1 normalized bytes at each fragment edge match nothing.
/// Space-delimited scripts recover single edge words through snapping but
/// leak longer multi-word edge pieces — a documented limit, because wider
/// Latin margins would redact the operator's own sentences wholesale.
/// Spaceless scripts have no word snapping at all, so the same leak is
/// closed by the boundary-script margin instead: spans extend outward
/// through up to SHINGLE_STRIDE-1 bytes of CJK, kana or hangul glyphs —
/// never through spaces, and stopping at punctuation rather than consuming
/// it, because sentence punctuation almost always belongs to the note's
/// structure rather than the copy. That margin can consume a few glyphs of
/// prose abutting a true copy; erasure beats precision at copy edges is
/// the subsystem's documented trade. Copies shorter than one shingle plus
/// stride escape entirely — the documented lower bound.
pub fn find_redaction_spans(text: &str, hashes: &HashSet<String>) -> Vec<(usize, usize)> {
    if hashes.is_empty() {
        return Vec::new();
    }
    let (normalized, map) = normalize_with_map(text);
    let bytes = normalized.as_bytes();
    if bytes.len() < SHINGLE_BYTES {
        return Vec::new();
    }
    let mut windows: Vec<(usize, usize)> = Vec::new();
    // Scan byte by byte, not word by word: surrounding prose can merge into
    // the copy's first word, so scan-side word starts are unknowable — only
    // byte stepping guarantees the scan visits every position a verbatim
    // window can occupy. Scan budgets bound files at 256 KiB, so the linear
    // hash lookups are trivially cheap.
    for start in 0..=(bytes.len() - SHINGLE_BYTES) {
        if hashes.contains(&shingle_hash(&bytes[start..start + SHINGLE_BYTES])) {
            windows.push((start, start + SHINGLE_BYTES));
        }
    }

    if windows.is_empty() {
        return Vec::new();
    }
    // Merge the raw matched windows first: only the extreme ends of a
    // contiguous run carry fragment-edge uncertainty, and margin-extending
    // every interior window would redact prose that continuous coverage
    // proves is copy.
    windows.sort_unstable();
    let mut cores: Vec<(usize, usize)> = Vec::new();
    for (window_start, window_end) in windows {
        if let Some((_, last_end)) = cores.last_mut()
            && window_start <= *last_end
        {
            *last_end = window_end.max(*last_end);
            continue;
        }
        cores.push((window_start, window_end));
    }
    let mut spans: Vec<(usize, usize)> = cores
        .into_iter()
        .map(|(core_start, core_end)| {
            let (snapped_start, snapped_end) = snap_to_word_boundaries(bytes, core_start, core_end);
            let margin_start = margin_snap_backward(bytes, core_start);
            let margin_end = margin_snap_forward(bytes, core_end);
            (snapped_start.min(margin_start), snapped_end.max(margin_end))
        })
        .collect();
    // Word snapping is unbounded through letter runs and can reach across a
    // neighbouring span in pathological layouts, so the merge input is
    // sorted rather than assumed.
    spans.sort_unstable();
    // Re-merge: the margin extension can close the gap between two nearby
    // copies. Spans that merely touch stay separate so the whitespace
    // between two quoted fragments survives instead of widening the
    // redaction — a margin-closed overlap is a genuine merge, not touching.
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (span_start, span_end) in spans {
        if let Some((_, last_end)) = merged.last_mut()
            && span_start < *last_end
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

/// A glyph of a spaceless script the fragment-edge margin extends through:
/// the boundary characters minus the ASCII space (which delimits the note's
/// own words) and minus the CJK punctuation block, which almost always
/// belongs to the surrounding sentence structure rather than to the copy —
/// consuming it would eat into the operator's prose at every quoted
/// sentence boundary. The cost is bounded and documented: a copy whose edge
/// region contains such punctuation leaks the few bytes between the last
/// match and that punctuation.
fn is_margin_glyph(character: char) -> bool {
    is_boundary_char(character) && character != ' ' && !matches!(character, '\u{3000}'..='\u{303F}')
}

/// Extend a span start backward through up to SHINGLE_STRIDE-1 normalized
/// bytes of spaceless-script glyphs: the fragment-edge leak window. The
/// copy's start is at most one stride before the first fully contained
/// generation window, so this many bytes is exactly the recall-complete
/// bound — wider would be pure precision loss, narrower leaks copy bytes.
fn margin_snap_backward(bytes: &[u8], start: usize) -> usize {
    let mut position = start;
    let mut budget = SHINGLE_STRIDE - 1;
    while position > 0 && budget > 0 {
        let mut lead = position - 1;
        while lead > 0 && (bytes[lead] & 0xC0) == 0x80 {
            lead -= 1;
        }
        match decode_char_at(bytes, lead) {
            Some(character) if is_margin_glyph(character) => {
                position = lead;
                budget = budget.saturating_sub(character.len_utf8());
            }
            _ => break,
        }
    }
    position
}

/// Extend a span end forward through the same boundary-script margin as
/// [`margin_snap_backward`]. Mid-character positions re-anchor to the next
/// lead byte first: bytes that are part of a glyph the match already
/// overlaps belong to the copy side, never the margin.
fn margin_snap_forward(bytes: &[u8], end: usize) -> usize {
    let mut position = end.min(bytes.len());
    let mut budget = SHINGLE_STRIDE - 1;
    while position < bytes.len() && budget > 0 {
        if (bytes[position] & 0xC0) == 0x80 {
            position += 1;
            continue;
        }
        match decode_char_at(bytes, position) {
            Some(character) if is_margin_glyph(character) => {
                position += character.len_utf8();
                budget = budget.saturating_sub(character.len_utf8());
            }
            _ => break,
        }
    }
    position
}

/// A snap-boundary character: the ASCII space separating space-delimited
/// words, or a character of a spaceless script where every glyph is its own
/// word unit (CJK ideographs, kana, hangul and their punctuation). Latin,
/// Cyrillic, Greek and other alphabetic scripts — including their multi-byte
/// letters like `é` — are deliberately NOT boundaries: they belong to the
/// word around them, and treating them as breaks would under-redact copy
/// tails. The spaceless boundary exists because pure space-snapping treats
/// an entire CJK note as one word, redacting the whole file for a single
/// embedded copy; per-character boundaries bound that over-redaction to the
/// copy plus at most a few adjacent glyphs — the erasure-beats-precision
/// trade already documented, narrowed to what spaceless text actually needs.
fn is_boundary_char(character: char) -> bool {
    character == ' '
        || matches!(character,
            '\u{3000}'..='\u{303F}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FF61}'..='\u{FF9F}'
            | '\u{20000}'..='\u{2EBEF}')
}

/// Decode the character starting at `bytes[lead]` where `lead` is the
/// position of a non-continuation byte, or `None` when the bytes do not form
/// valid UTF-8 there. Positions mid-character yield no decode and scan as
/// non-boundary, which errs toward wider redaction — the safe direction.
fn decode_char_at(bytes: &[u8], lead: usize) -> Option<char> {
    let width = match bytes[lead] {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => return None,
    };
    if lead + width > bytes.len() {
        return None;
    }
    std::str::from_utf8(&bytes[lead..lead + width])
        .ok()
        .and_then(|slice| slice.chars().next())
}

/// Expand a normalized-text span to the boundaries of the words it touches.
/// Normalized text separates words with single ASCII spaces; scanning works
/// in characters because word membership is a script property, not a byte
/// shape. Byte positions are never assumed to be character boundaries — a
/// pathological match can start anywhere — so the scan re-anchors on lead
/// bytes rather than slicing. Cost is linear in the overhang only.
fn snap_to_word_boundaries(bytes: &[u8], start: usize, end: usize) -> (usize, usize) {
    let mut snapped_start = start;
    while snapped_start > 0 {
        // The character ending at snapped_start begins at the nearest
        // preceding non-continuation byte.
        let mut lead = snapped_start - 1;
        while lead > 0 && (bytes[lead] & 0xC0) == 0x80 {
            lead -= 1;
        }
        match decode_char_at(bytes, lead) {
            Some(character) if !is_boundary_char(character) => {
                snapped_start = lead;
            }
            _ => break,
        }
    }
    let mut snapped_end = end.min(bytes.len());
    while snapped_end < bytes.len() {
        // Positions mid-character scan as part of the copy: re-anchor to
        // the next lead byte before testing.
        if (bytes[snapped_end] & 0xC0) == 0x80 {
            snapped_end += 1;
            continue;
        }
        match decode_char_at(bytes, snapped_end) {
            Some(character) if !is_boundary_char(character) => {
                snapped_end += character.len_utf8();
            }
            _ => break,
        }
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
    fn normalization_never_folds_case() {
        let memory = "Use Aurora Database For Every Service In This Project Because It Scales Horizontally Across Regions";
        let hashes = hash_set(memory);
        // A case-shifted copy shares every letter but no byte: normalization
        // collapses whitespace only, so case-shifted copies escape by design —
        // the precision-over-recall trade, pinned because documentation once
        // claimed case folding that never existed.
        let lowered = memory.to_lowercase();
        assert_ne!(lowered, memory);
        assert!(find_redaction_spans(&lowered, &hashes).is_empty());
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
