//! Record each action before starting the next one. A failed write stops the turn.
use super::{Conversation, ConversationError, HistoryStage, PreparedContext, TakeAmendment};
use crate::core::conversation::{
    AssistantPart, Message, ToolCallId, ToolOutcome, ToolRequest, ToolResult, UserPart,
};
use crate::core::history::HistoryEntry;
use crate::engine::ports::history::Journal;
use crate::engine::ports::provider::{CallIds, Provider, ProviderError, ProviderReplyPart};
use crate::engine::ports::tools::ToolExecutor;
use crate::engine::runs::{RunCancellation, RunEvent, RunEventKind, RunId, RunOutcome};

struct Reply {
    parts: Vec<AssistantPart>,
    external_id: Option<String>,
}

struct StepFinalizer {
    id: ToolCallId,
    outcome: ToolOutcome,
}

impl StepFinalizer {
    async fn finish<S: Journal>(
        self,
        turn: &mut Turn<'_, S>,
        executor: &mut dyn ToolExecutor,
    ) -> Result<Message, ConversationError> {
        executor
            .completed(self.id, matches!(self.outcome, ToolOutcome::Succeeded(_)))
            .await;
        let result = Message::ToolResult(ToolResult::new(self.id, self.outcome));
        turn.record_message(HistoryStage::ToolResult, result.clone(), None)
            .await?;
        Ok(result)
    }
}

pub(super) struct Turn<'a, S> {
    ids: CallIds,
    conversation: &'a mut Conversation<S>,
    run_id: RunId,
    provider: &'a mut dyn Provider,
    tool: Option<(ToolCallId, Box<dyn ToolExecutor>)>,
    take_amendment: Option<TakeAmendment>,
}

impl<'a, S: Journal> Turn<'a, S> {
    pub(super) fn new(
        conversation: &'a mut Conversation<S>,
        run_id: RunId,
        provider: &'a mut dyn Provider,
    ) -> Self {
        Self {
            ids: CallIds::new(),
            conversation,
            run_id,
            provider,
            tool: None,
            take_amendment: None,
        }
    }

    pub(super) fn with_options(
        mut self,
        tools: Option<Box<dyn ToolExecutor>>,
        take_amendment: Option<TakeAmendment>,
    ) -> Self {
        self.take_amendment = take_amendment;
        self.tool = tools.map(|executor| {
            // The next admission sequence is unique across reopenings.
            let sequence = self.conversation.history.sequence.saturating_add(1);
            (ToolCallId::new(sequence), executor)
        });
        self
    }

