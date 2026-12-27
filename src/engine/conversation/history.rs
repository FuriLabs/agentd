use super::{ConversationError, Fields, PreparedContext};
use crate::configs::context::{
    MAX_REPLAY_BYTES, MAX_REPLAY_PAIRS, MAX_REPLAY_TOOL_CALLS, SUMMARY_PREFIX,
};
use crate::core::context::ContextField;
use crate::core::conversation::{AssistantPart, Message, ToolCallId, UserPart};
use crate::core::history::{HistoryEntry, HistoryRecord};
use crate::core::runs::{RunEvent, RunEventKind, RunId, RunOutcome};
use std::collections::VecDeque;

// Keep the question and call IDs, never the intermediate workspace contents.
enum Replay {
    ExpectPrompt,
    AfterPrompt(String),
    AfterAmendment(String),
    ExpectToolResult {
        prompt: String,
        seen: Vec<ToolCallId>,
        pending: ToolCallId,
    },
    AfterToolResult {
        prompt: String,
        seen: Vec<ToolCallId>,
    },
    Completed {
        prompt: String,
        answer: String,
    },
    Invalid,
}

impl Replay {
    fn advance(self, message: Message) -> Self {
        match message {
            Message::User(parts) => {
                let mut parts = parts.into_iter();
                let (Some(UserPart::Text(text)), None) = (parts.next(), parts.next()) else {
                    return Self::Invalid;
                };
                match self {
                    Self::ExpectPrompt => Self::AfterPrompt(text),
                    Self::AfterPrompt(prompt) => Self::AfterAmendment(format!("{prompt}\n{text}")),
                    _ => Self::Invalid,
                }
            }
            Message::Assistant(parts) => self.assistant(parts),
            Message::ToolResult(result) => match self {
                Self::ExpectToolResult {
                    prompt,
                    seen,
                    pending,
                } if pending == result.id() => Self::AfterToolResult { prompt, seen },
                _ => Self::Invalid,
            },
        }
    }

    fn assistant(self, parts: Vec<AssistantPart>) -> Self {
        let (prompt, mut seen) = match self {
            Self::AfterPrompt(prompt) | Self::AfterAmendment(prompt) => (prompt, Vec::new()),
            Self::AfterToolResult { prompt, seen } => (prompt, seen),
            Self::ExpectPrompt
            | Self::ExpectToolResult { .. }
            | Self::Completed { .. }
            | Self::Invalid => return Self::Invalid,
        };
        let single = parts.len() == 1;
        let mut call_id = None;
        for part in parts {
            match part {
                AssistantPart::Text(answer) if single => return Self::Completed { prompt, answer },
                AssistantPart::Text(_) => {}
                AssistantPart::ToolRequest(call) if call_id.is_none() => call_id = Some(call.id()),
                AssistantPart::ToolRequest(_) => return Self::Invalid,
            }
        }
        let Some(pending) = call_id else {
            return Self::Invalid;
        };
        if seen.len() >= MAX_REPLAY_TOOL_CALLS || seen.contains(&pending) {
            return Self::Invalid;
        }
        seen.push(pending);
        Self::ExpectToolResult {
            prompt,
            seen,
            pending,
        }
    }
}

#[derive(Default)]
pub struct ConversationHistory {
    pub(super) sequence: u64,
    highest_call_id: u64,
    active: Option<(RunId, Replay)>,
    pub(super) exchanges: VecDeque<(String, String)>,
    exchange_bytes: usize,
    pub(super) summary: Option<String>,
    summarized_pairs: usize,
    unsupported_latest: bool,
    pub(super) persistent_context: Fields,
}

impl ConversationHistory {
    fn restore_context(&mut self, record: &HistoryRecord) -> Result<(), ConversationError> {
        if record.context.is_empty() {
            return Ok(());
        }
        if !matches!(
            record.entry(),
            HistoryEntry::Conversation {
                message: Message::User(_),
                ..
            }
        ) {
            return Err(ConversationError::InvalidContext);
        }
        for (label, text) in &record.context {
            ContextField::validate(label, text).map_err(|_| ConversationError::InvalidContext)?;
            self.persistent_context.insert(label.clone(), text.clone());
        }
        PreparedContext::check_size(&self.persistent_context)
    }

