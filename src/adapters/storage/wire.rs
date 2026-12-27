//! The v1 JSONL wire schema and its conversion to and from session history.

use std::{borrow::Cow, fmt::Display, num::NonZeroU64, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use serde_json::{Map, Value};

use crate::core::conversation::AssistantPart;
use crate::core::conversation::Message;
use crate::core::conversation::ToolCallId;
use crate::core::conversation::ToolOutcome;
use crate::core::conversation::ToolRequest;
use crate::core::conversation::ToolResult;
use crate::core::conversation::UserPart;
use crate::core::history::HistoryEntry;
use crate::core::history::HistoryRecord;
use crate::core::runs::RunEvent;
use crate::core::runs::RunEventKind;
use crate::core::runs::RunId;
use crate::core::runs::RunOutcome;
use crate::core::runs::SessionId;

use super::TranscriptError;

use crate::configs::storage::VERSION;

#[derive(Deserialize, Serialize)]
pub(super) struct RecordEnvelope<'a> {
    version: u64,
    sequence: NonZeroU64,
    // The v1 on-disk name predates the shared session API.
    #[serde(rename = "project_id")]
    session_id: DecimalId<u128>,
    run_id: DecimalId<u128>,
    timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    context: Vec<(String, String)>,
    payload: RecordPayload<'a>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum RecordPayload<'a> {
    Summary { text: String, keep: usize },
    RunLifecycle { kind: LifecycleKind },
    Conversation(ConversationPayload<'a>),
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum LifecycleKind {
    Admitted,
    CancellationRequested,
    CleanupFailed,
    Completed,
    Cancelled,
    Failed,
}

impl TryFrom<RunEventKind> for LifecycleKind {
    type Error = TranscriptError;

    fn try_from(kind: RunEventKind) -> Result<Self, Self::Error> {
        Ok(match kind {
            RunEventKind::Admitted => Self::Admitted,
            RunEventKind::CancellationRequested => Self::CancellationRequested,
            RunEventKind::CleanupFailed => Self::CleanupFailed,
            RunEventKind::Finished(RunOutcome::Completed) => Self::Completed,
            RunEventKind::Finished(RunOutcome::Cancelled) => Self::Cancelled,
            RunEventKind::Failed => Self::Failed,
            RunEventKind::CleanupStarted => return Err(TranscriptError::LiveOnlyEvent),
        })
    }
}

impl From<LifecycleKind> for RunEventKind {
    fn from(kind: LifecycleKind) -> Self {
        match kind {
            LifecycleKind::Admitted => Self::Admitted,
            LifecycleKind::CancellationRequested => Self::CancellationRequested,
            LifecycleKind::CleanupFailed => Self::CleanupFailed,
            LifecycleKind::Completed => Self::Finished(RunOutcome::Completed),
            LifecycleKind::Cancelled => Self::Finished(RunOutcome::Cancelled),
            LifecycleKind::Failed => Self::Failed,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ConversationPayload<'a> {
    User {
        parts: Vec<UserContent<'a>>,
    },
    Assistant {
        parts: Vec<AssistantContent<'a>>,
    },
    ToolResult {
        call_id: DecimalId<u64>,
        status: ToolStatus,
        output: Cow<'a, str>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum UserContent<'a> {
    Text {
        text: Cow<'a, str>,
    },
    // Images are decode-only for now: replay recognizes them but cannot
    // reconstruct the referenced snapshot, so encoding never emits this.
    #[serde(skip_serializing)]
    Image,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum AssistantContent<'a> {
    Text {
        text: Cow<'a, str>,
    },
    ToolRequest {
        call_id: DecimalId<u64>,
        name: Cow<'a, str>,
        arguments: Cow<'a, Map<String, Value>>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ToolStatus {
    Succeeded,
    Failed,
}

impl<'a> RecordEnvelope<'a> {
    pub(super) fn from_record(record: &'a HistoryRecord) -> Result<Self, TranscriptError> {
        let entry = record.entry();
        let (run_id, payload) = match entry {
            HistoryEntry::Summary {
                run_id, text, keep, ..
            } => (
                *run_id,
                RecordPayload::Summary {
                    text: text.clone(),
                    keep: *keep,
                },
            ),
            HistoryEntry::Lifecycle(event) => (
                event.run_id(),
                RecordPayload::RunLifecycle {
                    kind: event.kind().try_into()?,
                },
            ),
            HistoryEntry::Conversation {
                run_id, message, ..
            } => (
                *run_id,
                RecordPayload::Conversation(ConversationPayload::from_message(message)?),
            ),
        };
        Ok(Self {
            version: VERSION,
            sequence: record.sequence(),
            session_id: DecimalId(entry.session_id().as_u128()),
            run_id: DecimalId(run_id.as_u128()),
            timestamp_ms: record.timestamp_ms(),
            context: record.context.clone(),
            payload,
        })
    }

    pub(super) fn into_record(
        self,
        expected_session: SessionId,
        previous: u64,
    ) -> Result<HistoryRecord, TranscriptError> {
        if self.version != VERSION {
            return Err(TranscriptError::UnsupportedVersion(self.version));
        }
        let session_id = SessionId::new(self.session_id.0);
        if session_id != expected_session {
            return Err(TranscriptError::SessionMismatch);
        }
        if previous.checked_add(1) != Some(self.sequence.get()) {
            return Err(TranscriptError::NonconsecutiveSequence {
                previous,
                actual: self.sequence.get(),
            });
        }

        let run_id = RunId::new(self.run_id.0);
        let entry = match self.payload {
            RecordPayload::Summary { text, keep } => HistoryEntry::Summary {
                session_id,
                run_id,
                text,
                keep,
            },
            RecordPayload::RunLifecycle { kind } => {
                HistoryEntry::Lifecycle(RunEvent::new(run_id, session_id, kind.into()))
            }
            RecordPayload::Conversation(conversation) => HistoryEntry::Conversation {
                session_id,
                run_id,
                message: conversation.into_message()?,
            },
        };
        let mut record = HistoryRecord::new(self.sequence, self.timestamp_ms, entry);
        record.context = self.context;
        Ok(record)
    }
}

impl<'a> ConversationPayload<'a> {
    fn from_message(message: &'a Message) -> Result<Self, TranscriptError> {
        match message {
            Message::User(parts) => Ok(Self::User {
                parts: parts
                    .iter()
                    .map(UserContent::try_from)
                    .collect::<Result<_, _>>()?,
            }),
            Message::Assistant(parts) => Ok(Self::Assistant {
                parts: parts.iter().map(AssistantContent::from).collect(),
            }),
            Message::ToolResult(result) => {
                let (status, output) = match result.outcome() {
                    ToolOutcome::Succeeded(output) => (ToolStatus::Succeeded, output),
                    ToolOutcome::Failed(output) | ToolOutcome::Uncertain(output) => {
                        (ToolStatus::Failed, output)
                    }
                };
                Ok(Self::ToolResult {
                    call_id: DecimalId(result.id().as_u64()),
                    status,
                    output: output.as_str().into(),
                })
            }
        }
    }

    fn into_message(self) -> Result<Message, TranscriptError> {
        match self {
            Self::User { parts } => parts
                .into_iter()
                .map(UserPart::try_from)
                .collect::<Result<_, _>>()
                .map(Message::User),
            Self::Assistant { parts } => Ok(Message::Assistant(
                parts.into_iter().map(AssistantPart::from).collect(),
            )),
            Self::ToolResult {
                call_id,
                status,
                output,
            } => {
                let outcome = match status {
                    ToolStatus::Succeeded => ToolOutcome::Succeeded(output.into_owned()),
                    ToolStatus::Failed => ToolOutcome::Failed(output.into_owned()),
                };
                Ok(Message::ToolResult(ToolResult::new(
                    ToolCallId::new(call_id.0),
                    outcome,
                )))
            }
        }
    }
}

impl<'a> TryFrom<&'a UserPart> for UserContent<'a> {
    type Error = TranscriptError;

    fn try_from(part: &'a UserPart) -> Result<Self, Self::Error> {
        match part {
            UserPart::Text(text) => Ok(Self::Text {
                text: Cow::Borrowed(text),
            }),
            UserPart::Image(_) => Err(TranscriptError::UnsupportedConversationContent),
        }
    }
}

impl TryFrom<UserContent<'_>> for UserPart {
    type Error = TranscriptError;

    fn try_from(part: UserContent<'_>) -> Result<Self, Self::Error> {
        match part {
            UserContent::Text { text } => Ok(Self::Text(text.into_owned())),
            UserContent::Image => Err(TranscriptError::UnsupportedConversationContent),
        }
    }
}

impl<'a> From<&'a AssistantPart> for AssistantContent<'a> {
    fn from(part: &'a AssistantPart) -> Self {
        match part {
            AssistantPart::Text(text) => Self::Text {
                text: Cow::Borrowed(text),
            },
            AssistantPart::ToolRequest(request) => Self::ToolRequest {
                call_id: DecimalId(request.id().as_u64()),
                name: Cow::Borrowed(request.name()),
                arguments: Cow::Borrowed(request.arguments()),
            },
        }
    }
}

impl From<AssistantContent<'_>> for AssistantPart {
    fn from(part: AssistantContent<'_>) -> Self {
        match part {
            AssistantContent::Text { text } => Self::Text(text.into_owned()),
            AssistantContent::ToolRequest {
                call_id,
                name,
                arguments,
            } => Self::ToolRequest(ToolRequest::new(
                ToolCallId::new(call_id.0),
                name.into_owned(),
                arguments.into_owned(),
            )),
        }
    }
}

/// A wire ID serialized as a decimal string.
struct DecimalId<T>(T);

impl<T: Display> Serialize for DecimalId<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de, T: FromStr> Deserialize<'de> for DecimalId<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let id = String::deserialize(deserializer)?;
        if !id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(D::Error::custom("expected a decimal ID string"));
        }
        id.parse()
            .map(Self)
            .map_err(|_| D::Error::custom("invalid decimal ID"))
    }
}
