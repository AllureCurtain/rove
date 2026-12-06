//! Filesystem authority for product-managed Skills.
//!
//! Layout is fixed by the service, never by a request path:
//! - workspace: `<workspace>/.rove/skills/<name>/SKILL.md`
//! - global: `<product.sqlite parent>/skills/<name>/SKILL.md`
//!
//! Every write is fully parsed and resource-validated in memory before a staging
//! directory is promoted. Existing packages are never modified by invalid input.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use rove_agents::skill::{SkillCatalog, SkillDocument, SkillRef, SkillResource, SkillScope};
use rove_core::validated_mime_type;
use rove_foundation::boundary::resolve_workspace_read_path_without_links;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::ApiError;

const MAX_SKILL_ROOT_ENTRIES: usize = 4_096;
const MAX_DISCOVERED_SKILLS: usize = 128;
const MAX_PACKAGE_RESOURCE_BYTES: usize = 1024 * 1024;

static SKILL_FILE_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn skill_file_lock(root: &Path) -> Arc<Mutex<()>> {
    let key = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut locks = SKILL_FILE_LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

/// One UTF-8 resource in a create/import/draft bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProductSkillResourceInput {
    pub path: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
}

/// Complete editable Skill source. The file service owns all physical paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProductSkillBundle {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub references: Vec<String>,
    pub body: String,
    #[serde(default)]
    pub resources: Vec<ProductSkillResourceInput>,
}

#[derive(Debug, Clone)]
pub(crate) struct SkillFileRecord {
    pub document: SkillDocument,
    pub resources: Vec<SkillResource>,
}

#[derive(Debug, Clone)]
pub(crate) struct DiscoveredSkill {
    pub name: String,
    pub scope: SkillScope,
    pub reference: Result<SkillRef, String>,
}

pub(crate) fn workspace_skill_root(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".rove").join("skills")
}

pub(crate) fn global_skill_root(product_sqlite: &Path) -> PathBuf {
    product_sqlite
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("skills")
}

fn root_for(scope: SkillScope, workspace_root: &Path, global_root: &Path) -> PathBuf {
    match scope {
        SkillScope::Workspace => workspace_skill_root(workspace_root),
        SkillScope::Global => global_root.to_path_buf(),
    }
}

/// Discover only direct `<name>/SKILL.md` packages, in deterministic order.
pub(crate) fn discover_skills(
    scope: SkillScope,
    workspace_root: &Path,
    global_root: &Path,
) -> Result<Vec<DiscoveredSkill>, ApiError> {
    let root = root_for(scope, workspace_root, global_root);
    refuse_linked_components(&root)?;
    let lock = skill_file_lock(&root);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let metadata = match std::fs::symlink_metadata(&root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(skill_io_error("Skill root could not be inspected", error)),
    };
    if !metadata.is_dir() || rove_foundation::boundary::is_symlink_or_reparse(&metadata) {
        return Err(ApiError::conflict_with_code(
            "skill_source_invalid",
            "Skill root is not a real directory",
        ));
    }
    let entries = std::fs::read_dir(&root)
        .map_err(|error| skill_io_error("Skill root could not be listed", error))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|error| skill_io_error("Skill entry could not be read", error))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|error| skill_io_error("Skill entry could not be inspected", error))?;
        if rove_foundation::boundary::is_symlink_or_reparse(&metadata) {
            names.push(DiscoveredSkill {
                reference: Err("linked Skill packages are refused".to_string()),
                name,
                scope,
            });
            continue;
        }
        if metadata.is_dir() && path.join("SKILL.md").is_file() {
            let reference = SkillRef::new(scope, name.clone()).map_err(|error| error.to_string());
            names.push(DiscoveredSkill {
                name,
                scope,
                reference,
            });
        }
        if names.len() >= MAX_DISCOVERED_SKILLS {
            return Err(ApiError::payload_too_large_with_code(
                "skill_catalog_too_large",
                "Skill source exceeds its discovery bound",
            ));
        }
    }
    names.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(names)
}

/// Read and fully validate one current package, including every resource.
pub(crate) fn read_skill(
    scope: SkillScope,
    workspace_root: &Path,
    global_root: &Path,
    name: &str,
) -> Result<SkillFileRecord, ApiError> {
    let reference = SkillRef::new(scope, name).map_err(skill_domain_error)?;
    let root = root_for(scope, workspace_root, global_root).join(reference.name());
    let lock = skill_file_lock(&root);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    read_skill_from_root(scope, &root, &reference)
}

