//! Local, non-streaming chat with Ollama.

use serde::{Deserialize, de::IgnoredAny};

use crate::core::conversation::Message;
use crate::core::tools::Tool;
use crate::engine::ports::provider::CallIds;
use crate::engine::ports::provider::{Provider, ProviderError, ProviderReplyPart};

use super::{ProviderProtocol, chat::AssistantReply, chat_client::ChatClient};

/// A chat provider for an Ollama server listening on IPv4 loopback.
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

#[async_trait::async_trait]
impl Provider for OllamaProvider {
    async fn complete(
        &mut self,
        messages: &[Message],
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        self.complete_with_tools(messages, &[], &CallIds::new())
            .await
    }

    async fn complete_with_tools(
        &mut self,
        messages: &[Message],
        tools: &[Tool],
        ids: &CallIds,
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        let protocol = ProviderProtocol::Ollama;
        let request = protocol.chat_request(&self.model, messages, tools, ids)?;
        let reply: ChatResponse = self
            .client
            .post_json(self.endpoint.as_str(), &request, None)
            .await?;
        if reply.error.is_some() || !reply.done || reply.done_reason.as_deref() == Some("length") {
            return Err(ProviderError::InvalidReply);
        }
        reply.message.into_parts(protocol, tools)
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    error: Option<IgnoredAny>,
    done: bool,
    done_reason: Option<String>,
    message: AssistantReply,
}
