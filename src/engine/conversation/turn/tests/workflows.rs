//! Application workflow tests.

use crate::tests::history::{Records, admitted, connect_to, conversation, finished, input};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::Map;

use crate::core::conversation::{
    AssistantPart, Message, ToolCallId, ToolOutcome, ToolRequest, ToolResult, UserPart,
};
use crate::core::history::HistoryEntry;
use crate::engine::conversation::{Conversation, ToolGrant};
use crate::engine::ports::provider::{Provider, ProviderError, ProviderReplyPart};
use crate::engine::ports::tools::{ToolExecution, ToolExecutor};
use crate::engine::runs::{RunCoordinator, RunEvent, RunEventKind, RunId, RunOutcome, SessionId};

struct FakeProvider {
    requests: Arc<Mutex<Vec<Vec<Message>>>>,
    replies: VecDeque<Vec<ProviderReplyPart>>,
}

impl FakeProvider {
    fn new(replies: impl Into<VecDeque<Vec<ProviderReplyPart>>>) -> Self {
        Self {
            requests: Default::default(),
            replies: replies.into(),
        }
    }

    fn text(reply: &str) -> Self {
        Self::new([vec![ProviderReplyPart::Text(reply.into())]])
    }
}

#[async_trait::async_trait]

impl Provider for FakeProvider {
    async fn complete(
        &mut self,
        messages: &[Message],
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        self.requests.lock().unwrap().push(messages.to_vec());
        Ok(self.replies.pop_front().expect("unexpected provider call"))
    }
}

#[tokio::test]
async fn empty_provider_output_records_failure_instead_of_a_completed_exchange() {
    let session = SessionId::new(8);
    let run = RunId::new(9);
    for parts in [vec![], vec![ProviderReplyPart::Text(String::new())]] {
        let provider = FakeProvider::new([parts]);
        let mut chat = Conversation::new(session, Records::default(), Default::default());
        let result = chat
            .send(
                &RunCoordinator::default(),
                run,
                input("Hello"),
                connect_to(provider),
            )
            .await;
        assert!(result.is_err());
        assert_eq!(
            chat.storage.0,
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

#[tokio::test]
async fn one_text_turn_is_saved_in_order() {
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let coordinator = RunCoordinator::default();
    let provider = FakeProvider::text("A short menu.");
    let requests = provider.requests.clone();
    let mut chat = Conversation::new(session_id, Records::default(), Default::default());

    let prompt = "Build a café menu.";
    let outcome = chat
        .send(&coordinator, run_id, input(prompt), connect_to(provider))
        .await;
    assert_eq!(outcome.unwrap(), "A short menu.");
    assert_eq!(
        *requests.lock().unwrap(),
        [vec![Message::User(vec![UserPart::Text(prompt.into())])]]
    );
    assert!(coordinator.live_runs().unwrap().is_empty());
    let records = chat.storage.0;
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

#[tokio::test]
async fn a_follow_up_sends_selected_messages_without_saving_them_twice() {
    let session_id = SessionId::new(8);
    let coordinator = RunCoordinator::default();
    let mut chat = Conversation::new(session_id, Records::default(), Default::default());
    let first_turn = chat
        .send(
            &coordinator,
            RunId::new(9),
            input("Build a café menu."),
            connect_to(FakeProvider::text("A short menu.")),
        )
        .await;
    assert_eq!(first_turn.unwrap(), "A short menu.");

    let provider = FakeProvider::text("Tea and coffee.");
    let requests = provider.requests.clone();
    let follow_up = chat
        .send(
            &coordinator,
            RunId::new(10),
            input("What should it serve?"),
            connect_to(provider),
        )
        .await;
    assert_eq!(follow_up.unwrap(), "Tea and coffee.");
    let follow_up_prompt = Message::User(vec![UserPart::Text("What should it serve?".into())]);
    assert_eq!(
        *requests.lock().unwrap(),
        [vec![
            Message::User(vec![UserPart::Text("Build a café menu.".into())]),
            Message::Assistant(vec![AssistantPart::Text("A short menu.".into())]),
            follow_up_prompt.clone(),
        ]]
    );
    let records = chat.storage.0;
    assert_eq!(records.len(), 8);
    assert_eq!(
        &records[5],
        &conversation(session_id, RunId::new(10), follow_up_prompt)
    );
}

fn count_items_request() -> ProviderReplyPart {
    ProviderReplyPart::ToolRequest {
        external_id: None,
        name: "count_items".into(),
        arguments: Map::from_iter([("items".into(), serde_json::json!(["tea", "coffee"]))]),
    }
}

#[derive(Default)]
struct CountItems {
    requests: Arc<Mutex<Vec<ToolRequest>>>,
}

impl ToolExecutor for CountItems {
    fn execute(&mut self, request: &ToolRequest, _: &dyn Fn() -> bool) -> ToolExecution {
        self.requests.lock().unwrap().push(request.clone());
        assert_eq!(request.name(), "count_items");
        let items = request.arguments()["items"].as_array().unwrap();
        ToolOutcome::Succeeded(items.len().to_string()).into()
    }
}

#[tokio::test]
async fn sequential_calls_keep_every_pair_and_stop_at_the_answer() {
    for count in [2, 10] {
        let mut replies = vec![vec![count_items_request()]; count];
        replies.push(vec![ProviderReplyPart::Text("Done".into())]);
        let provider = FakeProvider::new(replies);
        let requests = provider.requests.clone();
        let tool = CountItems::default();
        let calls = tool.requests.clone();
        let mut turn = input("Count");
        turn.tools = ToolGrant::new(Box::new(tool), 10);
        let mut chat = Conversation::new(SessionId::new(8), Records::default(), Default::default());
        let result = chat
            .send(
                &RunCoordinator::default(),
                RunId::new(9),
                turn,
                connect_to(provider),
            )
            .await
            .unwrap();
        assert_eq!(result, "Done");
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), count);
        assert!(calls.windows(2).all(|pair| pair[0].id() != pair[1].id()));
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), count + 1);
        for (step, messages) in requests.iter().enumerate() {
            assert_eq!(messages.len(), 1 + step * 2);
            for (pair, call) in messages[1..].as_chunks::<2>().0.iter().zip(calls.iter()) {
                assert_eq!(
                    pair[0],
                    Message::Assistant(vec![AssistantPart::ToolRequest(call.clone())])
                );
                assert_eq!(
                    pair[1],
                    Message::ToolResult(ToolResult::new(
                        call.id(),
                        ToolOutcome::Succeeded("2".into())
                    ))
                );
            }
        }
    }
}

