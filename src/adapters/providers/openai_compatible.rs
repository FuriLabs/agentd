//! Chat Completions with optional server-sent text events.

use std::net::IpAddr;

use bytes::Bytes;
use reqwest::{Url, header::HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, de::IgnoredAny};
use zeroize::Zeroizing;

use crate::core::conversation::Message;
use crate::core::tools::Tool;
use crate::engine::ports::provider::{Provider, ProviderError, ProviderReplyPart, TextSink};

use super::{ProviderProtocol, chat::AssistantReply, chat_client::ChatClient};

/// A chat provider for an OpenAI-compatible Chat Completions endpoint.
pub struct OpenAiCompatibleProvider {
    authorization: Option<HeaderValue>,
    client: ChatClient,
    endpoint: Url,
    model: String,
    // The current turn allows exactly one call and one immediate follow-up.
    pending_call_id: Option<String>,
}

impl OpenAiCompatibleProvider {
    /// Builds a provider from a full Chat Completions URL, model ID, and optional API token.
    pub fn try_new(
        endpoint: &str,
        model: impl Into<String>,
        api_token: Option<SecretString>,
    ) -> Result<Self, ProviderError> {
        Self::build(
            ChatClient::try_new()?,
            Self::parse_endpoint(endpoint)?,
            model.into(),
            api_token,
        )
    }

    pub(crate) fn build(
        client: ChatClient,
        endpoint: Url,
        model: String,
        api_token: Option<SecretString>,
    ) -> Result<Self, ProviderError> {
        if model.trim().is_empty() {
            return Err(ProviderError::InvalidConfiguration);
        }
        let authorization = api_token.map(Self::authorization_header).transpose()?;
        Ok(Self {
            authorization,
            client,
            endpoint,
            model,
            pending_call_id: None,
        })
    }

    pub(super) fn parse_endpoint(endpoint: &str) -> Result<Url, ProviderError> {
        let url = ProviderProtocol::parse_endpoint(endpoint)
            .ok_or(ProviderError::InvalidConfiguration)?;
        let is_loopback = url
            .host_str()
            .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
            .is_some_and(|address| address.is_loopback());
        if url.scheme() == "http" && !is_loopback {
            return Err(ProviderError::InvalidConfiguration);
        }
        Ok(url)
    }

    fn authorization_header(token: SecretString) -> Result<HeaderValue, ProviderError> {
        use crate::configs::provider::BEARER_PREFIX;
        let key = token.expose_secret().as_bytes();
        if key.is_empty() || !key.iter().all(u8::is_ascii_graphic) {
            return Err(ProviderError::InvalidConfiguration);
        }
        let mut value = Zeroizing::new(Vec::with_capacity(BEARER_PREFIX.len() + key.len()));
        value.extend_from_slice(BEARER_PREFIX);
        value.extend_from_slice(key);
        drop(token);
        let mut header = HeaderValue::from_maybe_shared(Bytes::from_owner(value))
            .map_err(|_| ProviderError::InvalidConfiguration)?;
        header.set_sensitive(true);
        Ok(header)
    }
}

#[async_trait::async_trait]
impl Provider for OpenAiCompatibleProvider {
    async fn stream_text(
        &mut self,
        messages: &[Message],
        sink: &mut dyn TextSink,
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        let protocol = ProviderProtocol::OpenAiCompatible;
        let mut request = protocol.chat_request(
            &self.model,
            messages,
            &[],
            self.pending_call_id.take().as_deref(),
        )?;
        request["stream"] = true.into();
        let response = self
            .client
            .post(self.endpoint.clone(), &request, self.authorization.clone())
            .await?;
        if super::stream::is_event_stream(&response) {
            let text = super::stream::read_reply(response, sink).await?;
            return Ok(vec![ProviderReplyPart::Text(text)]);
        }
        // Some compatible endpoints return a single JSON response even with stream=true.
        let reply: ChatResponse = ChatClient::read_json_response(response).await?;
        Ok(reply.into_message()?.into_parts(protocol, &[])?.0)
    }

    async fn complete(
        &mut self,
        messages: &[Message],
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        self.complete_with_tools(messages, &[]).await
    }

    async fn complete_with_tools(
        &mut self,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        let protocol = ProviderProtocol::OpenAiCompatible;
        let request = protocol.chat_request(
            &self.model,
            messages,
            tools,
            self.pending_call_id.take().as_deref(),
        )?;
        let reply: ChatResponse = self
            .client
            .post_json(self.endpoint.clone(), &request, self.authorization.clone())
            .await?;
        let (parts, call_id) = reply.into_message()?.into_parts(protocol, tools)?;
        self.pending_call_id = call_id;
        Ok(parts)
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    error: Option<IgnoredAny>,
    #[serde(default)]
    choices: Vec<Choice>,
}

impl ChatResponse {
    fn into_message(self) -> Result<AssistantReply, ProviderError> {
        // Some servers report generation errors inside an HTTP 200 response.
        if self.error.is_some() {
            return Err(ProviderError::Unavailable);
        }
        let choice = self
            .choices
            .into_iter()
            .next()
            .ok_or(ProviderError::InvalidReply)?;
        if choice.error.is_some() || choice.finish_reason.as_deref() == Some("error") {
            return Err(ProviderError::Unavailable);
        }
        if choice.finish_reason.as_deref() == Some("content_filter") {
            return Err(ProviderError::Rejected);
        }
        if choice.finish_reason.as_deref() == Some("length") {
            return Err(ProviderError::InvalidReply);
        }
        choice.message.ok_or(ProviderError::InvalidReply)
    }
}

#[derive(Deserialize)]
struct Choice {
    error: Option<IgnoredAny>,
    finish_reason: Option<String>,
    message: Option<AssistantReply>,
}
