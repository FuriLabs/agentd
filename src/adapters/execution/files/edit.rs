use super::{Workspace, WorkspaceError};
use crate::adapters::execution::WorkspaceAccess;
use crate::configs::files::{MAX_EDIT_BYTES, MAX_WRITE_BYTES};
use rustix::fs::{self, FlockOperation, Mode, OFlags};
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

impl Workspace {
    pub(super) fn edit(&self, path: &Path, old: &str, new: &str) -> Result<String, WorkspaceError> {
        if old.is_empty() || old == new {
            return Err(WorkspaceError::Arguments);
        }
        if old.len() > MAX_EDIT_BYTES || new.len() > MAX_WRITE_BYTES {
            return Err(WorkspaceError::TooLarge);
        }
        let file = self.open_file(path, WorkspaceAccess::ReadWrite)?;
        fs::flock(&file, FlockOperation::NonBlockingLockExclusive)?;
        let original = file.metadata()?;
        if original.len() > MAX_EDIT_BYTES as u64 {
            return Err(WorkspaceError::TooLarge);
        }
        let mut bytes = Vec::new();
        (&file)
            .take(MAX_EDIT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_EDIT_BYTES {
            return Err(WorkspaceError::TooLarge);
        }
        if bytes.contains(&0) {
            return Err(WorkspaceError::InvalidText);
        }
        let mut text = String::from_utf8(bytes).map_err(|_| WorkspaceError::InvalidText)?;
        let start = text.find(old).ok_or(WorkspaceError::NotUnique)?;
        if text.rfind(old) != Some(start) {
            return Err(WorkspaceError::NotUnique);
        }
        if text.len() - old.len() + new.len() > MAX_EDIT_BYTES {
            return Err(WorkspaceError::TooLarge);
        }
        text.replace_range(start..start + old.len(), new);
        self.publish(path, &text, Some(&original))?;
        Ok("Edited (1 replacement)".into())
    }

    // The lock coordinates cooperating writers. Recheck the directory entry as
    // well, since a rename can replace the locked inode.
    pub(super) fn check_unchanged(
        directory: &File,
        name: &OsStr,
        original: &Metadata,
    ) -> Result<(), WorkspaceError> {
        let current = File::from(fs::openat(
            directory,
            name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?)
        .metadata()?;
        if current.dev() != original.dev()
            || current.ino() != original.ino()
            || current.ctime() != original.ctime()
            || current.ctime_nsec() != original.ctime_nsec()
            || current.nlink() != 1
        {
            return Err(WorkspaceError::Changed);
        }
        Ok(())
    }
}
