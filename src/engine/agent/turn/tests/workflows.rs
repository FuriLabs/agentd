//! Application workflow tests.

use crate::tests::history::{Records, admitted, conversation, finished};
use std::collections::VecDeque;

use serde_json::Map;

use crate::core::conversation::{
    AssistantPart, Message, ToolCallId, ToolOutcome, ToolRequest, ToolResult, UserPart,
};
use crate::core::history::HistoryEntry;
use crate::engine::agent::turn::TurnRequest;
use crate::engine::ports::provider::{Provider, ProviderError, ProviderReplyPart};
use crate::engine::ports::tools::ToolExecutor;
use crate::engine::runs::{RunCoordinator, RunEvent, RunEventKind, RunId, RunOutcome, SessionId};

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
fn empty_provider_output_records_failure_instead_of_a_completed_exchange() {
    let session = SessionId::new(8);
    let run = RunId::new(9);
    for parts in [vec![], vec![ProviderReplyPart::Text(String::new())]] {
        let mut provider = FakeProvider {
            response: Ok(parts),
            ..Default::default()
        };
        let mut history = Records::default();
        let result = TurnRequest::new(session, run, "Hello").run(
            &RunCoordinator::default(),
            &mut provider,
            &mut history,
        );
        assert!(result.is_err());
        assert_eq!(
            history.0,
            [
                admitted(run, session),
                conversation(
                    session,
                    run,
                    Message::User(vec![UserPart::Text("Hello".into())])
                ),
                HistoryEntry::Lifecycle(RunEvent::new(run, session, RunEventKind::Failed)),
            ]
        );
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
    let outcome =
        TurnRequest::new(session_id, run_id, prompt).run(&coordinator, &mut provider, &mut history);
    assert_eq!(outcome.unwrap(), RunOutcome::Completed);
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
    assert_eq!(records, expected);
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
    );
    assert_eq!(first_turn.unwrap(), RunOutcome::Completed);

    let selected_messages: Vec<_> = history
        .0
        .iter()
        .filter_map(|record| match record {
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
        .run(&RunCoordinator::default(), &mut provider, &mut history);
    assert_eq!(follow_up.unwrap(), RunOutcome::Completed);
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
        &records[5],
        &conversation(session_id, RunId::new(10), follow_up_prompt)
    );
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
    );

    assert_eq!(outcome.unwrap(), RunOutcome::Completed);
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
    assert_eq!(records, expected);
}
