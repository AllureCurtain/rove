//! Mode bits alone do not constrain inherited macOS extended ACLs.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;

unsafe extern "C" {
    fn acl_get_fd_np(fd: libc::c_int, acl_type: libc::c_int) -> *mut libc::c_void;
    fn acl_get_entry(
        acl: *mut libc::c_void,
        entry_id: libc::c_int,
        entry: *mut *mut libc::c_void,
    ) -> libc::c_int;
    fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
}

pub(super) fn validate(file: &File) -> io::Result<()> {
    // The live file handle prevents path substitution between metadata and ACL checks.
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), 0x100) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        // Darwin reports ENOENT for an existing file without an extended ACL.
        return if error.raw_os_error() == Some(libc::ENOENT) {
            Ok(())
        } else {
            Err(error)
        };
    }
    let mut entry = std::ptr::null_mut();
    // Darwin returns 0 for an entry and EINVAL when an empty ACL has no first entry.
    let found = unsafe { acl_get_entry(acl, 0, &mut entry) };
    let error = io::Error::last_os_error();
    unsafe {
        acl_free(acl);
    }
    if found == 0 {
        return Err(io::Error::other(
            "API token files cannot have extended ACL entries; choose a private data directory",
        ));
    }
    if error.raw_os_error() != Some(libc::EINVAL) {
        return Err(error);
    }
    Ok(())
}
