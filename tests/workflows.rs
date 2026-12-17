//! Application workflow tests.

#[path = "support/chat_server.rs"]
mod chat_server;
#[path = "workflows/ollama.rs"]
mod ollama;
#[path = "workflows/openai_compatible.rs"]
mod openai_compatible;

use std::collections::VecDeque;
use std::num::NonZeroU64;

use serde_json::Map;

use agentd::agent::TurnRequest;
use agentd::conversation::{
    AssistantPart, Message, ToolCallId, ToolOutcome, ToolRequest, ToolResult, UserPart,
};
use agentd::history::HistoryEntry;
use agentd::provider::{Provider, ProviderError, ProviderReplyPart};
use agentd::runs::{RunCoordinator, RunEvent, RunEventKind, RunId, RunOutcome, SessionId};
use agentd::tools::ToolExecutor;

use agentd::history::{HistoryRecord, HistoryWriteError, HistoryWriter};
#[derive(Default)]
struct Records(Vec<HistoryRecord>);
impl HistoryWriter for Records {
    fn append(&mut self, time: u64, entry: HistoryEntry) -> Result<(), HistoryWriteError> {
        let seq = NonZeroU64::new(self.0.len() as u64 + 1).unwrap();
        self.0.push(HistoryRecord::new(seq, time, entry));
        Ok(())
    }
}
struct FakeProvider {
    requests: Vec<Vec<Message>>,
    response: Result<Vec<ProviderReplyPart>, ProviderError>,
}

impl Default for FakeProvider {
    fn default() -> Self {
        Self {
            requests: Vec::new(),
            response: Ok(vec![ProviderReplyPart::Text("A short menu.".into())]),
        }
    }
}

impl Provider for FakeProvider {
    fn complete(&mut self, messages: &[Message]) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        self.requests.push(messages.to_vec());
        self.response.clone()
    }
}

#[test]
fn one_text_turn_is_saved_in_order() {
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let coordinator = RunCoordinator::default();
    let mut provider = FakeProvider::default();
    let mut history = Records::default();

    let prompt = "Build a café menu.";
    let mut time = 41..;
    let outcome = TurnRequest::new(session_id, run_id, prompt).run(
        &coordinator,
        &mut provider,
        &mut history,
        || time.next().unwrap(),
    );
    assert_eq!(outcome, Ok(RunOutcome::Completed));
    assert_eq!(
        provider.requests,
        [vec![Message::User(vec![UserPart::Text(prompt.into())])]]
    );
    assert!(coordinator.live_runs().unwrap().is_empty());
    let records = history.0;
    let expected = [
        admitted(run_id, session_id),
        conversation(
            session_id,
            run_id,
            Message::User(vec![UserPart::Text(prompt.into())]),
        ),
        conversation(
            session_id,
            run_id,
            Message::Assistant(vec![AssistantPart::Text("A short menu.".into())]),
        ),
        finished(run_id, session_id, RunOutcome::Completed),
    ];
    assert_eq!(
        records
            .iter()
            .map(|record| record.entry())
            .collect::<Vec<_>>(),
        expected.iter().collect::<Vec<_>>()
    );
    assert_eq!(
        records
            .iter()
            .map(|record| record.timestamp_ms())
            .collect::<Vec<_>>(),
        [41, 42, 43, 44]
    );
}

