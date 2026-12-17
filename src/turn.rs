use crate::TurnError;
use crate::conversation::{AssistantPart, Message, ToolCallId, ToolRequest, ToolResult, UserPart};
use crate::errors::HistoryStage;
use crate::provider::{Provider, ProviderError, ProviderReplyPart};
use crate::tools::ToolExecutor;

/// One provider exchange with an optional, single-use tool executor.
pub struct Turn<'a> {
    provider: &'a mut dyn Provider,
    tool: Option<(ToolCallId, &'a mut dyn ToolExecutor)>,
}

/// A completed reply or a cooperative stop between actions.
#[derive(Debug, PartialEq, Eq)]
pub enum TurnOutcome {
    Reply(String),
    Cancelled,
}

impl<'a> Turn<'a> {
    /// Starts with no tool access.
    pub fn new(provider: &'a mut dyn Provider) -> Self {
        Self {
            provider,
            tool: None,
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
        mut self,
        prior: &[Message],
        prompt: &str,
        cancelled: impl Fn() -> bool,
        mut record: impl FnMut(Message) -> Result<(), E>,
    ) -> Result<TurnOutcome, TurnError<E>> {
        self.run_recorded(prior, prompt, cancelled, |_, message| record(message))
    }

    pub(crate) fn run_recorded<E>(
        &mut self,
        prior: &[Message],
        prompt: &str,
        cancelled: impl Fn() -> bool,
        mut record: impl FnMut(HistoryStage, Message) -> Result<(), E>,
    ) -> Result<TurnOutcome, TurnError<E>> {
        let prompt = Message::User(vec![UserPart::Text(prompt.to_owned())]);
        record(HistoryStage::Prompt, prompt.clone()).map_err(TurnError::Record)?;
        if cancelled() {
            return Ok(TurnOutcome::Cancelled);
        }

        let mut messages = prior.to_vec();
        messages.push(prompt);
        let call_id = self.tool.as_ref().map(|(id, _)| *id);
        let mut parts = self
            .reply(&messages, call_id)
            .map_err(TurnError::Provider)?;
        let request = parts.iter().find_map(|part| match part {
            AssistantPart::ToolRequest(request) => Some(request),
            AssistantPart::Text(_) => None,
        });
        if let (Some((_, executor)), Some(request)) = (self.tool.take(), request) {
            record(HistoryStage::ToolRequest, Message::Assistant(parts.clone()))
                .map_err(TurnError::Record)?;
            if cancelled() {
                return Ok(TurnOutcome::Cancelled);
            }
            let result =
                Message::ToolResult(ToolResult::new(request.id(), executor.execute(request)));
            record(HistoryStage::ToolResult, result.clone()).map_err(TurnError::Record)?;
            if cancelled() {
                return Ok(TurnOutcome::Cancelled);
            }
            messages.extend([Message::Assistant(parts), result]);
            parts = self.reply(&messages, None).map_err(TurnError::Provider)?;
        }

        let text = parts
            .iter()
            .filter_map(|part| match part {
                AssistantPart::Text(text) => Some(text.as_str()),
                AssistantPart::ToolRequest(_) => None,
            })
            .collect();
        record(HistoryStage::Reply, Message::Assistant(parts)).map_err(TurnError::Record)?;
        Ok(TurnOutcome::Reply(text))
    }

    fn reply(
        &mut self,
        messages: &[Message],
        mut available_id: Option<ToolCallId>,
    ) -> Result<Vec<AssistantPart>, ProviderError> {
        self.provider
            .complete(messages)?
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
