//! Record each action before starting the next one. A failed write stops the turn.
use super::{Conversation, ConversationError, HistoryStage, PreparedContext, TakeAmendment};
use crate::core::conversation::{
    AssistantPart, Message, ToolCallId, ToolRequest, ToolResult, UserPart,
};
use crate::core::history::HistoryEntry;
use crate::engine::ports::history::Journal;
use crate::engine::ports::provider::{Provider, ProviderError, ProviderReplyPart};
use crate::engine::ports::tools::ToolExecutor;
use crate::engine::runs::{RunCancellation, RunEvent, RunEventKind, RunId, RunOutcome};

/// One provider exchange with an optional, single-use tool executor.
pub(crate) struct Turn<'a, S> {
    conversation: &'a mut Conversation<S>,
    run_id: RunId,
    provider: &'a mut dyn Provider,
    tool: Option<(ToolCallId, &'a mut dyn ToolExecutor)>,
    pub(super) take_amendment: Option<TakeAmendment>,
}

impl<'a, S: Journal> Turn<'a, S> {
    pub(crate) fn new(
        conversation: &'a mut Conversation<S>,
        run_id: RunId,
        provider: &'a mut dyn Provider,
    ) -> Self {
        Self {
            conversation,
            run_id,
            provider,
            tool: None,
            take_amendment: None,
        }
    }

    /// Allows one request with a fresh ID. The executor must check authorization.
    pub(crate) fn with_tool(mut self, id: ToolCallId, executor: &'a mut dyn ToolExecutor) -> Self {
        self.tool = Some((id, executor));
        self
    }

    pub(super) fn run(
        mut self,
        prompt: String,
        mut messages: Vec<Message>,
        context: Option<&mut PreparedContext>,
        cancel: &RunCancellation<'_>,
    ) -> Result<RunOutcome, ConversationError> {
        self.record_event(HistoryStage::Admission, RunEventKind::Admitted)?;
        let prompt = Message::User(vec![UserPart::Text(prompt)]);
        self.record_message(HistoryStage::Prompt, prompt.clone(), context)?;
        messages.push(prompt);
        let outcome = match self.exchange(messages, cancel) {
            Ok(outcome) => outcome,
            Err(ConversationError::Provider(provider_error)) => {
                let failed = self.event(RunEventKind::Failed);
                if let Err(error) = self.conversation.append_record(failed, None) {
                    return Err(ConversationError::ProviderAndHistory {
                        provider_error,
                        stage: HistoryStage::FinalOutcome,
                        error,
                    });
                }
                return Err(provider_error.into());
            }
            // Never append a failure event after an unacknowledged write.
            Err(error) => return Err(error),
        };
        if outcome == RunOutcome::Cancelled {
            self.record_event(
                HistoryStage::Cancellation,
                RunEventKind::CancellationRequested,
            )?;
        }
        self.record_event(HistoryStage::FinalOutcome, RunEventKind::Finished(outcome))?;
        Ok(outcome)
    }

    fn event(&self, kind: RunEventKind) -> HistoryEntry {
        HistoryEntry::Lifecycle(RunEvent::new(self.run_id, self.conversation.id, kind))
    }

    fn record_event(
        &mut self,
        stage: HistoryStage,
        kind: RunEventKind,
    ) -> Result<(), ConversationError> {
        self.conversation
            .append_record(self.event(kind), None)
            .map_err(|error| ConversationError::History { stage, error })
    }

    fn record_message(
        &mut self,
        stage: HistoryStage,
        message: Message,
        context: Option<&mut PreparedContext>,
    ) -> Result<(), ConversationError> {
        let entry = HistoryEntry::Conversation {
            session_id: self.conversation.id,
            run_id: self.run_id,
            message,
        };
        self.conversation
            .append_record(entry, context)
            .map_err(|error| ConversationError::History { stage, error })
    }

    fn exchange(
        &mut self,
        mut messages: Vec<Message>,
        cancel: &RunCancellation<'_>,
    ) -> Result<RunOutcome, ConversationError> {
        if cancel.is_requested() {
            return Ok(RunOutcome::Cancelled);
        }

        let reply = self.reply(&messages);
        if cancel.is_requested() {
            return Ok(RunOutcome::Cancelled);
        }
        let parts = reply?;
        let amendment = self
            .take_amendment
            .take()
            .and_then(|read_pending| read_pending());
        let request = parts.iter().find_map(|part| match part {
            AssistantPart::ToolRequest(request) => Some(request),
            AssistantPart::Text(_) => None,
        });
        let executor = self.tool.take();
        if let Some(text) = amendment {
            // Supersede the draft or proposed tool call before executing it.
            let steering = Message::User(vec![UserPart::Text(text)]);
            self.record_message(HistoryStage::Prompt, steering.clone(), None)?;
            messages.push(steering);
        } else if let (Some((_, executor)), Some(request)) = (executor, request) {
            self.record_message(
                HistoryStage::ToolRequest,
                Message::Assistant(parts.clone()),
                None,
            )?;
            if cancel.is_requested() {
                return Ok(RunOutcome::Cancelled);
            }
            let result =
                Message::ToolResult(ToolResult::new(request.id(), executor.execute(request)));
            self.record_message(HistoryStage::ToolResult, result.clone(), None)?;
            messages.extend([Message::Assistant(parts), result]);
        } else {
            return self.record_reply(parts);
        }
        if cancel.is_requested() {
            return Ok(RunOutcome::Cancelled);
        }
        let reply = self.reply(&messages);
        if cancel.is_requested() {
            return Ok(RunOutcome::Cancelled);
        }
        self.record_reply(reply?)
    }

    fn record_reply(&mut self, parts: Vec<AssistantPart>) -> Result<RunOutcome, ConversationError> {
        if !parts
            .iter()
            .any(|part| matches!(part, AssistantPart::Text(text) if !text.is_empty()))
        {
            return Err(ProviderError::InvalidReply.into());
        }
        self.record_message(HistoryStage::Reply, Message::Assistant(parts), None)?;
        Ok(RunOutcome::Completed)
    }

    fn reply(&mut self, messages: &[Message]) -> Result<Vec<AssistantPart>, ProviderError> {
        let (mut available_id, tools) = match &self.tool {
            Some((id, executor)) => (Some(*id), executor.tools()),
            None => (None, &[][..]),
        };
        self.provider
            .complete_with_tools(messages, tools)?
            .into_iter()
            .map(|part| match part {
                ProviderReplyPart::Text(text) => Ok(AssistantPart::Text(text)),
                ProviderReplyPart::ToolRequest { name, arguments } => {
                    let id = available_id
                        .take()
                        .ok_or(ProviderError::UnexpectedToolRequest)?;
                    Ok(AssistantPart::ToolRequest(ToolRequest::new(
                        id, name, arguments,
                    )))
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