#[test]
fn a_follow_up_sends_selected_messages_without_saving_them_twice() {
    let session_id = SessionId::new(8);
    let coordinator = RunCoordinator::default();
    let mut provider = FakeProvider::default();
    let mut history = Records::default();
    let first_turn = TurnRequest::new(session_id, RunId::new(9), "Build a café menu.").run(
        &coordinator,
        &mut provider,
        &mut history,
        || 42,
    );
    assert_eq!(first_turn, Ok(RunOutcome::Completed));

    let selected_messages: Vec<_> = history
        .0
        .iter()
        .filter_map(|record| match record.entry() {
            HistoryEntry::Conversation { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect();
    let mut provider = FakeProvider {
        response: Ok(vec![ProviderReplyPart::Text("Tea and coffee.".into())]),
        ..FakeProvider::default()
    };
    let follow_up = TurnRequest::new(session_id, RunId::new(10), "What should it serve?")
        .with_prior_messages(&selected_messages)
        .run(
            &RunCoordinator::default(),
            &mut provider,
            &mut history,
            || 43,
        );
    assert_eq!(follow_up, Ok(RunOutcome::Completed));
    let follow_up_prompt = Message::User(vec![UserPart::Text("What should it serve?".into())]);
    assert_eq!(
        provider.requests,
        [vec![
            Message::User(vec![UserPart::Text("Build a café menu.".into())]),
            Message::Assistant(vec![AssistantPart::Text("A short menu.".into())]),
            follow_up_prompt.clone(),
        ]]
    );
    let records = history.0;
    assert_eq!(records.len(), 8);
    assert_eq!(
        records[5].entry(),
        &conversation(session_id, RunId::new(10), follow_up_prompt)
    );
}

fn admitted(run_id: RunId, session_id: SessionId) -> HistoryEntry {
    HistoryEntry::Lifecycle(RunEvent::new(run_id, session_id, RunEventKind::Admitted))
}

fn finished(run_id: RunId, session_id: SessionId, outcome: RunOutcome) -> HistoryEntry {
    HistoryEntry::Lifecycle(RunEvent::new(
        run_id,
        session_id,
        RunEventKind::Finished(outcome),
    ))
}

fn conversation(session_id: SessionId, run_id: RunId, message: Message) -> HistoryEntry {
    HistoryEntry::Conversation {
        session_id,
        run_id,
        message,
    }
}

struct ToolTurnProvider {
    replies: VecDeque<Vec<ProviderReplyPart>>,
    requests: Vec<Vec<Message>>,
}

impl ToolTurnProvider {
    fn counting_turn(final_reply: Vec<ProviderReplyPart>) -> Self {
        Self {
            replies: VecDeque::from([
                vec![
                    ProviderReplyPart::Text("I'll count them.".into()),
                    count_items_request(),
                ],
                final_reply,
            ]),
            requests: Vec::new(),
        }
    }
}

impl Provider for ToolTurnProvider {
    fn complete(&mut self, messages: &[Message]) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        self.requests.push(messages.to_vec());
        Ok(self.replies.pop_front().expect("unexpected provider call"))
    }
}

fn count_items_request() -> ProviderReplyPart {
    ProviderReplyPart::ToolRequest {
        name: "count_items".into(),
        arguments: Map::from_iter([("items".into(), serde_json::json!(["tea", "coffee"]))]),
    }
}

#[derive(Default)]
struct CountItems {
    requests: Vec<ToolRequest>,
}

impl ToolExecutor for CountItems {
    fn execute(&mut self, request: &ToolRequest) -> ToolOutcome {
        self.requests.push(request.clone());
        assert_eq!(request.name(), "count_items");
        let items = request.arguments()["items"].as_array().unwrap();
        ToolOutcome::Succeeded(items.len().to_string())
    }
}

#[test]
fn one_tool_call_returns_its_saved_result_in_order() {
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let call_id = ToolCallId::new(72);
    let prompt = "Count the items.";
    let coordinator = RunCoordinator::default();
    let mut provider =
        ToolTurnProvider::counting_turn(vec![ProviderReplyPart::Text("Two.".into())]);
    let mut tool = CountItems::default();
    let mut history = Records::default();

    let outcome = TurnRequest::new(session_id, run_id, prompt).run_with_tool(
        &coordinator,
        &mut provider,
        &mut history,
        &mut tool,
        call_id,
        || 42,
    );

    assert_eq!(outcome, Ok(RunOutcome::Completed));
    let request = ToolRequest::new(
        call_id,
        "count_items".into(),
        Map::from_iter([("items".into(), serde_json::json!(["tea", "coffee"]))]),
    );
    assert_eq!(tool.requests, std::slice::from_ref(&request));
    let prompt_message = Message::User(vec![UserPart::Text(prompt.into())]);
    let assistant_request = Message::Assistant(vec![
        AssistantPart::Text("I'll count them.".into()),
        AssistantPart::ToolRequest(request),
    ]);
    let result = Message::ToolResult(ToolResult::new(call_id, ToolOutcome::Succeeded("2".into())));
    assert_eq!(
        provider.requests,
        [
            vec![prompt_message.clone()],
            vec![
                prompt_message.clone(),
                assistant_request.clone(),
                result.clone(),
            ]
        ]
    );
    let records = history.0;
    let expected = [
        admitted(run_id, session_id),
        conversation(session_id, run_id, prompt_message),
        conversation(session_id, run_id, assistant_request),
        conversation(session_id, run_id, result),
        conversation(
            session_id,
            run_id,
            Message::Assistant(vec![AssistantPart::Text("Two.".into())]),
        ),
        finished(run_id, session_id, RunOutcome::Completed),
    ];
    assert!(records.iter().map(|record| record.entry()).eq(&expected));
}
