//! OS-enforced write boundaries for shell tools, including their descendants.

use std::path::{Path, PathBuf};

use crate::boundary::is_symlink_or_reparse;
use crate::environment::EnvironmentError;

const MAX_PROTECTED_METADATA_ENTRIES: usize = 100_000;

#[cfg(test)]
pub(crate) fn wrap(
    root: &Path,
    program: String,
    arguments: Vec<String>,
) -> Result<(String, Vec<String>), EnvironmentError> {
    wrap_with_writable_paths(root, &[], program, arguments)
}

pub(crate) fn wrap_with_writable_paths(
    root: &Path,
    extra_writable: &[PathBuf],
    program: String,
    arguments: Vec<String>,
) -> Result<(String, Vec<String>), EnvironmentError> {
    let root = root
        .canonicalize()
        .map_err(|_| EnvironmentError::SandboxUnavailable {
            reason: "shell sandbox workspace is unavailable".to_owned(),
        })?;
    validate_protected_metadata(&root)?;
    let mut canonical_extras = Vec::with_capacity(extra_writable.len());
    for extra in extra_writable {
        let canonical = extra
            .canonicalize()
            .map_err(|_| EnvironmentError::SandboxUnavailable {
                reason: "shell sandbox writable scratch directory is unavailable".to_owned(),
            })?;
        for protected in [".git", ".rove"] {
            let protected_path = root.join(protected);
            if canonical.starts_with(&protected_path) || protected_path.starts_with(&canonical) {
                return Err(EnvironmentError::SandboxUnavailable {
                    reason: "shell sandbox scratch directory overlaps protected metadata"
                        .to_owned(),
                });
            }
        }
        canonical_extras.push(canonical);
    }
    platform_wrap(&root, &canonical_extras, program, arguments)
}