    pub(super) async fn run(
        mut self,
        prompt: String,
        context: &mut PreparedContext,
        cancel: &RunCancellation<'_>,
    ) -> Result<RunOutcome, ConversationError> {
        let mut messages = self
            .conversation
            .history
            .recent_messages(context.remaining_bytes());
        messages.extend(context.reference.take());

        self.record_event(HistoryStage::Admission, RunEventKind::Admitted)
            .await?;
        self.append_prompt(&mut messages, prompt, Some(context))
            .await?;
        let outcome = match self.exchange(messages, cancel).await {
            Ok(outcome) => outcome,
            Err(ConversationError::Provider(provider_error)) => {
                let failed = self.event(RunEventKind::Failed);
                if let Err(error) = self.conversation.append_record(failed, None).await {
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
            )
            .await?;
        }
        self.record_event(HistoryStage::FinalOutcome, RunEventKind::Finished(outcome))
            .await?;
        Ok(outcome)
    }

    fn event(&self, kind: RunEventKind) -> HistoryEntry {
        HistoryEntry::Lifecycle(RunEvent::new(self.run_id, self.conversation.id, kind))
    }

    async fn record_event(
        &mut self,
        stage: HistoryStage,
        kind: RunEventKind,
    ) -> Result<(), ConversationError> {
        self.conversation
            .record(stage, self.event(kind), None)
            .await
    }

    async fn record_message(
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
        self.conversation.record(stage, entry, context).await
    }

    async fn append_prompt(
        &mut self,
        messages: &mut Vec<Message>,
        text: String,
        context: Option<&mut PreparedContext>,
    ) -> Result<(), ConversationError> {
        let prompt = Message::User(vec![UserPart::Text(text)]);
        self.record_message(HistoryStage::Prompt, prompt.clone(), context)
            .await?;
        messages.push(prompt);
        Ok(())
    }

    async fn execute_tool(
        &mut self,
        parts: &[AssistantPart],
        request: &ToolRequest,
        external_id: Option<String>,
        mut executor: Box<dyn ToolExecutor>,
        cancel: &RunCancellation<'_>,
    ) -> Result<Option<Message>, ConversationError> {
        self.record_message(
            HistoryStage::ToolRequest,
            Message::Assistant(parts.to_vec()),
            None,
        )
        .await?;
        if let Some(id) = external_id {
            self.ids.insert(request.id(), id);
        }
        let authorization = if cancel.is_requested() {
            Ok(())
        } else {
            executor.authorize(request).await
        };
        let outcome = match authorization {
            Err(error) => ToolOutcome::Failed(error.to_string()),
            Ok(()) if cancel.is_requested() => ToolOutcome::Failed("cancelled".into()),
            Ok(()) => {
                let work_request = request.clone();
                let token = cancel.worker_token();
                let work = tokio::task::spawn_blocking(move || {
                    let outcome = if token.is_cancelled() {
                        ToolOutcome::Failed("cancelled".into())
                    } else {
                        executor.execute(&work_request)
                    };
                    (executor, outcome)
                })
                .await;
                match work {
                    Ok((returned, outcome)) => {
                        executor = returned;
                        outcome
                    }
                    Err(error) => {
                        let result = ToolResult::new(
                            request.id(),
                            ToolOutcome::Failed("tool outcome unknown".into()),
                        );
                        self.record_message(
                            HistoryStage::ToolResult,
                            Message::ToolResult(result),
                            None,
                        )
                        .await?;
                        self.record_event(HistoryStage::FinalOutcome, RunEventKind::Failed)
                            .await?;
                        return Err(error.into());
                    }
                }
            }
        };
        let result = StepFinalizer {
            id: request.id(),
            outcome,
        }
        .finish(self, executor.as_mut())
        .await?;
        Ok((!cancel.is_requested()).then_some(result))
    }

    async fn exchange(
        &mut self,
        mut messages: Vec<Message>,
        cancel: &RunCancellation<'_>,
    ) -> Result<RunOutcome, ConversationError> {
        let Some(reply) = cancel.until_cancelled(self.reply(&messages)).await else {
            return Ok(RunOutcome::Cancelled);
        };
        let Reply { parts, external_id } = reply?;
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
            self.append_prompt(&mut messages, text, None).await?;
        } else if let (Some((_, executor)), Some(request)) = (executor, request) {
            let Some(result) = self
                .execute_tool(&parts, request, external_id, executor, cancel)
                .await?
            else {
                return Ok(RunOutcome::Cancelled);
            };
            messages.extend([Message::Assistant(parts), result]);
        } else {
            return self.record_reply(parts).await;
        }
        let Some(reply) = cancel.until_cancelled(self.reply(&messages)).await else {
            return Ok(RunOutcome::Cancelled);
        };
        self.record_reply(reply?.parts).await
    }

    async fn record_reply(
        &mut self,
        parts: Vec<AssistantPart>,
    ) -> Result<RunOutcome, ConversationError> {
        if !parts
            .iter()
            .any(|part| matches!(part, AssistantPart::Text(text) if !text.is_empty()))
        {
            return Err(ProviderError::InvalidReply.into());
        }
        self.record_message(HistoryStage::Reply, Message::Assistant(parts), None)
            .await?;
        Ok(RunOutcome::Completed)
    }

    async fn reply(&mut self, messages: &[Message]) -> Result<Reply, ProviderError> {
        let (mut available_id, tools) = match &self.tool {
            Some((id, executor)) => (Some(*id), executor.tools()),
            None => (None, &[][..]),
        };
        let reply = self
            .provider
            .complete_with_tools(messages, tools, &self.ids)
            .await?;
        let mut parts = Vec::with_capacity(reply.len());
        let mut external_id = None;
        for part in reply {
            parts.push(match part {
                ProviderReplyPart::Text(text) => AssistantPart::Text(text),
                ProviderReplyPart::ToolRequest {
                    name,
                    arguments,
                    external_id: wire_id,
                } => {
                    external_id = wire_id;
                    let id = available_id
                        .take()
                        .ok_or(ProviderError::UnexpectedToolRequest)?;
                    AssistantPart::ToolRequest(ToolRequest::new(id, name, arguments))
                }
            });
        }
        Ok(Reply { parts, external_id })
    }
}

#[cfg(test)]
mod tests;
