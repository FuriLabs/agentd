use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use std::os::fd::{AsFd, AsRawFd};

fn is_executable(target: impl AsFd) -> std::io::Result<bool> {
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
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EACCES) => Ok(false),
        _ => Err(error),
    }
}

fn main() -> std::io::Result<()> {
    let fd = openat2(
        CWD,
        "/usr/bin/true",
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_MAGICLINKS,
    )?;
    assert!(is_executable(fd)?);
    Ok(())
}
