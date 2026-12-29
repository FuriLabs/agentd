use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use std::io;
use std::os::fd::{AsFd, AsRawFd};

// Even a batch of misses requires kernel support for effective access checks.
pub(super) fn check_execute_access_support() -> io::Result<()> {
    let root = openat2(
        CWD,
        "/",
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?;
    if !is_executable(root)? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

pub(super) fn is_executable(target: impl AsFd) -> io::Result<bool> {
    // rustix 1.1.6 rejects EMPTY_PATH before entering the kernel.
    // SAFETY: the borrowed descriptor and empty C string live through the syscall.
    let result = unsafe {
        libc::syscall(
            libc::SYS_faccessat2,
            target.as_fd().as_raw_fd(),
            c"".as_ptr(),
            libc::X_OK,
            libc::AT_EMPTY_PATH | libc::AT_EACCESS,
        )
    };
    if result == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EACCES) => Ok(false),
        _ => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    #[test]
    fn noexec_mount_overrides_execute_bits() {
        let path = Path::new("/dev/shm").join(format!("probe-{}", std::process::id()));
        let file = std::fs::File::create_new(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        file.set_permissions(std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let flags = rustix::fs::fstatvfs(&file).unwrap().f_flag;
        assert_eq!(
            is_executable(file).unwrap(),
            !flags.contains(rustix::fs::StatVfsMountFlags::NOEXEC)
        );
    }
}
