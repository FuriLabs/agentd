mod errors;
mod request;

pub use errors::{HistoryStage, RecordedTurnError, TurnError};
pub use request::TurnRequest;

use crate::core::conversation::{
    AssistantPart, Message, ToolCallId, ToolRequest, ToolResult, UserPart,
};
use crate::engine::ports::provider::{Provider, ProviderError, ProviderReplyPart};
use crate::engine::ports::tools::ToolExecutor;
use crate::engine::runs::RunOutcome;

/// Called once after the first reply, before accepting it or executing a tool.
pub(crate) type TakeAmendment = Box<dyn FnOnce() -> Option<String> + Send>;

/// One provider exchange with an optional, single-use tool executor.
pub struct Turn<'a> {
    provider: &'a mut dyn Provider,
    tool: Option<(ToolCallId, &'a mut dyn ToolExecutor)>,
    pub(crate) take_amendment: Option<TakeAmendment>,
}

impl<'a> Turn<'a> {
    /// Starts with no tool access.
    pub fn new(provider: &'a mut dyn Provider) -> Self {
        Self {
            provider,
            tool: None,
            take_amendment: None,
        }
    }

    /// Allows one request with a fresh ID. The executor must check authorization.
    pub fn with_tool(mut self, id: ToolCallId, executor: &'a mut dyn ToolExecutor) -> Self {
        self.tool = Some((id, executor));
        self
    }

    /// Records each new message before the next action. Prior messages are never re-recorded.
    /// A failed recording stops the turn, even if a tool has already run.
    pub fn run<E>(
        &mut self,
        prior: &[Message],
        prompt: &str,
        cancelled: impl Fn() -> bool,
        mut record: impl FnMut(HistoryStage, Message) -> Result<(), E>,
    ) -> Result<RunOutcome, TurnError<E>> {
        let prompt = Message::User(vec![UserPart::Text(prompt.to_owned())]);
        record(HistoryStage::Prompt, prompt.clone()).map_err(TurnError::Record)?;
        if cancelled() {
            return Ok(RunOutcome::Cancelled);
        }

        let mut messages = prior.to_vec();
        messages.push(prompt);
        let call_id = self.tool.as_ref().map(|(id, _)| *id);
        let reply = self.reply(&messages, call_id);
        if cancelled() {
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
            record(HistoryStage::Prompt, steering.clone()).map_err(TurnError::Record)?;
            messages.push(steering);
        } else if let (Some((_, executor)), Some(request)) = (executor, request) {
            record(HistoryStage::ToolRequest, Message::Assistant(parts.clone()))
                .map_err(TurnError::Record)?;
            if cancelled() {
                return Ok(RunOutcome::Cancelled);
            }
            let result =
                Message::ToolResult(ToolResult::new(request.id(), executor.execute(request)));
            record(HistoryStage::ToolResult, result.clone()).map_err(TurnError::Record)?;
            messages.extend([Message::Assistant(parts), result]);
        } else {
            return Self::record_reply(parts, record);
        }
        if cancelled() {
            return Ok(RunOutcome::Cancelled);
        }
        let reply = self.reply(&messages, None);
        if cancelled() {
            return Ok(RunOutcome::Cancelled);
        }
        Self::record_reply(reply?, record)
    }

    fn record_reply<E>(
        parts: Vec<AssistantPart>,
        mut record: impl FnMut(HistoryStage, Message) -> Result<(), E>,
    ) -> Result<RunOutcome, TurnError<E>> {
        if !parts
            .iter()
            .any(|part| matches!(part, AssistantPart::Text(text) if !text.is_empty()))
        {
            return Err(TurnError::Provider(ProviderError::InvalidReply));
        }
        record(HistoryStage::Reply, Message::Assistant(parts)).map_err(TurnError::Record)?;
        Ok(RunOutcome::Completed)
    }

    fn reply(
        &mut self,
        messages: &[Message],
        mut available_id: Option<ToolCallId>,
    ) -> Result<Vec<AssistantPart>, ProviderError> {
        let tools = self
            .tool
            .as_ref()
            .map_or(&[][..], |(_, executor)| executor.tools());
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
