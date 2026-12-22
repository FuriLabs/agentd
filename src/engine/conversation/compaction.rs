//! Checkpoints describe completed text exchanges only. Application fields and the
//! pending prompt are added separately, after compaction.
use super::{Conversation, ConversationError, ConversationHistory, TurnWriter};
use crate::configs::context::{
    COMPACT_AT, INSTRUCTIONS, KEEP_BYTES, MAX_BYTES, MAX_REPLAY_PAIRS, SUMMARY_BYTES,
    SUMMARY_PREFIX,
};
use crate::core::conversation::{AssistantPart, Message, UserPart};
use crate::core::history::HistoryEntry;
use crate::core::runs::{RunId, RunOutcome};
use crate::engine::agent::turn::{HistoryStage, RecordedTurnError, TurnRequest};
use crate::engine::ports::history::{HistoryWriter, Journal};
use crate::engine::ports::provider::{ConnectionError, Provider, ProviderError, ProviderReplyPart};
use crate::engine::runs::{RunCancellation, RunCoordinator};

impl ConversationHistory {
    pub(super) fn is_valid_summary(text: &str) -> bool {
        !text.trim().is_empty() && text.len() <= SUMMARY_BYTES && !text.contains('\0')
    }

    pub(super) fn needs_compaction(&self, pending_bytes: usize) -> bool {
        self.has_new_exchanges()
            && (self.context_bytes() + pending_bytes >= COMPACT_AT
                || self.exchanges.len() >= MAX_REPLAY_PAIRS)
    }

    fn recent_count(&self, mut budget: usize) -> usize {
        self.exchanges
            .iter()
            .rev()
            .take_while(|(prompt, reply)| {
                let size = prompt.len() + reply.len();
                if size > budget {
                    return false;
                }
                budget -= size;
                true
            })
            .count()
    }

    pub(super) fn recent_messages(&self, mut budget: usize) -> Vec<Message> {
        let mut messages = Vec::new();
        if let Some(summary) = &self.summary {
            let text = format!("{SUMMARY_PREFIX}{summary}");
            if text.len() <= budget {
                budget -= text.len();
                messages.push(Message::User(vec![UserPart::Text(text)]));
            }
        }
        let start = self.exchanges.len() - self.recent_count(budget);
        for (prompt, reply) in self.exchanges.range(start..) {
            messages.push(Message::User(vec![UserPart::Text(prompt.clone())]));
            messages.push(Message::Assistant(vec![AssistantPart::Text(reply.clone())]));
        }
        messages
    }

    pub(super) fn summary_request(&self) -> Vec<Message> {
        let mut messages = Vec::new();
        let mut budget = MAX_BYTES - INSTRUCTIONS.len();
        if let Some(summary) = &self.summary {
            let text = format!("{SUMMARY_PREFIX}{summary}");
            budget -= text.len();
            messages.push(Message::User(vec![UserPart::Text(text)]));
        }
        // Large replies can push the last turn past the limit. Cap long parts
        // before sacrificing short questions or earlier goals.
        let mut limit = budget;
        while self
            .exchanges
            .iter()
            .map(|(prompt, reply)| prompt.len().min(limit) + reply.len().min(limit))
            .sum::<usize>()
            > budget
        {
            limit /= 2;
        }
        for (prompt, reply) in &self.exchanges {
            messages.push(Message::User(vec![UserPart::Text(truncate_for_summary(
                prompt, limit,
            ))]));
            messages.push(Message::Assistant(vec![AssistantPart::Text(
                truncate_for_summary(reply, limit),
            )]));
        }
        messages.push(Message::User(vec![UserPart::Text(INSTRUCTIONS.into())]));
        messages
    }
}

fn truncate_for_summary(text: &str, mut limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    limit = limit.saturating_sub('…'.len_utf8());
    while !text.is_char_boundary(limit) {
        limit -= 1;
    }
    format!("{}…", &text[..limit])
}

impl<S: Journal> Conversation<S> {
    pub fn compact(
        &mut self,
        runs: &RunCoordinator,
        run: RunId,
        model: &str,
        share_history: bool,
        connect: impl Fn(&str) -> Result<Box<dyn Provider>, ConnectionError>,
    ) -> Result<(), ConversationError> {
        if self.requires_reopen {
            return Err(ConversationError::Closed);
        }
        if !share_history {
            return Err(ConversationError::SharingRequired);
        }
        self.history.ensure_supported()?;
        if !self.history.has_new_exchanges() {
            return Ok(());
        }
        let request = TurnRequest::new(self.id, run, INSTRUCTIONS);
        let outcome = request.coordinate(runs, |cancel| {
            let provider = connect(model);
            if cancel.is_requested() {
                return Ok(RunOutcome::Cancelled);
            }
            let mut provider = provider?;
            self.summarize(run, provider.as_mut(), cancel)?;
            if cancel.is_requested() {
                return Ok(RunOutcome::Cancelled);
            }
            Ok(RunOutcome::Completed)
        })?;
        if outcome != RunOutcome::Completed {
            return Err(ConversationError::Cancelled);
        }
        Ok(())
    }

    pub(super) fn summarize(
        &mut self,
        run: RunId,
        provider: &mut dyn Provider,
        cancel: &RunCancellation<'_>,
    ) -> Result<(), RecordedTurnError> {
        if cancel.is_requested() {
            return Ok(());
        }
        let reply = provider
            .complete(&self.history.summary_request())
            .map_err(RecordedTurnError::Provider)?;
        if cancel.is_requested() {
            return Ok(());
        }
        let [ProviderReplyPart::Text(text)] = reply.as_slice() else {
            return Err(RecordedTurnError::Provider(ProviderError::InvalidReply));
        };
        if !ConversationHistory::is_valid_summary(text) {
            return Err(RecordedTurnError::Provider(ProviderError::InvalidReply));
        }
        let checkpoint = HistoryEntry::Summary {
            session_id: self.id,
            run_id: run,
            text: text.clone(),
            keep: self
                .history
                .recent_count(KEEP_BYTES)
                .min(MAX_REPLAY_PAIRS / 2),
        };
        TurnWriter {
            conversation: self,
            prompt_context: None,
        }
        .append(checkpoint)
        .map_err(|error| RecordedTurnError::History {
            stage: HistoryStage::Summary,
            error,
        })?;
        Ok(())
    }
}
