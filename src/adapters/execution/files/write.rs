use super::{Workspace, WorkspaceError};
use crate::configs::files::MAX_WRITE_BYTES;
use crate::utils::random_u128;
use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

impl Workspace {
    pub(super) fn write(&self, path: &Path, content: &str) -> Result<String, WorkspaceError> {
        if content.len() > MAX_WRITE_BYTES {
            return Err(WorkspaceError::TooLarge);
        }
        self.publish(path, content, None)?;
        Ok(format!("Created ({} bytes)", content.len()))
    }

    /// Stage in the destination directory so readers never see a partial file.
    pub(super) fn publish(
        &self,
        path: &Path,
        content: &str,
        original: Option<&std::fs::Metadata>,
    ) -> Result<(), WorkspaceError> {
        let name = path.file_name().ok_or(WorkspaceError::InvalidPath)?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let directory = self.open_directory(parent)?;
        let temporary = format!(".agentd-{:032x}", random_u128()?);
        let mut file = File::from(fs::openat(
            &directory,
            temporary.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        let result = (|| -> Result<(), WorkspaceError> {
            file.write_all(content.as_bytes())?;
            if let Some(metadata) = original {
                let mode = metadata.permissions().mode() & 0o777;
                file.set_permissions(std::fs::Permissions::from_mode(mode))?;
            }
            file.sync_all()?;
            let flags = match original {
                None => RenameFlags::NOREPLACE,
                Some(metadata) => {
                    Self::check_unchanged(&directory, name, metadata)?;
                    RenameFlags::empty()
                }
            };
            fs::renameat_with(&directory, temporary.as_str(), &directory, name, flags)?;
            Ok(())
        })();
        if let Err(error) = result {
            let _ = fs::unlinkat(&directory, temporary.as_str(), AtFlags::empty());
            return Err(error);
        }
        directory.sync_all().map_err(WorkspaceError::Published)?;
        Ok(())
    }
}
