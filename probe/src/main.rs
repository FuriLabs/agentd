use agentd_probe::{
    ACCESS_DENIED, SANDBOX_SEARCH_ROOTS, UNAVAILABLE, are_valid_program_names,
    are_valid_workspace_roots,
};
use rustix::fs::{CWD, FileType, Mode, OFlags, ResolveFlags, fstat, openat2, readlinkat};
use std::os::fd::{AsFd, AsRawFd};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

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

fn main() -> ExitCode {
    let Ok(args) = std::env::args_os()
        .skip(1)
        .map(|s| s.into_string())
        .collect::<Result<Vec<_>, _>>()
    else {
        return ExitCode::FAILURE;
    };
    let Some(encoded_results) = probe(&args) else {
        return ExitCode::FAILURE;
    };
    if io::stdout().write_all(&encoded_results).is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn probe(args: &[String]) -> Option<Vec<u8>> {
    let [flag, count, items @ ..] = args else {
        return None;
    };
    let (names, roots) = items.split_at_checked(count.parse().ok()?)?;
    if !are_valid_program_names(names)
        || !are_valid_workspace_roots(roots)
        || !matches!(flag.as_str(), "0" | "1")
    {
        return None;
    }
    // An all-miss batch must not mask an unsupported effective-access syscall.
    let root = openat2(
        CWD,
        "/",
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .ok()?;
    is_executable(root).ok()?.then_some(())?;
    let mut result = Vec::new();
    if flag == "1" {
        result.extend(search(
            names,
            &SANDBOX_SEARCH_ROOTS.map(PathBuf::from),
            false,
        ));
    }
    if !roots.is_empty() {
        let paths = roots
            .iter()
            .map(|r| Path::new("/workspace").join(r))
            .collect::<Vec<_>>();
        result.extend(search(names, &paths, true));
    }
    (!result.is_empty()).then_some(result)
}

fn search(names: &[String], roots: &[PathBuf], workspace: bool) -> Vec<u8> {
    let mut encoded_results = vec![0; names.len()];
    for (record, name) in encoded_results.iter_mut().zip(names) {
        for (index, root) in roots.iter().enumerate() {
            match candidate(&root.join(name), workspace) {
                Ok(true) => {
                    *record = u8::try_from(index + 1).expect("at most eight roots");
                    break;
                }
                Ok(false) => (),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) => {}
                Err(e) => {
                    return vec![
                        if e.kind() == io::ErrorKind::PermissionDenied {
                            ACCESS_DENIED
                        } else {
                            UNAVAILABLE
                        };
                        names.len()
                    ];
                }
            }
        }
    }
    encoded_results
}

fn candidate(path: &Path, workspace: bool) -> io::Result<bool> {
    let mut path = path.to_owned();
    for _ in 0..=40 {
        let Some(base) = SANDBOX_SEARCH_ROOTS
            .into_iter()
            .chain(workspace.then_some("/workspace"))
            .find(|base| path.starts_with(base))
        else {
            return Ok(false);
        };
        let flags = OFlags::PATH | OFlags::CLOEXEC;
        let anchor = openat2(
            CWD,
            base,
            flags | OFlags::DIRECTORY,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )?;
        let mut relative = PathBuf::new();
        let mut parts = path
            .strip_prefix(base)
            .expect("matched prefix")
            .components()
            .peekable();
        let mut redirect = None;
        while let Some(part) = parts.next() {
            if part == std::path::Component::ParentDir {
                if !relative.pop() {
                    return Ok(false);
                }
                continue;
            }
            relative.push(part);
            // Recheck every ancestor on each open, even after a concurrent rename.
            let fd = openat2(
                &anchor,
                &relative,
                flags | OFlags::NOFOLLOW,
                Mode::empty(),
                ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
            )?;
            match FileType::from_raw_mode(fstat(&fd)?.st_mode) {
                FileType::Symlink => {
                    let link = readlinkat(&fd, "", Vec::new())?;
                    if parts.peek().is_none()
                        && (link.as_bytes().ends_with(b"/") || link.as_bytes().ends_with(b"/."))
                    {
                        return Ok(false);
                    }
                    relative.pop();
                    use std::os::unix::ffi::OsStrExt;
                    let mut next = Path::new(base)
                        .join(relative)
                        .join(std::ffi::OsStr::from_bytes(link.as_bytes()));
                    next.extend(parts);
                    redirect = Some(next);
                    break;
                }
                FileType::Directory => continue,
                FileType::RegularFile if parts.peek().is_none() => return is_executable(&fd),
                _ => return Ok(false),
            }
        }
        let Some(next) = redirect else {
            return Ok(false);
        };
        path = next;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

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