fn read_skill_from_root(
    scope: SkillScope,
    root: &Path,
    reference: &SkillRef,
) -> Result<SkillFileRecord, ApiError> {
    let root = existing_real_directory(root)?;
    let source_label = format!("{reference}/SKILL.md");
    let document_path = resolve_workspace_read_path_without_links(&root, "SKILL.md")
        .map_err(|error| ApiError::bad_request_with_code("skill_invalid", error.to_string()))?;
    let bytes = read_bounded(
        &document_path,
        rove_agents::procedure::document::MAX_PROCEDURE_BYTES,
    )
    .map_err(|error| skill_io_error("Skill document could not be read", error))?;
    let text = String::from_utf8(bytes).map_err(|_| {
        ApiError::bad_request_with_code("skill_invalid", "Skill document is not valid UTF-8")
    })?;
    let document = SkillDocument::parse(&text, scope, source_label).map_err(skill_domain_error)?;

    let mut resources = Vec::new();
    let mut total_bytes = 0usize;
    for path in package_files(&root)? {
        let relative = path
            .strip_prefix(&root)
            .map_err(|_| ApiError::internal("Skill resource escaped its package"))?;
        if relative == Path::new("SKILL.md") {
            continue;
        }
        let logical = relative.to_string_lossy().replace('\\', "/");
        let resource = SkillResource::read_utf8(reference.clone(), &root, &logical)
            .map_err(skill_domain_error)?;
        total_bytes = total_bytes.saturating_add(resource.metadata().byte_length);
        if total_bytes > MAX_PACKAGE_RESOURCE_BYTES {
            return Err(ApiError::payload_too_large_with_code(
                "skill_resource_limit",
                "Skill package exceeds its aggregate resource bound",
            ));
        }
        resources.push(resource);
    }
    Ok(SkillFileRecord {
        document,
        resources,
    })
}

fn package_files(root: &Path) -> Result<Vec<PathBuf>, ApiError> {
    fn visit(
        directory: &Path,
        depth: usize,
        inspected: &mut usize,
        files: &mut Vec<PathBuf>,
    ) -> Result<(), ApiError> {
        if depth > 8 {
            return Err(ApiError::payload_too_large_with_code(
                "skill_resource_limit",
                "Skill package exceeds its directory-depth bound",
            ));
        }
        let mut entries = std::fs::read_dir(directory)
            .map_err(|error| skill_io_error("Skill directory could not be listed", error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| skill_io_error("Skill directory entry could not be read", error))?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            *inspected += 1;
            if *inspected > MAX_SKILL_ROOT_ENTRIES {
                return Err(ApiError::payload_too_large_with_code(
                    "skill_resource_limit",
                    "Skill package exceeds its filesystem-entry bound",
                ));
            }
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|error| skill_io_error("Skill entry could not be inspected", error))?;
            if rove_foundation::boundary::is_symlink_or_reparse(&metadata) {
                return Err(ApiError::bad_request_with_code(
                    "skill_invalid",
                    "linked Skill resources are refused",
                ));
            }
            if metadata.is_dir() {
                visit(&path, depth + 1, inspected, files)?;
            } else if metadata.is_file() {
                files.push(path);
            }
        }
        Ok(())
    }

    let mut files = Vec::new();
    let mut inspected = 0usize;
    visit(root, 0, &mut inspected, &mut files)?;
    files.sort();
    Ok(files)
}

