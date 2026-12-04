//! Host-side execution of operator-authorized memory extraction.
//!
//! rove-state owns the queue, scanning, verbatim evidence verification and
//! admission; it cannot own the model call because provider construction is a
//! bootstrap concern. This module is the bridge: hosts (the API memory tick
//! and the CLI `memory worker` command) hand it the workspace's memory
//! directory plus its model configuration, and it injects the synchronous
//! closure the extraction pass needs. No store handle crosses this boundary:
//! the pass opens short-lived handles per phase so the cross-process memory
//! barrier never outlives a provider call — an operator revoking a grant or
//! an interactive session saving memory must never stall behind extraction.
//!
//! Each model call runs on its own scoped thread with its own current-thread
//! runtime. `tokio::block_on` panics on any async worker thread, and callers
//! reach this module from every kind of context — an API `spawn_blocking`
//! thread, a CLI worker thread inside the async main runtime — so the only
//! universally legal blocking context is a plain dedicated thread. The cost
//! is one thread per call, bounded by the pass's job limit and negligible
//! against the provider latency it waits on.

use std::io::{Error, ErrorKind};
use std::path::Path;
use std::time::Duration;

use futures::StreamExt;

use rove_models::{Message, ModelClient};
use rove_state::memory::extraction::{
    ExtractionPassReport, ExtractionPrompt, ExtractionScanReport, extraction_pass,
    extraction_system_prompt,
};
use rove_state::memory::store::MemoryStore;
use rove_state::state::index::StateIndex;

use crate::config::AppConfig;
use crate::factory::build_model_client;

/// One extraction model call may take at most this long; a slower provider is
/// a retried failure rather than a stalled queue. Completion fencing — not
/// the timeout — is what prevents double commits when a call outlives a lease.
const EXTRACTION_CALL_TIMEOUT: Duration = Duration::from_secs(90);
/// The scanner's serialized budget already keeps the prompt inside this cap;
/// the check stays as defense in depth, and its failure is input-inherent:
/// no retry can ever make the same transcript smaller.
const MAX_PROMPT_MESSAGE_BYTES: usize = 32 * 1024;

pub struct ExtractionHostOutcome {
    pub scan: ExtractionScanReport,
    pub pass: ExtractionPassReport,
    /// Jobs skipped because no usable model is configured: the scan still
    /// runs so work queues up for a host that does have one.
    pub model_unavailable: bool,
}

/// One bounded extraction cycle for one workspace: scan terminal runs into
/// the durable queue, then execute due extraction jobs through the workspace's
/// configured model. Store handles are opened per phase inside the state
/// crate and never held across a model call.
pub fn run_extraction_cycle(
    memory_directory: &Path,
    workspace: &rove_foundation::root::Workspace,
    index: &StateIndex,
    config: &AppConfig,
) -> std::io::Result<ExtractionHostOutcome> {
    let scan = MemoryStore::open(memory_directory)?.scan_for_extraction(index)?;
    let model_id = config.provider.model.trim().to_string();
    if model_id.is_empty() {
        return Ok(ExtractionHostOutcome {
            scan,
            pass: ExtractionPassReport::default(),
            model_unavailable: true,
        });
    }
    let pass =
        extraction_pass_with_lazy_model(memory_directory, workspace, index, || {
            match model_id.as_str() {
                "fake" | "fake-raw" => Box::new(rove_models::fake::FakeModelClient::new(
                    "{\"candidates\": []}".to_string(),
                )),
                _ => build_model_client(config, model_id.clone()),
            }
        })?;
    Ok(ExtractionHostOutcome {
        scan,
        pass,
        model_unavailable: false,
    })
}

fn extraction_pass_with_lazy_model(
    memory_directory: &Path,
    workspace: &rove_foundation::root::Workspace,
    index: &StateIndex,
    mut factory: impl FnMut() -> Box<dyn ModelClient>,
) -> std::io::Result<ExtractionPassReport> {
    let mut model: Option<Box<dyn ModelClient>> = None;
    let mut model_call = |prompt: &ExtractionPrompt| -> std::io::Result<String> {
        let messages = extraction_messages(prompt)?;
        let client = model.get_or_insert_with(&mut factory);
        let model_ref = client.as_ref();
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|error| {
                            Error::other(format!("extraction runtime unavailable: {error}"))
                        })?;
                    runtime.block_on(async {
                        match tokio::time::timeout(
                            EXTRACTION_CALL_TIMEOUT,
                            collect_extraction_text(model_ref, &messages),
                        )
                        .await
                        {
                            Ok(result) => result,
                            Err(_) => Err(Error::new(
                                ErrorKind::TimedOut,
                                "memory extraction model call timed out",
                            )),
                        }
                    })
                })
                .join()
                .unwrap_or_else(|_| Err(Error::other("memory extraction model thread panicked")))
        })
    };
    extraction_pass(memory_directory, workspace, index, &mut model_call)
}

fn extraction_messages(prompt: &ExtractionPrompt) -> std::io::Result<Vec<Message>> {
    let transcript = serde_json::to_string(prompt).map_err(|_| {
        Error::new(
            ErrorKind::InvalidData,
            "extraction prompt serialization failed",
        )
    })?;
    if transcript.len() > MAX_PROMPT_MESSAGE_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "extraction prompt exceeds its provider budget",
        ));
    }
    Ok(vec![
        Message::system(extraction_system_prompt()),
        Message::user(format!(
            "Extract durable memory candidates from this transcript JSON:\n{transcript}"
        )),
    ])
}

async fn collect_extraction_text(
    model: &dyn ModelClient,
    messages: &[Message],
) -> std::io::Result<String> {
    let mut stream = model.stream(messages, &[]);
    let mut text = String::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(rove_models::ModelEvent::TextDelta { text: delta }) => text.push_str(&delta),
            Ok(_) => {}
            Err(error) => {
                return Err(Error::new(
                    ErrorKind::ConnectionAborted,
                    format!("memory extraction model stream failed: {error}"),
                ));
            }
        }
        if text.len() > MAX_PROMPT_MESSAGE_BYTES {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "memory extraction model output exceeds its budget",
            ));
        }
    }
    if text.trim().is_empty() {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "memory extraction model returned no content",
        ));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_extraction_does_not_resolve_model_or_credentials() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = rove_foundation::root::Workspace::open_folder(temp.path()).unwrap();
        let memory = temp.path().join("memory");
        rove_state::memory::store::migrate_memory(&memory, true).unwrap();
        let index = StateIndex::new(&workspace.state_dir);
        for grants in [false, true] {
            if grants {
                rove_state::memory::permissions::set_permissions(
                    &memory,
                    0,
                    false,
                    false,
                    true,
                    None,
                    Some(true),
                )
                .unwrap();
            }
            let result = extraction_pass_with_lazy_model(&memory, &workspace, &index, || {
                panic!("no authorized ready job may access a provider or credential store")
            })
            .unwrap();
            assert_eq!(result.completed, 0);
        }
    }
}
