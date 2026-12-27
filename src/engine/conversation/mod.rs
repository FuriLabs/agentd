//! Stateful conversations: validate application context, compact completed
//! exchanges when needed, then record the new turn under one run reservation.
mod compaction;
mod context;
mod errors;
mod history;
#[cfg(test)]
mod tests;
mod turn;
mod writer;

use context::PreparedContext;
pub use errors::{ConversationError, HistoryStage};
pub use history::ConversationHistory;
use turn::Turn;

use std::collections::BTreeMap;

use crate::core::context::ContextField;
use crate::core::runs::{RunId, RunOutcome, SessionId};
use crate::engine::ports::history::Journal;
use crate::engine::ports::provider::{ConnectionError, Provider};
use crate::engine::ports::tools::ToolExecutor;
use crate::engine::runs::{RunCancellation, RunCoordinator};

type Fields = BTreeMap<String, String>;
pub(crate) type TakeAmendment = Box<dyn FnOnce() -> Option<String> + Send>;

async fn connect_provider(
    model: &str,
    connect: impl AsyncFnOnce(&str) -> Result<Box<dyn Provider>, ConnectionError>,
    cancel: &RunCancellation<'_>,
) -> Result<Option<Box<dyn Provider>>, ConversationError> {
    Ok(cancel.until_cancelled(connect(model)).await.transpose()?)
}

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
    pub tools: Option<ToolGrant>,
    pub(crate) take_amendment: Option<TakeAmendment>,
}

pub struct ToolGrant {
    executor: Box<dyn ToolExecutor>,
    remaining: u32,
}

impl ToolGrant {
    pub fn new(executor: Box<dyn ToolExecutor>, limit: u32) -> Option<Self> {
        (1..=crate::configs::runs::MAX_TOOL_CALLS)
            .contains(&limit)
            .then_some(Self {
                executor,
                remaining: limit,
            })
    }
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

    pub async fn send(
        &mut self,
        runs: &RunCoordinator,
        run: RunId,
        input: TurnInput,
        connect: impl AsyncFnOnce(&str) -> Result<Box<dyn Provider>, ConnectionError>,
    ) -> Result<String, ConversationError> {
        if self.requires_reopen {
            return Err(ConversationError::Closed);
        }
        let mut context = self.prepare(&input)?;
        let outcome = runs
            .run_scoped(self.id, run, async |cancel| {
                let Some(mut provider) = connect_provider(&input.model, connect, cancel).await?
                else {
                    return Ok(RunOutcome::Cancelled);
                };
                if self.history.needs_compaction(context.bytes) {
                    self.summarize(run, provider.as_mut(), cancel).await?;
                }
                if cancel.is_requested() {
                    return Ok(RunOutcome::Cancelled);
                }
                Turn::new(self, run, provider.as_mut())
                    .with_options(input.tools, input.take_amendment)
                    .run(input.prompt, &mut context, cancel)
                    .await
            })
            .await?;
        self.completed_reply(outcome)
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