/// Validate a complete in-memory bundle without touching the filesystem.
pub(crate) fn validate_bundle(
    bundle: &ProductSkillBundle,
    scope: SkillScope,
) -> Result<SkillFileRecord, ApiError> {
    let reference = SkillRef::new(scope, bundle.name.trim()).map_err(skill_domain_error)?;
    let rendered = render_skill_document(bundle)?;
    let document = SkillDocument::parse(&rendered, scope, format!("{reference}/SKILL.md"))
        .map_err(skill_domain_error)?;
    let mut resources = Vec::with_capacity(bundle.resources.len());
    let mut paths = BTreeSet::new();
    let mut total_bytes = 0usize;
    for input in &bundle.resources {
        if let Some(media_type) = input.media_type.as_deref()
            && validated_mime_type(Some(media_type)).is_none()
        {
            return Err(ApiError::bad_request_with_code(
                "skill_invalid",
                "resource media_type is invalid",
            ));
        }
        if !paths.insert(input.path.clone()) {
            return Err(ApiError::bad_request_with_code(
                "skill_invalid",
                "resource paths must be unique",
            ));
        }
        let resource =
            SkillResource::from_utf8(reference.clone(), input.path.clone(), input.content.clone())
                .map_err(skill_domain_error)?;
        total_bytes = total_bytes.saturating_add(resource.metadata().byte_length);
        if total_bytes > MAX_PACKAGE_RESOURCE_BYTES {
            return Err(ApiError::payload_too_large_with_code(
                "skill_resource_limit",
                "Skill package exceeds its aggregate resource bound",
            ));
        }
        resources.push(resource);
    }
    // Exercise the same eligibility path used for run attachment. Invalid or
    // externally untrusted sources never reach a staging directory.
    SkillCatalog::from_documents([document.clone()])
        .and_then(|catalog| catalog.select_explicit(std::slice::from_ref(&reference)))
        .map_err(skill_domain_error)?;
    Ok(SkillFileRecord {
        document,
        resources,
    })
}

