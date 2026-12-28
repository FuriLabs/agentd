use super::WorkspaceError;
use crate::adapters::execution::WorkspaceAccess;
use crate::core::conversation::{ToolOutcome, ToolRequest};
use crate::core::tools::{FileOperation, Tool};
use crate::engine::ports::tools::ToolExecutor;
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// One explicitly granted directory. Paths never resolve against the daemon's cwd.
pub struct Workspace {
    pub(in crate::adapters::execution) directory: File,
    pub(in crate::adapters::execution) access: WorkspaceAccess,
}

impl Workspace {
    #[expect(dead_code, reason = "pending bounded workspace text search")]
    fn grep(&self, _pattern: &str) -> Result<String, WorkspaceError> {
        todo!("Find text in files")
    }

    #[expect(dead_code, reason = "pending patch preview and approval")]
    fn patch(&self, _path: &Path, _diff: &str) -> Result<String, WorkspaceError> {
        todo!("Apply approved changes to one file")
    }

    /// Reject non-directory grants before accepting requests.
    pub fn new(directory: OwnedFd, access: WorkspaceAccess) -> io::Result<Self> {
        let directory = File::from(directory);
        if !directory.metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(Self { directory, access })
    }

    fn dispatch(
        &self,
        request: &ToolRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String, WorkspaceError> {
        let tool = self
            .tools()
            .iter()
            .find(|tool| tool.name() == request.name())
            .ok_or(WorkspaceError::Unavailable)?;
        match tool
            .parse_arguments(request.arguments())
            .ok_or(WorkspaceError::Arguments)?
        {
            FileOperation::Read {
                path,
                offset,
                limit,
            } => self.read(path, offset, limit),
            FileOperation::Glob(args) => {
                let limit = super::search::validate_search(&args, tool)?;
                self.glob(
                    args.path,
                    args.pattern,
                    limit,
                    &mut super::traversal::SearchBudget::new(cancelled),
                )
            }
            FileOperation::Grep(args) => {
                super::search::validate_search(&args, tool)?;
                Err(WorkspaceError::Unavailable)
            }
            FileOperation::List { path } => self.list(path),
            FileOperation::Write { path, content } => self.write(path, content),
            FileOperation::Edit { path, old, new } => self.edit(path, old, new),
        }
    }

    fn open(&self, path: &Path, flags: OFlags) -> Result<File, WorkspaceError> {
        let fd = openat2(
            &self.directory,
            path,
            flags | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
        )?;
        Ok(fd.into())
    }

    pub(super) fn open_directory(&self, path: &Path) -> Result<File, WorkspaceError> {
        self.open(path, OFlags::RDONLY | OFlags::DIRECTORY)
    }

    pub(super) fn open_file(
        &self,
        path: &Path,
        access: WorkspaceAccess,
    ) -> Result<File, WorkspaceError> {
        // Inspect before opening for I/O: a FIFO could block and a device could have side effects.
        let pinned = self.open(path, OFlags::PATH)?;
        Self::reopen_regular(&pinned, access)
    }

    pub(super) fn is_regular(metadata: &std::fs::Metadata) -> bool {
        metadata.is_file() && metadata.nlink() == 1
    }

    pub(super) fn reopen_regular(
        pinned: &File,
        access: WorkspaceAccess,
    ) -> Result<File, WorkspaceError> {
        if !Self::is_regular(&pinned.metadata()?) {
            return Err(WorkspaceError::InvalidFile);
        }
        Ok(File::options()
            .read(true)
            .write(access == WorkspaceAccess::ReadWrite)
            .open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))?)
    }
}

impl ToolExecutor for Workspace {
    fn tools(&self) -> &[Tool] {
        match self.access {
            WorkspaceAccess::ReadOnly => Tool::READ_ONLY,
            WorkspaceAccess::ReadWrite => Tool::READ_WRITE,
        }
    }

    fn execute(&mut self, request: &ToolRequest, cancelled: &dyn Fn() -> bool) -> ToolOutcome {
        match self.dispatch(request, cancelled) {
            Ok(result) => ToolOutcome::Succeeded(result),
            Err(error @ WorkspaceError::Published(_)) => ToolOutcome::Uncertain(error.to_string()),
            Err(error) => ToolOutcome::Failed(error.to_string()),
        }
    }
}
