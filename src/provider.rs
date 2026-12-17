//! Model API contract.

use serde_json::{Map, Value};

use crate::conversation::Message;

pub use super::errors::ProviderError;

/// One part of a provider reply before the harness assigns call IDs.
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
    /// Returns the next assistant reply in its original part order.
    fn complete(&mut self, messages: &[Message]) -> Result<Vec<ProviderReplyPart>, ProviderError>;
}
