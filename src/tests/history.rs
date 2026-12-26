use crate::core::conversation::{
    AssistantPart, Message, ToolCallId, ToolOutcome, ToolRequest, ToolResult, UserPart,
};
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

pub(crate) fn tool_exchange(ids: &[u64]) -> Vec<Message> {
    let mut messages = vec![
        Message::User(vec![UserPart::Text("Check the notes".into())]),
        Message::User(vec![UserPart::Text("Only today's".into())]),
    ];
    for &number in ids {
        let id = ToolCallId::new(number);
        let request = ToolRequest::new(
            id,
            "read".into(),
            serde_json::Map::from_iter([("path".into(), "private.txt".into())]),
        );
        messages.push(Message::Assistant(vec![
            AssistantPart::Text("Looking up the file".into()),
            AssistantPart::ToolRequest(request),
        ]));
        let outcome = if number == 1 {
            ToolOutcome::Failed("File missing".into())
        } else {
            ToolOutcome::Succeeded("Private contents".into())
        };
        messages.push(Message::ToolResult(ToolResult::new(id, outcome)));
    }
    messages.push(Message::Assistant(vec![AssistantPart::Text(
        "Checked".into(),
    )]));
    messages
}
