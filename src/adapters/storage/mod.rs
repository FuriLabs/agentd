mod codec;
mod errors;
mod reader;
#[cfg(test)]
mod tests;
mod wire;

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, Write};
use std::sync::Arc;

use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{FileExt, MetadataExt};

use rustix::fs::{self, FlockOperation, MemfdFlags, Mode, OFlags, SealFlags};
use rustix::io::Errno;

use crate::configs::storage::{HISTORY_FILE, LINE_LIMIT, TRANSFER_LIMIT};
use crate::core::history::HistoryRecord;
use crate::core::runs::SessionId;
use crate::engine::conversation::{Conversation, ConversationHistory};
use crate::engine::ports::history::{HistoryWriteError, Journal};
pub use errors::{StorageError, TranscriptError};
use reader::TranscriptReader;
use wire::RecordEnvelope;

const HISTORY_SEALS: SealFlags = SealFlags::WRITE
    .union(SealFlags::GROW)
    .union(SealFlags::SHRINK);

// The sender can change a shared file offset even after sealing the file.
struct SnapshotReader<'a> {
    file: &'a File,
    offset: usize,
    size: usize,
}

impl<'a> SnapshotReader<'a> {
    fn new(file: &'a File) -> Result<Self, StorageError> {
        let size = file.metadata()?.len();
        if size > TRANSFER_LIMIT as u64 {
            return Err(StorageError::TooLarge);
        }
        Ok(Self {
            file,
            offset: 0,
            size: size as usize,
        })
    }
}

impl Read for SnapshotReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let len = buffer.len().min(self.size - self.offset);
        self.file
            .read_exact_at(&mut buffer[..len], self.offset as u64)?;
        self.offset += len;
        Ok(len)
    }
}

pub enum Transcript {
    Memory(Vec<u8>),
    File(Arc<File>),
}

impl Transcript {
    pub fn open(
        id: SessionId,
        directory: Option<OwnedFd>,
    ) -> Result<Conversation<Self>, StorageError> {
        let Some(directory) = directory else {
            return Ok(Conversation::new(
                id,
                Self::Memory(Vec::new()),
                ConversationHistory::default(),
            ));
        };
        let mut file = Self::open_file(&directory)?;
        fs::flock(&file, FlockOperation::NonBlockingLockExclusive).map_err(StorageError::lock)?;
        fs::fsync(&directory).map_err(std::io::Error::from)?;
        let replay = Self::replay(id, &mut file)?;
        Ok(Conversation::new(id, Self::File(Arc::new(file)), replay))
    }

    fn open_file(directory: &OwnedFd) -> Result<File, StorageError> {
        let flags = OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::APPEND | OFlags::CLOEXEC;
        match fs::openat(directory, HISTORY_FILE, flags, Mode::RUSR | Mode::WUSR) {
            Ok(fd) => return Ok(File::from(fd)),
            Err(Errno::EXIST) => {}
            Err(error) => return Err(std::io::Error::from(error).into()),
        }
        let fd = fs::openat(
            directory,
            HISTORY_FILE,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(std::io::Error::from)?;
        let entry = File::from(fd);
        let metadata = entry.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(StorageError::InvalidFile);
        }
        Ok(File::options()
            .read(true)
            .append(true)
            .open(format!("/proc/self/fd/{}", entry.as_raw_fd()))?)
    }

    fn replay(id: SessionId, source: impl Read) -> Result<ConversationHistory, StorageError> {
        let mut history = ConversationHistory::default();
        for record in TranscriptReader::new(BufReader::new(source), id, LINE_LIMIT) {
            history.apply_record(record?)?;
        }
        Ok(history)
    }

    fn is_empty(&self) -> Result<bool, StorageError> {
        match self {
            Self::Memory(bytes) => Ok(bytes.is_empty()),
            Self::File(file) => Ok(file.metadata()?.len() == 0),
        }
    }

    pub fn export(&self) -> Result<OwnedFd, StorageError> {
        let fd = fs::memfd_create(
            "agentd-history",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .map_err(io::Error::from)?;
        let mut snapshot = File::from(fd);
        match self {
            Self::Memory(bytes) => snapshot.write_all(bytes)?,
            Self::File(file) => {
                io::copy(&mut SnapshotReader::new(file)?, &mut snapshot)?;
            }
        }
        snapshot.rewind()?;
        fs::fcntl_add_seals(&snapshot, HISTORY_SEALS | SealFlags::SEAL).map_err(io::Error::from)?;
        Ok(snapshot.into())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), StorageError> {
        match self {
            Self::Memory(buffer) => {
                if buffer.len() + bytes.len() > TRANSFER_LIMIT {
                    return Err(StorageError::TooLarge);
                }
                buffer.extend_from_slice(bytes);
            }
            Self::File(file) => {
                let mut file = file.as_ref();
                file.write_all(bytes)
                    .map_err(|error| TranscriptError::Write(error.into()))?;
                file.sync_all()
                    .map_err(|error| TranscriptError::Sync(error.into()))?;
            }
        }
        Ok(())
    }

    async fn append_line(&mut self, line: Vec<u8>) -> Result<(), HistoryWriteError> {
        let result = if let Self::File(file) = self {
            let mut transcript = Self::File(Arc::clone(file));
            tokio::task::spawn_blocking(move || transcript.write(&line))
                .await
                .map_err(|error| HistoryWriteError::Write(Box::new(error)))?
        } else {
            self.write(&line)
        };
        result.map_err(|error| HistoryWriteError::Write(Box::new(error)))
    }
}

impl Journal for Transcript {
    fn validate(&self, record: &HistoryRecord) -> Result<(), HistoryWriteError> {
        RecordEnvelope::encode(record, LINE_LIMIT)
            .map(drop)
            .map_err(|error| HistoryWriteError::Encoding(Box::new(error)))
    }
    fn persistent(&self) -> bool {
        matches!(self, Self::File(_))
    }
    async fn append(&mut self, record: &HistoryRecord) -> Result<(), HistoryWriteError> {
        let line = RecordEnvelope::encode(record, LINE_LIMIT)
            .map_err(|error| HistoryWriteError::Encoding(Box::new(error)))?;
        self.append_line(line).await
    }
}

impl Conversation<Transcript> {
    pub fn import_history(&mut self, fd: OwnedFd) -> Result<(), StorageError> {
        let snapshot = File::from(fd);
        if !fs::fcntl_get_seals(&snapshot).is_ok_and(|seals| seals.contains(HISTORY_SEALS)) {
            return Err(StorageError::InvalidSnapshot);
        }
        let reader = SnapshotReader::new(&snapshot)?;
        if !self.storage.is_empty()? {
            return Err(StorageError::NotEmpty);
        }
        let mut history = ConversationHistory::default();
        let mut canonical = Vec::new();
        for record in TranscriptReader::new(BufReader::new(reader), self.session_id(), LINE_LIMIT) {
            let record = record?;
            let line = RecordEnvelope::encode(&record, LINE_LIMIT)?;
            if canonical.len() + line.len() > TRANSFER_LIMIT {
                return Err(StorageError::TooLarge);
            }
            canonical.extend(line);
            history.apply_record(record)?;
        }
        self.install_history(history, |storage| storage.write(&canonical))?;
        Ok(())
    }
}
