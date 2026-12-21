//! Streaming validation of a project's transcript.

use std::{
    io::{BufRead, Read},
    num::NonZeroUsize,
};

use crate::core::history::HistoryRecord;
use crate::core::runs::SessionId;

use super::{TranscriptError, wire::RecordEnvelope};

/// Streams one project's history and stops at the first invalid record.
pub struct TranscriptReader<R> {
    reader: R,
    session_id: SessionId,
    max_record_bytes: NonZeroUsize,
    state: ReplayState,
    line: Vec<u8>,
}

#[derive(Clone, Copy)]
enum ReplayState {
    Reading { previous_sequence: u64 },
    Stopped,
}

impl<R: BufRead> TranscriptReader<R> {
    /// Starts reading from the beginning of a project's history.
    pub fn new(reader: R, session_id: SessionId, max_record_bytes: NonZeroUsize) -> Self {
        Self {
            reader,
            session_id,
            max_record_bytes,
            state: ReplayState::Reading {
                previous_sequence: 0,
            },
            line: Vec::new(),
        }
    }
}

impl<R: BufRead> Iterator for TranscriptReader<R> {
    type Item = Result<HistoryRecord, TranscriptError>;

    fn next(&mut self) -> Option<Self::Item> {
        let ReplayState::Reading { previous_sequence } = self.state else {
            return None;
        };
        self.line.clear();

        let limit = self.max_record_bytes.get();
        let result = match (&mut self.reader)
            .take((limit as u64).saturating_add(1))
            .read_until(b'\n', &mut self.line)
        {
            Ok(0) => return None,
            Ok(bytes) if bytes > limit => Err(TranscriptError::RecordTooLong),
            Ok(_) if self.line.last() != Some(&b'\n') => Err(TranscriptError::UnterminatedRecord),
            Ok(_) => RecordEnvelope::decode(&self.line, self.session_id, previous_sequence),
            Err(error) => Err(TranscriptError::Read(error.into())),
        };
        self.state = match &result {
            Ok(record) => ReplayState::Reading {
                previous_sequence: record.sequence().get(),
            },
            Err(_) => ReplayState::Stopped,
        };
        Some(result)
    }
}
