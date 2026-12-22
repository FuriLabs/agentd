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
    take_amendment: Option<TakeAmendment>,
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

    pub(crate) fn with_tool(mut self, id: ToolCallId, executor: &'a mut dyn ToolExecutor) -> Self {
        self.tool = Some((id, executor));
        self
    }

    pub(super) fn with_options(
        mut self,
        tools: Option<&'a mut (dyn ToolExecutor + Send + 'static)>,
        take_amendment: Option<TakeAmendment>,
    ) -> Self {
        self.take_amendment = take_amendment;
        if let Some(executor) = tools {
            // The next admission sequence is unique across reopenings.
            let sequence = self.conversation.history.sequence.saturating_add(1);
            self = self.with_tool(ToolCallId::new(sequence), executor);
        }
        self
    }

    pub(super) fn run(
        self,
        prompt: String,
        context: &mut PreparedContext,
        cancel: &RunCancellation<'_>,
    ) -> Result<RunOutcome, ConversationError> {
        let mut prior = self
            .conversation
            .history
            .recent_messages(context.remaining_bytes());
        prior.extend(context.reference.take());
        self.run_with_history(prompt, prior, Some(context), cancel)
    }

    fn run_with_history(
        mut self,
        prompt: String,
        mut messages: Vec<Message>,
        context: Option<&mut PreparedContext>,
        cancel: &RunCancellation<'_>,
    ) -> Result<RunOutcome, ConversationError> {
        self.record_event(HistoryStage::Admission, RunEventKind::Admitted)?;
        self.append_prompt(&mut messages, prompt, context)?;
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
        self.conversation.record(stage, self.event(kind), None)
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
        self.conversation.record(stage, entry, context)
    }

    fn append_prompt(
        &mut self,
        messages: &mut Vec<Message>,
        text: String,
        context: Option<&mut PreparedContext>,
    ) -> Result<(), ConversationError> {
        let prompt = Message::User(vec![UserPart::Text(text)]);
        self.record_message(HistoryStage::Prompt, prompt.clone(), context)?;
        messages.push(prompt);
        Ok(())
    }

    fn execute_tool(
        &mut self,
        parts: &[AssistantPart],
        request: &ToolRequest,
        executor: &mut dyn ToolExecutor,
        cancel: &RunCancellation<'_>,
    ) -> Result<Option<Message>, ConversationError> {
        self.record_message(
            HistoryStage::ToolRequest,
            Message::Assistant(parts.to_vec()),
            None,
        )?;
        if cancel.is_requested() {
            return Ok(None);
        }
        let result = Message::ToolResult(ToolResult::new(request.id(), executor.execute(request)));
        self.record_message(HistoryStage::ToolResult, result.clone(), None)?;
        Ok(Some(result))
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
            self.append_prompt(&mut messages, text, None)?;
        } else if let (Some((_, executor)), Some(request)) = (executor, request) {
            let Some(result) = self.execute_tool(&parts, request, executor, cancel)? else {
                return Ok(RunOutcome::Cancelled);
            };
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
