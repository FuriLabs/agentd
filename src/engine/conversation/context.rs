use super::{Conversation, ConversationError, Fields, TurnInput};
use crate::configs::context::{MAX_BYTES, MAX_FIELDS, REFERENCE_PREFIX};
use crate::core::context::ContextLifetime;
use crate::core::conversation::{Message, UserPart};
use crate::engine::ports::history::Journal;
use std::collections::BTreeMap;

pub(super) struct PreparedContext {
    pub(super) reference: Option<Message>,
    pub(super) bytes: usize,
    pub(super) new_session_fields: Fields,
    pub(super) persistent_context: Fields,
}

impl PreparedContext {
    pub(super) fn remaining_bytes(&self) -> usize {
        MAX_BYTES - self.bytes
    }

    pub(super) fn check_size<S: AsRef<str>>(
        fields: &BTreeMap<S, S>,
    ) -> Result<(), ConversationError> {
        if fields.len() > MAX_FIELDS
            || fields
                .iter()
                .map(|(label, text)| label.as_ref().len() + text.as_ref().len())
                .sum::<usize>()
                > MAX_BYTES
        {
            return Err(ConversationError::TooLarge);
        }
        Ok(())
    }
}

impl<S: Journal> Conversation<S> {
    fn has_retained_context(&self) -> bool {
        !self.history.exchanges.is_empty()
            || self.history.summary.is_some()
            || !self.session_context.is_empty()
            || !self.history.persistent_context.is_empty()
    }

    fn validate_context(&self, input: &TurnInput) -> Result<(), ConversationError> {
        if !input.share_history && self.has_retained_context() {
            return Err(ConversationError::SharingRequired);
        }
        self.history.ensure_supported()?;
        if input.context.len() > MAX_FIELDS || input.prompt.len() > MAX_BYTES {
            return Err(ConversationError::TooLarge);
        }
        Ok(())
    }

    fn serialize_reference(
        fields: &BTreeMap<&str, &str>,
    ) -> Result<Option<String>, ConversationError> {
        if fields.is_empty() {
            return Ok(None);
        }
        PreparedContext::check_size(fields)?;
        let json = serde_json::to_string(fields).map_err(|_| ConversationError::InvalidContext)?;
        let text = format!("{REFERENCE_PREFIX}{json}");
        Ok(Some(text))
    }

    pub(super) fn prepare(&self, input: &TurnInput) -> Result<PreparedContext, ConversationError> {
        self.validate_context(input)?;
        let mut fields = BTreeMap::new();
        for (label, text) in self
            .history
            .persistent_context
            .iter()
            .chain(&self.session_context)
        {
            fields.insert(label.as_str(), text.as_str());
        }
        let mut new_session_fields = Fields::new();
        let mut persistent_context = Fields::new();
        for item in &input.context {
            let label = item.label();
            let text = item.text();
            if fields.insert(label, text).is_some() {
                return Err(ConversationError::InvalidContext);
            }
            let retained = match item.lifetime() {
                ContextLifetime::Turn => continue,
                ContextLifetime::Session => &mut new_session_fields,
                ContextLifetime::Persistent if self.storage.persistent() => &mut persistent_context,
                ContextLifetime::Persistent => return Err(ConversationError::NeedsStorage),
            };
            retained.insert(label.to_owned(), text.to_owned());
        }
        let reference = Self::serialize_reference(&fields)?;
        let mut bytes = input.prompt.len() + reference.as_ref().map_or(0, String::len);
        if input.tools.is_some() {
            bytes += crate::configs::files::MAX_RESULT_BYTES;
        }
        if bytes > MAX_BYTES {
            return Err(ConversationError::TooLarge);
        }
        Ok(PreparedContext {
            reference: reference.map(|text| Message::User(vec![UserPart::Text(text)])),
            bytes,
            new_session_fields,
            persistent_context,
        })
    }
}
