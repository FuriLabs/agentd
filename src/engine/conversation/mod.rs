//! Stateful conversations: validate application context, compact completed
//! exchanges when needed, then record the new turn under one run reservation.
mod compaction;
mod context;
mod errors;
mod history;
#[cfg(test)]
mod tests;
mod writer;

use context::PreparedContext;
pub use errors::ConversationError;
pub use history::ConversationHistory;
use writer::TurnWriter;

use std::collections::BTreeMap;

use crate::core::context::ContextField;
use crate::core::conversation::ToolCallId;
use crate::core::runs::{RunId, RunOutcome, SessionId};
use crate::engine::agent::turn::{RecordedTurnError, TakeAmendment, Turn, TurnRequest};
use crate::engine::ports::history::Journal;
use crate::engine::ports::provider::{ConnectionError, Provider};
use crate::engine::ports::tools::ToolExecutor;
use crate::engine::runs::{RunCancellation, RunCoordinator};

type Fields = BTreeMap<String, String>;

pub struct Conversation<S> {
    pub storage: S,
    id: SessionId,
    history: ConversationHistory,
    session_context: Fields,
    requires_reopen: bool,
}

pub struct TurnInput {
    pub model: String,
    pub prompt: String,
    pub share_history: bool,
    pub context: Vec<ContextField>,
    /// Exists only until this turn finishes. Never restored from history.
    pub tools: Option<Box<dyn ToolExecutor + Send>>,
    pub(crate) take_amendment: Option<TakeAmendment>,
}

impl TurnInput {
    pub(crate) fn is_valid_model(model: &str) -> bool {
        !model.trim().is_empty() && model.len() <= crate::configs::provider::MAX_MODEL_BYTES
    }

    pub(crate) fn is_valid(&self) -> bool {
        Self::is_valid_model(&self.model) && !self.prompt.trim().is_empty()
    }
}

impl<S: Journal> Conversation<S> {
    pub(crate) fn context_bytes(&self) -> usize {
        self.history.context_bytes()
    }

    pub(crate) fn amendment_budget(&self, input: &TurnInput) -> Result<usize, ConversationError> {
        if self.requires_reopen {
            return Err(ConversationError::Closed);
        }
        Ok(self
            .prepare(input)?
            .remaining_bytes()
            .saturating_sub(self.context_bytes())
            // Replay joins the original prompt and its amendment with a newline.
            .saturating_sub("\n".len()))
    }

    pub(crate) fn session_id(&self) -> SessionId {
        self.id
    }

    pub fn install_history<E>(
        &mut self,
        history: ConversationHistory,
        persist: impl FnOnce(&mut S) -> Result<(), E>,
    ) -> Result<(), E> {
        self.requires_reopen = true;
        persist(&mut self.storage)?;
        self.history = history;
        self.session_context.clear();
        self.requires_reopen = false;
        Ok(())
    }

    pub fn new(id: SessionId, storage: S, history: ConversationHistory) -> Self {
        Self {
            id,
            storage,
            history,
            session_context: Fields::new(),
            requires_reopen: false,
        }
    }

    pub fn send(
        &mut self,
        runs: &RunCoordinator,
        run: RunId,
        mut input: TurnInput,
        connect: impl Fn(&str) -> Result<Box<dyn Provider>, ConnectionError>,
    ) -> Result<String, ConversationError> {
        if self.requires_reopen {
            return Err(ConversationError::Closed);
        }
        let mut context = self.prepare(&input)?;
        let request = TurnRequest::new(self.id, run, &input.prompt);
        let outcome = request.coordinate(runs, |cancel| {
            let provider = connect(&input.model);
            if cancel.is_requested() {
                return Ok(RunOutcome::Cancelled);
            }
            let mut provider = provider?;
            if self.history.needs_compaction(context.bytes) {
                self.summarize(run, provider.as_mut(), cancel)?;
            }
            if cancel.is_requested() {
                return Ok(RunOutcome::Cancelled);
            }
            self.record_turn(
                request,
                provider.as_mut(),
                input.tools.as_deref_mut(),
                input.take_amendment.take(),
                &mut context,
                cancel,
            )
        })?;
        self.completed_reply(outcome)
    }

    fn record_turn(
        &mut self,
        request: TurnRequest<'_>,
        provider: &mut dyn Provider,
        tools: Option<&mut (dyn ToolExecutor + Send + 'static)>,
        take_amendment: Option<TakeAmendment>,
        context: &mut PreparedContext,
        cancel: &RunCancellation<'_>,
    ) -> Result<RunOutcome, RecordedTurnError> {
        let mut prior = self.history.recent_messages(context.remaining_bytes());
        prior.extend(context.reference.take());
        let mut turn = Turn::new(provider);
        turn.take_amendment = take_amendment;
        if let Some(executor) = tools {
            // The next admission sequence is unique across reopenings.
            let sequence = self.history.sequence.saturating_add(1);
            turn = turn.with_tool(ToolCallId::new(sequence), executor);
        }
        let mut writer = TurnWriter {
            conversation: self,
            prompt_context: Some(context),
        };
        request
            .with_prior_messages(&prior)
            .record(turn, &mut writer, cancel)
    }

    fn completed_reply(&self, outcome: RunOutcome) -> Result<String, ConversationError> {
        if outcome != RunOutcome::Completed {
            return Err(ConversationError::Cancelled);
        }
        self.history.ensure_supported()?;
        self.history
            .latest_exchange()
            .map(|(_, reply)| reply.to_owned())
            .ok_or(ConversationError::MissingReply)
    }
}
