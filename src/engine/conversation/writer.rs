use super::{Conversation, ConversationError, HistoryStage, PreparedContext};
use crate::core::history::{HistoryEntry, HistoryRecord};
use crate::engine::ports::history::{HistoryWriteError, Journal};
use std::num::NonZeroU64;
use std::time::{SystemTime, UNIX_EPOCH};

impl<S: Journal> Conversation<S> {
    pub(super) async fn record(
        &mut self,
        stage: HistoryStage,
        entry: HistoryEntry,
        context: Option<&mut PreparedContext>,
    ) -> Result<(), ConversationError> {
        self.append_record(entry, context)
            .await
            .map_err(|error| match error {
                HistoryWriteError::Encoding(_) if !self.requires_reopen => {
                    ConversationError::RecordRejected(error)
                }
                _ => ConversationError::History { stage, error },
            })
    }

    pub(super) fn next_record(
        &self,
        entry: HistoryEntry,
    ) -> Result<HistoryRecord, HistoryWriteError> {
        let sequence = self
            .history
            .sequence
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(HistoryWriteError::Unavailable)?;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        Ok(HistoryRecord::new(sequence, time, entry))
    }

    pub(super) async fn append_record(
        &mut self,
        entry: HistoryEntry,
        mut context: Option<&mut PreparedContext>,
    ) -> Result<(), HistoryWriteError> {
        let mut record = self.next_record(entry)?;
        if let Some(context) = context.as_deref_mut() {
            record.context = std::mem::take(&mut context.persistent_context)
                .into_iter()
                .collect();
        }
        self.storage.validate(&record)?;
        // If either append or replay fails, disk and memory may disagree.
        self.requires_reopen = true;
        self.storage.append(&record).await?;
        self.history
            .apply_record(record)
            .map_err(|_| HistoryWriteError::UnsupportedEntry)?;
        if let Some(context) = context {
            self.session_context.append(&mut context.new_session_fields);
        }
        self.requires_reopen = false;
        Ok(())
    }
}
