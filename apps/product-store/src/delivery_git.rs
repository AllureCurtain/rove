//! Bounded local-Git primitives for isolated product worktrees.
//!
//! Git is invoked without a shell and with fixed argument boundaries. Preview
//! uses a temporary index, so reading a change never mutates either the
//! session's or the operator's index. Merge publication is deliberately split
//! into prepare/publish/recover phases for crash-safe API orchestration.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::ProductStoreError;
use crate::delivery::{
    DeliveryChangedFile, DeliveryOriginChange, MAX_DELIVERY_DIFF_BYTES, contains_delivery_secret,
    delivery_conflict, delivery_invalid,
};

const GIT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_GIT_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_PREVIEW_FILES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitPreviewCapture {
    pub target_commit: String,
    pub worktree_head: String,
    pub source_tree: String,
    pub fingerprint: String,
    pub files: Vec<DeliveryChangedFile>,
    pub diff: String,
    pub diff_truncated: bool,
    pub origin_changes: Vec<DeliveryOriginChange>,
    pub merge_blockers: Vec<DeliveryOriginChange>,
    pub conflict_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitMergePreparation {
    pub target_previous: String,
    pub source_commit: String,
    pub merge_commit: String,
    pub changed_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitMergePrepareOutcome {
    NoChange,
    Ready(GitMergePreparation),
    Conflict(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitPublishOutcome {
    Delivered,
    TargetDiverged,
    NeedsReview(String),
}

#[derive(Debug, Clone)]
pub struct GitMergeRequest<'a> {
    pub origin: &'a Path,
    pub worktree: &'a Path,
    pub integration: &'a Path,
    pub scratch: &'a Path,
    pub target_branch: &'a str,
    pub base_commit: &'a str,
    pub expected_target: &'a str,
    pub expected_source_tree: &'a str,
}

#[derive(Debug)]
struct GitOutput {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn delivery_git_error(message: impl Into<String>) -> ProductStoreError {
    delivery_conflict(message)
}

fn redact(bytes: &[u8]) -> String {
    let value = rove_foundation::secrets::registry().redact_text(&String::from_utf8_lossy(bytes));
    rove_foundation::secret_patterns::redact_secret_patterns(value).0
}

fn sanitize_git_stderr(bytes: &[u8]) -> String {
    redact(bytes).chars().take(2_000).collect()
}

fn read_pipe(mut pipe: impl Read, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    // Continue draining the pipe so a large diff cannot deadlock the child.
    std::io::copy(&mut pipe, &mut std::io::sink())?;
    Ok(bytes)
}

fn run_git_env<I, S>(
    cwd: &Path,
    args: I,
    environment: &[(&str, &std::ffi::OsStr)],
) -> Result<GitOutput, ProductStoreError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    command
        .arg("--no-replace-objects")
        .args(["-c", "commit.gpgSign=false", "-c", "merge.autoStash=false"])
        .args([
            "-c",
            "submodule.recurse=false",
            "-c",
            "protocol.allow=never",
        ])
        .arg("-c")
        .arg(if cfg!(windows) {
            "core.hooksPath=NUL"
        } else {
            "core.hooksPath=/dev/null"
        })
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("safe.bareRepository=explicit")
        .arg("-c")
        .arg("gc.auto=0")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("LC_ALL", "C");
    for (name, value) in environment {
        command.env(name, value);
    }
    let mut child = command
        .spawn()
        .map_err(|error| delivery_git_error(format!("failed to start local Git: {error}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| delivery_git_error("local Git stdout is unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| delivery_git_error("local Git stderr is unavailable"))?;
    let stdout_task = thread::spawn(move || read_pipe(stdout, MAX_GIT_OUTPUT_BYTES));
    let stderr_task = thread::spawn(move || read_pipe(stderr, 64 * 1024));
    let deadline = Instant::now() + GIT_TIMEOUT;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| delivery_git_error(format!("failed to wait for Git: {error}")))?
        {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_task.join();
            let _ = stderr_task.join();
            return Err(delivery_git_error("local Git operation timed out"));
        }
        thread::sleep(Duration::from_millis(10));
    };
    let stdout = stdout_task
        .join()
        .map_err(|_| delivery_git_error("Git stdout reader failed"))?
        .map_err(|error| delivery_git_error(format!("Git stdout read failed: {error}")))?;
    let stderr = stderr_task
        .join()
        .map_err(|_| delivery_git_error("Git stderr reader failed"))?
        .map_err(|error| delivery_git_error(format!("Git stderr read failed: {error}")))?;
    if stdout.len() > MAX_GIT_OUTPUT_BYTES {
        return Err(delivery_git_error(
            "Git output exceeds the local delivery limit",
        ));
    }
    Ok(GitOutput {
        code: status.code(),
        stdout,
        stderr,
    })
}

fn git_bytes<I, S>(cwd: &Path, args: I) -> Result<Vec<u8>, ProductStoreError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    git_bytes_env(cwd, args, &[])
}

fn git_bytes_env<I, S>(
    cwd: &Path,
    args: I,
    environment: &[(&str, &std::ffi::OsStr)],
) -> Result<Vec<u8>, ProductStoreError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let output = run_git_env(cwd, args, environment)?;
    if output.code != Some(0) {
        return Err(delivery_git_error(format!(
            "Git operation failed: {}",
            sanitize_git_stderr(&output.stderr)
        )));
    }
    Ok(output.stdout)
}

fn git_text<I, S>(cwd: &Path, args: I) -> Result<String, ProductStoreError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    git_text_env(cwd, args, &[])
}

fn git_text_env<I, S>(
    cwd: &Path,
    args: I,
    environment: &[(&str, &std::ffi::OsStr)],
) -> Result<String, ProductStoreError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let bytes = git_bytes_env(cwd, args, environment)?;
    Ok(utf8(&bytes)?.trim_end_matches(['\r', '\n']).to_string())
}

fn utf8(bytes: &[u8]) -> Result<&str, ProductStoreError> {
    std::str::from_utf8(bytes).map_err(|_| delivery_git_error("Git returned a non-UTF-8 path"))
}

fn nul_fields(bytes: &[u8]) -> Result<Vec<String>, ProductStoreError> {
    Ok(utf8(bytes)?
        .split_terminator('\0')
        .map(str::to_string)
        .collect())
}

fn validate_commit(value: &str) -> Result<(), ProductStoreError> {
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(delivery_invalid("invalid Git commit id"));
    }
    Ok(())
}

pub fn canonical_repository_root(origin: &Path) -> Result<PathBuf, ProductStoreError> {
    if fs::symlink_metadata(origin)
        .is_ok_and(|m| rove_foundation::boundary::is_symlink_or_reparse(&m))
    {
        return Err(delivery_invalid("workspace root must be a real directory"));
    }
    let canonical = origin
        .canonicalize()
        .map_err(|error| delivery_invalid(format!("origin repository is unavailable: {error}")))?;
    let root = PathBuf::from(git_text(&canonical, ["rev-parse", "--show-toplevel"])?);
    let root = root
        .canonicalize()
        .map_err(|error| delivery_invalid(format!("Git root is unavailable: {error}")))?;
    if root != canonical {
        return Err(delivery_invalid(
            "the registered workspace must be the local Git repository root",
        ));
    }
    // External drivers can run during add, checkout, or merge, outside the
    // session tool approval path. Reject repositories that require them.
    let drivers = run_git_env(
        &root,
        [
            "config",
            "--name-only",
            "--get-regexp",
            r"^(filter\..*\.(clean|smudge|process)|merge\..*\.driver)$",
        ],
        &[],
    )?;
    if drivers.code != Some(1) {
        return Err(delivery_invalid(
            "local delivery requires Git's built-in file and merge drivers",
        ));
    }
    Ok(root)
}

