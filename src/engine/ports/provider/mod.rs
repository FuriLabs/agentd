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

#[async_trait::async_trait]
pub trait TextSink: Send {
    async fn push(&mut self, text: String) -> Result<(), ProviderError>;
}

/// Providers are selected at runtime, so these futures must work through `dyn Provider`.
#[async_trait::async_trait]
pub trait Provider: Send {
    async fn stream_text(
        &mut self,
        messages: &[Message],
        _sink: &mut dyn TextSink,
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        self.complete(messages).await
    }
    /// Returns the next assistant reply in its original part order.
    async fn complete(
        &mut self,
        messages: &[Message],
    ) -> Result<Vec<ProviderReplyPart>, ProviderError>;

    /// Offer only tools authorized for this request.
    async fn complete_with_tools(
        &mut self,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        if !tools.is_empty() {
            return Err(ProviderError::UnsupportedInput);
        }
        self.complete(messages).await
    }
}
