//! Shared chat wire format. Only the adapters know how each protocol pairs calls with results.
use super::ProviderProtocol;
use crate::configs::files::{DEFAULT_LINES, MAX_LINES};
use crate::configs::provider::MAX_CALL_ID_BYTES;
use crate::configs::search::{DEFAULT_LIMIT, MAX_LIMIT, MAX_PATTERN_BYTES};
use crate::core::conversation::{AssistantPart, Message, ToolOutcome, ToolRequest, UserPart};
use crate::core::tools::Tool;
use crate::engine::ports::provider::{CallIds, ProviderError, ProviderReplyPart};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Value, json};

impl ProviderProtocol {
    fn tool_definition(tool: Tool) -> Result<Value, ProviderError> {
        let string = json!({"type":"string"});
        let (properties, required) = match tool {
            Tool::Read => (
                json!({
                    "path":string, "offset":{"type":"integer","minimum":1},
                    "limit":{"type":"integer","minimum":1,"maximum":MAX_LINES,"default":DEFAULT_LINES}
                }),
                json!(["path"]),
            ),
            Tool::List => (json!({"path":string}), json!(["path"])),
            Tool::Write => (
                json!({"path":string,"content":string}),
                json!(["path", "content"]),
            ),
            Tool::Edit => (
                json!({"path":string,"old":{"type":"string","minLength":1},"new":string}),
                json!(["path", "old", "new"]),
            ),
            Tool::Glob | Tool::Grep => {
                let pattern = json!({"type":"string","minLength":1,"maxLength":MAX_PATTERN_BYTES});
                let mut fields = json!({
                    "path":{"type":"string","description":"Workspace directory, or . for the root."},
                    "pattern":pattern,
                    "limit":{"type":"integer","minimum":1,"maximum":MAX_LIMIT,"default":DEFAULT_LIMIT}
                });
                if tool == Tool::Grep {
                    fields["include"] = pattern;
                }
                (fields, json!(["path", "pattern"]))
            }
            Tool::Which => (
                json!({"programs":{"type":"array","minItems":1,"maxItems":crate::configs::discovery::MAX_PROGRAMS,"uniqueItems":true,
                "items":{"type":"string","minLength":1,"maxLength":crate::configs::discovery::MAX_PROGRAM_NAME_BYTES,"pattern":"^[A-Za-z0-9_][A-Za-z0-9_.+-]*$"}}}),
                json!(["programs"]),
            ),
            Tool::Patch | Tool::Question | Tool::Skill | Tool::Shell => {
                return Err(ProviderError::UnsupportedInput);
            }
        };
        Ok(json!({"type":"function","function":{
            "name":tool.name(),"description":tool.description(),
            "parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
        }}))
    }

    pub(super) fn chat_request(
        self,
        model: &str,
        messages: &[Message],
        tools: &[Tool],
        ids: &CallIds,
    ) -> Result<Value, ProviderError> {
        let encoded = self.encode_messages(messages, ids)?;
        let mut request = json!({"model":model,"stream":false});
        request["messages"] = Value::Array(encoded);
        if !tools.is_empty() {
            request["tools"] = Value::Array(
                tools
                    .iter()
                    .copied()
                    .map(Self::tool_definition)
                    .collect::<Result<_, _>>()?,
            );
            if self == Self::OpenAiCompatible {
                request["parallel_tool_calls"] = json!(false);
            }
        }
        Ok(request)
    }

    fn encode_messages(
        self,
        messages: &[Message],
        ids: &CallIds,
    ) -> Result<Vec<Value>, ProviderError> {
        let mut encoded = Vec::with_capacity(messages.len());
        let mut pending: Option<&ToolRequest> = None;
        let mut seen = std::collections::HashSet::new();
        for message in messages {
            if pending.is_some() && !matches!(message, Message::ToolResult(_)) {
                return Err(ProviderError::UnsupportedInput);
            }
            let wire = match message {
                Message::User(parts) => {
                    let mut content = String::new();
                    for part in parts {
                        let UserPart::Text(text) = part else {
                            return Err(ProviderError::UnsupportedInput);
                        };
                        content.push_str(text);
                    }
                    json!({"role":"user","content":content})
                }
                Message::Assistant(parts) => {
                    let mut content = String::new();
                    for part in parts {
                        match part {
                            AssistantPart::Text(text) => content.push_str(text),
                            AssistantPart::ToolRequest(call)
                                if pending.is_none() && seen.insert(call.id()) =>
                            {
                                pending = Some(call)
                            }
                            _ => return Err(ProviderError::UnsupportedInput),
                        }
                    }
                    let mut assistant = json!({"role":"assistant","content":content});
                    if let Some(call) = pending {
                        assistant["tool_calls"] = Value::Array(vec![
                            self.encode_call(call, ids.get(&call.id()).map(String::as_str))?,
                        ]);
                    }
                    assistant
                }
                Message::ToolResult(result) => {
                    let call = pending
                        .take()
                        .filter(|call| call.id() == result.id())
                        .ok_or(ProviderError::UnsupportedInput)?;
                    let mut output = match self {
                        Self::OpenAiCompatible => {
                            let id = ids.get(&call.id()).ok_or(ProviderError::UnsupportedInput)?;
                            json!({"role":"tool","tool_call_id":id})
                        }
                        Self::Ollama => json!({"role":"tool","tool_name":call.name()}),
                    };
                    output["content"] = Value::String(match result.outcome() {
                        ToolOutcome::Succeeded(text) => text.clone(),
                        ToolOutcome::Failed(reason) | ToolOutcome::Uncertain(reason) => {
                            format!("Error: {reason}")
                        }
                    });
                    output
                }
            };
            encoded.push(wire);
        }
        if pending.is_some() {
            return Err(ProviderError::UnsupportedInput);
        }
        Ok(encoded)
    }

