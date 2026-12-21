//! Bounded capture of the task's two output streams.

use std::io::{self, Read};

use super::{SandboxError, SandboxOutcome, SandboxResult, scope::TaskScope};

pub(super) struct TaskOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    remaining: usize,
    overflowed: bool,
}

impl TaskOutput {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            stdout: Vec::new(),
            stderr: Vec::new(),
            remaining: limit,
            overflowed: false,
        }
    }

    pub(super) fn read(&mut self, scope: &mut TaskScope) -> Result<bool, SandboxError> {
        let before = self.remaining;
        // Streams share one budget; stdout is read first when both are ready.
        self.overflowed |=
            Self::read_stream(scope.stdout(), &mut self.stdout, &mut self.remaining)?;
        if !self.overflowed {
            self.overflowed =
                Self::read_stream(scope.stderr(), &mut self.stderr, &mut self.remaining)?;
        }
        Ok(before != self.remaining)
    }

    pub(super) fn overflowed(&self) -> bool {
        self.overflowed
    }

    pub(super) fn finish(self, outcome: SandboxOutcome) -> SandboxResult {
        SandboxResult {
            outcome,
            stdout: self.stdout,
            stderr: self.stderr,
        }
    }
    fn read_stream(
        stream: &mut impl Read,
        output: &mut Vec<u8>,
        remaining: &mut usize,
    ) -> Result<bool, SandboxError> {
        let mut bytes = [0; crate::configs::sandbox::OUTPUT_BUFFER_BYTES];
        match stream.read(&mut bytes) {
            Ok(count) => {
                let retained = count.min(*remaining);
                output.extend_from_slice(&bytes[..retained]);
                *remaining -= retained;
                Ok(count > retained)
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
            Err(error) => Err(SandboxError::Monitor(error.into())),
        }
    }
}
