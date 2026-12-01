//! Point-in-time session provenance for memory revisions; links grant no access.

use std::io::{Error, ErrorKind};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use rove_foundation::types::SessionId;

pub const MAX_EVIDENCE_LINKS: usize = 8;
pub const MAX_FRAGMENT_BYTES: usize = 4_096;
pub const MAX_TOTAL_FRAGMENT_BYTES: usize = 16_384;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryEvidenceInput {
    pub source_ref: String,
    #[serde(default)]
    pub offset: usize,
    pub length: usize,
    pub text_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct MemoryEvidenceLink {
    session_id: String,
    source_ref: String,
    offset: usize,
    end: usize,
    role: String,
    text_sha256: String,
}

impl MemoryEvidenceLink {
    pub(crate) fn verified(
        session_id: SessionId,
        source_ref: String,
        offset: usize,
        text: &str,
        role: &str,
    ) -> Self {
        Self {
            session_id: session_id.to_string(),
            source_ref,
            offset,
            end: offset + text.len(),
            role: role.into(),
            text_sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
        }
    }

    pub(crate) fn source_ref(&self) -> &str {
        &self.source_ref
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

    pub(crate) fn offset(&self) -> usize {
        self.offset
    }

    pub(crate) fn end(&self) -> usize {
        self.end
    }

    pub(super) fn exclusion_key(&self) -> String {
        format!(
            "{:x}",
            Sha256::digest(format!("{}:{}", self.session_id, self.source_ref).as_bytes())
        )
    }

    pub(super) fn byte_len(&self) -> usize {
        self.end.saturating_sub(self.offset)
    }

    pub(super) fn validate(&self) -> bool {
        self.session_id
            .parse::<SessionId>()
            .is_ok_and(|id| id.to_string() == self.session_id)
            && crate::state::session_evidence::parse_reference(&self.source_ref).is_ok()
            && self.end > self.offset
            && self.end <= 65_536
            && self.byte_len() <= MAX_FRAGMENT_BYTES
            && matches!(self.role.as_str(), "user" | "assistant")
            && valid_hash(&self.text_sha256)
    }
}

pub(crate) fn validate_inputs(inputs: &[MemoryEvidenceInput]) -> std::io::Result<()> {
    if inputs.is_empty()
        || inputs.len() > MAX_EVIDENCE_LINKS
        || inputs.iter().any(|input| {
            !(1..=MAX_FRAGMENT_BYTES).contains(&input.length)
                || input.offset > 65_536
                || input.offset.saturating_add(input.length) > 65_536
                || crate::state::session_evidence::parse_reference(&input.source_ref).is_err()
                || !valid_hash(&input.text_sha256)
        })
        || inputs.iter().map(|input| input.length).sum::<usize>() > MAX_TOTAL_FRAGMENT_BYTES
    {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "invalid memory evidence fragments or budget",
        ));
    }
    Ok(())
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}
