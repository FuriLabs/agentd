use crate::core::conversation::Message;
use crate::core::tools::Tool;
use serde_json::{Map, Value};
mod errors;
pub use errors::{ConnectionError, ProviderError};
/// One part of a provider reply before the daemon assigns call IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderReplyPart {
    /// Text returned by the provider.
    Text(String),
    /// A proposed tool call with untrusted arguments.
    ToolRequest {
        /// The requested tool name.
        name: String,
        /// The requested arguments as a JSON object.
        arguments: Map<String, Value>,
    },
}

/// A model provider that completes an ordered conversation.
pub trait Provider {
    /// Emit provisional text when supported. Stop reading if the consumer returns false.
    fn stream_text(
        &mut self,
        messages: &[Message],
        _delta: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        self.complete(messages)
    }
    /// Returns the next assistant reply in its original part order.
    fn complete(&mut self, messages: &[Message]) -> Result<Vec<ProviderReplyPart>, ProviderError>;

    /// Offer only tools authorized for this request.
    fn complete_with_tools(
        &mut self,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        if !tools.is_empty() {
            return Err(ProviderError::UnsupportedInput);
        }
        self.complete(messages)
    }
}

impl Provider for Box<dyn Provider> {
    fn stream_text(
        &mut self,
        messages: &[Message],
        delta: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        self.as_mut().stream_text(messages, delta)
    }

    fn complete(&mut self, messages: &[Message]) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        self.as_mut().complete(messages)
    }

    fn complete_with_tools(
        &mut self,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        self.as_mut().complete_with_tools(messages, tools)
    }
}
