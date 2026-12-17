//! Non-streaming text chat with OpenAI-compatible Chat Completions servers.

use std::net::IpAddr;

use reqwest::{Url, header::HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, de::IgnoredAny};
use zeroize::Zeroizing;

use crate::conversation::Message;
use crate::provider::{Provider, ProviderError, ProviderReplyPart};

use super::{Role, SupportedProviders, TextChatRequest, chat_client::ChatClient};

/// OpenRouter's Chat Completions endpoint, also used to identify its credential.
pub const OPENROUTER_ENDPOINT: &str = "https://openrouter.ai/api/v1/chat/completions";

/// A text provider for an OpenAI-compatible Chat Completions endpoint.
pub struct OpenAiCompatibleProvider {
    client: ChatClient,
    endpoint: Url,
    model: String,
    api_token: Option<SecretString>,
}

impl OpenAiCompatibleProvider {
    /// Builds a provider for OpenRouter's Chat Completions endpoint.
    pub fn for_openrouter(
        model: impl Into<String>,
        api_token: SecretString,
    ) -> Result<Self, ProviderError> {
        Self::try_new(OPENROUTER_ENDPOINT, model, Some(api_token))
    }

    /// Builds a provider from a full Chat Completions URL, model ID, and optional API token.
    pub fn try_new(
        endpoint: &str,
        model: impl Into<String>,
        api_token: Option<SecretString>,
    ) -> Result<Self, ProviderError> {
        let endpoint = Self::parse_endpoint(endpoint)?;
        let model = model.into();
        if model.trim().is_empty() {
            return Err(ProviderError::InvalidConfiguration);
        }
        if let Some(token) = &api_token {
            let token = token.expose_secret();
            if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
                return Err(ProviderError::InvalidConfiguration);
            }
        }
        Ok(Self {
            client: ChatClient::try_new()?,
            endpoint,
            model,
            api_token,
        })
    }

    fn parse_endpoint(endpoint: &str) -> Result<Url, ProviderError> {
        let url = SupportedProviders::parse_endpoint(endpoint)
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

    fn authorization_header(&self) -> Result<Option<HeaderValue>, ProviderError> {
        let Some(token) = &self.api_token else {
            return Ok(None);
        };

        const PREFIX: &[u8] = b"Bearer ";
        let token = token.expose_secret().as_bytes();
        let mut value = Zeroizing::new(Vec::with_capacity(PREFIX.len() + token.len()));
        value.extend_from_slice(PREFIX);
        value.extend_from_slice(token);
        let mut header =
            HeaderValue::from_bytes(&value).map_err(|_| ProviderError::InvalidConfiguration)?;
        header.set_sensitive(true);
        Ok(Some(header))
    }
}

impl Provider for OpenAiCompatibleProvider {
    fn complete(&mut self, messages: &[Message]) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        let request = TextChatRequest::new(&self.model, messages)?;
        let authorization = self.authorization_header()?;
        let reply: ChatResponse =
            self.client
                .post_json(self.endpoint.clone(), &request, authorization)?;
        Ok(vec![ProviderReplyPart::Text(reply.into_text()?)])
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    error: Option<IgnoredAny>,
    #[serde(default)]
    choices: Vec<Choice>,
}

impl ChatResponse {
    fn into_text(self) -> Result<String, ProviderError> {
        // OpenRouter can report generation errors inside an HTTP 200 response.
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
        let message = choice.message.ok_or(ProviderError::InvalidReply)?;
        if message.role != Role::Assistant {
            return Err(ProviderError::InvalidReply);
        }
        if message.tool_calls.is_some_and(|calls| !calls.is_empty())
            || message.function_call.is_some()
        {
            return Err(ProviderError::UnexpectedToolRequest);
        }
        message.content.ok_or(ProviderError::InvalidReply)
    }
}

#[derive(Deserialize)]
struct Choice {
    error: Option<IgnoredAny>,
    finish_reason: Option<String>,
    message: Option<AssistantReply>,
}

#[derive(Deserialize)]
struct AssistantReply {
    role: Role,
    content: Option<String>,
    tool_calls: Option<Vec<IgnoredAny>>,
    function_call: Option<IgnoredAny>,
}
