//! Model API adapters.

use reqwest::Url;

mod account;
mod chat;
mod chat_client;
mod errors;
mod stream;
pub(crate) use account::ProviderAccount;
pub(crate) use chat_client::ChatClient;
pub(crate) use errors::HttpError;

pub mod ollama;
pub mod openai_compatible;

/// A supported model protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderProtocol {
    OpenAiCompatible,
    Ollama,
}

impl ProviderProtocol {
    /// Parses an endpoint that can also serve as a non-secret credential identifier.
    fn parse_endpoint(endpoint: &str) -> Option<Url> {
        let url = Url::parse(endpoint).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        Some(url)
    }

    /// Returns the stable ID used to identify credentials for this protocol.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai-compatible",
            Self::Ollama => "ollama",
        }
    }
}

#[cfg(test)]
mod tests;