    fn encode_call(
        self,
        call: &ToolRequest,
        call_id: Option<&str>,
    ) -> Result<Value, ProviderError> {
        match self {
            Self::OpenAiCompatible => {
                let id = call_id.ok_or(ProviderError::UnsupportedInput)?;
                let arguments = serde_json::to_string(call.arguments())
                    .map_err(|_| ProviderError::UnsupportedInput)?;
                Ok(
                    json!({"id":id,"type":"function","function":{"name":call.name(),"arguments":arguments}}),
                )
            }
            Self::Ollama => {
                Ok(json!({"function":{"name":call.name(),"arguments":call.arguments()}}))
            }
        }
    }
}

#[derive(Deserialize)]
pub(super) struct AssistantReply {
    role: String,
    content: Option<String>,
    tool_calls: Option<Vec<Value>>,
    function_call: Option<IgnoredAny>,
}

impl AssistantReply {
    pub(super) fn into_parts(
        self,
        protocol: ProviderProtocol,
        tools: &[Tool],
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        if self.role != "assistant"
            || self
                .content
                .as_ref()
                .is_some_and(|text| text.contains('\0'))
        {
            return Err(ProviderError::InvalidReply);
        }
        let mut calls = self.tool_calls.unwrap_or_default();
        if self.function_call.is_some()
            || calls.len() > 1
            || (!calls.is_empty() && tools.is_empty())
        {
            return Err(ProviderError::UnexpectedToolRequest);
        }
        let mut parts = Vec::new();
        if let Some(text) = self.content.filter(|text| !text.is_empty()) {
            parts.push(ProviderReplyPart::Text(text));
        }
        let Some(call) = calls.pop() else {
            if parts.is_empty() {
                return Err(ProviderError::InvalidReply);
            }
            return Ok(parts);
        };
        parts.push(Self::decode_call(protocol, tools, call)?);
        Ok(parts)
    }

    fn decode_call(
        protocol: ProviderProtocol,
        tools: &[Tool],
        mut call: Value,
    ) -> Result<ProviderReplyPart, ProviderError> {
        let name = call["function"]["name"]
            .as_str()
            .ok_or(ProviderError::InvalidReply)?;
        let tool = tools
            .iter()
            .find(|tool| tool.name() == name)
            .ok_or(ProviderError::UnexpectedToolRequest)?;
        let (arguments, id) = match protocol {
            ProviderProtocol::OpenAiCompatible => {
                if call["type"] != "function" {
                    return Err(ProviderError::InvalidReply);
                }
                let id = call["id"]
                    .as_str()
                    .filter(|id| {
                        !id.trim().is_empty()
                            && id.len() <= MAX_CALL_ID_BYTES
                            && !id.chars().any(char::is_control)
                    })
                    .ok_or(ProviderError::InvalidReply)?;
                let raw = call["function"]["arguments"]
                    .as_str()
                    .ok_or(ProviderError::InvalidReply)?;
                let arguments =
                    serde_json::from_str(raw).map_err(|_| ProviderError::InvalidReply)?;
                (arguments, Some(id.to_owned()))
            }
            ProviderProtocol::Ollama => {
                let Value::Object(arguments) = call["function"]["arguments"].take() else {
                    return Err(ProviderError::InvalidReply);
                };
                (arguments, None)
            }
        };
        tool.parse_arguments(&arguments)
            .ok_or(ProviderError::InvalidReply)?;
        Ok(ProviderReplyPart::ToolRequest {
            external_id: id,
            name: tool.name().into(),
            arguments,
        })
    }
}
