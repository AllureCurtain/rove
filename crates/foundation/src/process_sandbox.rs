//! OS-enforced write boundaries for shell tools, including their descendants.

use std::path::Path;

use crate::environment::EnvironmentError;

pub(crate) fn wrap(
    root: &Path,
    program: String,
    arguments: Vec<String>,
) -> Result<(String, Vec<String>), EnvironmentError> {
    let root = root
        .canonicalize()
        .map_err(|_| EnvironmentError::SandboxUnavailable {
            reason: "shell sandbox workspace is unavailable".to_owned(),
        })?;
    for protected in [".git", ".rove"] {
        match std::fs::symlink_metadata(root.join(protected)) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(EnvironmentError::SandboxUnavailable {
                    reason: "shell sandbox refuses linked workspace metadata paths".to_owned(),
                });
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(EnvironmentError::SandboxUnavailable {
                    reason: "shell sandbox could not inspect workspace metadata paths".to_owned(),
                });
            }
        }
    }
    reject_shared_inodes(&root)?;
    platform_wrap(&root, program, arguments)
}

#[cfg(unix)]
fn reject_shared_inodes(root: &Path) -> Result<(), EnvironmentError> {
    use std::os::unix::fs::MetadataExt;

    let mut directories = vec![root.to_owned()];
    let mut entries = 0_usize;
    let unavailable = |_| EnvironmentError::SandboxUnavailable {
        reason: "shell sandbox could not inspect the workspace write boundary".to_owned(),
    };
    while let Some(directory) = directories.pop() {
        let protected =
            directory.starts_with(root.join(".git")) || directory.starts_with(root.join(".rove"));
        for entry in std::fs::read_dir(directory).map_err(unavailable)? {
            let entry = entry.map_err(unavailable)?;
            entries += 1;
            if entries > 100_000 {
                return Err(EnvironmentError::SandboxUnavailable {
                    reason: "shell sandbox workspace inspection exceeded 100000 entries".to_owned(),
                });
            }
            let metadata = std::fs::symlink_metadata(entry.path()).map_err(unavailable)?;
            if protected && metadata.file_type().is_symlink() {
                return Err(EnvironmentError::SandboxUnavailable {
                    reason: "shell sandbox refuses links inside workspace metadata".to_owned(),
                });
            }
            if metadata.is_file() && metadata.nlink() > 1 {
                return Err(EnvironmentError::SandboxUnavailable {
                    reason: "shell sandbox refuses files with multiple hard links".to_owned(),
                });
            }
            if metadata.is_dir() {
                directories.push(entry.path());
            }
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn reject_shared_inodes(_root: &Path) -> Result<(), EnvironmentError> {
    Ok(())
}

#[cfg(target_os = "macos")]
fn platform_wrap(
    root: &Path,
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
        "(version 1) (allow default) (deny file-write*) (allow file-write* (subpath {root_literal}) (literal \"/dev/null\") (literal \"/dev/tty\"))"
    );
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
    fn preexisting_hard_links_are_rejected() {
        let workspace = tempfile::TempDir::new().unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        let victim = outside.path().join("victim");
        std::fs::write(&victim, "unchanged").unwrap();
        std::fs::hard_link(&victim, workspace.path().join("linked")).unwrap();
        assert!(
            super::wrap(
                workspace.path(),
                "/bin/sh".to_owned(),
                vec!["-c".to_owned(), "printf escaped > linked".to_owned()]
            )
            .is_err()
        );
        assert_eq!(std::fs::read_to_string(victim).unwrap(), "unchanged");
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
