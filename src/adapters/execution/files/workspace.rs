use super::WorkspaceError;
use super::search::SearchReport;
use super::search::ValidatedSearch;
use crate::adapters::execution::WorkspaceAccess;
use crate::core::conversation::{ToolOutcome, ToolRequest};
use crate::core::tools::{FileOperation, Tool, ToolOperation};
use crate::engine::ports::tools::{ToolExecution, ToolExecutor, ToolSummary};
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

impl From<SearchReport> for ToolExecution {
    fn from(output: SearchReport) -> Self {
        Self {
            outcome: ToolOutcome::Succeeded(output.json),
            summary: ToolSummary::Search {
                count: output.count,
                reason: output.reason.map(|reason| reason.code()),
            },
        }
    }
}

impl Workspace {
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
    ) -> Result<ToolExecution, WorkspaceError> {
        let tool = self
            .tools()
            .iter()
            .find(|tool| tool.name() == request.name())
            .ok_or(WorkspaceError::Unavailable)?;
        let Some(ToolOperation::File(operation)) = tool.parse_arguments(request.arguments()) else {
            return Err(WorkspaceError::Arguments);
        };
        let success = |text| ToolExecution::from(ToolOutcome::Succeeded(text));
        match operation {
            FileOperation::Read {
                path,
                offset,
                limit,
            } => self.read(path, offset, limit).map(success),
            FileOperation::Glob(args) => {
                let search = ValidatedSearch::for_glob(&args)?;
                self.glob(&search, &mut super::traversal::SearchBudget::new(cancelled))
                    .map(Into::into)
            }
            FileOperation::Grep(args) => {
                let search = ValidatedSearch::for_grep(&args)?;
                self.grep(&search, &mut super::traversal::SearchBudget::new(cancelled))
                    .map(Into::into)
            }
            FileOperation::List { path } => self.list(path).map(success),
            FileOperation::Write { path, content } => self.write(path, content).map(success),
            FileOperation::Edit { path, old, new } => self.edit(path, old, new).map(success),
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

    fn execute(&mut self, request: &ToolRequest, cancelled: &dyn Fn() -> bool) -> ToolExecution {
        self.dispatch(request, cancelled)
            .unwrap_or_else(ToolExecution::from)
    }
}