fn validate_protected_metadata(root: &Path) -> Result<(), EnvironmentError> {
    let unavailable = |_| EnvironmentError::SandboxUnavailable {
        reason: "shell sandbox could not inspect workspace metadata paths".to_owned(),
    };
    let mut entries = 0_usize;
    for protected in [".git", ".rove"] {
        let path = root.join(protected);
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(EnvironmentError::SandboxUnavailable {
                    reason: "shell sandbox could not inspect workspace metadata paths".to_owned(),
                });
            }
        };
        if is_symlink_or_reparse(&metadata) {
            return Err(EnvironmentError::SandboxUnavailable {
                reason: "shell sandbox refuses linked workspace metadata paths".to_owned(),
            });
        }
        #[cfg(unix)]
        if metadata.is_file() && std::os::unix::fs::MetadataExt::nlink(&metadata) > 1 {
            return Err(EnvironmentError::SandboxUnavailable {
                reason: "shell sandbox refuses hard-linked workspace metadata".to_owned(),
            });
        }
        if !metadata.is_dir() {
            continue;
        }
        let mut directories = vec![path];
        while let Some(directory) = directories.pop() {
            for entry in std::fs::read_dir(directory).map_err(unavailable)? {
                let entry = entry.map_err(unavailable)?;
                entries += 1;
                if entries > MAX_PROTECTED_METADATA_ENTRIES {
                    return Err(EnvironmentError::SandboxUnavailable {
                        reason:
                            "shell sandbox workspace metadata inspection exceeded 100000 entries"
                                .to_owned(),
                    });
                }
                let entry_meta = std::fs::symlink_metadata(entry.path()).map_err(unavailable)?;
                if is_symlink_or_reparse(&entry_meta) {
                    return Err(EnvironmentError::SandboxUnavailable {
                        reason: "shell sandbox refuses links inside workspace metadata".to_owned(),
                    });
                }
                #[cfg(unix)]
                if entry_meta.is_file() && std::os::unix::fs::MetadataExt::nlink(&entry_meta) > 1 {
                    return Err(EnvironmentError::SandboxUnavailable {
                        reason: "shell sandbox refuses hard-linked workspace metadata".to_owned(),
                    });
                }
                if entry_meta.is_dir() {
                    directories.push(entry.path());
                }
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn platform_wrap(
    root: &Path,
    extra_writable: &[PathBuf],
    program: String,
    arguments: Vec<String>,
) -> Result<(String, Vec<String>), EnvironmentError> {
    let quote = |path: &Path| -> Result<String, EnvironmentError> {
        let path = path
            .to_str()
            .ok_or_else(|| EnvironmentError::SandboxUnavailable {
                reason: "shell sandbox requires a UTF-8 workspace path".to_owned(),
            })?;
        serde_json::to_string(path).map_err(|_| EnvironmentError::SandboxUnavailable {
            reason: "shell sandbox path cannot be encoded".to_owned(),
        })
    };
    let root_literal = quote(root)?;
    let mut profile = format!(
        "(version 1) (allow default) (deny file-write*) (allow file-write* (subpath {root_literal})"
    );
    for extra in extra_writable {
        let extra_literal = quote(extra)?;
        profile.push_str(&format!(" (subpath {extra_literal})"));
    }
    profile.push_str(" (literal \"/dev/null\") (literal \"/dev/tty\"))");
    for protected in [".git", ".rove"] {
        let path = quote(&root.join(protected))?;
        profile.push_str(&format!(" (deny file-write* (subpath {path}))"));
    }
    let mut wrapped = vec!["-p".to_owned(), profile, program];
    wrapped.extend(arguments);
    Ok(("/usr/bin/sandbox-exec".to_owned(), wrapped))
}

#[cfg(target_os = "linux")]
fn platform_wrap(
    root: &Path,
    extra_writable: &[PathBuf],
    program: String,
    arguments: Vec<String>,
) -> Result<(String, Vec<String>), EnvironmentError> {
    let executable = ["/usr/bin/bwrap", "/bin/bwrap"].into_iter().find(|path| Path::new(path).is_file())
        .ok_or_else(|| EnvironmentError::SandboxUnavailable { reason: "shell sandbox requires bubblewrap; install it or explicitly disable tool.shell.sandbox in trusted operator configuration".to_owned() })?;
    let mut wrapped: Vec<String> = [
        "--die-with-parent",
        "--new-session",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--bind",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let root_text = root
        .to_str()
        .ok_or_else(|| EnvironmentError::SandboxUnavailable {
            reason: "shell sandbox requires a UTF-8 workspace path".to_owned(),
        })?;
    wrapped.extend([root_text.to_owned(), root_text.to_owned()]);
    for protected in [".git", ".rove"] {
        let path = root.join(protected);
        if path.exists() {
            let path = path.to_string_lossy().into_owned();
            wrapped.extend(["--ro-bind".to_owned(), path.clone(), path]);
        }
    }
    for extra in extra_writable {
        let extra_text = extra
            .to_str()
            .ok_or_else(|| EnvironmentError::SandboxUnavailable {
                reason: "shell sandbox requires UTF-8 writable paths".to_owned(),
            })?;
        wrapped.extend([
            "--bind".to_owned(),
            extra_text.to_owned(),
            extra_text.to_owned(),
        ]);
    }
    wrapped.extend([
        "--chdir".to_owned(),
        root_text.to_owned(),
        "--".to_owned(),
        program,
    ]);
    wrapped.extend(arguments);
    Ok((executable.to_owned(), wrapped))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn platform_wrap(
    _root: &Path,
    _extra_writable: &[PathBuf],
    _program: String,
    _arguments: Vec<String>,
) -> Result<(String, Vec<String>), EnvironmentError> {
    Err(EnvironmentError::SandboxUnavailable {
        reason: "shell workspace sandbox is unavailable on this platform".to_owned(),
    })
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    #[test]
    fn protected_metadata_cannot_alias_a_writable_workspace_directory() {
        for protected in [".git", ".rove"] {
            let workspace = tempfile::TempDir::new().unwrap();
            std::fs::create_dir(workspace.path().join("metadata")).unwrap();
            std::os::unix::fs::symlink("metadata", workspace.path().join(protected)).unwrap();
            assert!(
                super::wrap(
                    workspace.path(),
                    "/bin/sh".to_owned(),
                    vec![
                        "-c".to_owned(),
                        "printf changed > metadata/config.toml".to_owned()
                    ]
                )
                .is_err()
            );
            std::fs::remove_file(workspace.path().join(protected)).unwrap();
            std::fs::create_dir(workspace.path().join(protected)).unwrap();
            std::fs::write(workspace.path().join("metadata/config.toml"), "original").unwrap();
            std::os::unix::fs::symlink(
                "../metadata/config.toml",
                workspace.path().join(protected).join("config.toml"),
            )
            .unwrap();
            assert!(
                super::wrap(
                    workspace.path(),
                    "/bin/sh".to_owned(),
                    vec![
                        "-c".to_owned(),
                        "printf changed > metadata/config.toml".to_owned()
                    ]
                )
                .is_err()
            );
        }
    }

    #[test]
    fn protected_metadata_hard_links_are_rejected() {
        for (dir, file) in [(".git", "config"), (".rove", "config.toml")] {
            let workspace = tempfile::TempDir::new().unwrap();
            std::fs::create_dir(workspace.path().join(dir)).unwrap();
            let linked_cfg = workspace.path().join("linked_cfg");
            std::fs::write(&linked_cfg, "original").unwrap();
            std::fs::hard_link(&linked_cfg, workspace.path().join(dir).join(file)).unwrap();
            let err = super::wrap(
                workspace.path(),
                "/bin/sh".to_owned(),
                vec!["-c".to_owned(), "printf changed > linked_cfg".to_owned()],
            )
            .unwrap_err();
            assert!(matches!(
                err,
                crate::environment::EnvironmentError::SandboxUnavailable { .. }
            ));
            assert_eq!(std::fs::read_to_string(linked_cfg).unwrap(), "original");
        }
    }

    #[test]
    fn workspace_package_hard_links_and_extra_writable_tmpdir_are_allowed() {
        let workspace = tempfile::TempDir::new().unwrap();
        let pkg_store = tempfile::TempDir::new().unwrap();
        let scratch = tempfile::TempDir::new().unwrap();
        let outside = tempfile::TempDir::new().unwrap();

        let store_file = pkg_store.path().join("index.js");
        std::fs::write(&store_file, "export const ok = true;\n").unwrap();
        let nm_dir = workspace.path().join("node_modules/pkg");
        std::fs::create_dir_all(&nm_dir).unwrap();
        std::fs::hard_link(&store_file, nm_dir.join("index.js")).unwrap();

        std::fs::create_dir(workspace.path().join(".git")).unwrap();
        std::fs::write(workspace.path().join(".git/config"), "[core]\n").unwrap();

        let scratch_file = scratch.path().join("probe.txt");
        let outside_file = outside.path().join("blocked.txt");
        let command = format!(
            "printf ws > inside.txt && printf tmp > '{}' && ! printf bad > '{}' && ! printf git > .git/config",
            scratch_file.display(),
            outside_file.display(),
        );
        let (program, args) = super::wrap_with_writable_paths(
            workspace.path(),
            &[scratch.path().to_path_buf()],
            "/bin/sh".to_owned(),
            vec!["-c".to_owned(), command],
        )
        .unwrap();
        let output = std::process::Command::new(program)
            .args(args)
            .current_dir(workspace.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(workspace.path().join("inside.txt")).unwrap(),
            "ws"
        );
        assert_eq!(std::fs::read_to_string(scratch_file).unwrap(), "tmp");
        assert!(!outside_file.exists());
        assert_eq!(
            std::fs::read_to_string(workspace.path().join(".git/config")).unwrap(),
            "[core]\n"
        );
    }

    #[test]
    fn child_processes_cannot_write_outside_workspace_or_through_symlinks() {
        let workspace = tempfile::TempDir::new().unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), workspace.path().join("escape")).unwrap();
        let command =
            "printf inside > inside.txt; /bin/sh -c 'printf outside > escape/outside.txt'";
        let (program, args) = super::wrap(
            workspace.path(),
            "/bin/sh".to_owned(),
            vec!["-c".to_owned(), command.to_owned()],
        )
        .unwrap();
        let output = std::process::Command::new(program)
            .args(args)
            .current_dir(workspace.path())
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert_eq!(
            std::fs::read_to_string(workspace.path().join("inside.txt")).unwrap(),
            "inside"
        );
        assert!(!outside.path().join("outside.txt").exists());
    }
}
