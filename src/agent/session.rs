//! Context selection and durable replies for a conversation.

use crate::conversation::{AssistantPart, Message, UserPart};
use crate::history::{HistoryEntry, HistoryRecord, HistoryWriter};
use crate::provider::Provider;
use crate::runs::{RunCoordinator, RunEventKind, RunId, RunOutcome, SessionId};

use super::{SessionError, SessionFailure, TurnRequest};

pub(super) const MAX_CONTEXT_BYTES: usize = 32 * 1024;

type HistoryVisitor<'a> = &'a mut (dyn FnMut(HistoryRecord) + 'a);

/// The user's decision about sending saved messages to the selected connection.
#[derive(Clone, Copy)]
pub enum HistorySharing {
    /// Saved messages may not be sent.
    NotApproved,
    /// The user approved sharing saved messages for this turn.
    Approved,
}

struct SessionContext {
    session_id: SessionId,
    active: Option<(RunId, Exchange)>,
    latest: Option<Exchange>,
}

enum Exchange {
    WaitingForPrompt,
    WaitingForReply(Message),
    Text([Message; 2]),
    Unsupported,
}

impl SessionContext {
    fn new(session_id: SessionId) -> Self {
        Self {
            session_id,
            active: None,
            latest: None,
        }
    }

    fn observe(&mut self, entry: HistoryEntry) {
        if entry.session_id() != self.session_id {
            return;
        }
        match entry {
            HistoryEntry::Lifecycle(event) if event.kind() == RunEventKind::Admitted => {
                self.active = Some((event.run_id(), Exchange::WaitingForPrompt));
            }
            HistoryEntry::Lifecycle(event) => {
                if self.active.as_ref().map(|(id, _)| *id) != Some(event.run_id()) {
                    return;
                }
                match event.kind() {
                    RunEventKind::Finished(RunOutcome::Completed) => {
                        self.latest = self.active.take().map(|(_, exchange)| exchange);
                    }
                    RunEventKind::Finished(_) | RunEventKind::Failed => self.active = None,
                    _ => {}
                }
            }
            HistoryEntry::Conversation {
                run_id, message, ..
            } => {
                if let Some((id, exchange)) = &mut self.active {
                    if *id == run_id {
                        exchange.observe(message);
                    }
                }
            }
        }
    }

    fn messages(&self, prompt: &str, sharing: HistorySharing) -> Result<&[Message], SessionError> {
        let messages = match &self.latest {
            None => &[][..],
            Some(Exchange::Text(messages)) => {
                if matches!(sharing, HistorySharing::NotApproved) {
                    return Err(SessionError::SharingRequired);
                }
                messages.as_slice()
            }
            Some(_) => return Err(SessionError::UnsupportedHistory),
        };
        let bytes = messages.iter().map(Message::text_bytes).sum::<usize>();
        if bytes.saturating_add(prompt.len()) > MAX_CONTEXT_BYTES {
            return Err(SessionError::ContextTooLarge);
        }
        Ok(messages)
    }
}

impl Exchange {
    fn observe(&mut self, message: Message) {
        *self = match (std::mem::replace(self, Self::Unsupported), &message) {
            (Self::WaitingForPrompt, Message::User(parts))
                if parts.iter().all(|part| matches!(part, UserPart::Text(_))) =>
            {
                Self::WaitingForReply(message)
            }
            (Self::WaitingForReply(prompt), Message::Assistant(parts))
                if parts
                    .iter()
                    .all(|part| matches!(part, AssistantPart::Text(_))) =>
            {
                Self::Text([prompt, message])
            }
            _ => Self::Unsupported,
        };
    }
}

/// A conversation on a shared coordinator. History and consent are supplied per turn.
pub struct Session<'a> {
    id: SessionId,
    coordinator: &'a RunCoordinator,
}

impl<'a> Session<'a> {
    /// Binds a caller-assigned conversation ID to its run coordinator.
    pub fn new(id: SessionId, coordinator: &'a RunCoordinator) -> Self {
        Self { id, coordinator }
    }

