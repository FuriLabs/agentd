use super::{Workspace, WorkspaceError};
use crate::configs::files::{MAX_ENTRIES, MAX_RESULT_BYTES};
use rustix::fs::{Dir, FileType};
use std::path::Path;

impl Workspace {
    pub(super) fn list(&self, path: &Path) -> Result<String, WorkspaceError> {
        let mut entries = Vec::new();
        let mut bytes = 0;
        let mut truncated = false;
        for entry in Dir::new(self.open_directory(path)?)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .to_str()
                .map_err(|_| WorkspaceError::InvalidText)?;
            if matches!(name, "." | "..") {
                continue;
            }
            let mut label: String = name.chars().flat_map(char::escape_debug).collect();
            if entry.file_type() == FileType::Directory {
                label.push('/');
            }
            bytes += label.len() + 1;
            if entries.len() >= MAX_ENTRIES || bytes + "[truncated]".len() > MAX_RESULT_BYTES {
                truncated = true;
                break;
            }
            entries.push(label);
        }
        entries.sort_unstable();
        if truncated {
            entries.push("[truncated]".into());
        }
        Ok(entries.join("\n"))
    }
}
