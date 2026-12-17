//! Model API adapters.

use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::conversation::{AssistantPart, Message, UserPart};
use crate::provider::ProviderError;

mod chat_client;
pub mod ollama;
pub mod openai_compatible;

/// A supported model protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupportedProviders {
    OpenAiCompatible,
    Ollama,
}

impl SupportedProviders {
    /// Normalizes an endpoint for credential lookup, rejecting user info, queries and fragments.
    pub fn normalize_endpoint(endpoint: &str) -> Option<String> {
        Self::parse_endpoint(endpoint).map(String::from)
    }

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

#[derive(Serialize)]
struct TextChatRequest<'a> {
    model: &'a str,
    messages: Vec<TextChatMessage>,
    stream: bool,
}

impl<'a> TextChatRequest<'a> {
    fn new(model: &'a str, messages: &[Message]) -> Result<Self, ProviderError> {
        Ok(Self {
            model,
            messages: messages
                .iter()
                .map(TextChatMessage::try_from)
                .collect::<Result<_, _>>()?,
            stream: false,
        })
    }
}

#[derive(Serialize)]
struct TextChatMessage {
    role: Role,
    content: String,
}

#[derive(Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    User,
    Assistant,
}

impl TryFrom<&Message> for TextChatMessage {
    type Error = ProviderError;

    fn try_from(message: &Message) -> Result<Self, Self::Error> {
        let mut content = String::new();
        let role = match message {
            Message::User(parts) => {
                for part in parts {
                    match part {
                        UserPart::Text(text) => content.push_str(text),
                        UserPart::Image(_) => return Err(ProviderError::UnsupportedInput),
                    }
                }
                Role::User
            }
            Message::Assistant(parts) => {
                for part in parts {
                    match part {
                        AssistantPart::Text(text) => content.push_str(text),
                        AssistantPart::ToolRequest(_) => {
                            return Err(ProviderError::UnsupportedInput);
                        }
                    }
                }
                Role::Assistant
            }
            Message::ToolResult(_) => return Err(ProviderError::UnsupportedInput),
        };
        Ok(Self { role, content })
    }
}
