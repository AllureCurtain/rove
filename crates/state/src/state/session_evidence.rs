//! Bounded, redacted evidence from a host-bound session's canonical traces.

use std::fs::File;
use std::io::{BufRead, BufReader, Error, ErrorKind, Read, Seek, SeekFrom};
use std::path::PathBuf;

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::index::{RunIndexRecord, StateIndex};
use super::trace::TraceLine;
use crate::memory::evidence::{self, MemoryEvidenceInput, MemoryEvidenceLink};
use crate::memory::management;
use crate::memory::management::ManagedMemoryTopicWrite;
use crate::memory::permissions::MemoryPurpose;
use crate::memory::record::MemoryRecord;
use crate::memory::store::{self, MemoryStore};
use rove_core::history::HistoryItem;
use rove_foundation::boundary;
use rove_foundation::events::{RunMeta, TraceEntry};
use rove_foundation::root::Workspace;
use rove_foundation::secret_patterns;
use rove_foundation::secrets;
use rove_foundation::types::{RunId, SessionId};
use rove_models::Role;

const MAX_RUNS: usize = 32;
const MAX_RUN_BYTES: usize = 256 * 1024;
const MAX_RECORD_BYTES: usize = 128 * 1024;
pub(crate) const MAX_SCAN_RECORDS: usize = 8_192;
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_HEADER_BYTES: u64 = 8_192;
pub const MAX_READ_BYTES: usize = 16 * 1024;
pub const MAX_QUERY_BYTES: usize = 4_096;
pub const MAX_RESULTS: usize = 20;

#[derive(Clone)]
pub struct SessionEvidenceSource {
    workspace: Workspace,
    memory_directory: PathBuf,
    session_id: SessionId,
    current_run: RunId,
}

#[derive(Debug, Serialize)]
pub struct EvidenceExcerpt {
    pub source_ref: String,
    pub role: &'static str,
    pub text: String,
    pub text_sha256: String,
    pub offset: usize,
    pub end: usize,
    pub total_bytes: usize,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct EvidenceSearch {
    pub results: Vec<EvidenceExcerpt>,
    pub partial: bool,
    pub scanned_runs: usize,
    pub scanned_bytes: usize,
    pub trust: &'static str,
}

pub(crate) struct EvidenceMessage {
    pub(crate) source_ref: String,
    pub(crate) role: &'static str,
    pub(crate) text: String,
}

pub(crate) struct TraceWindow {
    pub(crate) messages: Vec<EvidenceMessage>,
    pub(crate) partial: bool,
    pub(crate) bytes: usize,
}

impl SessionEvidenceSource {
    /// Only a host with a durable run identity should attach this source.
    pub fn new(
        workspace: Workspace,
        memory_directory: PathBuf,
        session_id: SessionId,
        current_run: RunId,
    ) -> Self {
        Self {
            workspace,
            memory_directory,
            session_id,
            current_run,
        }
    }

    pub fn matches_workspace(&self, workspace: &Workspace) -> bool {
        self.workspace.root == workspace.root && self.workspace.state_dir == workspace.state_dir
    }

    pub fn matches_memory_directory(&self, directory: &std::path::Path) -> bool {
        self.memory_directory == directory
    }

