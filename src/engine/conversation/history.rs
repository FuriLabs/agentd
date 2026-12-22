use super::{ConversationError, Fields, PreparedContext};
use crate::configs::context::{MAX_REPLAY_BYTES, MAX_REPLAY_PAIRS, SUMMARY_PREFIX};
use crate::core::context::ContextField;
use crate::core::conversation::{AssistantPart, Message, UserPart};
use crate::core::history::{HistoryEntry, HistoryRecord};
use crate::core::runs::{RunEvent, RunEventKind, RunId, RunOutcome};
use std::collections::VecDeque;

#[derive(Default)]
pub struct ConversationHistory {
    pub(super) sequence: u64,
    active: Option<(RunId, Vec<Message>)>,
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
            self.active = Some((event.run_id(), Vec::new()));
            return;
        }
        if self.active.as_ref().map(|(run, _)| *run) != Some(event.run_id()) {
            return;
        }
        match event.kind() {
            RunEventKind::Finished(RunOutcome::Completed) => {
                if let Some((_, messages)) = self.active.take() {
                    self.record_exchange(&messages);
                }
            }
            RunEventKind::Failed | RunEventKind::Finished(_) => self.active = None,
            _ => {}
        }
    }

    fn push_message(&mut self, run_id: RunId, message: Message) {
        let Some((run, messages)) = &mut self.active else {
            return;
        };
        // Keep one extra message to detect an unsupported longer exchange.
        if *run == run_id && messages.len() < 5 {
            messages.push(message);
        }
    }

    // Unsupported exchanges remain available for export.
    pub(super) fn ensure_supported(&self) -> Result<(), ConversationError> {
        if self.unsupported_latest {
            return Err(ConversationError::UnsupportedHistory);
        }
        Ok(())
    }

    fn replayable_exchange(messages: &[Message]) -> Option<(String, &str)> {
        // Replay the final answer, never the raw workspace output or a tool grant.
        let (user, amendment, reply) = match messages {
            [Message::User(user), Message::Assistant(reply)] => (user, None, reply),
            [
                Message::User(user),
                Message::User(amendment),
                Message::Assistant(reply),
            ] => {
                let [UserPart::Text(extra)] = amendment.as_slice() else {
                    return None;
                };
                (user, Some(extra), reply)
            }
            [
                Message::User(user),
                Message::Assistant(parts),
                Message::ToolResult(result),
                Message::Assistant(reply),
            ] => {
                let mut calls = parts.iter().filter_map(|part| match part {
                    AssistantPart::ToolRequest(call) => Some(call.id()),
                    AssistantPart::Text(_) => None,
                });
                if calls.next() != Some(result.id()) || calls.next().is_some() {
                    return None;
                }
                (user, None, reply)
            }
            _ => return None,
        };
        let ([UserPart::Text(prompt)], [AssistantPart::Text(answer)]) =
            (user.as_slice(), reply.as_slice())
        else {
            return None;
        };
        let prompt = match amendment {
            Some(extra) => format!("{prompt}\n{extra}"),
            None => prompt.to_owned(),
        };
        Some((prompt, answer))
    }

    fn record_exchange(&mut self, messages: &[Message]) {
        let Some((prompt, answer)) = Self::replayable_exchange(messages) else {
            self.unsupported_latest = true;
            return;
        };
        self.unsupported_latest = false;
        self.exchange_bytes += prompt.len() + answer.len();
        self.exchanges.push_back((prompt, answer.to_owned()));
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