#[tokio::test]
async fn a_proposal_over_the_transient_limit_is_never_executed_or_saved() {
    let provider = FakeProvider::new([
        vec![count_items_request()],
        vec![
            ProviderReplyPart::Text("x".repeat(512 * 1024)),
            count_items_request(),
        ],
        vec![ProviderReplyPart::Text("Only one completed".into())],
    ]);
    let requests = provider.requests.clone();
    let tool = CountItems::default();
    let calls = tool.requests.clone();
    let mut turn = input("Count");
    turn.tools = ToolGrant::new(Box::new(tool), 3);
    let mut chat = Conversation::new(SessionId::new(8), Records::default(), Default::default());
    let result = chat
        .send(
            &RunCoordinator::default(),
            RunId::new(9),
            turn,
            connect_to(provider),
        )
        .await
        .unwrap();
    assert_eq!(result, "Only one completed");
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(chat.storage.0.len(), 6);
    let requests = requests.lock().unwrap();
    assert_eq!(requests[2].len(), 4);
    assert!(
        matches!(&requests[2][3], Message::User(parts) if matches!(&parts[..], [UserPart::Text(text)] if text.contains("limit")))
    );
}

#[tokio::test]
async fn amendments_preserve_the_workspace_and_do_not_execute_the_draft() {
    let provider = FakeProvider::new([
        vec![count_items_request()],
        vec![count_items_request()],
        vec![ProviderReplyPart::Text("Two.".into())],
    ]);
    let requests = provider.requests.clone();
    let tool = CountItems::default();
    let calls = tool.requests.clone();
    let mut turn = input("Count");
    turn.tools = ToolGrant::new(Box::new(tool), 1);
    turn.take_amendment = Some(Box::new(|| Some("Only drinks".into())));
    let mut chat = Conversation::new(SessionId::new(8), Records::default(), Default::default());
    let result = chat
        .send(
            &RunCoordinator::default(),
            RunId::new(9),
            turn,
            connect_to(provider),
        )
        .await
        .unwrap();
    assert_eq!(result, "Two.");
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(
        requests.lock().unwrap()[1],
        [
            Message::User(vec![UserPart::Text("Count".into())]),
            Message::User(vec![UserPart::Text("Only drinks".into())]),
        ]
    );
}

#[test]
fn tool_grants_do_not_reduce_the_prompt_or_amendment_budget() {
    let chat = Conversation::new(SessionId::new(8), Records::default(), Default::default());
    let mut turn = input("hi");
    let budget = chat.amendment_budget(&turn).unwrap();
    turn.tools = ToolGrant::new(Box::new(CountItems::default()), 1);
    assert_eq!(chat.amendment_budget(&turn).unwrap(), budget);
    turn.prompt = "é".repeat(16 * 1024);
    assert_eq!(chat.amendment_budget(&turn).unwrap(), 0);
    turn.prompt.push('x');
    assert!(chat.amendment_budget(&turn).is_err());
}

#[tokio::test]
async fn one_tool_call_returns_its_saved_result_in_order() {
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let call_id = ToolCallId::new(3);
    let prompt = "Count the items.";
    let coordinator = RunCoordinator::default();
    let provider = FakeProvider::new([
        vec![
            ProviderReplyPart::Text("I'll count them.".into()),
            count_items_request(),
        ],
        vec![ProviderReplyPart::Text("Two.".into())],
    ]);
    let requests = provider.requests.clone();
    let tool = CountItems::default();
    let tool_requests = tool.requests.clone();
    let mut turn = input(prompt);
    turn.tools = ToolGrant::new(Box::new(tool), 1);
    let mut chat = Conversation::new(session_id, Records::default(), Default::default());

    let outcome = chat
        .send(&coordinator, run_id, turn, connect_to(provider))
        .await;

    assert_eq!(outcome.unwrap(), "Two.");
    let request = ToolRequest::new(
        call_id,
        "count_items".into(),
        Map::from_iter([("items".into(), serde_json::json!(["tea", "coffee"]))]),
    );
    assert_eq!(
        *tool_requests.lock().unwrap(),
        std::slice::from_ref(&request)
    );
    let prompt_message = Message::User(vec![UserPart::Text(prompt.into())]);
    let assistant_request = Message::Assistant(vec![
        AssistantPart::Text("I'll count them.".into()),
        AssistantPart::ToolRequest(request),
    ]);
    let result = Message::ToolResult(ToolResult::new(call_id, ToolOutcome::Succeeded("2".into())));
    assert_eq!(
        *requests.lock().unwrap(),
        [
            vec![prompt_message.clone()],
            vec![
                prompt_message.clone(),
                assistant_request.clone(),
                result.clone(),
            ]
        ]
    );
    let records = chat.storage.0;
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
