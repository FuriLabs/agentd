//! Provider-neutral conversation content.

use serde_json::{Map, Value};

/// One entry in a conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// User text and images in their original order.
    User(Vec<UserPart>),
    /// Assistant text and tool requests in their original order.
    Assistant(Vec<AssistantPart>),
    /// A tool outcome linked by call ID.
    ToolResult(ToolResult),
}

impl Message {
    /// Counts UTF-8 bytes in user and assistant text parts.
    pub fn text_bytes(&self) -> usize {
        match self {
            Self::User(parts) => parts
                .iter()
                .map(|part| match part {
                    UserPart::Text(text) => text.len(),
                    UserPart::Image(_) => 0,
                })
                .sum(),
            Self::Assistant(parts) => parts
                .iter()
                .map(|part| match part {
                    AssistantPart::Text(text) => text.len(),
                    AssistantPart::ToolRequest(_) => 0,
                })
                .sum(),
            Self::ToolResult(_) => 0,
        }
    }
}

/// One part of a user message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserPart {
    /// Text submitted by the user.
    Text(String),
    /// A reference to an image the user attached.
    Image(ImageReference),
}

/// Identifies a managed image snapshot without granting access.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageReference(u64);

impl ImageReference {
    /// Wraps a unique snapshot ID within the conversation.
    pub fn new(number: u64) -> Self {
        Self(number)
    }
}

/// One part of an assistant reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssistantPart {
    /// Text returned by the assistant.
    Text(String),
    /// A tool the assistant requested.
    ToolRequest(ToolRequest),
}

/// Identifies a tool call within a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ToolCallId(u64);

impl ToolCallId {
    /// Wraps a caller-assigned ID unique within the conversation.
    pub fn new(number: u64) -> Self {
        Self(number)
    }

    /// Returns the call ID's numeric value.
    pub fn as_u64(self) -> u64 {
        self.0
    }
}

/// A tool request with an untrusted name and arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolRequest {
    id: ToolCallId,
    name: String,
    arguments: Map<String, Value>,
}

impl ToolRequest {
    /// Records a requested tool and its arguments under a call ID.
    pub fn new(id: ToolCallId, name: String, arguments: Map<String, Value>) -> Self {
        Self {
            id,
            name,
            arguments,
        }
    }

    /// Returns the call ID used to pair this request with its result.
    pub fn id(&self) -> ToolCallId {
        self.id
    }

    /// Borrows the requested tool name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Borrows the arguments as a JSON object.
    pub fn arguments(&self) -> &Map<String, Value> {
        &self.arguments
    }
}

/// The outcome reported for a tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolOutcome {
    /// The call succeeded and returned this output.
    Succeeded(String),
    /// The call failed and returned this explanation.
    Failed(String),
}

/// A reported tool outcome paired with the originating request's ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolResult {
    id: ToolCallId,
    outcome: ToolOutcome,
}

impl ToolResult {
    /// Records an outcome using the ID of the corresponding request.
    pub fn new(id: ToolCallId, outcome: ToolOutcome) -> Self {
        Self { id, outcome }
    }

    /// Returns the call ID of the originating request.
    pub fn id(&self) -> ToolCallId {
        self.id
    }

    /// Borrows the reported outcome.
    pub fn outcome(&self) -> &ToolOutcome {
        &self.outcome
    }
}

#[cfg(test)]
mod tests;