    /// Apply the same replay rules to newly appended records and reopened transcripts.
    pub fn apply_record(&mut self, record: HistoryRecord) -> Result<(), ConversationError> {
        self.sequence = record.sequence().get();
        self.restore_context(&record)?;
        match record.into_entry() {
            HistoryEntry::Summary { text, keep, .. } => self.apply_summary(text, keep)?,
            HistoryEntry::Lifecycle(event) => self.apply_lifecycle(event),
            HistoryEntry::Conversation {
                run_id, message, ..
            } => self.push_message(run_id, message),
        }
        Ok(())
    }

    fn apply_summary(&mut self, text: String, keep: usize) -> Result<(), ConversationError> {
        if !Self::is_valid_summary(&text)
            || keep > self.exchanges.len()
            || !self.has_new_exchanges()
        {
            return Err(ConversationError::InvalidContext);
        }
        self.active = None;
        self.keep_recent(keep);
        self.summarized_pairs = keep;
        self.summary = Some(text);
        Ok(())
    }

    fn apply_lifecycle(&mut self, event: RunEvent) {
        if event.kind() == RunEventKind::Admitted {
            self.active = Some((event.run_id(), Replay::ExpectPrompt));
            return;
        }
        if self.active.as_ref().map(|(run, _)| *run) != Some(event.run_id()) {
            return;
        }
        match event.kind() {
            RunEventKind::Finished(RunOutcome::Completed) => {
                if let Some((_, Replay::Completed { prompt, answer })) = self.active.take() {
                    self.record_exchange(prompt, answer);
                } else {
                    self.unsupported_latest = true;
                }
            }
            RunEventKind::Failed | RunEventKind::Finished(_) => self.active = None,
            _ => {}
        }
    }

    fn push_message(&mut self, run_id: RunId, message: Message) {
        // Imported IDs need not follow the journal sequence, even in interrupted turns.
        if let Message::Assistant(parts) = &message {
            for part in parts {
                if let AssistantPart::ToolRequest(call) = part {
                    self.highest_call_id = self.highest_call_id.max(call.id().as_u64());
                }
            }
        }
        if let Some((run, phase)) = &mut self.active
            && *run == run_id
        {
            *phase = std::mem::replace(phase, Replay::Invalid).advance(message);
        }
    }

    pub(super) fn next_call_id(&self) -> Result<ToolCallId, ConversationError> {
        self.highest_call_id
            .max(self.sequence)
            .checked_add(1)
            .map(ToolCallId::new)
            .ok_or(ConversationError::CallIdExhausted)
    }

    // Unsupported exchanges remain available for export.
    pub(super) fn ensure_supported(&self) -> Result<(), ConversationError> {
        if self.unsupported_latest {
            return Err(ConversationError::UnsupportedHistory);
        }
        Ok(())
    }

    fn record_exchange(&mut self, prompt: String, answer: String) {
        self.unsupported_latest = false;
        self.exchange_bytes += prompt.len() + answer.len();
        self.exchanges.push_back((prompt, answer));
        // Streaming replay must stay bounded even for large pre-checkpoint transcripts.
        while self.exchanges.len() > 1
            && (self.exchange_bytes > MAX_REPLAY_BYTES || self.exchanges.len() > MAX_REPLAY_PAIRS)
        {
            self.keep_recent(self.exchanges.len() - 1);
        }
    }

    fn keep_recent(&mut self, count: usize) {
        for (prompt, reply) in self.exchanges.drain(..self.exchanges.len() - count) {
            self.exchange_bytes -= prompt.len() + reply.len();
            self.summarized_pairs = self.summarized_pairs.saturating_sub(1);
        }
    }

    pub(super) fn has_new_exchanges(&self) -> bool {
        self.exchanges.len() > self.summarized_pairs
    }

    pub(super) fn context_bytes(&self) -> usize {
        self.exchange_bytes
            + self
                .summary
                .as_ref()
                .map_or(0, |text| text.len() + SUMMARY_PREFIX.len())
    }

    pub(super) fn latest_exchange(&self) -> Option<(&str, &str)> {
        self.exchanges
            .back()
            .map(|(prompt, reply)| (prompt.as_str(), reply.as_str()))
    }
}