/// Create or replace a Skill package after complete validation. Promotion uses a
/// sibling staging directory and rename; failed replacement restores the original.
pub(crate) fn write_skill(
    scope: SkillScope,
    workspace_root: &Path,
    global_root: &Path,
    bundle: &ProductSkillBundle,
    overwrite: bool,
) -> Result<SkillFileRecord, ApiError> {
    let root = root_for(scope, workspace_root, global_root);
    let lock = skill_file_lock(&root);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let validated = validate_bundle(bundle, scope)?;
    ensure_real_directory(&root)?;
    let name = validated.document.reference().name();
    let target = root.join(name);
    if target.exists() && !overwrite {
        return Err(ApiError::conflict_with_code(
            "skill_conflict",
            "Skill already exists; update requires an explicit overwrite",
        ));
    }
    let nonce = ulid::Ulid::new().to_string();
    let staging = root.join(format!(".{name}.staging-{nonce}"));
    let backup = root.join(format!(".{name}.backup-{nonce}"));
    std::fs::create_dir(&staging)
        .map_err(|error| skill_io_error("Skill staging directory could not be created", error))?;
    let result = (|| {
        write_new_file(
            &staging.join("SKILL.md"),
            render_skill_document(bundle)?.as_bytes(),
        )?;
        for resource in &bundle.resources {
            let logical = rove_agents::skill::normalize_resource_path(&resource.path)
                .map_err(skill_domain_error)?;
            let path = staging.join(logical);
            if let Some(parent) = path.parent() {
                create_real_directories(parent)?;
            }
            write_new_file(&path, resource.content.as_bytes())?;
        }
        if target.exists() {
            std::fs::rename(&target, &backup)
                .map_err(|error| skill_io_error("Skill original could not be preserved", error))?;
        }
        if let Err(error) = std::fs::rename(&staging, &target) {
            if backup.exists() {
                let _ = std::fs::rename(&backup, &target);
            }
            return Err(skill_io_error("Skill staging could not be promoted", error));
        }
        if backup.exists() {
            std::fs::remove_dir_all(&backup)
                .map_err(|error| skill_io_error("Skill backup could not be removed", error))?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
        if backup.exists() && !target.exists() {
            let _ = std::fs::rename(&backup, &target);
        }
    }
    result?;
    read_skill_from_root(scope, &root.join(name), validated.document.reference())
}

pub(crate) fn delete_skill(
    scope: SkillScope,
    workspace_root: &Path,
    global_root: &Path,
    name: &str,
) -> Result<(), ApiError> {
    let reference = SkillRef::new(scope, name).map_err(skill_domain_error)?;
    let root = root_for(scope, workspace_root, global_root);
    let lock = skill_file_lock(&root);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let canonical_root = existing_real_directory(&root)?;
    let target = canonical_root.join(reference.name());
    let canonical_target = existing_real_directory(&target)?;
    if canonical_target == canonical_root || !canonical_target.starts_with(&canonical_root) {
        return Err(ApiError::bad_request_with_code(
            "skill_invalid",
            "Skill deletion target escaped its canonical package root",
        ));
    }
    let trash = canonical_root.join(format!(".{name}.deleted-{}", ulid::Ulid::new()));
    std::fs::rename(&canonical_target, &trash)
        .map_err(|error| skill_io_error("Skill could not be removed", error))?;
    std::fs::remove_dir_all(&trash)
        .map_err(|error| skill_io_error("Skill removal could not be completed", error))
}

fn render_skill_document(bundle: &ProductSkillBundle) -> Result<String, ApiError> {
    let mut lines = vec![
        "---".to_string(),
        format!("name: {}", yaml_scalar(&bundle.name, "name")?),
        format!(
            "description: {}",
            yaml_scalar(&bundle.description, "description")?
        ),
    ];
    if let Some(version) = &bundle.version {
        lines.push(format!("version: {}", yaml_scalar(version, "version")?));
    }
    if let Some(title) = &bundle.title {
        lines.push(format!("title: {}", yaml_scalar(title, "title")?));
    }
    if !bundle.tags.is_empty() {
        lines.push(format!("tags: {}", yaml_sequence(&bundle.tags, "tags")?));
    }
    if !bundle.references.is_empty() {
        lines.push(format!(
            "references: {}",
            yaml_sequence(&bundle.references, "references")?
        ));
    }
    lines.push("---".to_string());
    lines.push(String::new());
    lines.push(bundle.body.clone());
    Ok(lines.join("\n"))
}

fn yaml_scalar(value: &str, field: &str) -> Result<String, ApiError> {
    if value.chars().any(char::is_control) {
        return Err(ApiError::bad_request_with_code(
            "skill_invalid",
            format!("{field} cannot contain control characters or newlines"),
        ));
    }
    // The restricted procedure frontmatter parser removes one matching pair of
    // quotes and otherwise preserves the scalar. Reject comma only in sequences;
    // quoted colons, brackets and hashes remain ordinary description text.
    Ok(format!("\"{value}\""))
}

fn yaml_sequence(values: &[String], field: &str) -> Result<String, ApiError> {
    values
        .iter()
        .map(|value| {
            if value.contains(',') {
                return Err(ApiError::bad_request_with_code(
                    "skill_invalid",
                    format!("{field} items cannot contain commas with the restricted frontmatter grammar"),
                ));
            }
            yaml_scalar(value, field)
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|items| format!("[{}]", items.join(", ")))
}

fn refuse_linked_components(path: &Path) -> Result<(), ApiError> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if rove_foundation::boundary::is_symlink_or_reparse(&metadata) {
                    return Err(ApiError::bad_request_with_code(
                        "skill_invalid",
                        "Skill paths cannot contain linked components",
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(skill_io_error("Skill path could not be inspected", error));
            }
        }
    }
    Ok(())
}

fn existing_real_directory(path: &Path) -> Result<PathBuf, ApiError> {
    refuse_linked_components(path)?;
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| skill_io_error("Skill package could not be inspected", error))?;
    if !metadata.is_dir() || rove_foundation::boundary::is_symlink_or_reparse(&metadata) {
        return Err(ApiError::bad_request_with_code(
            "skill_invalid",
            "Skill package must be a real directory",
        ));
    }
    path.canonicalize()
        .map_err(|error| skill_io_error("Skill package could not be canonicalized", error))
}

fn ensure_real_directory(path: &Path) -> Result<(), ApiError> {
    create_real_directories(path)?;
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| skill_io_error("Skill root could not be inspected", error))?;
    if !metadata.is_dir() || rove_foundation::boundary::is_symlink_or_reparse(&metadata) {
        return Err(ApiError::bad_request_with_code(
            "skill_invalid",
            "Skill root must be a real directory",
        ));
    }
    Ok(())
}

fn create_real_directories(path: &Path) -> Result<(), ApiError> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if rove_foundation::boundary::is_symlink_or_reparse(&metadata) || !metadata.is_dir()
                {
                    return Err(ApiError::bad_request_with_code(
                        "skill_invalid",
                        "Skill paths cannot traverse links or non-directories",
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&current).map_err(|create_error| {
                    skill_io_error("Skill directory could not be created", create_error)
                })?;
            }
            Err(error) => {
                return Err(skill_io_error(
                    "Skill directory could not be inspected",
                    error,
                ));
            }
        }
    }
    Ok(())
}

