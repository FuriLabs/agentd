//! Encodes and decodes v1 transcript records.

use std::{
    io::{self, Write},
    num::NonZeroUsize,
};

use crate::adapters::logging::TracedError;
use serde::Deserialize;

use crate::core::history::HistoryRecord;
use crate::core::runs::SessionId;

use super::{TranscriptError, wire::RecordEnvelope};
use crate::configs::storage::VERSION;

impl<'a> RecordEnvelope<'a> {
    pub(super) fn encode(
        record: &'a HistoryRecord,
        max_record_bytes: NonZeroUsize,
    ) -> Result<Vec<u8>, TranscriptError> {
        let envelope = Self::from_record(record)?;
        let mut line = BoundedLine {
            bytes: Vec::new(),
            limit: max_record_bytes.get() - 1, // Reserve one byte for the newline.
        };
        serde_json::to_writer(&mut line, &envelope).map_err(|error| {
            if error.is_io() {
                TranscriptError::RecordTooLong
            } else {
                TranscriptError::Serialization(TracedError::capture(error))
            }
        })?;
        line.bytes.push(b'\n');
        Ok(line.bytes)
    }

    pub(super) fn decode(
        line: &[u8],
        expected_session: SessionId,
        previous: u64,
    ) -> Result<HistoryRecord, TranscriptError> {
        let envelope: Self =
            serde_json::from_slice(line).map_err(|error| Self::decode_error(line, error))?;
        envelope.into_record(expected_session, previous)
    }

    fn decode_error(line: &[u8], error: serde_json::Error) -> TranscriptError {
        if !error.is_data() {
            return TranscriptError::MalformedJson(error);
        }
        // An unfamiliar version may not have any other v1 fields.
        serde_json::from_slice::<VersionHeader>(line)
            .ok()
            .filter(|header| header.version != VERSION)
            .map_or(TranscriptError::InvalidRecord(error), |header| {
                TranscriptError::UnsupportedVersion(header.version)
            })
    }
}

#[derive(Deserialize)]
struct VersionHeader {
    version: u64,
}

struct BoundedLine {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for BoundedLine {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other("transcript record size limit exceeded"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