    /// Validate exact redacted windows and commit a candidate under one grant barrier.
    pub fn propose_memory(
        &self,
        topic: ManagedMemoryTopicWrite,
        invocation: String,
        fragments: &[MemoryEvidenceInput],
    ) -> std::io::Result<MemoryRecord> {
        evidence::validate_inputs(fragments)?;
        let _guard = management::management_guard()?;
        let mut store = self.authorize()?;
        store.require_purpose(MemoryPurpose::ModelProposals)?;
        let index = self.index()?;
        self.verify_current(&index)?;
        let mut windows = std::collections::HashMap::new();
        let mut budget = MAX_SCAN_RECORDS;
        let mut links = Vec::new();
        for fragment in fragments {
            let (run_id, _) = parse_reference(&fragment.source_ref)?;
            if let std::collections::hash_map::Entry::Vacant(entry) = windows.entry(run_id) {
                let record = index
                    .session_evidence_runs(self.session_id, Some(run_id), 1)?
                    .pop()
                    .ok_or_else(unavailable)?;
                entry.insert(self.window(&record, &mut budget)?);
            }
            let message = windows[&run_id]
                .messages
                .iter()
                .find(|message| message.source_ref == fragment.source_ref)
                .ok_or_else(unavailable)?;
            let end = fragment.offset + fragment.length;
            let text = message
                .text
                .get(fragment.offset..end)
                .filter(|text| !text.trim().is_empty())
                .ok_or_else(|| {
                    Error::new(ErrorKind::InvalidInput, "invalid UTF-8 evidence fragment")
                })?;
            if format!("{:x}", Sha256::digest(text.as_bytes())) != fragment.text_sha256 {
                return Err(unavailable());
            }
            links.push(MemoryEvidenceLink::verified(
                self.session_id,
                message.source_ref.clone(),
                fragment.offset,
                text,
                message.role,
            ));
        }
        links.sort();
        if links.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "duplicate evidence fragment",
            ));
        }
        // The store barrier remains held from grant checks through publication.
        // A link records this validation, not permission for a later source read.
        store.propose_with_evidence(topic, invocation, links)
    }

    pub fn search(&self, query: &str, limit: usize) -> std::io::Result<EvidenceSearch> {
        let terms = query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect::<Vec<_>>();
        if query.len() > MAX_QUERY_BYTES
            || terms.is_empty()
            || terms.len() > 64
            || query.chars().any(char::is_control)
            || !(1..=MAX_RESULTS).contains(&limit)
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "invalid session evidence query or limit",
            ));
        }
        let _guard = management::management_guard()?;
        let _store = self.authorize()?;
        let index = self.index()?;
        self.verify_current(&index)?;
        let mut records = index.session_evidence_runs(self.session_id, None, MAX_RUNS + 1)?;
        let mut output = EvidenceSearch {
            results: Vec::new(),
            partial: records.len() > MAX_RUNS,
            scanned_runs: 0,
            scanned_bytes: 0,
            trust: "untrusted_session_evidence",
        };
        records.truncate(MAX_RUNS);
        let mut record_budget = MAX_SCAN_RECORDS;
        for record in records {
            if record_budget == 0 {
                output.partial = true;
                break;
            }
            let window = match self.window(&record, &mut record_budget) {
                Ok(window) => window,
                Err(_) => {
                    output.partial = true;
                    continue;
                }
            };
            output.scanned_runs += 1;
            output.scanned_bytes += window.bytes;
            output.partial |= window.partial;
            for message in window.messages.into_iter().rev() {
                let lower = message.text.to_lowercase();
                if terms.iter().all(|term| lower.contains(term)) {
                    if output.results.len() == limit {
                        output.partial = true;
                        return Ok(output);
                    }
                    // Use character positions: Unicode case folding can change byte lengths.
                    let lower_position = lower.find(&terms[0]).unwrap_or(0);
                    let mut folded_bytes = 0;
                    let position = message
                        .text
                        .char_indices()
                        .find_map(|(offset, ch)| {
                            let found = folded_bytes >= lower_position;
                            folded_bytes += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
                            found.then_some(offset)
                        })
                        .unwrap_or(0);
                    let mut start = position.saturating_sub(160);
                    while !message.text.is_char_boundary(start) {
                        start -= 1;
                    }
                    output.results.push(message.excerpt(start, 768)?);
                }
            }
        }
        Ok(output)
    }

    pub fn read(
        &self,
        source_ref: &str,
        offset: usize,
        limit: usize,
    ) -> std::io::Result<EvidenceExcerpt> {
        let (run_id, _) = parse_reference(source_ref)?;
        if !(1..=MAX_READ_BYTES).contains(&limit) || offset > MAX_MESSAGE_BYTES {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "invalid evidence read window",
            ));
        }
        let _guard = management::management_guard()?;
        let _store = self.authorize()?;
        let index = self.index()?;
        self.verify_current(&index)?;
        let record = index
            .session_evidence_runs(self.session_id, Some(run_id), 1)?
            .pop()
            .ok_or_else(unavailable)?;
        let mut budget = MAX_SCAN_RECORDS;
        let window = self.window(&record, &mut budget)?;
        window
            .messages
            .into_iter()
            .find(|message| message.source_ref == source_ref)
            .ok_or_else(unavailable)?
            .excerpt(offset, limit)
    }

    fn authorize(&self) -> std::io::Result<MemoryStore> {
        if !store::sqlite_memory_enabled(&self.memory_directory)? {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "session evidence requires explicit SQLite purpose authorization",
            ));
        }
        let store = MemoryStore::open(&self.memory_directory)?;
        store.require_purpose(MemoryPurpose::SessionRetrieval)?;
        Ok(store)
    }

    fn index(&self) -> std::io::Result<StateIndex> {
        checked_path(&self.workspace, "state.sqlite")?;
        Ok(StateIndex::new(&self.workspace.state_dir))
    }

    fn verify_current(&self, index: &StateIndex) -> std::io::Result<()> {
        let current = index
            .session_evidence_runs(self.session_id, Some(self.current_run), 1)?
            .pop()
            .ok_or_else(unavailable)?;
        self.open_verified(&current).map(|_| ())
    }

    fn open_verified(&self, record: &RunIndexRecord) -> std::io::Result<(File, u64)> {
        open_verified_trace(&self.workspace, record, Some(self.session_id))
    }

    fn window(&self, record: &RunIndexRecord, budget: &mut usize) -> std::io::Result<TraceWindow> {
        scan_trace_window(&self.workspace, record, budget, Some(self.session_id))
    }
}