fn write_new_file(path: &Path, bytes: &[u8]) -> Result<(), ApiError> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| skill_io_error("Skill staged file could not be created", error))?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|error| skill_io_error("Skill staged file could not be written", error))
}

fn read_bounded(path: &Path, max: usize) -> Result<Vec<u8>, std::io::Error> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take((max + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Skill document exceeds its byte bound",
        ));
    }
    Ok(bytes)
}

pub(crate) fn skill_domain_error(error: rove_agents::skill::SkillError) -> ApiError {
    let code = error.code();
    match code {
        "skill_not_found" => ApiError::not_found_with_code("skill_not_found", error.to_string()),
        "skill_disabled" | "skill_ineligible" | "skill_not_attached" => {
            ApiError::conflict_with_code("skill_unavailable", error.to_string())
        }
        "skill_resource_too_large" | "skill_resource_limit" | "skill_resource_budget_exceeded" => {
            ApiError::payload_too_large_with_code("skill_resource_limit", error.to_string())
        }
        "skill_resource_hash_mismatch"
        | "skill_content_changed"
        | "skill_snapshot_hash_mismatch" => {
            ApiError::conflict_with_code("skill_snapshot_invalid", error.to_string())
        }
        _ => ApiError::bad_request_with_code("skill_invalid", error.to_string()),
    }
}

