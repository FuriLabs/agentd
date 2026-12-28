//! Record each action before starting the next one. A failed write stops the turn.
use super::{
    Conversation, ConversationError, HistoryStage, PreparedContext, TakeAmendment, ToolGrant,
};
mod budget;
use crate::core::conversation::{
    AssistantPart, Message, ToolCallId, ToolOutcome, ToolRequest, ToolResult, UserPart,
};
use crate::core::history::HistoryEntry;
use crate::engine::ports::history::Journal;
use crate::engine::ports::provider::{CallIds, Provider, ProviderError, ProviderReplyPart};
use crate::engine::ports::tools::{AuthorizationError, ToolExecution, ToolExecutor};
use crate::engine::runs::{RunCancellation, RunEvent, RunEventKind, RunId, RunOutcome};
use budget::ToolBudget;

struct Reply {
    parts: Vec<AssistantPart>,
    external_id: Option<String>,
}

struct StepFinalizer {
    id: ToolCallId,
    execution: ToolExecution,
}

impl ToolGrant {
    async fn execute(
        mut self,
        request: &ToolRequest,
        cancel: &RunCancellation<'_>,
    ) -> Result<(Self, ToolExecution), tokio::task::JoinError> {
        let request = request.clone();
        let token = cancel.worker_token();
        tokio::task::spawn_blocking(move || {
            // Cancellation can arrive while this task waits for a worker.
            let execution = if token.is_cancelled() {
                ToolOutcome::Failed("cancelled".into()).into()
            } else {
                self.executor.execute(&request, &|| token.is_cancelled())
            };
            (self, execution)
        })
        .await
    }
}

