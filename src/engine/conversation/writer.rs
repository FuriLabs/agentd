use super::{Conversation, PreparedContext};
use crate::core::conversation::Message;
use crate::core::history::{HistoryEntry, HistoryRecord};
use crate::engine::ports::history::{HistoryWriteError, HistoryWriter, Journal};
use std::num::NonZeroU64;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) struct TurnWriter<'a, S> {
    pub(super) conversation: &'a mut Conversation<S>,
    pub(super) prompt_context: Option<&'a mut PreparedContext>,
}

impl<S: Journal> HistoryWriter for TurnWriter<'_, S> {
    fn append(&mut self, entry: HistoryEntry) -> Result<(), HistoryWriteError> {
        let conversation = &mut self.conversation;
        let sequence = conversation
            .history
            .sequence
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(HistoryWriteError::Unavailable)?;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mut context = match &entry {
            HistoryEntry::Conversation {
                message: Message::User(_),
                ..
            } => self.prompt_context.take(),
            _ => None,
        };
        let mut record = HistoryRecord::new(sequence, time, entry);
        if let Some(context) = context.as_deref_mut() {
            record.context = std::mem::take(&mut context.persistent_context)
                .into_iter()
                .collect();
        }
        // If either append or replay fails, disk and memory may disagree.
        conversation.requires_reopen = true;
        conversation.storage.append(&record)?;
        conversation
            .history
            .apply_record(record)
            .map_err(|_| HistoryWriteError::UnsupportedEntry)?;
        if let Some(context) = context {
            conversation
                .session_context
                .append(&mut context.new_session_fields);
        }
        conversation.requires_reopen = false;
        Ok(())
    }
}
