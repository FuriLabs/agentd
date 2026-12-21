//! Reserve a run before opening credentials and keep it until the final write.

use crate::core::conversation::Message;
use crate::core::history::HistoryEntry;
use crate::engine::ports::history::HistoryWriter;
use crate::engine::runs::{
    RunCancellation, RunCoordinator, RunError, RunEvent, RunEventKind, RunId, RunOutcome,
    RunWorker, SessionId,
};

use super::{HistoryStage, RecordedTurnError, Turn, TurnError};

type Outcome = Result<RunOutcome, RecordedTurnError>;

#[derive(Clone, Copy)]
pub struct TurnRequest<'a> {
    session_id: SessionId,
    run_id: RunId,
    prompt: &'a str,
    prior_messages: &'a [Message],
}

impl<'a> TurnRequest<'a> {
    pub fn new(session_id: SessionId, run_id: RunId, prompt: &'a str) -> Self {
        Self {
            session_id,
            run_id,
            prompt,
            prior_messages: &[],
        }
    }

    pub fn with_prior_messages(mut self, messages: &'a [Message]) -> Self {
        self.prior_messages = messages;
        self
    }

    pub(crate) fn coordinate(
        &self,
        coordinator: &RunCoordinator,
        work: impl FnMut(&RunCancellation<'_>) -> Outcome,
    ) -> Outcome {
        let mut worker = TurnWorker(work);
        match coordinator.run(self.session_id, self.run_id, &mut worker) {
            Ok(outcome) => Ok(outcome),
            Err(RunError::Worker(error)) => Err(error),
            Err(RunError::Admission(error)) => Err(RecordedTurnError::Admission(error)),
            Err(RunError::AdmissionUnavailable) => Err(RecordedTurnError::AdmissionUnavailable),
            Err(RunError::Cleanup { .. }) => unreachable!("turn cleanup is infallible"),
        }
    }

    pub(crate) fn record(
        &self,
        mut turn: Turn<'_>,
        history: &mut impl HistoryWriter,
        cancellation: &RunCancellation<'_>,
    ) -> Outcome {
        let mut append = |stage, entry| {
            history
                .append(entry)
                .map_err(|error| RecordedTurnError::History { stage, error })
        };
        append(
            HistoryStage::Admission,
            self.lifecycle(RunEventKind::Admitted),
        )?;
        let result = turn.run(
            self.prior_messages,
            self.prompt,
            || cancellation.is_requested(),
            |stage, message| {
                append(
                    stage,
                    HistoryEntry::Conversation {
                        session_id: self.session_id,
                        run_id: self.run_id,
                        message,
                    },
                )
            },
        );
        match result {
            Ok(outcome) => {
                if outcome == RunOutcome::Cancelled {
                    append(
                        HistoryStage::Cancellation,
                        self.lifecycle(RunEventKind::CancellationRequested),
                    )?;
                }
                append(
                    HistoryStage::FinalOutcome,
                    self.lifecycle(RunEventKind::Finished(outcome)),
                )?;
                Ok(outcome)
            }
            Err(TurnError::Provider(provider_error)) => {
                if let Err(error) = history.append(self.lifecycle(RunEventKind::Failed)) {
                    return Err(RecordedTurnError::ProviderAndHistory {
                        provider_error,
                        stage: HistoryStage::FinalOutcome,
                        error,
                    });
                }
                Err(RecordedTurnError::Provider(provider_error))
            }
            // Never attempt another append after an unacknowledged write.
            Err(TurnError::Record(error)) => Err(error),
        }
    }

    fn lifecycle(&self, kind: RunEventKind) -> HistoryEntry {
        HistoryEntry::Lifecycle(RunEvent::new(self.run_id, self.session_id, kind))
    }
}

struct TurnWorker<F>(F);

impl<F: FnMut(&RunCancellation<'_>) -> Outcome> RunWorker for TurnWorker<F> {
    type Error = RecordedTurnError;

    fn run(&mut self, cancellation: &RunCancellation<'_>) -> Outcome {
        (self.0)(cancellation)
    }

    fn cleanup(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}