impl StepFinalizer {
    async fn finish<S: Journal>(
        self,
        turn: &mut Turn<'_, S>,
        executor: &mut dyn ToolExecutor,
    ) -> Result<Message, ConversationError> {
        executor.completed(self.id, self.execution.summary).await;
        let result = Message::ToolResult(ToolResult::new(self.id, self.execution.outcome));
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
    grant: Option<ToolGrant>,
    budget: ToolBudget,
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
            grant: None,
            budget: ToolBudget::default(),
            take_amendment: None,
        }
    }

    pub(super) fn with_options(
        mut self,
        tools: Option<ToolGrant>,
        take_amendment: Option<TakeAmendment>,
    ) -> Self {
        self.take_amendment = take_amendment;
        self.grant = tools;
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
            Err(error @ ConversationError::History { .. }) => return Err(error),
            Err(error) => {
                self.record_event(HistoryStage::FinalOutcome, RunEventKind::Failed)
                    .await?;
                return Err(error);
            }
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
        mut grant: ToolGrant,
        cancel: &RunCancellation<'_>,
    ) -> Result<Message, ConversationError> {
        self.record_message(
            HistoryStage::ToolRequest,
            Message::Assistant(parts.to_vec()),
            None,
        )
        .await?;
        if let Some(id) = external_id {
            self.ids.insert(request.id(), id);
        }
        grant.remaining -= 1;
        let authorization = if cancel.is_requested() {
            Ok(())
        } else {
            grant.executor.authorize(request).await
        };
        let work = match &authorization {
            Err(error) => Ok((grant, ToolOutcome::Failed(error.to_string()).into())),
            Ok(()) if cancel.is_requested() => {
                Ok((grant, ToolOutcome::Failed("cancelled".into()).into()))
            }
            Ok(()) => grant.execute(request, cancel).await,
        };
        let (mut grant, execution) = match work {
            Ok(step) => step,
            Err(error) => {
                // The executor was lost. The progress drain closes the outstanding signal.
                let result = ToolResult::new(
                    request.id(),
                    ToolOutcome::Failed("tool outcome unknown".into()),
                );
                self.record_message(HistoryStage::ToolResult, Message::ToolResult(result), None)
                    .await?;
                return Err(error.into());
            }
        };
        let uncertain = matches!(execution.outcome, ToolOutcome::Uncertain(_));
        self.budget.charge_result(&execution.outcome);
        let result = StepFinalizer {
            id: request.id(),
            execution,
        }
        .finish(self, grant.executor.as_mut())
        .await?;
        if !cancel.is_requested() {
            match authorization {
                Ok(()) if !uncertain && grant.remaining > 0 => self.grant = Some(grant),
                Ok(()) | Err(AuthorizationError::Denied(_) | AuthorizationError::TimedOut(_)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(result)
    }

    async fn exchange(
        &mut self,
        mut messages: Vec<Message>,
        cancel: &RunCancellation<'_>,
    ) -> Result<RunOutcome, ConversationError> {
        loop {
            let Some(reply) = cancel.until_cancelled(self.reply(&messages)).await else {
                return Ok(RunOutcome::Cancelled);
            };
            let Reply { parts, external_id } = reply?;
            if let Some(text) = self.take_amendment.take().and_then(|take| take()) {
                self.append_prompt(&mut messages, text, None).await?;
                continue;
            }
            let Some(request) = parts.iter().find_map(|part| match part {
                AssistantPart::ToolRequest(request) => Some(request),
                AssistantPart::Text(_) => None,
            }) else {
                if !cancel.begin_finalization() {
                    return Ok(RunOutcome::Cancelled);
                }
                return self.record_reply(parts).await;
            };
            let grant = self
                .grant
                .take()
                .ok_or(ProviderError::UnexpectedToolRequest)?;
            if !self.budget.charge_request(&parts, request)? {
                let record = self
                    .conversation
                    .next_record(HistoryEntry::Conversation {
                        session_id: self.conversation.id,
                        run_id: self.run_id,
                        message: Message::Assistant(parts),
                    })
                    .map_err(ConversationError::RecordRejected)?;
                self.conversation
                    .storage
                    .validate(&record)
                    .map_err(ConversationError::RecordRejected)?;
                messages.push(ToolBudget::stop_notice());
                continue;
            }
            let result = self
                .execute_tool(&parts, request, external_id, grant, cancel)
                .await?;
            messages.extend([Message::Assistant(parts), result]);
            if self.grant.is_some() && self.budget.exhausted() {
                self.grant = None;
                messages.push(ToolBudget::stop_notice());
            }
        }
    }

    async fn record_reply(
        &mut self,
        parts: Vec<AssistantPart>,
    ) -> Result<RunOutcome, ConversationError> {
        if !matches!(parts.as_slice(), [AssistantPart::Text(text)] if !text.is_empty() && !text.contains('\0'))
        {
            return Err(ProviderError::InvalidReply.into());
        }
        self.record_message(HistoryStage::Reply, Message::Assistant(parts), None)
            .await?;
        Ok(RunOutcome::Completed)
    }

    async fn reply(&mut self, messages: &[Message]) -> Result<Reply, ConversationError> {
        let tools = self
            .grant
            .as_ref()
            .map_or(&[][..], |grant| grant.executor.tools());
        let reply = self
            .provider
            .complete_with_tools(messages, tools, &self.ids)
            .await?;
        let mut parts = Vec::with_capacity(reply.len());
        let mut external_id = None;
        let mut can_call = self.grant.is_some();
        for part in reply {
            parts.push(match part {
                ProviderReplyPart::Text(text) => AssistantPart::Text(text),
                ProviderReplyPart::ToolRequest {
                    name,
                    arguments,
                    external_id: wire_id,
                } => {
                    external_id = wire_id;
                    if !can_call
                        || (!tools.is_empty() && !tools.iter().any(|tool| tool.name() == name))
                    {
                        return Err(ProviderError::UnexpectedToolRequest.into());
                    }
                    can_call = false;
                    let id = self.conversation.history.next_call_id()?;
                    AssistantPart::ToolRequest(ToolRequest::new(id, name, arguments))
                }
            });
        }
        Ok(Reply { parts, external_id })
    }
}

#[cfg(test)]
mod tests;
