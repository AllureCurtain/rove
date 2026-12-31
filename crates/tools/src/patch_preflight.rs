//! Bounded patch planning against current, explicitly observed workspace files.

use std::collections::{BTreeMap, BTreeSet};

use icu_casemap::CaseMapper;
use icu_normalizer::DecomposingNormalizerBorrowed;
use rove_core::ToolError;
use rove_foundation::environment::WorkspaceEntryKind;
use rove_tools_text::{ApplyOutcome, FileOperation, Patch};
use serde::Deserialize;

use crate::coding;
use crate::runtime_context::RuntimeToolServices;

pub(crate) const MAX_PATCH_BYTES: usize = 256 * 1024;
const MAX_OPERATIONS: usize = 32;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;
const MAX_MATCH_WORK: usize = 64 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PatchInput {
    pub patch: String,
    #[serde(default)]
    pub observations: Vec<FileObservation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileObservation {
    path: String,
    observation_id: String,
    version: String,
}

pub(crate) fn parse(input: &str) -> Result<Patch, ToolError> {
    if input.len() > MAX_PATCH_BYTES {
        return Err(invalid("patch exceeds 256 KiB"));
    }
    let mut patch = rove_tools_text::parse_patch(input).map_err(|e| invalid(&e.to_string()))?;
    if patch.operations.len() > MAX_OPERATIONS {
        return Err(invalid("patch exceeds 32 file operations"));
    }
    let mut paths = BTreeSet::new();
    for operation in &mut patch.operations {
        let (path, destination) = match operation {
            FileOperation::Add { path, .. } | FileOperation::Delete { path } => (path, None),
            FileOperation::Update { path, move_to, .. } => (path, move_to.as_mut()),
        };
        for path in std::iter::once(path).chain(destination) {
            *path = normalize_path(path)?;
            // Refuse common case/normalization aliases before any writes,
            // including on adapters whose host filesystem distinguishes them.
            let normalized = DecomposingNormalizerBorrowed::new_nfd().normalize(path);
            let folded = CaseMapper::new().fold_string(&normalized);
            let key = DecomposingNormalizerBorrowed::new_nfd()
                .normalize(&folded)
                .into_owned();
            if !paths.insert(key) {
                return Err(invalid("patch repeats a source or destination path"));
            }
        }
    }
    for path in &paths {
        let mut parent = std::path::Path::new(path).parent();
        while let Some(value) = parent {
            if paths.contains(value.to_string_lossy().as_ref()) {
                return Err(invalid(
                    "patch paths must not be ancestors of other patch paths",
                ));
            }
            parent = value.parent();
        }
    }
    Ok(patch)
}

fn normalize_path(path: &str) -> Result<String, ToolError> {
    if path.len() > 4096
        || path.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        || path.chars().any(char::is_control)
        || path.split('/').any(|part| {
            part == ".." || part.ends_with(['.', ' ']) && part != "." || reserved_device_name(part)
        })
    {
        return Err(invalid(
            "patch paths must be portable workspace-relative file paths",
        ));
    }
    let normalized = coding::normalize_tool_path(path)?;
    if normalized == "." {
        return Err(invalid("patch cannot mutate the workspace root"));
    }
    Ok(normalized)
}

fn reserved_device_name(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}

type Coverage = BTreeMap<String, Vec<std::ops::Range<usize>>>;

pub(crate) async fn prepare(
    services: &RuntimeToolServices,
    input: PatchInput,
    reads: Option<&crate::file_reads::FileReadState>,
) -> Result<(ApplyOutcome, Coverage), ToolError> {
    let mut coverage = Coverage::new();
    let patch = parse(&input.patch)?;
    if input.observations.len() > 128 {
        return Err(invalid("patch exceeds 128 file observations"));
    }
    let mut observations: BTreeMap<String, Vec<FileObservation>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for observation in input.observations {
        if !seen.insert(observation.observation_id.clone()) {
            return Err(invalid("patch repeats an observation"));
        }
        observations
            .entry(normalize_path(&observation.path)?)
            .or_default()
            .push(observation);
    }
    let filesystem = services.environment.filesystem();
    let mut files = BTreeMap::new();
    let mut bytes = 0usize;
    let mut match_work = 0usize;
    for operation in &patch.operations {
        let path = operation.path();
        filesystem
            .validate_write_path(path)
            .await
            .map_err(coding::map_environment_error)?;
        if matches!(operation, FileOperation::Add { .. }) {
            require_absent(services, path).await?;
            continue;
        }
        let current = filesystem
            .read_versioned(path, MAX_FILE_BYTES)
            .await
            .map_err(coding::map_environment_error)?;
        bytes = bytes.saturating_add(current.bytes.len());
        if bytes > MAX_TOTAL_BYTES {
            return Err(invalid("patch input files exceed 8 MiB"));
        }
        if let Some(state) = reads {
            coverage.insert(path.to_owned(), state.ranges(path, &current.version)?);
        }
        let references = observations.remove(path).unwrap_or_default();
        if !references.is_empty() || reads.is_none() {
            if references.is_empty() {
                return Err(invalid(
                    "every existing patch file requires current read_file observations",
                ));
            }
            let mut ranges = Vec::new();
            for reference in references {
                let observation = coding::require_file_observation(
                    services,
                    path,
                    &reference.observation_id,
                    &reference.version,
                    &current,
                )
                .await?;
                ranges.push((observation.start, observation.end));
            }
            ranges.sort_unstable();
            let mut covered = 0;
            for (start, end) in ranges {
                if start > covered || end < start || end > current.bytes.len() {
                    return Err(invalid(
                        "patch observations must cover the entire current file without gaps",
                    ));
                }
                covered = covered.max(end);
            }
            if covered != current.bytes.len() {
                return Err(invalid(
                    "patch observations must cover the entire current file without gaps",
                ));
            }
        }
        let content =
            String::from_utf8(current.bytes).map_err(|_| invalid("patch requires UTF-8 files"))?;
        if let FileOperation::Update { move_to, hunks, .. } = operation {
            let added_lines: usize = hunks.iter().map(|hunk| hunk.added.len()).sum();
            let maximum_lines = content.lines().count().saturating_add(added_lines);
            for hunk in hunks {
                let expected = hunk.expected_lines();
                let needle_bytes: usize = expected
                    .iter()
                    .map(|line| line.len().saturating_add(1))
                    .sum();
                // Bound both line comparisons and repeated long-line scans in
                // the pure kernel's exact and whitespace-tolerant passes.
                match_work = match_work.saturating_add(
                    content
                        .len()
                        .saturating_add(input.patch.len())
                        .saturating_mul(expected.len().saturating_add(1))
                        .saturating_add(
                            maximum_lines.saturating_mul(
                                needle_bytes
                                    .saturating_add(hunk.heading.as_ref().map_or(0, String::len)),
                            ),
                        ),
                );
                if match_work > MAX_MATCH_WORK {
                    return Err(invalid(
                        "patch matching work exceeds its bound; use smaller hunks or edit_file",
                    ));
                }
            }
            if let Some(destination) = move_to {
                filesystem
                    .validate_write_path(destination)
                    .await
                    .map_err(coding::map_environment_error)?;
                require_absent(services, destination).await?;
            }
        }
        files.insert(path.to_string(), content);
    }
    if !observations.is_empty() {
        return Err(invalid(
            "observations must name only existing files changed by this patch",
        ));
    }
    let outcome =
        rove_tools_text::apply_patch(&files, &patch).map_err(|e| invalid(&e.to_string()))?;
    for change in &outcome.changes {
        if change
            .after
            .as_ref()
            .is_some_and(|content| content.len() > MAX_FILE_BYTES)
        {
            return Err(invalid("patched file exceeds 1 MiB"));
        }
    }
    for change in &outcome.changes {
        if let Some(ranges) = coverage.get_mut(&change.path) {
            for (span, replacement) in &change.edits {
                crate::file_reads::translate(ranges, span.clone(), *replacement)?;
            }
        }
    }
    Ok((outcome, coverage))
}

async fn require_absent(services: &RuntimeToolServices, path: &str) -> Result<(), ToolError> {
    match services
        .environment
        .filesystem()
        .path_kind(path)
        .await
        .map_err(coding::map_environment_error)?
    {
        Some(WorkspaceEntryKind::File | WorkspaceEntryKind::Directory) => {
            Err(invalid("patch destination already exists"))
        }
        None => Ok(()),
    }
}

pub(crate) fn invalid(reason: &str) -> ToolError {
    ToolError::InvalidInput {
        reason: reason.to_string(),
    }
}
