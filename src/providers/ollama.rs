//! Local, non-streaming text chat with Ollama.

use serde::{Deserialize, de::IgnoredAny};

use crate::conversation::Message;
use crate::provider::{Provider, ProviderError, ProviderReplyPart};

use super::{Role, TextChatRequest, chat_client::ChatClient};

/// A text provider for an Ollama server listening on IPv4 loopback.
pub struct OllamaProvider {
    client: ChatClient,
    endpoint: String,
    model: String,
}

impl OllamaProvider {
    /// Builds a local HTTP client for the selected model and port.
    pub fn try_new(model: impl Into<String>, port: u16) -> Result<Self, ProviderError> {
        Ok(Self {
            client: ChatClient::try_new()?,
            endpoint: format!("http://127.0.0.1:{port}/api/chat"),
            model: model.into(),
        })
    }
}

impl Provider for OllamaProvider {
    fn complete(&mut self, messages: &[Message]) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        let request = TextChatRequest::new(&self.model, messages)?;
        let reply: ChatResponse = self
            .client
            .post_json(self.endpoint.as_str(), &request, None)?;
        if !reply.done || reply.message.role != Role::Assistant {
            return Err(ProviderError::InvalidReply);
        }
        if !reply.message.tool_calls.is_empty() {
            return Err(ProviderError::UnexpectedToolRequest);
        }
        Ok(vec![ProviderReplyPart::Text(reply.message.content)])
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    done: bool,
    message: ChatReply,
}

#[derive(Deserialize)]
struct ChatReply {
    role: Role,
    content: String,
    #[serde(default)]
    tool_calls: Vec<IgnoredAny>,
}