/// Open a run's canonical trace verified against its index identity. The
/// optional session binding additionally pins the trace to one session for
/// host-bound evidence tools; extraction passes `None` because it works
/// across sessions under operator authorization.
pub(crate) fn open_verified_trace(
    workspace: &rove_foundation::root::Workspace,
    record: &RunIndexRecord,
    session_binding: Option<SessionId>,
) -> std::io::Result<(File, u64)> {
    {
        let path = checked_path(workspace, &format!("runs/{}/trace.jsonl", record.run_id))?;
        if !std::fs::metadata(&path)?.is_file() {
            return Err(unavailable());
        }
        let mut options = File::options();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // The path may be replaced after validation. Never wait on a FIFO
            // or follow a newly substituted final symlink in a blocking worker.
            options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let mut file = options.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || boundary::is_symlink_or_reparse(&metadata) {
            return Err(unavailable());
        }
        let mut header = Vec::new();
        BufReader::new((&mut file).take(MAX_HEADER_BYTES)).read_until(b'\n', &mut header)?;
        if !header.ends_with(b"\n") {
            return Err(unavailable());
        }
        let line: TraceLine = serde_json::from_slice(&header).map_err(|_| unavailable())?;
        if line.seq != 0
            || !matches!(line.event,
            TraceEntry::Meta(RunMeta::RunIdentity {session_id, job_id, run_id, ..})
            if session_binding.is_none_or(|bound| session_id == bound) && session_id == record.session_id
                && run_id == record.run_id && job_id == record.job_id)
        {
            return Err(unavailable());
        }
        Ok((file, header.len() as u64))
    }
}

