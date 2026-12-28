//! Walk one pinned directory at a time. Display paths never authorize an open.
use super::{Workspace, WorkspaceError};
use crate::adapters::execution::WorkspaceAccess;
use crate::configs::{files::MAX_PATH_BYTES, search::*};
use rustix::fs::{Dir, Mode, OFlags, ResolveFlags, openat2};
use rustix::io::Errno;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::path::Path;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SearchStopReason {
    ScanBytes,
    ResultBytes,
    Limit,
    Entries,
    Depth,
    Timeout,
    Skipped,
    Cancelled,
}

impl SearchStopReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::ScanBytes => "scan_bytes",
            Self::ResultBytes => "result_bytes",
            Self::Limit => "limit",
            Self::Entries => "entries",
            Self::Depth => "depth",
            Self::Timeout => "timeout",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
        }
    }
}

pub(super) struct SearchBudget<'a> {
    pub(super) remaining_entries: usize,
    pub(super) remaining_scan_bytes: u64,
    deadline: Instant,
    cancelled: &'a dyn Fn() -> bool,
    incomplete_reason: Option<SearchStopReason>,
}

impl<'a> SearchBudget<'a> {
    pub fn new(cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            remaining_entries: MAX_ENTRIES,
            remaining_scan_bytes: crate::configs::files::MAX_SCAN_BYTES,
            deadline: Instant::now() + TIMEOUT,
            cancelled,
            incomplete_reason: None,
        }
    }

    pub fn check(&self) -> Result<(), SearchStopReason> {
        if (self.cancelled)() {
            return Err(SearchStopReason::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(SearchStopReason::Timeout);
        }
        Ok(())
    }

    pub fn mark_skipped(&mut self) {
        self.incomplete_reason
            .get_or_insert(SearchStopReason::Skipped);
    }

    fn consume_entry(&mut self) -> Result<(), SearchStopReason> {
        self.remaining_entries = self
            .remaining_entries
            .checked_sub(1)
            .ok_or(SearchStopReason::Entries)?;
        Ok(())
    }

    pub(super) fn consume_scan_bytes(&mut self, count: usize) -> Result<(), SearchStopReason> {
        self.remaining_scan_bytes = self
            .remaining_scan_bytes
            .checked_sub(count as u64)
            .ok_or(SearchStopReason::ScanBytes)?;
        Ok(())
    }
}

pub(super) struct SearchEntry<'a> {
    pub path: &'a str,
    pub relative_path: &'a str,
    pinned: File,
}

impl SearchEntry<'_> {
    pub fn reader(&self) -> Result<File, WorkspaceError> {
        Workspace::reopen_regular(&self.pinned, WorkspaceAccess::ReadOnly)
    }
}

type EntryVisitor<'a> =
    dyn FnMut(SearchEntry<'_>, &mut SearchBudget<'_>) -> Result<(), SearchStopReason> + 'a;

impl Workspace {
    pub(super) fn walk_files(
        &self,
        root: &str,
        budget: &mut SearchBudget<'_>,
        mut visit: impl FnMut(SearchEntry<'_>, &mut SearchBudget<'_>) -> Result<(), SearchStopReason>,
    ) -> Result<Option<SearchStopReason>, WorkspaceError> {
        let directory = self
            .open_directory(Path::new(root))
            .map_err(|error| match error {
                WorkspaceError::Io(source) => WorkspaceError::SearchDirectory(source),
                other => other,
            })?;
        let mut walker = DirectoryWalker::new(root, &mut visit);
        let result = walker.descend(&directory, 0, budget);
        if (budget.cancelled)() || result == Err(SearchStopReason::Cancelled) {
            return Err(WorkspaceError::Cancelled);
        }
        Ok(result.err().or(budget.incomplete_reason))
    }
}

struct DirectoryWalker<'a> {
    relative_path_offset: usize,
    path: String,
    visit: &'a mut EntryVisitor<'a>,
}

impl<'a> DirectoryWalker<'a> {
    fn new(root: &str, visit: &'a mut EntryVisitor<'a>) -> Self {
        let path = if root == "." {
            String::new()
        } else {
            format!("{root}/")
        };
        Self {
            relative_path_offset: path.len(),
            path,
            visit,
        }
    }

    fn read_entry_names(
        budget: &mut SearchBudget<'_>,
        parent: &File,
    ) -> Result<Vec<CString>, SearchStopReason> {
        let mut names = Vec::new();
        let entries = Dir::read_from(parent).map_err(|_| SearchStopReason::Skipped)?;
        for entry in entries {
            budget.check()?;
            let entry = entry.map_err(|_| SearchStopReason::Skipped)?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            budget.consume_entry()?;
            if !name.to_bytes().starts_with(b".") {
                names.push(name.to_owned());
            }
        }
        // Never process a filesystem-dependent prefix of an oversized directory.
        names.sort_unstable();
        Ok(names)
    }

    fn open_child(parent: &File, name: &CStr, flags: OFlags) -> Result<File, Errno> {
        openat2(
            parent,
            name,
            flags | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
        )
        .map(File::from)
    }

    fn descend(
        &mut self,
        parent: &File,
        depth: usize,
        budget: &mut SearchBudget<'_>,
    ) -> Result<(), SearchStopReason> {
        let prefix = self.path.len();
        for name in Self::read_entry_names(budget, parent)? {
            budget.check()?;
            self.path.truncate(prefix);
            match self.visit_child(parent, &name, depth, budget) {
                Err(SearchStopReason::Skipped) => budget.mark_skipped(),
                result => result?,
            }
        }
        Ok(())
    }

    fn visit_child(
        &mut self,
        parent: &File,
        name: &CStr,
        depth: usize,
        budget: &mut SearchBudget<'_>,
    ) -> Result<(), SearchStopReason> {
        let text = name.to_str().map_err(|_| SearchStopReason::Skipped)?;
        if self.path.len() + text.len() > MAX_PATH_BYTES {
            return Err(SearchStopReason::Skipped);
        }
        let pinned = match Self::open_child(parent, name, OFlags::PATH) {
            Ok(file) => file,
            Err(Errno::LOOP | Errno::XDEV) => return Ok(()),
            Err(_) => return Err(SearchStopReason::Skipped),
        };
        let metadata = pinned.metadata().map_err(|_| SearchStopReason::Skipped)?;
        self.path.push_str(text);
        if Workspace::is_regular(&metadata) {
            (self.visit)(
                SearchEntry {
                    path: &self.path,
                    relative_path: &self.path[self.relative_path_offset..],
                    pinned,
                },
                budget,
            )?;
        } else if metadata.is_dir() {
            if depth == MAX_DEPTH {
                budget.incomplete_reason = Some(SearchStopReason::Depth);
                return Ok(());
            }
            let directory = Self::open_child(&pinned, c".", OFlags::DIRECTORY | OFlags::RDONLY)
                .map_err(|_| SearchStopReason::Skipped)?;
            self.path.push('/');
            self.descend(&directory, depth + 1, budget)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
