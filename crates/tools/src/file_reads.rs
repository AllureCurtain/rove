//! A private ledger per kernel. Only successful reads and validated mutations
//! produce observations. The shared environment and model never own this state.
use rove_core::{FileObservationFact, ToolContext, ToolError};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Mutex;

#[derive(Default, Debug)]
pub struct FileReadState(Mutex<BTreeMap<String, Vec<FileObservationFact>>>);

#[derive(Default)]
pub(crate) struct CallFacts(pub Mutex<Vec<FileObservationFact>>);

impl FileReadState {
    pub fn restore(facts: &[FileObservationFact]) -> Self {
        let state = Self::default();
        for fact in facts {
            state.add(fact.clone());
        }
        state
    }

    fn add(&self, fact: FileObservationFact) {
        if fact.byte_start > fact.byte_end || fact.byte_end > fact.total_bytes {
            return;
        }
        let mut files = self.0.lock().expect("file read state");
        let entries = files.entry(fact.path.clone()).or_default();
        entries.retain(|f| f.version == fact.version && f.total_bytes == fact.total_bytes);
        let mut merged = fact;
        entries.retain(|f| {
            if f.byte_end < merged.byte_start || merged.byte_end < f.byte_start {
                return true;
            }
            merged.byte_start = merged.byte_start.min(f.byte_start);
            merged.byte_end = merged.byte_end.max(f.byte_end);
            false
        });
        entries.push(merged);
        entries.sort_by_key(|f| f.byte_start);
    }

    pub(crate) fn ranges(&self, path: &str, version: &str) -> Result<Vec<Range<usize>>, ToolError> {
        let files = self.0.lock().expect("file read state");
        let facts = files
            .get(path)
            .ok_or_else(|| ToolError::PreconditionRequired {
                reason: format!("read_file {path} before modifying it"),
            })?;
        if facts.iter().any(|f| f.version != version) {
            return Err(crate::coding::map_environment_error(
                rove_foundation::environment::EnvironmentError::StaleObservation,
            ));
        }
        Ok(facts.iter().map(|f| f.byte_start..f.byte_end).collect())
    }
}

pub(crate) fn publish(
    ctx: &ToolContext<'_>,
    path: &str,
    version: &str,
    total: usize,
    ranges: Vec<Range<usize>>,
) {
    let Some(state) = ctx.extension::<FileReadState>() else {
        return;
    };
    for range in ranges {
        let fact = FileObservationFact {
            path: path.to_owned(),
            version: version.to_owned(),
            byte_start: range.start,
            byte_end: range.end,
            total_bytes: total,
        };
        state.add(fact.clone());
        if let Some(output) = ctx.extension::<CallFacts>() {
            output.0.lock().expect("invocation observations").push(fact);
        }
    }
}

/// Each edit is expressed in the coordinate system left by its predecessor.
pub(crate) fn translate(
    ranges: &mut [Range<usize>],
    span: Range<usize>,
    replacement: usize,
) -> Result<(), ToolError> {
    let Some(index) = ranges
        .iter()
        .position(|r| r.start <= span.start && span.end <= r.end)
    else {
        return Err(ToolError::PreconditionRequired {
            reason: format!(
                "read_file must cover bytes {}..{} before editing",
                span.start, span.end
            ),
        });
    };
    let shift = |n: usize| n - span.len() + replacement;
    ranges[index].end = shift(ranges[index].end);
    for range in &mut ranges[index + 1..] {
        range.start = shift(range.start);
        range.end = shift(range.end);
    }
    Ok(())
}
