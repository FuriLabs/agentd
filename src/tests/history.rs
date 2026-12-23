use crate::core::conversation::Message;
use crate::core::history::{HistoryEntry, HistoryRecord};
use crate::engine::conversation::TurnInput;
use crate::engine::ports::history::{HistoryWriteError, Journal};
use crate::engine::ports::provider::{ConnectionError, Provider};
use crate::engine::runs::{RunEvent, RunEventKind, RunId, RunOutcome, SessionId};

pub(crate) fn connect_to(
    provider: impl Provider + 'static,
) -> impl AsyncFnOnce(&str) -> Result<Box<dyn Provider>, ConnectionError> {
    async move |_| Ok(Box::new(provider) as Box<dyn Provider>)
}

pub(crate) fn input(prompt: &str) -> TurnInput {
    TurnInput {
        model: "test".into(),
        prompt: prompt.into(),
        share_history: true,
        context: vec![],
        tools: None,
        take_amendment: None,
    }
}

#[derive(Default)]
pub(crate) struct Records(pub(crate) Vec<HistoryEntry>);

impl Journal for Records {
    fn persistent(&self) -> bool {
        false
    }

    async fn append(&mut self, record: &HistoryRecord) -> Result<(), HistoryWriteError> {
        self.0.push(record.entry().clone());
        Ok(())
    }
}

pub(crate) fn admitted(run_id: RunId, session_id: SessionId) -> HistoryEntry {
    HistoryEntry::Lifecycle(RunEvent::new(run_id, session_id, RunEventKind::Admitted))
}

pub(crate) fn finished(run_id: RunId, session_id: SessionId, outcome: RunOutcome) -> HistoryEntry {
    HistoryEntry::Lifecycle(RunEvent::new(
        run_id,
        session_id,
        RunEventKind::Finished(outcome),
    ))
}

pub(crate) fn conversation(session_id: SessionId, run_id: RunId, message: Message) -> HistoryEntry {
    HistoryEntry::Conversation {
        session_id,
        run_id,
        message,
    }
}