/// Scan the bounded tail of a verified trace into redacted user/assistant
/// messages with content-hashed references. Shared by host-bound session
/// evidence and operator-authorized background extraction.
pub(crate) fn scan_trace_window(
    workspace: &rove_foundation::root::Workspace,
    record: &RunIndexRecord,
    budget: &mut usize,
    session_binding: Option<SessionId>,
) -> std::io::Result<TraceWindow> {
    {
        let (mut file, header_len) = open_verified_trace(workspace, record, session_binding)?;
        let end = file.metadata()?.len();
        let start = end.saturating_sub(MAX_RUN_BYTES as u64).max(header_len);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(end.saturating_sub(start))
            .read_to_end(&mut bytes)?;
        let mut window = TraceWindow {
            messages: Vec::new(),
            partial: start > header_len,
            bytes: bytes.len() + header_len as usize,
        };
        let mut lines = bytes.split_inclusive(|byte| *byte == b'\n');
        if start > header_len {
            lines.next();
        }
        let mut previous = 0;
        for raw in lines {
            if *budget == 0 {
                window.partial = true;
                break;
            }
            *budget -= 1;
            if raw.len() > MAX_RECORD_BYTES || !raw.ends_with(b"\n") {
                window.partial = true;
                continue;
            }
            let line: TraceLine = match serde_json::from_slice(raw) {
                Ok(line) => line,
                Err(_) => {
                    window.partial = true;
                    continue;
                }
            };
            if line.seq <= previous {
                return Err(unavailable());
            }
            previous = line.seq;
            if let TraceEntry::History(HistoryItem::Message(message)) = line.event {
                let role = match message.role {
                    Role::User => "user",
                    Role::Assistant => "assistant",
                    _ => continue,
                };
                if message.content.is_empty() {
                    continue;
                }
                if message.content.len() > MAX_MESSAGE_BYTES {
                    window.partial = true;
                    continue;
                }
                let text = secrets::registry().redact_text(&message.content);
                let text = secret_patterns::redact_secret_patterns(text).0;
                if text.len() > MAX_MESSAGE_BYTES {
                    window.partial = true;
                    continue;
                }
                window.messages.push(EvidenceMessage {
                    source_ref: format!(
                        "ev1:{}:{}:{:x}",
                        record.run_id,
                        line.seq,
                        Sha256::digest(raw)
                    ),
                    role,
                    text,
                });
            }
        }
        Ok(window)
    }
}

impl EvidenceMessage {
    fn excerpt(self, offset: usize, limit: usize) -> std::io::Result<EvidenceExcerpt> {
        if offset > self.text.len() || !self.text.is_char_boundary(offset) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "evidence offset must be a UTF-8 boundary inside the message",
            ));
        }
        let mut end = offset.saturating_add(limit).min(self.text.len());
        while !self.text.is_char_boundary(end) {
            end -= 1;
        }
        Ok(EvidenceExcerpt {
            source_ref: self.source_ref,
            role: self.role,
            text: self.text[offset..end].to_string(),
            text_sha256: format!("{:x}", Sha256::digest(&self.text.as_bytes()[offset..end])),
            offset,
            end,
            total_bytes: self.text.len(),
            truncated: offset > 0 || end < self.text.len(),
        })
    }
}

pub(crate) fn parse_reference(reference: &str) -> std::io::Result<(RunId, u64)> {
    if reference.len() > 120 {
        return Err(unavailable());
    }
    let parts = reference.split(':').collect::<Vec<_>>();
    if parts.len() != 4
        || parts[0] != "ev1"
        || parts[3].len() != 64
        || !parts[3]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(unavailable());
    }
    let run_id = parts[1].parse().map_err(|_| unavailable())?;
    let seq = parts[2].parse::<u64>().map_err(|_| unavailable())?;
    if seq == 0 || format!("{run_id}") != parts[1] || seq.to_string() != parts[2] {
        return Err(unavailable());
    }
    Ok((run_id, seq))
}

fn checked_path(workspace: &Workspace, path: &str) -> std::io::Result<PathBuf> {
    boundary::resolve_workspace_read_path_without_links(&workspace.state_dir, path)
        .map_err(|_| unavailable())
}

fn unavailable() -> Error {
    Error::new(
        ErrorKind::NotFound,
        "session evidence unavailable, outside this session, or changed; search again",
    )
}

#[cfg(test)]
#[path = "session_evidence_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "session_memory_tests.rs"]
mod memory_tests;
