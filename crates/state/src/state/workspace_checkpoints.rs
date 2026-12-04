//! Durable, bounded whole-turn checkpoints outside the writable workspace.
//! Completed snapshots are evidence, never commands to replay after a crash.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use fs2::FileExt;
use rove_foundation::boundary;
use rove_foundation::environment;
use rove_foundation::root::{self, Workspace};
use rove_foundation::types::{RunId, SessionId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_FILES: usize = 10_000;
const MAX_SCAN: usize = 40_000;
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SNAPSHOT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_RUNS: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error("workspace checkpoint unavailable: {0}")]
    Unavailable(&'static str),
    #[error("workspace checkpoint conflicts with current files")]
    Conflict,
    #[error("workspace is active or checkpoint storage is busy")]
    Busy,
    #[error("rollback was interrupted or partially applied; inspect files before proceeding")]
    Interrupted,
    #[error("workspace checkpoint I/O failed")]
    Io(#[from] std::io::Error),
}
type Result<T> = std::result::Result<T, CheckpointError>;

#[derive(Debug, Clone)]
pub struct WorkspaceCheckpointStore {
    workspace: Workspace,
    directory: PathBuf,
    identity: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Entry {
    File { hash: String, bytes: u64, mode: u32 },
    Directory { mode: u32 },
    Excluded,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u32,
    run_id: RunId,
    session_id: SessionId,
    identity: String,
    epoch: u64,
    overlapped: bool,
    entries: BTreeMap<String, Entry>,
    excluded_path_hashes: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckpointChange {
    pub path: String,
    pub operation: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckpointPreview {
    pub run_id: RunId,
    pub session_id: SessionId,
    pub fingerprint: String,
    pub changes: Vec<CheckpointChange>,
    pub excluded_entries: usize,
    pub already_reverted: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RevertJournal {
    fingerprint: String,
    completed: usize,
    finished: bool,
}

/// Shared OS lock lives for the entire Engine stream, including cancellation.
#[must_use]
pub struct CheckpointLease {
    store: WorkspaceCheckpointStore,
    _activity: File,
    run_id: RunId,
    session_id: SessionId,
    epoch: u64,
    overlapped: bool,
    pub unavailable: Option<String>,
}

impl WorkspaceCheckpointStore {
    pub fn new(workspace: &Workspace, directory: PathBuf) -> Self {
        Self {
            workspace: workspace.clone(),
            directory,
            identity: root::workspace_identity_digest(&workspace.root, workspace.kind.clone()),
        }
    }

    fn ensure(&self) -> Result<()> {
        if root::workspace_identity_digest(&self.workspace.root, self.workspace.kind.clone())
            != self.identity
        {
            return Err(CheckpointError::Conflict);
        }
        safe_directory(&self.directory)?;
        let directory = self.directory.canonicalize()?;
        let workspace = self.workspace.root.canonicalize()?;
        if directory.starts_with(&workspace) || workspace.starts_with(&directory) {
            return Err(CheckpointError::Unavailable(
                "storage must be outside workspace",
            ));
        }
        Ok(())
    }

    fn run_dir(&self, run_id: RunId) -> PathBuf {
        self.directory.join(run_id.to_string())
    }

    fn run_ids(&self) -> Result<Vec<RunId>> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(&self.directory)?.take(MAX_RUNS + 9) {
            let entry = entry?;
            if let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse().ok())
            {
                ids.push(id);
            }
        }
        if ids.len() > MAX_RUNS {
            return Err(CheckpointError::Unavailable("checkpoint catalog limit"));
        }
        ids.sort_by_key(ToString::to_string);
        Ok(ids)
    }

    pub fn list(&self) -> Result<Vec<RunId>> {
        self.ensure()?;
        let _catalog = exclusive_lock(&self.directory.join("catalog.lock"))?;
        self.run_ids()
    }

    /// Discard only snapshot data, never the run artifacts or workspace files.
    pub fn discard(&self, run: RunId, discard_incomplete: bool) -> Result<()> {
        self.ensure()?;
        let _catalog = exclusive_lock(&self.directory.join("catalog.lock"))?;
        let _idle = exclusive_lock(&self.directory.join("activity.lock"))?;
        self.discard_locked(run, discard_incomplete)
    }

    fn discard_locked(&self, run: RunId, discard_incomplete: bool) -> Result<()> {
        let directory = self.run_dir(run);
        let intent = self.directory.join(format!("discard-{run}.json"));
        let retry = intent.exists();
        let epoch: u64 = if retry {
            read_json(&intent)?
        } else {
            existing_directory(&directory)?;
            read_json(&directory.join("pending.json"))?
        };
        if !retry && !discard_incomplete {
            let _: Snapshot = read_json(&directory.join("after.json"))?;
            if directory.join("revert.json").exists() {
                let journal: RevertJournal = read_json(&directory.join("revert.json"))?;
                if !journal.finished {
                    return Err(CheckpointError::Interrupted);
                }
            }
        }
        let objects = directory.join("objects");
        let mut files = Vec::new();
        if directory.symlink_metadata().is_ok() {
            existing_directory(&directory)?;
            if objects.symlink_metadata().is_ok() {
                existing_directory(&objects)?;
                for entry in fs::read_dir(&objects)?.take(MAX_FILES * 2 + 1) {
                    let entry = entry?;
                    if !entry.file_name().to_str().is_some_and(valid_hash) {
                        return Err(CheckpointError::Conflict);
                    }
                    safe_regular(&entry.path())?;
                    files.push(entry.path());
                }
                if files.len() > MAX_FILES * 2 {
                    return Err(CheckpointError::Conflict);
                }
            }
            for entry in fs::read_dir(&directory)?.take(6) {
                let entry = entry?;
                if entry.file_name() == "objects" {
                    continue;
                }
                if !entry.file_name().to_str().is_some_and(|name| {
                    matches!(
                        name,
                        "before.json" | "after.json" | "pending.json" | "revert.json"
                    )
                }) {
                    return Err(CheckpointError::Conflict);
                }
                safe_regular(&entry.path())?;
                files.push(entry.path());
            }
        } else if !retry {
            return Err(CheckpointError::Conflict);
        }
        atomic_json(&intent, &epoch)?;
        for path in files {
            safe_regular(&path)?;
            fs::remove_file(path)?;
        }
        if objects.exists() {
            fs::remove_dir(objects)?;
        }
        if directory.exists() {
            fs::remove_dir(directory)?;
        }
        let acknowledged_path = self.directory.join("discarded-epoch.json");
        let previous: u64 = if acknowledged_path.exists() {
            read_json(&acknowledged_path)?
        } else {
            0
        };
        atomic_json(&acknowledged_path, &previous.max(epoch))?;
        fs::remove_file(intent)?;
        #[cfg(unix)]
        File::open(&self.directory)?.sync_all()?;
        Ok(())
    }

    pub fn begin(&self, run_id: RunId, session_id: SessionId) -> Result<CheckpointLease> {
        self.ensure()?;
        let _catalog = waiting_lock(&self.directory.join("catalog.lock"))?;
        let activity = regular_open(&self.directory.join("activity.lock"), true)?;
        let overlapped = match activity.try_lock_exclusive() {
            Ok(()) => {
                FileExt::unlock(&activity)?;
                false
            }
            Err(error) if lock_contended(&error) => true,
            Err(error) => return Err(error.into()),
        };
        FileExt::try_lock_shared(&activity).map_err(|_| CheckpointError::Busy)?;
        if self.run_dir(run_id).symlink_metadata().is_ok() {
            return Err(CheckpointError::Unavailable(
                "existing checkpoint was preserved",
            ));
        }
        let mut runs = self.run_ids()?;
        if runs.len() >= MAX_RUNS {
            runs.sort_by_key(ToString::to_string);
            let oldest = runs
                .into_iter()
                .find(|id| {
                    self.run_dir(*id).join("after.json").is_file()
                        && !self.run_dir(*id).join("revert.json").exists()
                })
                .ok_or(CheckpointError::Unavailable(
                    "checkpoint retention requires explicit discard",
                ))?;
            self.discard_locked(oldest, false)?;
        }
        let epoch_file = self.directory.join("epoch.json");
        let epoch: u64 = if epoch_file.exists() {
            read_json(&epoch_file)?
        } else {
            0
        };
        let epoch = epoch
            .checked_add(1)
            .ok_or(CheckpointError::Unavailable("epoch overflow"))?;
        atomic_json(&epoch_file, &epoch)?;
        let mut lease = CheckpointLease {
            store: self.clone(),
            _activity: activity,
            run_id,
            session_id,
            epoch,
            overlapped,
            unavailable: None,
        };
        safe_directory(&self.run_dir(run_id))?;
        safe_directory(&self.run_dir(run_id).join("objects"))?;
        atomic_json(&self.run_dir(run_id).join("pending.json"), &epoch)?;
        match self.capture(run_id, session_id, epoch, overlapped) {
            Ok(snapshot) => atomic_json(&self.run_dir(run_id).join("before.json"), &snapshot)?,
            Err(error) => lease.unavailable = Some(error.to_string()),
        }
        Ok(lease)
    }

    fn capture(
        &self,
        run_id: RunId,
        session_id: SessionId,
        epoch: u64,
        overlapped: bool,
    ) -> Result<Snapshot> {
        self.ensure()?;
        let root = self.workspace.root.canonicalize()?;
        let filter_root = root.clone();
        let walker = ignore::WalkBuilder::new(&root)
            .standard_filters(false)
            .follow_links(false)
            .filter_entry(move |entry| {
                entry
                    .path()
                    .strip_prefix(&filter_root)
                    .ok()
                    .is_some_and(|relative| {
                        !excluded_path(&relative.to_string_lossy().replace('\\', "/"))
                    })
            })
            .build();
        let mut entries = BTreeMap::new();
        let mut excluded_path_hashes = BTreeSet::new();
        let mut total = 0_u64;
        for (scanned, entry) in walker.enumerate() {
            if scanned >= MAX_SCAN {
                return Err(CheckpointError::Unavailable("scan limit"));
            }
            let entry = entry.map_err(|_| CheckpointError::Unavailable("workspace scan failed"))?;
            if entry.path() == root {
                continue;
            }
            let path = entry
                .path()
                .strip_prefix(&root)
                .map_err(|_| CheckpointError::Conflict)?
                .to_str()
                .ok_or(CheckpointError::Unavailable("non-UTF8 path"))?
                .to_string();
            #[cfg(windows)]
            let path = path.replace('\\', "/");
            if contains_secret(&path) {
                excluded_path_hashes.insert(digest(path.as_bytes()));
                continue;
            }
            validate_relative(&path)?;
            let metadata = fs::symlink_metadata(entry.path())?;
            let value = if boundary::is_symlink_or_reparse(&metadata) {
                Entry::Excluded
            } else if metadata.is_dir() {
                Entry::Directory {
                    mode: mode(&metadata),
                }
            } else if metadata.is_file() {
                if metadata.len() > MAX_FILE_BYTES {
                    return Err(CheckpointError::Unavailable("file size limit"));
                }
                if safe_regular(entry.path()).is_err() {
                    Entry::Excluded
                } else {
                    let absolute = self.target(&path)?;
                    let bytes = read_bounded(&absolute, MAX_FILE_BYTES)?;
                    total = total.saturating_add(bytes.len() as u64);
                    if total > MAX_SNAPSHOT_BYTES {
                        return Err(CheckpointError::Unavailable("snapshot byte limit"));
                    }
                    if contains_secret_bytes(&bytes) {
                        Entry::Excluded
                    } else {
                        let hash = digest(&bytes);
                        let object = self.run_dir(run_id).join("objects").join(&hash);
                        if object.exists() {
                            if read_bounded(&object, MAX_FILE_BYTES)? != bytes {
                                return Err(CheckpointError::Conflict);
                            }
                        } else {
                            atomic_bytes(&object, &bytes)?;
                        }
                        Entry::File {
                            hash,
                            bytes: bytes.len() as u64,
                            mode: mode(&metadata),
                        }
                    }
                }
            } else {
                Entry::Excluded
            };
            entries.insert(path, value);
            if entries.len() > MAX_FILES {
                return Err(CheckpointError::Unavailable("entry limit"));
            }
        }
        Ok(Snapshot {
            version: 1,
            run_id,
            session_id,
            identity: self.identity.clone(),
            epoch,
            overlapped,
            entries,
            excluded_path_hashes,
        })
    }

    fn load_pair(&self, run_id: RunId) -> Result<(Snapshot, Snapshot)> {
        self.ensure()?;
        let before: Snapshot = read_json(&self.run_dir(run_id).join("before.json"))?;
        let after: Snapshot = read_json(&self.run_dir(run_id).join("after.json"))?;
        for snapshot in [&before, &after] {
            if snapshot.version != 1
                || snapshot.run_id != run_id
                || snapshot.identity != self.identity
                || snapshot.overlapped
                || snapshot.entries.len() > MAX_FILES
                || snapshot.excluded_path_hashes.len() > MAX_SCAN
                || snapshot
                    .excluded_path_hashes
                    .iter()
                    .any(|hash| !valid_hash(hash))
            {
                return Err(CheckpointError::Unavailable(
                    "checkpoint is incomplete, overlapping or foreign",
                ));
            }
            for (path, entry) in &snapshot.entries {
                validate_relative(path)?;
                if let Entry::File { hash, bytes, .. } = entry
                    && (!valid_hash(hash) || *bytes > MAX_FILE_BYTES)
                {
                    return Err(CheckpointError::Unavailable("invalid object metadata"));
                }
            }
        }
        if before.session_id != after.session_id || before.epoch != after.epoch {
            return Err(CheckpointError::Conflict);
        }
        Ok((before, after))
    }

    pub fn preview(&self, run_id: RunId) -> Result<CheckpointPreview> {
        self.ensure()?;
        let _catalog = exclusive_lock(&self.directory.join("catalog.lock"))?;
        let _idle = exclusive_lock(&self.directory.join("activity.lock"))?;
        self.verify_complete_history()?;
        let (before, after) = self.load_pair(run_id)?;
        self.preview_pair(&before, &after)
    }

    fn preview_pair(&self, before: &Snapshot, after: &Snapshot) -> Result<CheckpointPreview> {
        let fingerprint = digest(
            &serde_json::to_vec(&(before, after))
                .map_err(|_| CheckpointError::Unavailable("invalid manifest"))?,
        );
        let journal_path = self.run_dir(before.run_id).join("revert.json");
        let already_reverted = if journal_path.exists() {
            let journal: RevertJournal = read_json(&journal_path)?;
            if journal.fingerprint != fingerprint || !journal.finished {
                return Err(CheckpointError::Interrupted);
            }
            true
        } else {
            false
        };
        let changes = changed_paths(before, after)
            .into_iter()
            .map(|path| {
                let operation = match (before.entries.get(&path), after.entries.get(&path)) {
                    (None, _) => "remove_created",
                    (_, None) => "restore_deleted",
                    _ => "restore_updated",
                };
                CheckpointChange {
                    path,
                    operation: operation.into(),
                }
            })
            .collect();
        Ok(CheckpointPreview {
            run_id: before.run_id,
            session_id: before.session_id,
            fingerprint,
            changes,
            excluded_entries: before
                .entries
                .values()
                .chain(after.entries.values())
                .filter(|entry| matches!(entry, Entry::Excluded))
                .count(),
            already_reverted,
        })
    }

    pub fn revert(&self, run_id: RunId, expected: &str) -> Result<CheckpointPreview> {
        self.ensure()?;
        let _catalog = exclusive_lock(&self.directory.join("catalog.lock"))?;
        let _idle = exclusive_lock(&self.directory.join("activity.lock"))?;
        self.verify_complete_history()?;
        let (before, after) = self.load_pair(run_id)?;
        let preview = self.preview_pair(&before, &after)?;
        if preview.fingerprint != expected {
            return Err(CheckpointError::Conflict);
        }
        if preview.already_reverted {
            return Ok(preview);
        }
        let paths: Vec<_> = preview.changes.iter().map(|c| c.path.clone()).collect();
        // Verify every target and every saved payload before changing anything.
        for path in &paths {
            self.verify_current(path, after.entries.get(path))?;
            if let Some(Entry::File { hash, bytes, .. }) = before.entries.get(path) {
                self.object(run_id, hash, *bytes)?;
            }
        }
        self.verify_removable_directories(&paths, &before, &after)?;
        let temporary_dirs = self.temporary_directory_modes(&paths, &before, &after)?;
        let journal_path = self.run_dir(run_id).join("revert.json");
        let mut journal = RevertJournal {
            fingerprint: preview.fingerprint.clone(),
            completed: 0,
            finished: false,
        };
        atomic_json(&journal_path, &journal)?;
        // Remove postimage files and empty directories deepest-first; then
        // recreate preimage directories/files shallowest-first. Never recurse.
        let mut removals = paths.clone();
        removals.sort_by_key(|path| std::cmp::Reverse(path.split('/').count()));
        let mut restores = paths;
        let mut directory_modes = Vec::new();
        restores.sort_by_key(|path| path.split('/').count());
        let result = (|| -> Result<()> {
            for (path, (current, _)) in &temporary_dirs {
                self.verify_current(path, Some(&Entry::Directory { mode: *current }))?;
                set_mode(&self.target(path)?, writable_directory_mode(*current))?;
                journal.completed += 1;
                atomic_json(&journal_path, &journal)?;
            }
            for path in removals {
                let old = before.entries.get(&path);
                let new = after.entries.get(&path);
                if new.is_some()
                    && old != new
                    && !matches!(
                        (old, new),
                        (Some(Entry::Directory { .. }), Some(Entry::Directory { .. }))
                    )
                {
                    let adjusted = temporary_dirs.get(&path).map(|(mode, _)| Entry::Directory {
                        mode: writable_directory_mode(*mode),
                    });
                    self.verify_current(&path, adjusted.as_ref().or(new))?;
                    let absolute = self.target(&path)?;
                    match new {
                        Some(Entry::File { .. }) => {
                            #[cfg(windows)]
                            set_mode(&absolute, 0)?;
                            fs::remove_file(absolute)?;
                        }
                        Some(Entry::Directory { .. }) => fs::remove_dir(absolute)?,
                        _ => {}
                    }
                    journal.completed += 1;
                    atomic_json(&journal_path, &journal)?;
                }
            }
            for path in restores {
                let absolute = self.target(&path)?;
                match before.entries.get(&path) {
                    Some(Entry::File { hash, bytes, mode }) => {
                        if absolute.exists() {
                            return Err(CheckpointError::Conflict);
                        }
                        let data = self.object(run_id, hash, *bytes)?;
                        create_new_bytes(&absolute, &data, *mode)?;
                    }
                    Some(Entry::Directory { mode }) => {
                        if !absolute.exists() {
                            fs::create_dir(&absolute)?;
                        }
                        directory_modes.push((absolute, *mode));
                    }
                    _ => continue,
                }
                journal.completed += 1;
                atomic_json(&journal_path, &journal)?;
            }
            for (path, (_, original)) in &temporary_dirs {
                if let Some(mode) = original {
                    directory_modes.push((self.target(path)?, *mode));
                }
            }
            directory_modes.sort_by_key(|(path, _)| path.components().count());
            directory_modes.dedup_by(|a, b| a.0 == b.0);
            for (path, mode) in directory_modes.into_iter().rev() {
                set_mode(&path, mode)?;
            }
            journal.finished = true;
            atomic_json(&journal_path, &journal)
        })();
        result.map_err(|_| CheckpointError::Interrupted)?;
        Ok(CheckpointPreview {
            already_reverted: true,
            ..preview
        })
    }

    fn target(&self, path: &str) -> Result<PathBuf> {
        validate_relative(path)?;
        boundary::resolve_workspace_write_path(&self.workspace.root, path)
            .map_err(|_| CheckpointError::Conflict)
    }
    fn verify_complete_history(&self) -> Result<()> {
        let epoch: u64 = read_json(&self.directory.join("epoch.json"))?;
        let mut latest = if self.directory.join("discarded-epoch.json").exists() {
            read_json(&self.directory.join("discarded-epoch.json"))?
        } else {
            0
        };
        for entry in fs::read_dir(&self.directory)?.take(MAX_RUNS + 8) {
            let entry = entry?;
            let Some(run_id) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<RunId>().ok())
            else {
                continue;
            };
            let after: Snapshot =
                read_json(&self.run_dir(run_id).join("after.json")).map_err(|_| {
                    CheckpointError::Unavailable(
                        "an unfinished turn requires inspection and checkpoint discard",
                    )
                })?;
            latest = latest.max(after.epoch);
        }
        if epoch != latest {
            return Err(CheckpointError::Unavailable(
                "a later turn has no complete checkpoint",
            ));
        }
        Ok(())
    }
    fn temporary_directory_modes(
        &self,
        paths: &[String],
        before: &Snapshot,
        after: &Snapshot,
    ) -> Result<BTreeMap<String, (u32, Option<u32>)>> {
        let mut directories = BTreeMap::new();
        for path in paths {
            let mut parent = Path::new(path).parent();
            while let Some(relative) = parent.filter(|parent| !parent.as_os_str().is_empty()) {
                let text = relative.to_string_lossy();
                if let Some(Entry::Directory { mode }) = after.entries.get(text.as_ref()) {
                    self.verify_current(&text, after.entries.get(text.as_ref()))?;
                    if writable_directory_mode(*mode) != *mode {
                        let original = match before.entries.get(text.as_ref()) {
                            Some(Entry::Directory { mode }) => Some(*mode),
                            _ => None,
                        };
                        directories.insert(text.into_owned(), (*mode, original));
                    }
                }
                parent = relative.parent();
            }
        }
        #[cfg(unix)]
        if mode(&fs::metadata(&self.workspace.root)?) & 0o300 != 0o300 {
            return Err(CheckpointError::Conflict);
        }
        Ok(directories)
    }

    fn verify_removable_directories(
        &self,
        paths: &[String],
        before: &Snapshot,
        after: &Snapshot,
    ) -> Result<()> {
        let removals: BTreeSet<_> = paths.iter().collect();
        for path in paths {
            if !matches!(after.entries.get(path), Some(Entry::Directory { .. }))
                || matches!(before.entries.get(path), Some(Entry::Directory { .. }))
            {
                continue;
            }
            for child in fs::read_dir(self.target(path)?)?.take(MAX_SCAN + 1) {
                let child = child?;
                let name = child.file_name();
                let name = name.to_str().ok_or(CheckpointError::Conflict)?;
                let relative = format!("{path}/{name}");
                if !removals.contains(&relative) {
                    return Err(CheckpointError::Conflict);
                }
            }
        }
        Ok(())
    }
    fn verify_current(&self, path: &str, expected: Option<&Entry>) -> Result<()> {
        self.ensure()?;
        if expected.is_none() {
            validate_relative(path)?;
            let mut current = self.workspace.root.clone();
            for part in Path::new(path).components() {
                current.push(part);
                match fs::symlink_metadata(&current) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                    Ok(metadata) if boundary::is_symlink_or_reparse(&metadata) => {
                        return Err(CheckpointError::Conflict);
                    }
                    Ok(metadata)
                        if metadata.is_file() && current != self.workspace.root.join(path) =>
                    {
                        return Ok(());
                    }
                    Ok(_) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            return Err(CheckpointError::Conflict);
        }
        let absolute = self.target(path)?;
        let metadata = match fs::symlink_metadata(&absolute) {
            Ok(value) => Some(value),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let matched = match (metadata, expected) {
            (None, None) => true,
            (
                Some(metadata),
                Some(Entry::Directory {
                    mode: expected_mode,
                }),
            ) => {
                metadata.is_dir()
                    && !boundary::is_symlink_or_reparse(&metadata)
                    && mode(&metadata) == *expected_mode
            }
            (
                Some(metadata),
                Some(Entry::File {
                    hash,
                    bytes,
                    mode: expected_mode,
                }),
            ) => {
                metadata.len() == *bytes
                    && mode(&metadata) == *expected_mode
                    && digest(&read_bounded(&absolute, MAX_FILE_BYTES)?) == *hash
            }
            _ => false,
        };
        if matched {
            Ok(())
        } else {
            Err(CheckpointError::Conflict)
        }
    }
    fn object(&self, run_id: RunId, hash: &str, expected: u64) -> Result<Vec<u8>> {
        let bytes = read_bounded(
            &self.run_dir(run_id).join("objects").join(hash),
            MAX_FILE_BYTES,
        )?;
        if bytes.len() as u64 != expected || digest(&bytes) != hash || contains_secret_bytes(&bytes)
        {
            return Err(CheckpointError::Conflict);
        }
        Ok(bytes)
    }
}

impl CheckpointLease {
    pub fn finish(self) -> Result<()> {
        if self.unavailable.is_some() {
            return Err(CheckpointError::Unavailable("baseline unavailable"));
        }
        let _catalog = waiting_lock(&self.store.directory.join("catalog.lock"))?;
        let current: u64 = read_json(&self.store.directory.join("epoch.json"))?;
        let after = self.store.capture(
            self.run_id,
            self.session_id,
            self.epoch,
            self.overlapped || current != self.epoch,
        )?;
        atomic_json(&self.store.run_dir(self.run_id).join("after.json"), &after)?;
        if after.overlapped {
            return Err(CheckpointError::Unavailable(
                "overlapping turns cannot be individually reverted",
            ));
        }
        Ok(())
    }
}

fn changed_paths(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    before
        .entries
        .keys()
        .chain(after.entries.keys())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter(|path| {
            let old = before.entries.get(*path);
            let new = after.entries.get(*path);
            old != new
                && !contains_secret(path)
                && !has_excluded_ancestor(path, before)
                && !has_excluded_ancestor(path, after)
                && !matches!(old, Some(Entry::Excluded))
                && !matches!(new, Some(Entry::Excluded))
        })
        .cloned()
        .collect()
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn contains_secret(text: &str) -> bool {
    rove_foundation::secrets::registry()
        .redact_text_with_count(text)
        .1
        > 0
}
fn contains_secret_bytes(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    if contains_secret(&text) {
        return true;
    }
    if let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(bytes) {
        return rove_foundation::secrets::registry().redact_json_value(&mut value) > 0;
    }
    false
}
fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn has_excluded_ancestor(path: &str, snapshot: &Snapshot) -> bool {
    let mut current = Some(Path::new(path));
    while let Some(path) = current {
        let text = path.to_string_lossy();
        if snapshot
            .excluded_path_hashes
            .contains(&digest(text.as_bytes()))
            || matches!(snapshot.entries.get(text.as_ref()), Some(Entry::Excluded))
        {
            return true;
        }
        current = path.parent();
    }
    false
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
fn existing_directory(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part);
        // A Windows verbatim drive prefix is not an inspectable directory
        // until RootDir has been joined (for example \?\C:\).
        if matches!(part, Component::Prefix(_)) {
            continue;
        }
        let metadata = fs::symlink_metadata(&current)?;
        if !metadata.is_dir() || boundary::is_symlink_or_reparse(&metadata) {
            return Err(CheckpointError::Conflict);
        }
    }
    Ok(())
}
fn excluded_path(path: &str) -> bool {
    environment::is_sensitive_traversal_path(path)
        || path
            .split('/')
            .any(|part| matches!(part, ".worktrees" | "node_modules" | "target" | ".next"))
}
fn validate_relative(path: &str) -> Result<()> {
    if path.is_empty()
        || path.len() > 4096
        || path.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        || path.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.ends_with(['.', ' '])
                || reserved_device_name(part)
        })
        || path.chars().any(char::is_control)
        || excluded_path(path)
        || Path::new(path)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(CheckpointError::Unavailable("invalid checkpoint path"));
    }
    Ok(())
}
fn safe_directory(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part);
        if matches!(part, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() && !boundary::is_symlink_or_reparse(&metadata) => {}
            Ok(_) => return Err(CheckpointError::Unavailable("linked storage directory")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
                set_mode(&current, 0o700)?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
fn safe_regular(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || boundary::is_symlink_or_reparse(&metadata) {
        return Err(CheckpointError::Conflict);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(CheckpointError::Conflict);
        }
    }
    #[cfg(windows)]
    {
        if winapi_util::file::information(&File::open(path)?)?.number_of_links() != 1 {
            return Err(CheckpointError::Conflict);
        }
    }
    Ok(())
}
fn regular_open(path: &Path, create: bool) -> Result<File> {
    existing_directory(path.parent().ok_or(CheckpointError::Conflict)?)?;
    if path.symlink_metadata().is_ok() {
        safe_regular(path)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .truncate(false)
        .open(path)?;
    safe_regular(path)?;
    Ok(file)
}
fn lock_contended(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || error.raw_os_error() == Some(fs2::lock_contended_error().raw_os_error().unwrap_or(-1))
}
fn exclusive_lock(path: &Path) -> Result<File> {
    let file = regular_open(path, true)?;
    file.try_lock_exclusive()
        .map_err(|_| CheckpointError::Busy)?;
    Ok(file)
}
fn waiting_lock(path: &Path) -> Result<File> {
    let file = regular_open(path, true)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(file),
            Err(error) if lock_contended(&error) => {
                if std::time::Instant::now() >= deadline {
                    return Err(CheckpointError::Busy);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => return Err(error.into()),
        }
    }
}
fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = regular_open(path, false)?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(CheckpointError::Unavailable("storage byte limit"));
    }
    Ok(bytes)
}
fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&read_bounded(path, MAX_MANIFEST_BYTES)?)
        .map_err(|_| CheckpointError::Unavailable("invalid checkpoint document"))
}
fn atomic_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| CheckpointError::Unavailable("invalid checkpoint document"))?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(CheckpointError::Unavailable("manifest byte limit"));
    }
    atomic_bytes(path, &bytes)
}
fn atomic_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or(CheckpointError::Conflict)?;
    safe_directory(parent)?;
    if path.symlink_metadata().is_ok() {
        safe_regular(path)?;
    }
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}
fn create_new_bytes(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().ok_or(CheckpointError::Conflict)?;
    existing_directory(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    set_mode(temp.path(), mode)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path).map_err(|error| error.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}
fn writable_directory_mode(mode: u32) -> u32 {
    #[cfg(unix)]
    {
        mode | 0o700
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        0
    }
}
fn mode(metadata: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        u32::from(metadata.permissions().readonly())
    }
}
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))?;
    }
    #[cfg(not(unix))]
    {
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_readonly(mode == 1);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        storage: PathBuf,
        store: WorkspaceCheckpointStore,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("workspace");
            fs::create_dir(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let storage = temp.path().canonicalize().unwrap().join("checkpoints");
            let workspace = Workspace::open_folder(&root).unwrap();
            let store = WorkspaceCheckpointStore::new(&workspace, storage.clone());
            Self {
                _temp: temp,
                root,
                storage,
                store,
            }
        }
        fn write(&self, path: &str, bytes: &str) {
            fs::write(self.root.join(path), bytes).unwrap();
        }
        fn start(&self) -> (RunId, CheckpointLease) {
            let run = RunId::new();
            (run, self.store.begin(run, SessionId::new()).unwrap())
        }
    }

    #[test]
    fn restart_reverts_shell_style_create_update_delete_and_move_without_touching_other_files() {
        let f = Fixture::new();
        f.write("update.txt", "before");
        f.write("delete.txt", "deleted content");
        f.write("move.txt", "moved content");
        f.write("unchanged.txt", "keep");
        let (run, lease) = f.start();
        f.write("update.txt", "after");
        fs::remove_file(f.root.join("delete.txt")).unwrap();
        fs::create_dir(f.root.join("new-dir")).unwrap();
        fs::rename(f.root.join("move.txt"), f.root.join("new-dir/moved.txt")).unwrap();
        f.write("created.txt", "new");
        lease.finish().unwrap();
        f.write("unrelated.txt", "later human file");
        let restarted = WorkspaceCheckpointStore::new(
            &Workspace::open_folder(&f.root).unwrap(),
            f.storage.clone(),
        );
        let preview = restarted.preview(run).unwrap();
        assert_eq!(preview.changes.len(), 6);
        let applied = restarted.revert(run, &preview.fingerprint).unwrap();
        assert!(applied.already_reverted);
        assert_eq!(
            fs::read_to_string(f.root.join("update.txt")).unwrap(),
            "before"
        );
        assert_eq!(
            fs::read_to_string(f.root.join("delete.txt")).unwrap(),
            "deleted content"
        );
        assert_eq!(
            fs::read_to_string(f.root.join("move.txt")).unwrap(),
            "moved content"
        );
        assert_eq!(
            fs::read_to_string(f.root.join("unchanged.txt")).unwrap(),
            "keep"
        );
        assert_eq!(
            fs::read_to_string(f.root.join("unrelated.txt")).unwrap(),
            "later human file"
        );
        assert!(!f.root.join("new-dir").exists());
        assert!(!f.root.join("created.txt").exists());
        f.write("update.txt", "another edit");
        assert!(
            restarted
                .revert(run, &preview.fingerprint)
                .unwrap()
                .already_reverted
        );
        assert_eq!(
            fs::read_to_string(f.root.join("update.txt")).unwrap(),
            "another edit"
        );
    }

    #[test]
    fn postimage_conflict_and_wrong_fingerprint_prevent_all_writes() {
        let f = Fixture::new();
        f.write("a", "before");
        f.write("b", "before");
        let (run, lease) = f.start();
        f.write("a", "after");
        f.write("b", "after");
        lease.finish().unwrap();
        let preview = f.store.preview(run).unwrap();
        assert!(matches!(
            f.store.revert(run, "incorrect"),
            Err(CheckpointError::Conflict)
        ));
        f.write("b", "human edit");
        assert!(matches!(
            f.store.revert(run, &preview.fingerprint),
            Err(CheckpointError::Conflict)
        ));
        assert_eq!(fs::read_to_string(f.root.join("a")).unwrap(), "after");
        assert!(!f.store.run_dir(run).join("revert.json").exists());
    }

    #[test]
    fn ignored_and_sensitive_children_refuse_directory_removal_before_any_writes() {
        let f = Fixture::new();
        f.write("a", "before");
        let (run, lease) = f.start();
        f.write("a", "after");
        fs::create_dir(f.root.join("created")).unwrap();
        f.write("created/ordinary", "new");
        f.write("created/.env", "excluded");
        lease.finish().unwrap();
        let preview = f.store.preview(run).unwrap();
        assert!(matches!(
            f.store.revert(run, &preview.fingerprint),
            Err(CheckpointError::Conflict)
        ));
        assert_eq!(fs::read_to_string(f.root.join("a")).unwrap(), "after");
        assert!(f.root.join("created/ordinary").exists());
    }

    #[test]
    fn gitignore_changes_never_turn_existing_files_into_created_files() {
        let f = Fixture::new();
        f.write(".gitignore", "keep\n");
        f.write("keep", "keep");
        let (run, lease) = f.start();
        f.write(".gitignore", "");
        lease.finish().unwrap();
        let preview = f.store.preview(run).unwrap();
        f.store.revert(run, &preview.fingerprint).unwrap();
        assert_eq!(fs::read_to_string(f.root.join("keep")).unwrap(), "keep");
    }

    #[test]
    fn active_overlap_and_unfinished_turns_refuse_rollback() {
        let f = Fixture::new();
        let (run, lease) = f.start();
        assert!(matches!(f.store.preview(run), Err(CheckpointError::Busy)));
        let (second, other) = f.start();
        assert!(lease.finish().is_err());
        assert!(other.finish().is_err());
        assert!(f.store.preview(run).is_err());
        assert!(f.store.preview(second).is_err());
        let (third, lease) = f.start();
        lease.finish().unwrap();
        assert!(f.store.preview(third).is_ok());
        let (_, unfinished) = f.start();
        drop(unfinished);
        assert!(f.store.preview(third).is_err());
    }

    #[test]
    fn corrupt_objects_and_interrupted_journal_never_replay() {
        let f = Fixture::new();
        f.write("file", "before");
        let (run, lease) = f.start();
        f.write("file", "after");
        lease.finish().unwrap();
        let preview = f.store.preview(run).unwrap();
        let object = f.store.run_dir(run).join("objects").join(digest(b"before"));
        fs::write(&object, "tampered").unwrap();
        assert!(f.store.revert(run, &preview.fingerprint).is_err());
        assert_eq!(fs::read_to_string(f.root.join("file")).unwrap(), "after");
        atomic_json(
            &f.store.run_dir(run).join("revert.json"),
            &RevertJournal {
                fingerprint: preview.fingerprint.clone(),
                completed: 1,
                finished: false,
            },
        )
        .unwrap();
        fs::write(&object, "before").unwrap();
        assert!(matches!(
            f.store.revert(run, &preview.fingerprint),
            Err(CheckpointError::Interrupted)
        ));
    }

    #[test]
    fn secrets_are_excluded_without_persisting_values_or_secret_paths() {
        let f = Fixture::new();
        let secret = format!("checkpoint-secret-{}", RunId::new());
        rove_foundation::secrets::registry().register_value(&secret);
        f.write("private.txt", &secret);
        f.write(&secret, "content");
        f.write(".env", "unregistered credential");
        let (run, lease) = f.start();
        f.write("private.txt", "now public");
        lease.finish().unwrap();
        let preview = f.store.preview(run).unwrap();
        assert!(preview.changes.is_empty());
        for name in ["before.json", "after.json"] {
            let manifest = fs::read_to_string(f.store.run_dir(run).join(name)).unwrap();
            assert!(!manifest.contains(&secret));
            assert!(!manifest.contains("unregistered credential"));
        }
        assert!(
            !f.store
                .run_dir(run)
                .join("objects")
                .join(digest(secret.as_bytes()))
                .exists()
        );
    }

    #[test]
    fn portable_paths_and_oversized_files_fail_closed() {
        for path in [
            "../outside",
            "/outside",
            "a//b",
            "a/./b",
            "CON",
            "x/NUL.txt",
            "file.",
            "file ",
            "a:b",
            "a\\b",
            ".env",
        ] {
            assert!(validate_relative(path).is_err(), "{path}");
        }
        let f = Fixture::new();
        let file = File::create(f.root.join("large")).unwrap();
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        let (_, lease) = f.start();
        assert!(lease.unavailable.is_some());
    }

    #[test]
    fn replaced_workspace_and_linked_workspace_files_are_rejected() {
        let f = Fixture::new();
        f.write("file", "before");
        let (run, lease) = f.start();
        f.write("file", "after");
        lease.finish().unwrap();
        let preview = f.store.preview(run).unwrap();
        let moved = f.root.with_extension("old");
        fs::rename(&f.root, &moved).unwrap();
        fs::create_dir(&f.root).unwrap();
        f.write("file", "after");
        assert!(f.store.revert(run, &preview.fingerprint).is_err());
    }

    #[test]
    fn directory_file_replacement_is_reversible() {
        let f = Fixture::new();
        fs::create_dir(f.root.join("dir")).unwrap();
        f.write("dir/file", "before");
        let (run, lease) = f.start();
        fs::remove_file(f.root.join("dir/file")).unwrap();
        fs::remove_dir(f.root.join("dir")).unwrap();
        f.write("dir", "replacement file");
        lease.finish().unwrap();
        let preview = f.store.preview(run).unwrap();
        f.store.revert(run, &preview.fingerprint).unwrap();
        assert_eq!(
            fs::read_to_string(f.root.join("dir/file")).unwrap(),
            "before"
        );
    }

    #[cfg(unix)]
    #[test]
    fn directory_permissions_are_restored_after_descendants() {
        let f = Fixture::new();
        fs::create_dir(f.root.join("dir")).unwrap();
        f.write("dir/file", "before");
        set_mode(&f.root.join("dir"), 0o555).unwrap();
        let (run, lease) = f.start();
        set_mode(&f.root.join("dir"), 0o755).unwrap();
        fs::remove_file(f.root.join("dir/file")).unwrap();
        fs::remove_dir(f.root.join("dir")).unwrap();
        lease.finish().unwrap();
        let preview = f.store.preview(run).unwrap();
        f.store.revert(run, &preview.fingerprint).unwrap();
        assert_eq!(
            fs::read_to_string(f.root.join("dir/file")).unwrap(),
            "before"
        );
        assert_eq!(mode(&fs::metadata(f.root.join("dir")).unwrap()), 0o555);
        set_mode(&f.root.join("dir"), 0o755).unwrap();
    }

    #[test]
    fn encoded_and_declared_json_credentials_are_not_saved() {
        let f = Fixture::new();
        let secret = format!("checkpoint-json-{}", RunId::new());
        rove_foundation::secrets::registry().register_value(&secret);
        let escaped: String = secret
            .chars()
            .map(|c| format!("\\u{:04x}", c as u32))
            .collect();
        f.write("encoded.json", &format!("{{\"value\":\"{escaped}\"}}"));
        f.write("declared.json", "{\"api_key\":\"unregistered credential\"}");
        let (run, lease) = f.start();
        lease.finish().unwrap();
        assert!(f.store.preview(run).unwrap().changes.is_empty());
        assert_eq!(
            fs::read_dir(f.store.run_dir(run).join("objects"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn bounded_retention_and_explicit_incomplete_discard_preserve_workspace() {
        let f = Fixture::new();
        f.write("keep", "original");
        let (oldest, lease) = f.start();
        lease.finish().unwrap();
        for _ in 0..MAX_RUNS {
            let (_, lease) = f.start();
            lease.finish().unwrap();
        }
        assert_eq!(f.store.list().unwrap().len(), MAX_RUNS);
        assert!(!f.store.run_dir(oldest).exists());
        let (incomplete, lease) = f.start();
        drop(lease);
        assert!(f.store.discard(incomplete, false).is_err());
        f.store.discard(incomplete, true).unwrap();
        let latest = *f.store.list().unwrap().last().unwrap();
        assert!(f.store.preview(latest).is_ok());
        assert_eq!(fs::read_to_string(f.root.join("keep")).unwrap(), "original");
    }

    #[cfg(unix)]
    #[test]
    fn current_readonly_directory_can_restore_children_before_final_mode() {
        let f = Fixture::new();
        fs::create_dir(f.root.join("dir")).unwrap();
        f.write("dir/file", "before");
        set_mode(&f.root.join("dir"), 0o755).unwrap();
        let (run, lease) = f.start();
        f.write("dir/file", "after");
        set_mode(&f.root.join("dir"), 0o555).unwrap();
        lease.finish().unwrap();
        let preview = f.store.preview(run).unwrap();
        f.store.revert(run, &preview.fingerprint).unwrap();
        assert_eq!(
            fs::read_to_string(f.root.join("dir/file")).unwrap(),
            "before"
        );
        assert_eq!(mode(&fs::metadata(f.root.join("dir")).unwrap()), 0o755);
    }

    #[test]
    fn discard_resumes_after_missing_manifest_or_removed_directory() {
        let f = Fixture::new();
        f.write("keep", "unchanged");
        let (run, lease) = f.start();
        lease.finish().unwrap();
        let epoch: u64 = read_json(&f.store.run_dir(run).join("pending.json")).unwrap();
        let intent = f.storage.join(format!("discard-{run}.json"));
        atomic_json(&intent, &epoch).unwrap();
        fs::remove_file(f.store.run_dir(run).join("pending.json")).unwrap();
        f.store.discard(run, false).unwrap();
        assert!(!f.store.run_dir(run).exists());
        assert!(!intent.exists());
        atomic_json(&intent, &epoch).unwrap();
        f.store.discard(run, false).unwrap();
        assert!(!intent.exists());
        assert_eq!(
            fs::read_to_string(f.root.join("keep")).unwrap(),
            "unchanged"
        );
    }

    #[cfg(unix)]
    #[test]
    fn literal_backslash_names_cannot_alias_directory_entries() {
        let f = Fixture::new();
        fs::create_dir(f.root.join("dir")).unwrap();
        f.write("dir/file", "nested");
        f.write("dir\\file", "literal");
        let (_, lease) = f.start();
        assert!(lease.unavailable.is_some());
    }

    #[cfg(windows)]
    #[test]
    fn current_readonly_file_is_restored_with_original_mode() {
        let f = Fixture::new();
        f.write("file", "before");
        let (run, lease) = f.start();
        f.write("file", "after");
        set_mode(&f.root.join("file"), 1).unwrap();
        lease.finish().unwrap();
        let preview = f.store.preview(run).unwrap();
        f.store.revert(run, &preview.fingerprint).unwrap();
        assert_eq!(fs::read_to_string(f.root.join("file")).unwrap(), "before");
        assert_eq!(mode(&fs::metadata(f.root.join("file")).unwrap()), 0);
    }

    #[test]
    fn hardlinks_never_become_restoration_targets() {
        let f = Fixture::new();
        f.write("file", "before");
        let (run, lease) = f.start();
        f.write("file", "after");
        lease.finish().unwrap();
        let preview = f.store.preview(run).unwrap();
        fs::hard_link(f.root.join("file"), f.root.join("alias")).unwrap();
        assert!(f.store.revert(run, &preview.fingerprint).is_err());
        assert_eq!(fs::read_to_string(f.root.join("alias")).unwrap(), "after");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_objects_and_workspace_ancestors_are_rejected() {
        let f = Fixture::new();
        fs::create_dir(f.root.join("dir")).unwrap();
        f.write("dir/file", "before");
        let (run, lease) = f.start();
        f.write("dir/file", "after");
        lease.finish().unwrap();
        let preview = f.store.preview(run).unwrap();
        let outside = f.root.with_extension("outside");
        fs::rename(f.root.join("dir"), &outside).unwrap();
        std::os::unix::fs::symlink(&outside, f.root.join("dir")).unwrap();
        assert!(f.store.revert(run, &preview.fingerprint).is_err());
        fs::remove_file(f.root.join("dir")).unwrap();
        fs::rename(&outside, f.root.join("dir")).unwrap();
        let objects = f.store.run_dir(run).join("objects");
        let moved = objects.with_extension("moved");
        fs::rename(&objects, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &objects).unwrap();
        assert!(f.store.revert(run, &preview.fingerprint).is_err());
    }
}