fn skill_io_error(message: &str, error: std::io::Error) -> ApiError {
    match error.kind() {
        std::io::ErrorKind::NotFound => ApiError::not_found_with_code("skill_not_found", message),
        std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::DirectoryNotEmpty => {
            ApiError::conflict_with_code("skill_conflict", message)
        }
        std::io::ErrorKind::InvalidData | std::io::ErrorKind::InvalidInput => {
            ApiError::bad_request_with_code("skill_invalid", error.to_string())
        }
        _ => {
            tracing::warn!(error = %error, "Skill filesystem operation failed");
            ApiError::internal(message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(name: &str, body: &str) -> ProductSkillBundle {
        ProductSkillBundle {
            name: name.to_string(),
            description: "Review safely: use evidence.".to_string(),
            version: Some("1.2.0".to_string()),
            title: Some("Safe review".to_string()),
            tags: vec!["review".to_string(), "safety".to_string()],
            references: vec!["references/checklist.md".to_string()],
            body: body.to_string(),
            resources: vec![ProductSkillResourceInput {
                path: "references/checklist.md".to_string(),
                content: "Check the diff.".to_string(),
                media_type: Some("text/markdown".to_string()),
            }],
        }
    }

    #[test]
    fn file_crud_import_and_metadata_adapter_round_trip() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = temp.path().join("workspace");
        let global = temp.path().join("global");
        fs_create(&workspace);

        let created = write_skill(
            SkillScope::Workspace,
            &workspace,
            &global,
            &bundle("review", "# Steps\nRead first."),
            false,
        )
        .unwrap();
        assert_eq!(created.document.reference().to_string(), "workspace:review");
        assert_eq!(created.document.metadata().version, "1.2.0");
        assert_eq!(created.document.metadata().title, "Safe review");
        assert_eq!(created.resources.len(), 1);

        let discovered = discover_skills(SkillScope::Workspace, &workspace, &global).unwrap();
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].reference.as_ref().unwrap().name(), "review");

        let updated = write_skill(
            SkillScope::Workspace,
            &workspace,
            &global,
            &bundle("review", "# Steps\nRead the updated body."),
            true,
        )
        .unwrap();
        assert!(updated.document.procedure().body.contains("updated body"));
        delete_skill(SkillScope::Workspace, &workspace, &global, "review").unwrap();
        assert!(
            discover_skills(SkillScope::Workspace, &workspace, &global)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn invalid_import_never_replaces_an_existing_package() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = temp.path().join("workspace");
        let global = temp.path().join("global");
        fs_create(&workspace);
        write_skill(
            SkillScope::Workspace,
            &workspace,
            &global,
            &bundle("review", "original"),
            false,
        )
        .unwrap();

        let mut invalid = bundle("review", "replacement");
        invalid.description.clear();
        invalid.resources[0].path = "../outside.md".to_string();
        let error =
            write_skill(SkillScope::Workspace, &workspace, &global, &invalid, true).unwrap_err();
        assert_eq!(error.code, "skill_invalid");
        let current = read_skill(SkillScope::Workspace, &workspace, &global, "review").unwrap();
        assert_eq!(current.document.procedure().body, "original");
        assert!(!temp.path().join("outside.md").exists());
        assert!(
            discover_skills(SkillScope::Workspace, &workspace, &global)
                .unwrap()
                .iter()
                .all(|entry| !entry.name.contains("staging"))
        );
    }

    #[test]
    fn global_and_workspace_roots_are_fixed_and_distinct() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = temp.path().join("workspace");
        let database = temp.path().join("product").join("product.sqlite");
        fs_create(&workspace);
        let global = global_skill_root(&database);
        write_skill(
            SkillScope::Global,
            &workspace,
            &global,
            &bundle("review", "global body"),
            false,
        )
        .unwrap();
        assert!(global.join("review/SKILL.md").is_file());
        assert!(
            !workspace_skill_root(&workspace)
                .join("review/SKILL.md")
                .exists()
        );
    }

    #[test]
    fn invalid_utf8_and_binary_resources_fail_complete_validation() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = temp.path().join("workspace");
        let global = temp.path().join("global");
        fs_create(&workspace);
        write_skill(
            SkillScope::Workspace,
            &workspace,
            &global,
            &bundle("review", "body"),
            false,
        )
        .unwrap();
        std::fs::write(
            workspace_skill_root(&workspace).join("review/references/checklist.md"),
            [0xff, 0xfe],
        )
        .unwrap();
        assert_eq!(
            read_skill(SkillScope::Workspace, &workspace, &global, "review")
                .unwrap_err()
                .code,
            "skill_invalid"
        );
    }

    #[cfg(unix)]
    #[test]
    fn linked_resource_is_not_read_or_followed() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = temp.path().join("workspace");
        let global = temp.path().join("global");
        fs_create(&workspace);
        write_skill(
            SkillScope::Workspace,
            &workspace,
            &global,
            &bundle("review", "body"),
            false,
        )
        .unwrap();
        std::fs::write(temp.path().join("outside.md"), "outside").unwrap();
        std::os::unix::fs::symlink(
            temp.path().join("outside.md"),
            workspace_skill_root(&workspace).join("review/linked.md"),
        )
        .unwrap();
        assert!(read_skill(SkillScope::Workspace, &workspace, &global, "review").is_err());
    }

    #[test]
    fn concurrent_create_without_overwrite_has_one_winner() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = temp.path().join("workspace");
        let global = temp.path().join("global");
        fs_create(&workspace);
        let bundle = bundle("review", "body");
        let barrier = std::sync::Barrier::new(2);
        let results = std::thread::scope(|scope| {
            let handles = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        write_skill(SkillScope::Workspace, &workspace, &global, &bundle, false)
                    })
                })
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(results.iter().filter(|result| result.is_err()).count(), 1);
        let current = read_skill(SkillScope::Workspace, &workspace, &global, "review").unwrap();
        assert_eq!(current.document.procedure().body, "body");
        let entries = std::fs::read_dir(workspace_skill_root(&workspace))
            .unwrap()
            .count();
        assert_eq!(
            entries, 1,
            "losing create must not leave a backup or replace the winner"
        );
    }

    #[cfg(unix)]
    #[test]
    fn linked_root_or_ancestor_is_refused_by_read_write_and_delete() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = temp.path().join("workspace");
        let global = temp.path().join("global");
        let outside = temp.path().join("outside");
        fs_create(&workspace);
        fs_create(&outside.join("skills/review"));
        std::fs::write(
            outside.join("skills/review/SKILL.md"),
            "---\nname: review\ndescription: Outside.\n---\n\nBody.\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, workspace.join(".rove")).unwrap();

        for operation in [
            read_skill(SkillScope::Workspace, &workspace, &global, "review").map(|_| ()),
            write_skill(
                SkillScope::Workspace,
                &workspace,
                &global,
                &bundle("review", "replacement"),
                false,
            )
            .map(|_| ()),
            delete_skill(SkillScope::Workspace, &workspace, &global, "review"),
        ] {
            assert!(operation.is_err());
        }
        assert_eq!(
            std::fs::read_to_string(outside.join("skills/review/SKILL.md")).unwrap(),
            "---\nname: review\ndescription: Outside.\n---\n\nBody.\n"
        );
    }

    fn fs_create(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
    }
}
