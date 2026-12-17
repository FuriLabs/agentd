//! A recorded turn with an optional single tool call.

use crate::conversation::{Message, ToolCallId};
use crate::history::{HistoryEntry, HistoryWriter};
use crate::provider::Provider;
use crate::runs::{
    RunCancellation, RunCoordinator, RunError, RunEvent, RunEventKind, RunId, RunOutcome,
    RunWorker, SessionId,
};
use crate::tools::ToolExecutor;
use crate::{Turn, TurnError, TurnOutcome};

use super::{HistoryStage, RecordedTurnError};

/// A text prompt associated with a session and run.
#[derive(Clone, Copy, Debug)]
pub struct TurnRequest<'a> {
    session_id: SessionId,
    run_id: RunId,
    prompt: &'a str,
    prior_messages: &'a [Message],
}

impl<'a> TurnRequest<'a> {
    /// Associates a prompt with its session and run.
    pub fn new(session_id: SessionId, run_id: RunId, prompt: &'a str) -> Self {
        Self {
            session_id,
            run_id,
            prompt,
            prior_messages: &[],
        }
    }

    /// Adds previously selected messages for the same session and authorized destination.
    pub fn with_prior_messages(mut self, messages: &'a [Message]) -> Self {
        self.prior_messages = messages;
        self
    }

    /// Runs a text turn with exclusive history access until finalization.
    pub fn run(
        self,
        coordinator: &RunCoordinator,
        provider: &mut impl Provider,
        history: &mut impl HistoryWriter,
        timestamp_ms: impl FnMut() -> u64,
    ) -> Result<RunOutcome, RecordedTurnError> {
        self.run_with_reply(coordinator, provider, history, timestamp_ms)
            .map(|(outcome, _)| outcome)
    }

    /// Runs a turn that may execute one tool with a call ID unused in the session's history.
    pub fn run_with_tool(
        self,
        coordinator: &RunCoordinator,
        provider: &mut impl Provider,
        history: &mut impl HistoryWriter,
        tool: &mut impl ToolExecutor,
        call_id: ToolCallId,
        timestamp_ms: impl FnMut() -> u64,
    ) -> Result<RunOutcome, RecordedTurnError> {
        let turn = Turn::new(provider).with_tool(call_id, tool);
        TurnWorker::new(self, turn, history, timestamp_ms)
            .run_to_completion(coordinator)
            .map(|(outcome, _)| outcome)
    }

    pub(super) fn run_with_reply(
        self,
        coordinator: &RunCoordinator,
        provider: &mut impl Provider,
        history: &mut impl HistoryWriter,
        timestamp_ms: impl FnMut() -> u64,
    ) -> Result<(RunOutcome, Option<String>), RecordedTurnError> {
        TurnWorker::new(self, Turn::new(provider), history, timestamp_ms)
            .run_to_completion(coordinator)
    }
}

struct TurnWorker<'a, H, Clock> {
    request: TurnRequest<'a>,
    turn: Turn<'a>,
    history: &'a mut H,
    timestamp_ms: Clock,
    saved_reply: Option<String>,
}

impl<H: HistoryWriter, Clock: FnMut() -> u64> RunWorker for TurnWorker<'_, H, Clock> {
    type Error = RecordedTurnError;

    fn run(&mut self, cancellation: &RunCancellation<'_>) -> Result<RunOutcome, Self::Error> {
        let work = self.perform_turn(cancellation);
        self.save_outcome(work)
    }

    fn cleanup(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl<'a, H: HistoryWriter, Clock: FnMut() -> u64> TurnWorker<'a, H, Clock> {
    fn perform_turn(
        &mut self,
        cancellation: &RunCancellation<'_>,
    ) -> Result<RunOutcome, RecordedTurnError> {
        self.append(
            HistoryStage::Admission,
            self.lifecycle(RunEventKind::Admitted),
        )?;
        let request = self.request;
        let result = self.turn.run_recorded(
            request.prior_messages,
            request.prompt,
            || cancellation.is_requested(),
            |stage, message| {
                let entry = HistoryEntry::Conversation {
                    session_id: request.session_id,
                    run_id: request.run_id,
                    message,
                };
                self.history
                    .append((self.timestamp_ms)(), entry)
                    .map_err(|error| RecordedTurnError::History { stage, error })
            },
        );
        match result {
            Ok(TurnOutcome::Reply(text)) => {
                self.saved_reply = Some(text);
                Ok(RunOutcome::Completed)
            }
            Ok(TurnOutcome::Cancelled) => self.save_cancellation(),
            Err(TurnError::Provider(error)) => Err(RecordedTurnError::Provider(error)),
            Err(TurnError::Record(error)) => Err(error),
        }
    }

    fn new(
        request: TurnRequest<'a>,
        turn: Turn<'a>,
        history: &'a mut H,
        timestamp_ms: Clock,
    ) -> Self {
        Self {
            request,
            turn,
            history,
            timestamp_ms,
            saved_reply: None,
        }
    }

    fn run_to_completion(
        mut self,
        coordinator: &RunCoordinator,
    ) -> Result<(RunOutcome, Option<String>), RecordedTurnError> {
        match coordinator.run(self.request.session_id, self.request.run_id, &mut self) {
            Ok(outcome) => Ok((outcome, self.saved_reply)),
            Err(RunError::Worker(error)) => Err(error),
            Err(RunError::Admission(error)) => Err(RecordedTurnError::Admission(error)),
            Err(RunError::AdmissionUnavailable) => Err(RecordedTurnError::AdmissionUnavailable),
            Err(RunError::Cleanup { .. }) => {
                unreachable!("the text worker owns no resources to clean up")
            }
        }
    }

    fn save_cancellation(&mut self) -> Result<RunOutcome, RecordedTurnError> {
        self.append(
            HistoryStage::Cancellation,
            self.lifecycle(RunEventKind::CancellationRequested),
        )?;
        Ok(RunOutcome::Cancelled)
    }

    fn append(
        &mut self,
        stage: HistoryStage,
        entry: HistoryEntry,
    ) -> Result<(), RecordedTurnError> {
        self.history
            .append((self.timestamp_ms)(), entry)
            .map_err(|error| RecordedTurnError::History { stage, error })
    }

    fn save_outcome(
        &mut self,
        work: Result<RunOutcome, RecordedTurnError>,
    ) -> Result<RunOutcome, RecordedTurnError> {
        let (kind, provider_error) = match &work {
            Ok(outcome) => (RunEventKind::Finished(*outcome), None),
            Err(RecordedTurnError::Provider(error)) => (RunEventKind::Failed, Some(*error)),
            // A history failure already explains why this turn cannot continue;
            // appending another record would likely fail the same way.
            Err(_) => return work,
        };
        let entry = self.lifecycle(kind);
        self.history.append((self.timestamp_ms)(), entry).map_err(
            |error| match provider_error {
                Some(provider_error) => RecordedTurnError::ProviderAndHistory {
                    provider_error,
                    stage: HistoryStage::FinalOutcome,
                    error,
                },
                None => RecordedTurnError::History {
                    stage: HistoryStage::FinalOutcome,
                    error,
                },
            },
        )?;
        work
    }

    fn lifecycle(&self, kind: RunEventKind) -> HistoryEntry {
        HistoryEntry::Lifecycle(RunEvent::new(
            self.request.run_id,
            self.request.session_id,
            kind,
        ))
    }
}
