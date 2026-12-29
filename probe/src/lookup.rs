use crate::access;
use agentd_probe::{ACCESS_DENIED, SANDBOX_SEARCH_ROOTS, UNAVAILABLE};
use rustix::fs::{CWD, FileType, Mode, OFlags, ResolveFlags, fstat, openat2, readlinkat};
use std::{
    ffi::OsStr,
    io,
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::{Component, Components, Path, PathBuf},
};

const WORKSPACE: &str = "/workspace";
const MAX_SYMLINKS: usize = 40;
const NOT_FOUND: u8 = 0;

pub(super) enum SearchInventory {
    Sandbox([PathBuf; SANDBOX_SEARCH_ROOTS.len()]),
    Workspace(Vec<PathBuf>),
}

impl SearchInventory {
    pub(super) fn sandbox() -> Self {
        Self::Sandbox(SANDBOX_SEARCH_ROOTS.map(PathBuf::from))
    }

    pub(super) fn workspace(roots: &[String]) -> Self {
        Self::Workspace(
            roots
                .iter()
                .map(|root| Path::new(WORKSPACE).join(root))
                .collect(),
        )
    }

    pub(super) fn search(&self, names: &[String]) -> Vec<u8> {
        let encoded_results: io::Result<Vec<_>> =
            names.iter().map(|name| self.first_match(name)).collect();
        // An inaccessible earlier root invalidates the entire inventory.
        match encoded_results {
            Ok(encoded_results) => encoded_results,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                vec![ACCESS_DENIED; names.len()]
            }
            Err(_) => vec![UNAVAILABLE; names.len()],
        }
    }

    fn first_match(&self, name: &str) -> io::Result<u8> {
        let roots = match self {
            Self::Sandbox(paths) => paths.as_slice(),
            Self::Workspace(paths) => paths.as_slice(),
        };

        for (index, root) in roots.iter().enumerate() {
            match self.is_executable(root.join(name)) {
                Ok(true) => return Ok(u8::try_from(index + 1).expect("at most eight roots")),
                Ok(false) => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(NOT_FOUND)
    }

    fn is_executable(&self, mut path: PathBuf) -> io::Result<bool> {
        for _ in 0..=MAX_SYMLINKS {
            let Some((base, relative)) = self.allowed_path(&path) else {
                return Ok(false);
            };
            match CandidateResolution::resolve(base, relative)? {
                CandidateResolution::SymlinkTarget(next) => path = next,
                CandidateResolution::Executable => return Ok(true),
                CandidateResolution::NotExecutable => return Ok(false),
            }
        }
        Ok(false)
    }

    fn allowed_path<'a>(&self, path: &'a Path) -> Option<(&'static Path, &'a Path)> {
        let workspace = matches!(self, Self::Workspace(_)).then_some(WORKSPACE);
        SANDBOX_SEARCH_ROOTS
            .into_iter()
            .chain(workspace)
            .map(Path::new)
            .find_map(|base| {
                path.strip_prefix(base)
                    .ok()
                    .map(|relative| (base, relative))
            })
    }
}

enum CandidateResolution {
    Executable,
    NotExecutable,
    SymlinkTarget(PathBuf),
}

impl CandidateResolution {
    fn resolve(base: &Path, relative: &Path) -> io::Result<CandidateResolution> {
        let flags = OFlags::PATH | OFlags::CLOEXEC;
        let anchor = openat2(
            CWD,
            base,
            flags | OFlags::DIRECTORY,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )?;
        let mut prefix = PathBuf::new();
        let mut parts = relative.components();
        while let Some(part) = parts.next() {
            if part == Component::ParentDir {
                if !prefix.pop() {
                    return Ok(CandidateResolution::NotExecutable);
                }
                continue;
            }
            prefix.push(part);
            // Recheck every ancestor on each open, even after a concurrent rename.
            let fd = openat2(
                &anchor,
                &prefix,
                flags | OFlags::NOFOLLOW,
                Mode::empty(),
                ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
            )?;
            match FileType::from_raw_mode(fstat(&fd)?.st_mode) {
                FileType::Directory => continue,
                FileType::Symlink => {
                    prefix.pop();
                    return Self::follow_symlink(fd, base.join(prefix), parts);
                }
                FileType::RegularFile if parts.as_path().as_os_str().is_empty() => {
                    return access::is_executable(fd).map(|allowed| {
                        if allowed {
                            Self::Executable
                        } else {
                            Self::NotExecutable
                        }
                    });
                }
                _ => return Ok(CandidateResolution::NotExecutable),
            }
        }
        Ok(CandidateResolution::NotExecutable)
    }

    fn follow_symlink(
        fd: impl AsFd,
        parent: PathBuf,
        remaining: Components<'_>,
    ) -> io::Result<CandidateResolution> {
        let link = readlinkat(fd, "", Vec::new())?;
        let target = link.as_bytes();
        // A trailing slash or /. requires a directory, never a program.
        if remaining.as_path().as_os_str().is_empty()
            && (target.ends_with(b"/") || target.ends_with(b"/."))
        {
            return Ok(CandidateResolution::NotExecutable);
        }
        let mut next = parent.join(OsStr::from_bytes(target));
        next.extend(remaining);
        Ok(CandidateResolution::SymlinkTarget(next))
    }
}
