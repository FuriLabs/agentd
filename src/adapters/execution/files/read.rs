use super::{Workspace, WorkspaceError};
use crate::adapters::execution::WorkspaceAccess;
use crate::configs::files::{MAX_LINES, MAX_RESULT_BYTES, MAX_SCAN_BYTES};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

impl Workspace {
    pub(super) fn read(
        &self,
        path: &Path,
        offset: usize,
        limit: usize,
    ) -> Result<String, WorkspaceError> {
        if limit > MAX_LINES {
            return Err(WorkspaceError::Arguments);
        }
        let file = self.open_file(path, WorkspaceAccess::ReadOnly)?;
        let mut reader = BufReader::new(file.take(MAX_SCAN_BYTES + 1));
        for _ in 1..offset {
            if reader.skip_until(b'\n')? == 0 {
                break;
            }
        }
        let mut output = String::new();
        for index in 0..=limit {
            if reader.fill_buf()?.is_empty() {
                if reader.get_ref().limit() == 0 {
                    return Err(WorkspaceError::TooLarge);
                }
                break;
            }
            let number = offset.saturating_add(index);
            if index == limit {
                output.push_str(&format!("[continue at line {number}]"));
                break;
            }
            let mut line = Vec::new();
            reader
                .by_ref()
                .take(MAX_RESULT_BYTES as u64 + 1)
                .read_until(b'\n', &mut line)?;
            if reader.get_ref().limit() == 0 && reader.buffer().is_empty() {
                return Err(WorkspaceError::TooLarge);
            }
            let continuation = format!("[continue at line {}]", number.saturating_add(1));
            if output.len() + line.len() + number.to_string().len() + 3 + continuation.len()
                > MAX_RESULT_BYTES
            {
                if output.is_empty() {
                    return Err(WorkspaceError::TooLarge);
                }
                output.push_str(&format!("[continue at line {number}]"));
                break;
            }
            if line.contains(&0) {
                return Err(WorkspaceError::InvalidText);
            }
            let text = std::str::from_utf8(&line).map_err(|_| WorkspaceError::InvalidText)?;
            let numbered = format!("{number}: {}\n", text.trim_end_matches(['\r', '\n']));
            output.push_str(&numbered);
        }
        Ok(output)
    }
}