pub fn is_ignored(worktree: &Path, relative_path: &str) -> Result<bool, ProductStoreError> {
    let output = run_git_env(worktree, ["check-ignore", "-q", "--", relative_path], &[])?;
    match output.code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(delivery_git_error(sanitize_git_stderr(&output.stderr))),
    }
}

fn registered_checkouts(
    origin: &Path,
) -> Result<BTreeMap<PathBuf, Option<String>>, ProductStoreError> {
    let fields = nul_fields(&git_bytes(
        origin,
        ["worktree", "list", "--porcelain", "-z"],
    )?)?;
    let mut entries = BTreeMap::new();
    let mut root = None;
    for field in fields {
        if let Some(path) = field.strip_prefix("worktree ") {
            root = Some(PathBuf::from(path));
        } else if let Some(path) = root.as_ref() {
            if let Some(branch) = field.strip_prefix("branch refs/heads/") {
                entries.insert(path.clone(), Some(branch.to_string()));
            } else if field == "detached" {
                entries.insert(path.clone(), None);
            }
        }
    }
    Ok(entries)
}

fn verify_checkout(
    origin: &Path,
    checkout: &Path,
    branch: Option<&str>,
) -> Result<(), ProductStoreError> {
    let root = canonical_repository_root(checkout)?;
    let common_dir = |path: &Path| -> Result<PathBuf, ProductStoreError> {
        let dir = git_text(
            path,
            ["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        fs::canonicalize(dir).map_err(|_| delivery_conflict("Git common directory is unavailable"))
    };
    if root == origin
        || common_dir(origin)? != common_dir(&root)?
        || registered_checkouts(origin)?
            .get(&root)
            .map(Option::as_deref)
            != Some(branch)
        || current_branch(&root)?.as_deref() != branch
    {
        return Err(delivery_conflict(
            "Git checkout does not match its registered worktree and branch",
        ));
    }
    Ok(())
}

pub fn verify_isolated_worktree(
    origin: &Path,
    checkout: &Path,
    branch: &str,
) -> Result<(), ProductStoreError> {
    let origin = canonical_repository_root(origin)?;
    crate::delivery::validate_branch(branch)?;
    verify_checkout(&origin, checkout, Some(branch))
}

fn target_checked_out(origin: &Path, branch: &str) -> Result<bool, ProductStoreError> {
    if registered_checkouts(origin)?
        .iter()
        .any(|(path, name)| path != origin && name.as_deref() == Some(branch))
    {
        return Err(delivery_conflict(
            "target branch is checked out in a different worktree",
        ));
    }
    Ok(current_branch(origin)?.as_deref() == Some(branch))
}

fn metadata_path(repository: &Path, name: &str) -> Result<PathBuf, ProductStoreError> {
    let value = PathBuf::from(git_text(repository, ["rev-parse", "--git-path", name])?);
    Ok(if value.is_absolute() {
        value
    } else {
        repository.join(value)
    })
}

fn origin_has_active_git_operation(origin: &Path) -> Result<bool, ProductStoreError> {
    let git_dir = PathBuf::from(git_text(origin, ["rev-parse", "--absolute-git-dir"])?);
    Ok([
        "index.lock",
        "MERGE_HEAD",
        "rebase-merge",
        "rebase-apply",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "sequencer",
    ]
    .iter()
    .any(|name| git_dir.join(name).exists()))
}

pub fn target_commit(origin: &Path, target_branch: &str) -> Result<String, ProductStoreError> {
    crate::delivery::validate_branch(target_branch)?;
    let reference = format!("refs/heads/{target_branch}");
    let commit = git_text(origin, ["rev-parse", "--verify", &reference])?;
    validate_commit(&commit)?;
    Ok(commit)
}

pub fn worktree_head(worktree: &Path) -> Result<String, ProductStoreError> {
    let head = git_text(worktree, ["rev-parse", "--verify", "HEAD"])?;
    validate_commit(&head)?;
    Ok(head)
}

pub fn create_isolated_worktree(
    origin: &Path,
    worktree: &Path,
    private_branch: &str,
    target_branch: &str,
) -> Result<String, ProductStoreError> {
    let origin = canonical_repository_root(origin)?;
    crate::delivery::validate_branch(private_branch)?;
    let base = target_commit(&origin, target_branch)?;
    if worktree.as_os_str().is_empty() || !worktree.is_absolute() {
        return Err(delivery_invalid("worktree path must be absolute"));
    }
    if worktree.exists() {
        return Err(delivery_conflict("worktree path already exists"));
    }
    let parent = worktree
        .parent()
        .ok_or_else(|| delivery_invalid("worktree path has no parent"))?;
    fs::create_dir_all(parent)
        .map_err(|error| delivery_git_error(format!("cannot create worktree parent: {error}")))?;
    git_bytes(
        &origin,
        [
            std::ffi::OsString::from("worktree"),
            std::ffi::OsString::from("add"),
            std::ffi::OsString::from("-b"),
            std::ffi::OsString::from(private_branch),
            worktree.as_os_str().to_owned(),
            std::ffi::OsString::from(&base),
        ],
    )?;
    Ok(base)
}

pub fn remove_integration_worktree(
    origin: &Path,
    integration: &Path,
) -> Result<(), ProductStoreError> {
    let origin = canonical_repository_root(origin)?;
    remove_checkout(&origin, integration, None, true)
}

fn remove_checkout(
    origin: &Path,
    checkout: &Path,
    branch: Option<&str>,
    force: bool,
) -> Result<(), ProductStoreError> {
    match fs::symlink_metadata(checkout) {
        Ok(_) => verify_checkout(origin, checkout, branch)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let entries = registered_checkouts(origin)?;
            let Some(registered) = entries.get(checkout) else {
                return Ok(());
            };
            if registered.as_deref() != branch || checkout == origin {
                return Err(delivery_conflict(
                    "missing Git checkout has a different registration",
                ));
            }
        }
        Err(error) => {
            return Err(delivery_git_error(format!(
                "cannot inspect checkout: {error}"
            )));
        }
    }
    let mut args = vec![
        std::ffi::OsStr::new("worktree"),
        std::ffi::OsStr::new("remove"),
    ];
    if force {
        args.push(std::ffi::OsStr::new("--force"));
    }
    args.push(checkout.as_os_str());
    git_bytes(origin, args)?;
    Ok(())
}

pub fn remove_isolated_worktree(
    origin: &Path,
    worktree: &Path,
    private_branch: &str,
    force: bool,
) -> Result<(), ProductStoreError> {
    let origin = canonical_repository_root(origin)?;
    crate::delivery::validate_branch(private_branch)?;
    if !private_branch.starts_with("rove/") {
        return Err(delivery_invalid("only a managed branch can be removed"));
    }
    remove_checkout(&origin, worktree, Some(private_branch), force)?;
    let reference = format!("refs/heads/{private_branch}");
    let exists = run_git_env(
        &origin,
        ["show-ref", "--verify", "--quiet", &reference],
        &[],
    )?;
    match exists.code {
        Some(0) => {
            git_bytes(&origin, ["branch", "-D", "--", private_branch])?;
        }
        Some(1) => {}
        _ => return Err(delivery_git_error(sanitize_git_stderr(&exists.stderr))),
    }
    Ok(())
}

fn origin_changes(origin: &Path) -> Result<Vec<DeliveryOriginChange>, ProductStoreError> {
    changes_with_index(origin, &[])
}

fn changes_with_index(
    origin: &Path,
    environment: &[(&str, &std::ffi::OsStr)],
) -> Result<Vec<DeliveryOriginChange>, ProductStoreError> {
    let fields = nul_fields(&git_bytes_env(
        origin,
        [
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ],
        environment,
    )?)?;
    let mut changes = Vec::new();
    for entry in fields {
        if entry.len() < 4 {
            return Err(delivery_git_error("unrecognized Git status record"));
        }
        let status = &entry[..2];
        let path = entry[3..].to_string();
        if contains_delivery_secret(&path) {
            return Err(delivery_conflict("sensitive filename in Git status"));
        }
        let untracked = status == "??";
        changes.push(DeliveryOriginChange {
            path,
            staged: !untracked && !status.starts_with(' ') && !status.starts_with('?'),
            unstaged: !untracked && !status.ends_with(' ') && !status.ends_with('?'),
            untracked,
        });
    }
    changes.sort_by(|left, right| left.path.cmp(&right.path));
    changes.dedup_by(|left, right| left.path == right.path);
    Ok(changes)
}

struct TemporaryIndex(PathBuf);

impl Drop for TemporaryIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn temporary_index(scratch: &Path) -> Result<TemporaryIndex, ProductStoreError> {
    fs::create_dir_all(scratch).map_err(|error| {
        delivery_git_error(format!("cannot create Git scratch directory: {error}"))
    })?;
    let path = scratch.join(format!("index-{}", ulid::Ulid::new()));
    if path.exists() {
        return Err(delivery_git_error("temporary Git index already exists"));
    }
    Ok(TemporaryIndex(path))
}

fn check_delivery_path(path: &str) -> Result<(), ProductStoreError> {
    if rove_foundation::environment::is_sensitive_traversal_path(path)
        || path
            .split('/')
            .any(crate::attachment_paths::is_secret_filename)
        || contains_delivery_secret(path)
    {
        return Err(delivery_conflict(
            "sensitive paths cannot be included in a delivery",
        ));
    }
    Ok(())
}

fn stage_files(
    worktree: &Path,
    environment: &[(&str, &std::ffi::OsStr)],
) -> Result<(), ProductStoreError> {
    for change in changes_with_index(worktree, environment)? {
        if !(change.untracked && change.path.starts_with(".rove/")) {
            check_delivery_path(&change.path)?;
        }
    }
    git_bytes_env(
        worktree,
        ["add", "-A", "--", ".", ":(exclude,icase).rove"],
        environment,
    )?;
    Ok(())
}

pub fn source_tree(
    worktree: &Path,
    base_commit: &str,
    scratch: &Path,
) -> Result<String, ProductStoreError> {
    validate_commit(base_commit)?;
    let index = temporary_index(scratch)?;
    let environment = [("GIT_INDEX_FILE", index.0.as_os_str())];
    git_bytes_env(worktree, ["read-tree", base_commit], &environment)?;
    stage_files(worktree, &environment)?;
    let tree = git_text_env(worktree, ["write-tree"], &environment)?;
    validate_commit(&tree)?;
    for path in changed_paths_between(worktree, base_commit, &tree)? {
        check_delivery_path(&path)?;
    }
    Ok(tree)
}

fn current_branch(worktree: &Path) -> Result<Option<String>, ProductStoreError> {
    let output = run_git_env(worktree, ["symbolic-ref", "--quiet", "HEAD"], &[])?;
    match output.code {
        Some(0) => utf8(&output.stdout)?
            .trim_end()
            .strip_prefix("refs/heads/")
            .map(|branch| Some(branch.to_string()))
            .ok_or_else(|| delivery_conflict("checkout HEAD is not a local branch")),
        Some(1) => Ok(None),
        _ => Err(delivery_git_error(sanitize_git_stderr(&output.stderr))),
    }
}

pub fn changed_paths_between(
    origin: &Path,
    from: &str,
    to: &str,
) -> Result<Vec<String>, ProductStoreError> {
    validate_commit(from)?;
    validate_commit(to)?;
    nul_fields(&git_bytes(
        origin,
        [
            "diff",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--name-only",
            "-z",
            from,
            to,
            "--",
        ],
    )?)
}

fn conflict_files(worktree: &Path) -> Result<Vec<String>, ProductStoreError> {
    let paths = nul_fields(&git_bytes(
        worktree,
        ["diff", "--name-only", "--diff-filter=U", "-z"],
    )?)?;
    for path in &paths {
        check_delivery_path(path)?;
    }
    Ok(paths)
}

fn changed_files(
    worktree: &Path,
    base: &str,
    tree: &str,
) -> Result<(Vec<DeliveryChangedFile>, bool), ProductStoreError> {
    let statuses = nul_fields(&git_bytes(
        worktree,
        [
            "diff",
            "--name-status",
            "-z",
            "--find-renames",
            base,
            tree,
            "--",
        ],
    )?)?;
    let stats = nul_fields(&git_bytes(
        worktree,
        [
            "diff",
            "--numstat",
            "-z",
            "--find-renames",
            "--no-ext-diff",
            "--no-textconv",
            base,
            tree,
            "--",
        ],
    )?)?;
    let mut stat_by_path = BTreeMap::new();
    let mut index = 0;
    while index < stats.len() {
        let record = &stats[index];
        let mut parts = record.splitn(3, '\t');
        let additions = parts.next().unwrap_or("-");
        let deletions = parts.next().unwrap_or("-");
        let path = parts.next().unwrap_or_default();
        let path = if path.is_empty() {
            index += 2;
            stats.get(index).cloned().unwrap_or_default()
        } else {
            path.to_string()
        };
        stat_by_path.insert(
            path,
            (additions.parse::<u64>().ok(), deletions.parse::<u64>().ok()),
        );
        index += 1;
    }
    let mut files = Vec::new();
    let mut index = 0;
    let mut truncated = false;
    while index < statuses.len() {
        let status = statuses[index].clone();
        let rename = status.starts_with('R') || status.starts_with('C');
        if rename {
            index += 1;
        }
        let Some(path) = statuses.get(index + 1).cloned() else {
            break;
        };
        if files.len() < MAX_PREVIEW_FILES {
            let (additions, deletions) = stat_by_path.get(&path).copied().unwrap_or((None, None));
            files.push(DeliveryChangedFile {
                path,
                status,
                additions: additions.unwrap_or(0),
                deletions: deletions.unwrap_or(0),
                binary: additions.is_none() || deletions.is_none(),
            });
        } else {
            truncated = true;
        }
        index += 2;
    }
    Ok((files, truncated))
}

pub fn capture_preview(
    origin: &Path,
    worktree: &Path,
    scratch: &Path,
    target_branch: &str,
    base_commit: &str,
) -> Result<GitPreviewCapture, ProductStoreError> {
    let origin = canonical_repository_root(origin)?;
    let worktree = worktree
        .canonicalize()
        .map_err(|error| delivery_conflict(format!("isolated worktree is unavailable: {error}")))?;
    let target = target_commit(&origin, target_branch)?;
    let head = worktree_head(&worktree)?;
    let tree = source_tree(&worktree, base_commit, scratch)?;
    let (files, files_truncated) = changed_files(&worktree, base_commit, &tree)?;
    let diff_bytes = git_bytes(
        &worktree,
        [
            "diff",
            "--no-color",
            "--find-renames",
            "--no-ext-diff",
            "--no-textconv",
            base_commit,
            &tree,
            "--",
        ],
    )?;
    let diff_truncated = files_truncated || diff_bytes.len() > MAX_DELIVERY_DIFF_BYTES;
    let mut diff = redact(&diff_bytes);
    if diff.len() > MAX_DELIVERY_DIFF_BYTES {
        let mut boundary = MAX_DELIVERY_DIFF_BYTES;
        while !diff.is_char_boundary(boundary) {
            boundary -= 1;
        }
        diff.truncate(boundary);
    }
    let origin_changes = origin_changes(&origin)?;
    let delivery_paths = changed_paths_between(&origin, &target, &tree)?;
    let merge_blockers = if target_checked_out(&origin, target_branch)? {
        overlapping_changes(&origin, &origin_changes, &delivery_paths)?
    } else {
        Vec::new()
    };
    let conflicts = conflict_files(&worktree)?;
    let mut fingerprint = Sha256::new();
    for value in [
        base_commit,
        target.as_str(),
        head.as_str(),
        tree.as_str(),
        target_branch,
    ] {
        fingerprint.update(value.len().to_string());
        fingerprint.update(b":");
        fingerprint.update(value);
        fingerprint.update(b"\n");
    }
    for blocker in &merge_blockers {
        fingerprint.update(format!(
            "{}:{}:{}:{}\n",
            blocker.path, blocker.staged, blocker.unstaged, blocker.untracked
        ));
    }
    for conflict in &conflicts {
        fingerprint.update(format!("conflict:{conflict}\n"));
    }
    Ok(GitPreviewCapture {
        target_commit: target,
        worktree_head: head,
        source_tree: tree,
        fingerprint: format!("{:x}", fingerprint.finalize()),
        files,
        diff,
        diff_truncated,
        origin_changes,
        merge_blockers,
        conflict_files: conflicts,
    })
}

fn commit_all(worktree: &Path, message: &str) -> Result<String, ProductStoreError> {
    stage_files(worktree, &[])?;
    let staged = run_git_env(worktree, ["diff", "--cached", "--quiet"], &[])?;
    match staged.code {
        Some(0) if !metadata_path(worktree, "MERGE_HEAD")?.exists() => {}
        Some(0 | 1) => {
            git_bytes(
                worktree,
                [
                    "-c",
                    "user.name=ROVE Local Delivery",
                    "-c",
                    "user.email=rove-delivery@localhost",
                    "commit",
                    "-m",
                    message,
                ],
            )?;
        }
        _ => {
            return Err(delivery_git_error(format!(
                "cannot inspect isolated index: {}",
                sanitize_git_stderr(&staged.stderr)
            )));
        }
    }
    worktree_head(worktree)
}

fn conflict_markers_remain(worktree: &Path, paths: &[String]) -> Result<bool, ProductStoreError> {
    // Only infer a resolution for edited, ordinary text conflicts. Git can
    // leave a binary file or one side of a deletion with no conflict markers.
    let mut stages = BTreeMap::new();
    for record in nul_fields(&git_bytes(worktree, ["ls-files", "--unmerged", "-z"])?)? {
        let Some((metadata, path)) = record.split_once('\t') else {
            return Err(delivery_git_error("unrecognized Git conflict record"));
        };
        let mut fields = metadata.split_whitespace();
        if !matches!(fields.next(), Some("100644" | "100755")) {
            return Ok(true);
        }
        let stage = fields.nth(1);
        if matches!(stage, Some("2" | "3")) {
            *stages.entry(path.to_owned()).or_insert(0) += 1;
        }
    }
    for path in paths {
        if stages.get(path) != Some(&2) {
            return Ok(true);
        }
        let file = worktree.join(path);
        let Ok(metadata) = fs::symlink_metadata(&file) else {
            return Ok(true);
        };
        if !metadata.is_file()
            || metadata.len() > 1024 * 1024
            || rove_foundation::boundary::resolve_workspace_read_path_without_links(worktree, path)
                .is_err()
        {
            return Ok(true);
        }
        let mut bytes = Vec::new();
        fs::File::open(&file)
            .and_then(|file| file.take(1024 * 1024).read_to_end(&mut bytes))
            .map_err(|error| {
                delivery_git_error(format!("cannot inspect conflict resolution: {error}"))
            })?;
        if bytes.contains(&0)
            || std::str::from_utf8(&bytes).is_err()
            || bytes
                .windows(7)
                .any(|window| window == b"<<<<<<<" || window == b">>>>>>>")
        {
            return Ok(true);
        }
        if git_bytes(worktree, ["cat-file", "blob", &format!(":2:{path}")])? == bytes {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn synchronize_target(worktree: &Path, target: &str) -> Result<Vec<String>, ProductStoreError> {
    validate_commit(target)?;
    let conflicts = conflict_files(worktree)?;
    if !conflicts.is_empty() {
        if conflict_markers_remain(worktree, &conflicts)? {
            return Ok(conflicts);
        }
        stage_files(worktree, &[])?;
        if !conflict_files(worktree)?.is_empty() {
            return Ok(conflicts);
        }
    }
    let merge_in_progress =
        run_git_env(worktree, ["rev-parse", "-q", "--verify", "MERGE_HEAD"], &[])?;
    if merge_in_progress.code == Some(0) {
        commit_all(worktree, "ROVE: resolve target synchronization")?;
    } else {
        commit_all(worktree, "ROVE: checkpoint isolated session changes")?;
    }
    let output = run_git_env(
        worktree,
        [
            "-c",
            "user.name=ROVE Local Delivery",
            "-c",
            "user.email=rove-delivery@localhost",
            "merge",
            "--no-edit",
            target,
        ],
        &[],
    )?;
    if output.code == Some(0) {
        return Ok(Vec::new());
    }
    let conflicts = conflict_files(worktree)?;
    if conflicts.is_empty() {
        return Err(delivery_git_error(format!(
            "target synchronization failed: {}",
            sanitize_git_stderr(&output.stderr)
        )));
    }
    Ok(conflicts)
}

// A literal pathspec is essential here. A filename may itself contain a glob
// or start with Git's pathspec magic. Include ignored files in this query.
fn untracked_paths(origin: &Path, paths: &[String]) -> Result<Vec<String>, ProductStoreError> {
    let mut untracked = Vec::new();
    for chunk in paths.chunks(64) {
        let args = ["--literal-pathspecs", "ls-files", "--others", "-z", "--"];
        let bytes = git_bytes(
            origin,
            args.into_iter().chain(chunk.iter().map(String::as_str)),
        )?;
        untracked.extend(nul_fields(&bytes)?);
    }
    Ok(untracked)
}

fn overlapping_changes(
    origin: &Path,
    changes: &[DeliveryOriginChange],
    paths: &[String],
) -> Result<Vec<DeliveryOriginChange>, ProductStoreError> {
    let mut blockers = BTreeMap::new();
    let delivered: BTreeSet<&Path> = paths.iter().map(Path::new).collect();
    for change in changes {
        let path = Path::new(&change.path);
        if path.ancestors().any(|parent| delivered.contains(parent))
            || delivered
                .range(path..)
                .next()
                .is_some_and(|entry| entry.starts_with(path))
        {
            blockers.insert(change.path.clone(), change.clone());
        }
    }
    for path in untracked_paths(origin, paths)? {
        if contains_delivery_secret(&path) {
            return Err(delivery_conflict("sensitive filename in overlapping paths"));
        }
        blockers
            .entry(path.clone())
            .or_insert(DeliveryOriginChange {
                path,
                staged: false,
                unstaged: false,
                untracked: true,
            });
    }
    Ok(blockers.into_values().collect())
}

pub fn prepare_merge(
    request: &GitMergeRequest<'_>,
) -> Result<GitMergePrepareOutcome, ProductStoreError> {
    let origin = canonical_repository_root(request.origin)?;
    let worktree = request
        .worktree
        .canonicalize()
        .map_err(|error| delivery_conflict(format!("isolated worktree is unavailable: {error}")))?;
    let actual_target = target_commit(&origin, request.target_branch)?;
    if actual_target != request.expected_target {
        return Err(delivery_conflict(
            "target branch changed after merge review",
        ));
    }
    let checked_out = target_checked_out(&origin, request.target_branch)?;
    if checked_out && origin_has_active_git_operation(&origin)? {
        return Err(delivery_conflict(
            "origin has an active Git operation or index lock; finish it before delivery",
        ));
    }
    if request.base_commit != actual_target
        || run_git_env(
            &worktree,
            ["merge-base", "--is-ancestor", &actual_target, "HEAD"],
            &[],
        )?
        .code
            != Some(0)
    {
        return Err(delivery_conflict(
            "synchronize the target and preview again before delivery",
        ));
    }
    let actual_tree = source_tree(&worktree, request.base_commit, request.scratch)?;
    if actual_tree != request.expected_source_tree {
        return Err(delivery_conflict(
            "isolated files changed after merge review",
        ));
    }
    if !conflict_files(&worktree)?.is_empty() {
        return Err(delivery_conflict(
            "resolve isolated merge conflicts before delivery",
        ));
    }
    let target_tree = git_text(&origin, ["rev-parse", &format!("{actual_target}^{{tree}}")])?;
    if target_tree == actual_tree {
        return Ok(GitMergePrepareOutcome::NoChange);
    }
    if checked_out {
        let paths = changed_paths_between(&origin, &actual_target, &actual_tree)?;
        if !overlapping_changes(&origin, &origin_changes(&origin)?, &paths)?.is_empty() {
            return Err(delivery_conflict("merge would overwrite origin changes"));
        }
    }
    let source = commit_all(&worktree, "ROVE: approved isolated delivery")?;
    let source_tree_at_commit = git_text(&worktree, ["rev-parse", "HEAD^{tree}"])?;
    if source_tree_at_commit != request.expected_source_tree {
        return Err(delivery_conflict(
            "approved source tree changed while committing",
        ));
    }
    remove_integration_worktree(&origin, request.integration)?;
    git_bytes(
        &origin,
        [
            std::ffi::OsString::from("worktree"),
            std::ffi::OsString::from("add"),
            std::ffi::OsString::from("--detach"),
            request.integration.as_os_str().to_owned(),
            std::ffi::OsString::from(&actual_target),
        ],
    )?;
    let merged = run_git_env(
        request.integration,
        [
            "-c",
            "user.name=ROVE Local Delivery",
            "-c",
            "user.email=rove-delivery@localhost",
            "merge",
            "--no-ff",
            "--no-edit",
            &source,
        ],
        &[],
    )?;
    if merged.code != Some(0) {
        let conflicts = conflict_files(request.integration)?;
        let _ = run_git_env(request.integration, ["merge", "--abort"], &[]);
        if conflicts.is_empty() {
            return Err(delivery_git_error(format!(
                "integration merge failed: {}",
                sanitize_git_stderr(&merged.stderr)
            )));
        }
        return Ok(GitMergePrepareOutcome::Conflict(conflicts));
    }
    let merge_commit = worktree_head(request.integration)?;
    if commit_tree(&origin, &merge_commit)? != request.expected_source_tree {
        return Err(delivery_conflict(
            "integration result differs from approved source tree",
        ));
    }
    let changed_files = changed_paths_between(&origin, &actual_target, &merge_commit)?;
    Ok(GitMergePrepareOutcome::Ready(GitMergePreparation {
        target_previous: actual_target,
        source_commit: source,
        merge_commit,
        changed_files,
    }))
}

fn paths_match_commit(
    origin: &Path,
    commit: &str,
    paths: &[String],
) -> Result<bool, ProductStoreError> {
    if !untracked_paths(origin, paths)?.is_empty() {
        return Ok(false);
    }
    for chunk in paths.chunks(64) {
        // Compare the index and worktree independently. A staged edit can be
        // hidden by restoring only the working copy to the reviewed bytes.
        for cached in [true, false] {
            let mut args = vec![
                "--literal-pathspecs",
                "diff",
                "--quiet",
                "--no-ext-diff",
                "--no-textconv",
            ];
            if cached {
                args.push("--cached");
            }
            args.extend([commit, "--"]);
            args.extend(chunk.iter().map(String::as_str));
            let output = run_git_env(origin, args, &[])?;
            match output.code {
                Some(0) => {}
                Some(1) => return Ok(false),
                _ => return Err(delivery_git_error(sanitize_git_stderr(&output.stderr))),
            }
        }
    }
    Ok(true)
}

fn restore_checked_out_target(
    origin: &Path,
    preparation: &GitMergePreparation,
) -> Result<GitPublishOutcome, ProductStoreError> {
    if paths_match_commit(
        origin,
        &preparation.merge_commit,
        &preparation.changed_files,
    )? {
        return Ok(GitPublishOutcome::Delivered);
    }
    if !paths_match_commit(
        origin,
        &preparation.target_previous,
        &preparation.changed_files,
    )? {
        return Ok(GitPublishOutcome::NeedsReview(
            "target was published, but origin files changed before checkout reconciliation".into(),
        ));
    }
    // Git locks the index and performs a two-tree fast-forward, preserving
    // unrelated staged edits and refusing to overwrite concurrent changes.
    let output = run_git_env(
        origin,
        [
            "read-tree",
            "-m",
            "-u",
            &preparation.target_previous,
            &preparation.merge_commit,
        ],
        &[],
    )?;
    if output.code != Some(0) {
        return Ok(GitPublishOutcome::NeedsReview(format!(
            "target was published, but origin checkout reconciliation failed: {}",
            sanitize_git_stderr(&output.stderr)
        )));
    }
    if paths_match_commit(
        origin,
        &preparation.merge_commit,
        &preparation.changed_files,
    )? {
        Ok(GitPublishOutcome::Delivered)
    } else {
        Ok(GitPublishOutcome::NeedsReview(
            "target was published, but origin checkout evidence is inconsistent".into(),
        ))
    }
}

pub fn published_in_history(
    origin: &Path,
    commit: &str,
    current: &str,
) -> Result<GitPublishOutcome, ProductStoreError> {
    validate_commit(commit)?;
    validate_commit(current)?;
    let ancestor = run_git_env(
        origin,
        ["merge-base", "--is-ancestor", commit, current],
        &[],
    )?;
    match ancestor.code {
        Some(0) => Ok(GitPublishOutcome::Delivered),
        Some(1) => Ok(GitPublishOutcome::TargetDiverged),
        _ => Err(delivery_git_error("could not establish target history")),
    }
}

pub fn publish_merge(
    origin: &Path,
    target_branch: &str,
    preparation: &GitMergePreparation,
) -> Result<GitPublishOutcome, ProductStoreError> {
    let origin = canonical_repository_root(origin)?;
    let current = target_commit(&origin, target_branch)?;
    let checked_out = target_checked_out(&origin, target_branch)?;
    if commit_parents(&origin, &preparation.merge_commit)?
        != [
            preparation.target_previous.clone(),
            preparation.source_commit.clone(),
        ]
        || commit_tree(&origin, &preparation.merge_commit)?
            != commit_tree(&origin, &preparation.source_commit)?
        || changed_paths_between(
            &origin,
            &preparation.target_previous,
            &preparation.merge_commit,
        )? != preparation.changed_files
    {
        return Ok(GitPublishOutcome::NeedsReview(
            "invalid merge evidence".into(),
        ));
    }
    if checked_out && origin_has_active_git_operation(&origin)? {
        return Ok(GitPublishOutcome::NeedsReview(
            "origin has an active Git operation".into(),
        ));
    }
    if current == preparation.merge_commit {
        if checked_out {
            return restore_checked_out_target(&origin, preparation);
        }
        return Ok(GitPublishOutcome::Delivered);
    }
    if current != preparation.target_previous {
        return published_in_history(&origin, &preparation.merge_commit, &current);
    }
    if checked_out
        && (!paths_match_commit(&origin, &current, &preparation.changed_files)?
            || run_git_env(
                &origin,
                [
                    "read-tree",
                    "-n",
                    "-m",
                    "-u",
                    &current,
                    &preparation.merge_commit,
                ],
                &[],
            )?
            .code
                != Some(0))
    {
        return Ok(GitPublishOutcome::NeedsReview(
            "origin changed after merge review".into(),
        ));
    }
    let reference = format!("refs/heads/{target_branch}");
    git_bytes(
        &origin,
        [
            "update-ref",
            &reference,
            &preparation.merge_commit,
            &preparation.target_previous,
        ],
    )?;
    if checked_out != target_checked_out(&origin, target_branch)?
        || target_commit(&origin, target_branch)? != preparation.merge_commit
    {
        return Ok(GitPublishOutcome::NeedsReview(
            "origin moved during publication".into(),
        ));
    }
    if checked_out {
        restore_checked_out_target(&origin, preparation)
    } else {
        Ok(GitPublishOutcome::Delivered)
    }
}

pub fn commit_tree(origin: &Path, commit: &str) -> Result<String, ProductStoreError> {
    validate_commit(commit)?;
    git_text(origin, ["rev-parse", &format!("{commit}^{{tree}}")])
}

/// Check the immutable Git tree as well as the checkout. Ignored output and
/// files under a nested repository can exist on disk but never reach the target.
pub(crate) fn artifact_matches_tree(
    checkout: &Path,
    tree: &str,
    path: &str,
    expected_sha256: &str,
) -> Result<bool, ProductStoreError> {
    validate_commit(tree)?;
    crate::validate_relative_path(path)?;
    let listing = git_bytes(
        checkout,
        ["--literal-pathspecs", "ls-tree", "-z", tree, "--", path],
    )?;
    let Some((entry, name)) = utf8(&listing)?.split_once('\t') else {
        return Ok(false);
    };
    if name.strip_suffix('\0') != Some(path)
        || !matches!(entry.split_whitespace().next(), Some("100644" | "100755"))
    {
        return Ok(false);
    }
    let content = git_bytes(checkout, ["cat-file", "blob", &format!("{tree}:{path}")])?;
    Ok(format!("{:x}", Sha256::digest(content)) == expected_sha256)
}

pub fn commit_parents(origin: &Path, commit: &str) -> Result<Vec<String>, ProductStoreError> {
    validate_commit(commit)?;
    Ok(git_text(origin, ["show", "-s", "--format=%P", commit])?
        .split_whitespace()
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn git(cwd: &Path, args: &[&str]) -> String {
        git_text(cwd, args.iter().copied()).unwrap()
    }

    fn commit_file(repo: &Path, path: &str, content: &str, message: &str) -> String {
        let file = repo.join(path);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(file, content).unwrap();
        git(repo, &["add", "-A"]);
        git(
            repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "commit",
                "-m",
                message,
            ],
        );
        git(repo, &["rev-parse", "HEAD"])
    }

    fn repository() -> (TempDir, PathBuf) {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        commit_file(&repo, "shared.txt", "base\n", "base");
        (temp, repo)
    }

    #[test]
    fn preview_includes_untracked_without_touching_session_index() {
        let (temp, repo) = repository();
        let worktree = temp.path().join("isolated");
        let base = create_isolated_worktree(&repo, &worktree, "rove/test-preview", "main").unwrap();
        fs::write(worktree.join("shared.txt"), "session\n").unwrap();
        fs::write(worktree.join("new.txt"), "new\n").unwrap();
        let before = git_bytes(&worktree, ["status", "--porcelain=v1", "-z"]).unwrap();
        let preview = capture_preview(&repo, &worktree, temp.path(), "main", &base).unwrap();
        let after = git_bytes(&worktree, ["status", "--porcelain=v1", "-z"]).unwrap();
        assert_eq!(before, after);
        assert!(preview.diff.contains("session"));
        assert!(preview.diff.contains("new.txt"));
        assert_eq!(preview.files.len(), 2);
    }

    #[test]
    fn target_and_source_changes_invalidate_fingerprint() {
        let (temp, repo) = repository();
        let worktree = temp.path().join("isolated");
        let base = create_isolated_worktree(&repo, &worktree, "rove/test-stale", "main").unwrap();
        fs::write(worktree.join("shared.txt"), "one\n").unwrap();
        let first = capture_preview(&repo, &worktree, temp.path(), "main", &base).unwrap();
        fs::write(worktree.join("shared.txt"), "two\n").unwrap();
        let second = capture_preview(&repo, &worktree, temp.path(), "main", &base).unwrap();
        assert_ne!(first.fingerprint, second.fingerprint);
        commit_file(&repo, "other.txt", "target moved\n", "target moved");
        let third = capture_preview(&repo, &worktree, temp.path(), "main", &base).unwrap();
        assert_ne!(second.fingerprint, third.fingerprint);
    }

    #[test]
    fn validation_requires_the_exact_bytes_in_the_reviewed_tree() {
        let (temp, repo) = repository();
        let base = worktree_head(&repo).unwrap();
        fs::write(repo.join(".git/info/exclude"), "ignored.txt\n").unwrap();
        fs::write(repo.join("ignored.txt"), "expected").unwrap();
        fs::write(repo.join("task-123.txt"), "expected").unwrap();
        let digest = format!("{:x}", Sha256::digest(b"expected"));
        let tree = source_tree(&repo, &base, temp.path()).unwrap();
        assert!(artifact_matches_tree(&repo, &tree, "task-123.txt", &digest).unwrap());
        assert!(!artifact_matches_tree(&repo, &tree, "ignored.txt", &digest).unwrap());
        assert!(!artifact_matches_tree(&repo, &tree, "shared.txt", &digest).unwrap());
    }

    #[test]
    fn merge_preserves_staged_unstaged_and_untracked_origin_changes() {
        let (temp, repo) = repository();
        commit_file(&repo, "staged.txt", "staged base\n", "add staged base");
        commit_file(
            &repo,
            "unstaged.txt",
            "unstaged base\n",
            "add unstaged base",
        );
        fs::write(repo.join("staged.txt"), "operator staged\n").unwrap();
        git(&repo, &["add", "staged.txt"]);
        fs::write(repo.join("unstaged.txt"), "operator unstaged\n").unwrap();
        fs::write(repo.join("untracked.txt"), "operator untracked\n").unwrap();
        let before = git_bytes(&repo, ["status", "--porcelain=v1", "-z"]).unwrap();
        let worktree = temp.path().join("isolated");
        let base = target_commit(&repo, "main").unwrap();
        create_isolated_worktree(&repo, &worktree, "rove/test-merge", "main").unwrap();
        fs::write(worktree.join("delivery.txt"), "delivered\n").unwrap();
        let preview = capture_preview(&repo, &worktree, temp.path(), "main", &base).unwrap();
        assert!(preview.merge_blockers.is_empty());
        let prepared = prepare_merge(&GitMergeRequest {
            origin: &repo,
            worktree: &worktree,
            integration: &temp.path().join("integration"),
            scratch: temp.path(),
            target_branch: "main",
            base_commit: &base,
            expected_target: &preview.target_commit,
            expected_source_tree: &preview.source_tree,
        })
        .unwrap();
        let GitMergePrepareOutcome::Ready(preparation) = prepared else {
            panic!("merge should be ready")
        };
        assert_eq!(
            publish_merge(&repo, "main", &preparation).unwrap(),
            GitPublishOutcome::Delivered
        );
        assert_eq!(
            target_commit(&repo, "main").unwrap(),
            preparation.merge_commit
        );
        assert_eq!(
            fs::read_to_string(repo.join("delivery.txt")).unwrap(),
            "delivered\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("staged.txt")).unwrap(),
            "operator staged\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("unstaged.txt")).unwrap(),
            "operator unstaged\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("untracked.txt")).unwrap(),
            "operator untracked\n"
        );
        let after = git_bytes(&repo, ["status", "--porcelain=v1", "-z"]).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn overlapping_untracked_file_blocks_without_modifying_origin() {
        let (temp, repo) = repository();
        fs::write(repo.join("delivery.txt"), "operator untracked\n").unwrap();
        let worktree = temp.path().join("isolated");
        let base = target_commit(&repo, "main").unwrap();
        create_isolated_worktree(&repo, &worktree, "rove/test-block", "main").unwrap();
        fs::write(worktree.join("delivery.txt"), "agent delivery\n").unwrap();
        let preview = capture_preview(&repo, &worktree, temp.path(), "main", &base).unwrap();
        assert_eq!(preview.merge_blockers.len(), 1);
        assert!(preview.merge_blockers[0].untracked);
        let result = prepare_merge(&GitMergeRequest {
            origin: &repo,
            worktree: &worktree,
            integration: &temp.path().join("integration"),
            scratch: temp.path(),
            target_branch: "main",
            base_commit: &base,
            expected_target: &preview.target_commit,
            expected_source_tree: &preview.source_tree,
        });
        assert!(result.is_err());
        assert_eq!(
            fs::read_to_string(repo.join("delivery.txt")).unwrap(),
            "operator untracked\n"
        );
        assert_eq!(target_commit(&repo, "main").unwrap(), base);
    }

    #[test]
    fn staged_and_unstaged_overlaps_are_blocked_before_any_publication() {
        for staged in [true, false] {
            let (temp, repo) = repository();
            commit_file(&repo, "delivery.txt", "base\n", "delivery base");
            let base = target_commit(&repo, "main").unwrap();
            let worktree = temp.path().join("isolated");
            create_isolated_worktree(
                &repo,
                &worktree,
                if staged {
                    "rove/test-staged"
                } else {
                    "rove/test-unstaged"
                },
                "main",
            )
            .unwrap();
            fs::write(worktree.join("delivery.txt"), "agent\n").unwrap();
            fs::write(repo.join("delivery.txt"), "operator\n").unwrap();
            if staged {
                git(&repo, &["add", "delivery.txt"]);
            }
            let before = git_bytes(&repo, ["status", "--porcelain=v1", "-z"]).unwrap();
            let preview = capture_preview(&repo, &worktree, temp.path(), "main", &base).unwrap();
            assert_eq!(preview.merge_blockers.len(), 1);
            assert_eq!(preview.merge_blockers[0].staged, staged);
            assert_eq!(preview.merge_blockers[0].unstaged, !staged);
            let result = prepare_merge(&GitMergeRequest {
                origin: &repo,
                worktree: &worktree,
                integration: &temp.path().join("integration"),
                scratch: temp.path(),
                target_branch: "main",
                base_commit: &base,
                expected_target: &preview.target_commit,
                expected_source_tree: &preview.source_tree,
            });
            assert!(result.is_err());
            assert_eq!(target_commit(&repo, "main").unwrap(), base);
            assert_eq!(worktree_head(&worktree).unwrap(), base);
            assert_eq!(
                fs::read_to_string(repo.join("delivery.txt")).unwrap(),
                "operator\n"
            );
            assert_eq!(
                git_bytes(&repo, ["status", "--porcelain=v1", "-z"]).unwrap(),
                before
            );
        }
    }

    #[test]
    fn origin_index_lock_blocks_before_source_commit() {
        let (temp, repo) = repository();
        let worktree = temp.path().join("isolated");
        let base =
            create_isolated_worktree(&repo, &worktree, "rove/test-index-lock", "main").unwrap();
        fs::write(worktree.join("shared.txt"), "agent\n").unwrap();
        let preview = capture_preview(&repo, &worktree, temp.path(), "main", &base).unwrap();
        fs::write(repo.join(".git/index.lock"), "fixture lock\n").unwrap();
        let result = prepare_merge(&GitMergeRequest {
            origin: &repo,
            worktree: &worktree,
            integration: &temp.path().join("integration"),
            scratch: temp.path(),
            target_branch: "main",
            base_commit: &base,
            expected_target: &preview.target_commit,
            expected_source_tree: &preview.source_tree,
        });
        assert!(result.is_err());
        assert_eq!(worktree_head(&worktree).unwrap(), base);
        assert_eq!(target_commit(&repo, "main").unwrap(), base);
    }

    #[test]
    fn stale_review_is_rejected_before_source_commit() {
        let (temp, repo) = repository();
        let worktree = temp.path().join("isolated");
        let base =
            create_isolated_worktree(&repo, &worktree, "rove/test-stale-merge", "main").unwrap();
        fs::write(worktree.join("shared.txt"), "reviewed\n").unwrap();
        let preview = capture_preview(&repo, &worktree, temp.path(), "main", &base).unwrap();
        fs::write(worktree.join("shared.txt"), "edited later\n").unwrap();
        let result = prepare_merge(&GitMergeRequest {
            origin: &repo,
            worktree: &worktree,
            integration: &temp.path().join("integration"),
            scratch: temp.path(),
            target_branch: "main",
            base_commit: &base,
            expected_target: &preview.target_commit,
            expected_source_tree: &preview.source_tree,
        });
        assert!(result.is_err());
        assert_eq!(worktree_head(&worktree).unwrap(), base);
    }

    #[test]
    fn publish_after_crash_is_idempotent() {
        let (temp, repo) = repository();
        let worktree = temp.path().join("isolated");
        let base =
            create_isolated_worktree(&repo, &worktree, "rove/test-recovery", "main").unwrap();
        fs::write(worktree.join("delivery.txt"), "once\n").unwrap();
        let preview = capture_preview(&repo, &worktree, temp.path(), "main", &base).unwrap();
        let GitMergePrepareOutcome::Ready(preparation) = prepare_merge(&GitMergeRequest {
            origin: &repo,
            worktree: &worktree,
            integration: &temp.path().join("integration"),
            scratch: temp.path(),
            target_branch: "main",
            base_commit: &base,
            expected_target: &preview.target_commit,
            expected_source_tree: &preview.source_tree,
        })
        .unwrap() else {
            panic!("merge should be ready")
        };
        assert_eq!(target_commit(&repo, "main").unwrap(), base);
        assert_eq!(
            publish_merge(&repo, "main", &preparation).unwrap(),
            GitPublishOutcome::Delivered
        );
        let delivered = target_commit(&repo, "main").unwrap();
        assert_eq!(
            publish_merge(&repo, "main", &preparation).unwrap(),
            GitPublishOutcome::Delivered
        );
        assert_eq!(target_commit(&repo, "main").unwrap(), delivered);
        assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]), "3");
    }

    fn prepared_change(temp: &TempDir, repo: &Path, file: &str) -> GitMergePreparation {
        let worktree = temp.path().join("isolated");
        let base = create_isolated_worktree(repo, &worktree, "rove/test-review", "main").unwrap();
        fs::write(worktree.join(file), "approved\n").unwrap();
        let tree = source_tree(&worktree, &base, temp.path()).unwrap();
        let outcome = prepare_merge(&GitMergeRequest {
            origin: repo,
            worktree: &worktree,
            integration: &temp.path().join("integration"),
            scratch: temp.path(),
            target_branch: "main",
            base_commit: &base,
            expected_target: &base,
            expected_source_tree: &tree,
        })
        .unwrap();
        let GitMergePrepareOutcome::Ready(prepared) = outcome else {
            panic!("expected merge")
        };
        prepared
    }

    #[test]
    fn publication_and_recovery_preserve_late_untracked_files_even_when_ignored() {
        for already_published in [false, true] {
            let (temp, repo) = repository();
            let prepared = prepared_change(&temp, &repo, "result.txt");
            if already_published {
                git(
                    &repo,
                    &["update-ref", "refs/heads/main", &prepared.merge_commit],
                );
            }
            let head = worktree_head(&repo).unwrap();
            fs::write(repo.join(".git/info/exclude"), "result.txt\n").unwrap();
            fs::write(repo.join("result.txt"), "operator\n").unwrap();
            assert!(is_ignored(&repo, "result.txt").unwrap());
            assert!(matches!(
                publish_merge(&repo, "main", &prepared).unwrap(),
                GitPublishOutcome::NeedsReview(_)
            ));
            assert_eq!(head, worktree_head(&repo).unwrap());
            assert_eq!(
                fs::read_to_string(repo.join("result.txt")).unwrap(),
                "operator\n"
            );
        }
    }

    #[test]
    fn matching_tag_does_not_hide_target_checkout_or_later_commits() {
        let (temp, repo) = repository();
        git(&repo, &["tag", "main"]);
        let prepared = prepared_change(&temp, &repo, "result.txt");
        assert_eq!(current_branch(&repo).unwrap().as_deref(), Some("main"));
        assert_eq!(
            publish_merge(&repo, "main", &prepared).unwrap(),
            GitPublishOutcome::Delivered
        );
        assert_eq!(
            fs::read_to_string(repo.join("result.txt")).unwrap(),
            "approved\n"
        );
        let subsequent = commit_file(&repo, "result.txt", "next\n", "later work");
        assert_eq!(
            publish_merge(&repo, "main", &prepared).unwrap(),
            GitPublishOutcome::Delivered
        );
        assert_eq!(worktree_head(&repo).unwrap(), subsequent);
        assert_eq!(
            fs::read_to_string(repo.join("result.txt")).unwrap(),
            "next\n"
        );
    }

    #[test]
    fn divergent_target_requires_a_new_review_before_publication() {
        let (temp, repo) = repository();
        let prepared = prepared_change(&temp, &repo, "result.txt");
        let new_head = commit_file(&repo, "other.txt", "user edit\n", "new target");
        assert_eq!(
            publish_merge(&repo, "main", &prepared).unwrap(),
            GitPublishOutcome::TargetDiverged
        );
        assert_eq!(worktree_head(&repo).unwrap(), new_head);
        assert!(!repo.join("result.txt").exists());
    }

    #[test]
    fn staged_bytes_are_protected_even_if_the_working_copy_matches_the_old_commit() {
        let (temp, repo) = repository();
        let prepared = prepared_change(&temp, &repo, "shared.txt");
        fs::write(repo.join("shared.txt"), "staged by operator\n").unwrap();
        git(&repo, &["add", "shared.txt"]);
        fs::write(repo.join("shared.txt"), "base\n").unwrap();
        assert!(matches!(
            publish_merge(&repo, "main", &prepared).unwrap(),
            GitPublishOutcome::NeedsReview(_)
        ));
        assert_eq!(git(&repo, &["show", ":shared.txt"]), "staged by operator");
        assert_eq!(worktree_head(&repo).unwrap(), prepared.target_previous);
    }

    #[test]
    fn reconciliation_after_only_ref_publication_preserves_unrelated_edits() {
        let (temp, repo) = repository();
        let prepared = prepared_change(&temp, &repo, "result.txt");
        git(
            &repo,
            &["update-ref", "refs/heads/main", &prepared.merge_commit],
        );
        fs::write(repo.join("shared.txt"), "local\n").unwrap();
        assert_eq!(
            publish_merge(&repo, "main", &prepared).unwrap(),
            GitPublishOutcome::Delivered
        );
        assert_eq!(
            fs::read_to_string(repo.join("result.txt")).unwrap(),
            "approved\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("shared.txt")).unwrap(),
            "local\n"
        );
    }

    #[test]
    fn preview_rejects_sensitive_paths_and_marks_both_sides_of_a_rename() {
        let (temp, repo) = repository();
        let worktree = temp.path().join("isolated");
        let base = create_isolated_worktree(&repo, &worktree, "rove/rename", "main").unwrap();
        fs::write(worktree.join(".env.test"), "private").unwrap();
        assert!(capture_preview(&repo, &worktree, temp.path(), "main", &base).is_err());
        fs::remove_file(worktree.join(".env.test")).unwrap();
        fs::rename(worktree.join("shared.txt"), worktree.join("new.txt")).unwrap();
        git(&repo, &["mv", "shared.txt", "local.txt"]);
        fs::write(repo.join("new.txt"), "local\n").unwrap();
        let preview = capture_preview(&repo, &worktree, temp.path(), "main", &base).unwrap();
        assert_eq!(
            preview
                .merge_blockers
                .iter()
                .map(|change| change.path.as_str())
                .collect::<Vec<_>>(),
            ["new.txt", "shared.txt"]
        );
    }

    #[test]
    fn other_checkout_and_branch_changes_block_publication_and_deletion() {
        let (temp, repo) = repository();
        let prepared = prepared_change(&temp, &repo, "result.txt");
        let checkout = temp.path().join("isolated");
        let branch = "rove/test-review";
        verify_isolated_worktree(&repo, &checkout, branch).unwrap();
        git(&repo, &["switch", "-c", "other"]);
        let sibling = temp.path().join("sibling");
        git(
            &repo,
            &["worktree", "add", sibling.to_str().unwrap(), "main"],
        );
        assert!(publish_merge(&repo, "main", &prepared).is_err());
        assert_eq!(
            target_commit(&repo, "main").unwrap(),
            prepared.target_previous
        );
        git(&checkout, &["switch", "-c", "user-edits"]);
        assert!(verify_isolated_worktree(&repo, &checkout, branch).is_err());
        assert!(remove_isolated_worktree(&repo, &checkout, branch, true).is_err());
        assert!(checkout.join("result.txt").is_file());
        git(&checkout, &["switch", branch]);
        remove_isolated_worktree(&repo, &checkout, branch, false).unwrap();
        assert!(!checkout.exists());
        assert!(sibling.join("shared.txt").is_file());
    }

    #[test]
    fn target_sync_reports_real_conflicts_and_finishes_after_resolution() {
        let (temp, repo) = repository();
        let worktree = temp.path().join("isolated");
        let base =
            create_isolated_worktree(&repo, &worktree, "rove/test-conflict", "main").unwrap();
        fs::write(worktree.join("shared.txt"), "session\n").unwrap();
        commit_file(&repo, "shared.txt", "target\n", "target edit");
        let target = target_commit(&repo, "main").unwrap();
        assert_eq!(
            synchronize_target(&worktree, &target).unwrap(),
            vec!["shared.txt"]
        );
        assert!(
            fs::read_to_string(worktree.join("shared.txt"))
                .unwrap()
                .contains("<<<<<<<")
        );
        fs::write(worktree.join("shared.txt"), "resolved\n").unwrap();
        assert!(synchronize_target(&worktree, &target).unwrap().is_empty());
        assert!(conflict_files(&worktree).unwrap().is_empty());
        assert!(base != worktree_head(&worktree).unwrap());
    }

    #[test]
    fn repeating_sync_cannot_implicitly_choose_a_binary_or_deleted_file() {
        for delete in [false, true] {
            let (temp, repo) = repository();
            let worktree = temp.path().join("isolated");
            create_isolated_worktree(&repo, &worktree, "rove/test-conflict", "main").unwrap();
            if delete {
                fs::remove_file(worktree.join("shared.txt")).unwrap();
            } else {
                fs::write(worktree.join("shared.txt"), b"session\0").unwrap();
            }
            let target = commit_file(&repo, "shared.txt", "target\n", "target edit");
            for _ in 0..2 {
                assert_eq!(
                    synchronize_target(&worktree, &target).unwrap(),
                    ["shared.txt"]
                );
            }
            git(&worktree, &["add", "shared.txt"]);
            assert!(synchronize_target(&worktree, &target).unwrap().is_empty());
        }
    }
}
