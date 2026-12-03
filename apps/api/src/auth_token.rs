//! Private, durable credentials for the local API host.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use base64::Engine;
use rand::RngCore;

#[cfg(windows)]
#[path = "auth_token_windows.rs"]
mod windows;

#[cfg(target_os = "macos")]
#[path = "auth_token_macos.rs"]
mod macos;

const TOKEN_BYTES: usize = 32;
const ENCODED_TOKEN_BYTES: usize = 43;

pub(crate) fn token_path(database: &Path) -> std::io::Result<PathBuf> {
    database
        .parent()
        .map(|path| path.join("api-token"))
        .ok_or_else(|| std::io::Error::other("product data directory is missing"))
}

pub(crate) fn load_or_create(path: &Path) -> std::io::Result<String> {
    match read_token(path) {
        Ok(token) => return Ok(token),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("token directory is missing"))?;
    std::fs::create_dir_all(parent)?;
    let mut bytes = [0u8; TOKEN_BYTES];
    rand::rngs::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| std::io::Error::other("operating system randomness unavailable"))?;
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    #[cfg(not(windows))]
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(windows)]
    let mut temporary = tempfile::Builder::new().make_in(parent, windows::create_private)?;
    #[cfg(target_os = "macos")]
    macos::validate(temporary.as_file())?;
    temporary.write_all(token.as_bytes())?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(path) {
        Ok(_) => {
            #[cfg(unix)]
            std::fs::File::open(parent)?.sync_all()?;
            Ok(token)
        }
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => read_token(path),
        Err(error) => Err(error.error),
    }
}

fn read_token(path: &Path) -> std::io::Result<String> {
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(std::io::Error::other("token is not a regular private file"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != ENCODED_TOKEN_BYTES as u64 {
        return Err(std::io::Error::other(
            "token file has an invalid size or type",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o077 != 0 || metadata.nlink() != 1 {
            return Err(std::io::Error::other(
                "token file must be private and have one link",
            ));
        }
    }
    #[cfg(windows)]
    {
        windows::validate(&file)?;
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(std::io::Error::other("token file is a reparse point"));
        }
    }
    #[cfg(target_os = "macos")]
    macos::validate(&file)?;
    let mut token = String::new();
    file.take((ENCODED_TOKEN_BYTES + 1) as u64)
        .read_to_string(&mut token)?;
    if token.len() != ENCODED_TOKEN_BYTES
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(std::io::Error::other("invalid private token encoding"));
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_private_stable_and_published_atomically() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("api-token");
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || load_or_create(&path).unwrap())
            })
            .collect();
        let values: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert!(values.iter().all(|token| token == &values[0]));
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(&values[0])
                .unwrap()
                .len(),
            TOKEN_BYTES
        );
        assert_eq!(read_token(&path).unwrap(), values[0]);
        std::fs::write(&path, "partial").unwrap();
        assert!(load_or_create(&path).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn credentials_reject_inherited_windows_access_lists() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("api-token");
        std::fs::write(&path, "a".repeat(ENCODED_TOKEN_BYTES)).unwrap();
        assert!(
            std::process::Command::new("icacls")
                .arg(&path)
                .args(["/grant", "*S-1-1-0:R"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(load_or_create(&path).is_err());
        std::fs::remove_file(&path).unwrap();
        let token = load_or_create(&path).unwrap();
        assert_eq!(read_token(&path).unwrap(), token);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn extended_acls_are_rejected_before_secret_bytes_are_written_or_loaded() {
        use std::process::Command;
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("api-token");
        let status = Command::new("/bin/chmod").args(["+a", "everyone allow read,readattr,readextattr,readsecurity,file_inherit,directory_inherit"])
            .arg(temp.path()).status().unwrap();
        assert!(status.success());
        assert!(load_or_create(&path).is_err());
        assert!(!path.exists());
        assert!(
            Command::new("/bin/chmod")
                .arg("-N")
                .arg(temp.path())
                .status()
                .unwrap()
                .success()
        );
        load_or_create(&path).unwrap();
        assert!(
            Command::new("/bin/chmod")
                .args(["+a", "everyone allow read"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        assert!(load_or_create(&path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn credentials_reject_links_and_public_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("api-token");
        let other = temp.path().join("other");
        load_or_create(&other).unwrap();
        symlink(&other, &path).unwrap();
        assert!(load_or_create(&path).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::hard_link(&other, &path).unwrap();
        assert!(load_or_create(&path).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_or_create(&other).is_err());
    }
}