    /// Runs the chat with exclusive history access and returns the saved reply.
    pub fn run<H: HistoryWriter, P: Provider, OpenError, ConnectError>(
        &self,
        run_id: RunId,
        prompt: &str,
        sharing: HistorySharing,
        open_history: impl FnOnce(HistoryVisitor<'_>) -> Result<H, OpenError>,
        connect: impl FnOnce() -> Result<P, ConnectError>,
        timestamp_ms: impl FnMut() -> u64,
    ) -> Result<String, SessionFailure<OpenError, ConnectError>> {
        if prompt.trim().is_empty() {
            return Err(SessionError::EmptyPrompt.into());
        }
        let mut context = SessionContext::new(self.id);
        let mut writer = open_history(&mut |record| context.observe(record.into_entry()))
            .map_err(SessionFailure::OpenHistory)?;
        let messages = context.messages(prompt, sharing)?;
        let mut provider = connect().map_err(SessionFailure::Connect)?;
        let (outcome, reply) = TurnRequest::new(self.id, run_id, prompt)
            .with_prior_messages(messages)
            .run_with_reply(self.coordinator, &mut provider, &mut writer, timestamp_ms)
            .map_err(SessionError::Turn)?;
        match outcome {
            RunOutcome::Completed => Ok(reply.ok_or(SessionError::MissingReply)?),
            RunOutcome::Cancelled => Err(SessionError::Interrupted(outcome).into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runs::RunEvent;

    fn lifecycle(run_id: RunId, kind: RunEventKind) -> HistoryEntry {
        HistoryEntry::Lifecycle(RunEvent::new(run_id, SessionId::new(8), kind))
    }

    fn message(run_id: RunId, message: Message) -> HistoryEntry {
        HistoryEntry::Conversation {
            session_id: SessionId::new(8),
            run_id,
            message,
        }
    }

    fn record_text_exchange(
        context: &mut SessionContext,
        run_id: RunId,
        prompt: &str,
        reply: &str,
    ) {
        context.observe(lifecycle(run_id, RunEventKind::Admitted));
        context.observe(message(
            run_id,
            Message::User(vec![UserPart::Text(prompt.into())]),
        ));
        context.observe(message(
            run_id,
            Message::Assistant(vec![AssistantPart::Text(reply.into())]),
        ));
        context.observe(lifecycle(
            run_id,
            RunEventKind::Finished(RunOutcome::Completed),
        ));
    }

    #[test]
    fn only_the_latest_completed_exchange_is_selected_after_a_failed_or_incomplete_turn() {
        let mut context = SessionContext::new(SessionId::new(8));
        record_text_exchange(&mut context, RunId::new(1), "Older prompt", "Older reply");
        record_text_exchange(&mut context, RunId::new(2), "Recent prompt", "Recent reply");
        let failed = RunId::new(3);
        context.observe(lifecycle(failed, RunEventKind::Admitted));
        context.observe(message(
            failed,
            Message::User(vec![UserPart::Text("Failed prompt".into())]),
        ));
        context.observe(lifecycle(failed, RunEventKind::Failed));
        let interrupted = RunId::new(4);
        context.observe(lifecycle(interrupted, RunEventKind::Admitted));
        context.observe(message(
            interrupted,
            Message::User(vec![UserPart::Text("Unfinished prompt".into())]),
        ));

        assert_eq!(
            context.messages("Follow up", HistorySharing::Approved),
            Ok([
                Message::User(vec![UserPart::Text("Recent prompt".into())]),
                Message::Assistant(vec![AssistantPart::Text("Recent reply".into())]),
            ]
            .as_slice())
        );
    }

    #[test]
    fn context_limit_counts_the_prompt_and_saved_exchange_in_bytes() {
        let mut context = SessionContext::new(SessionId::new(8));
        let prompt = "é".repeat(16_383);
        record_text_exchange(&mut context, RunId::new(1), &prompt, "x");

        assert!(context.messages("y", HistorySharing::Approved).is_ok());
        assert_eq!(
            context.messages("é", HistorySharing::Approved),
            Err(SessionError::ContextTooLarge)
        );
    }

    #[test]
    fn context_does_not_include_messages_from_another_session() {
        let mut context = SessionContext::new(SessionId::new(9));
        record_text_exchange(
            &mut context,
            RunId::new(1),
            "Session A",
            "Reply about session A",
        );
        assert_eq!(
            context.messages("Session B", HistorySharing::Approved),
            Ok([].as_slice())
        );
    }
}
