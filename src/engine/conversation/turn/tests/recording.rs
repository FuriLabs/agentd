//! Recording and cancellation barriers independent of transcript storage.

use crate::core::conversation::ToolCallId;
use crate::core::conversation::{AssistantPart, Message, ToolOutcome, ToolRequest};
use crate::core::history::{HistoryEntry, HistoryRecord};
use crate::engine::conversation::{
    Conversation, ConversationError, HistoryStage, ToolGrant, TurnInput,
};
use crate::engine::ports::history::{HistoryWriteError, Journal};
use crate::engine::ports::provider::{Provider, ProviderError, ProviderReplyPart};
use crate::engine::ports::tools::{ToolExecution, ToolExecutor, ToolSummary};
use crate::engine::runs::{RunCoordinator, RunEvent, RunEventKind, RunId, RunOutcome, SessionId};
use crate::tests::history::{admitted, connect_to, finished, input};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Clone, Default)]
struct Calls(Arc<AtomicUsize>);

impl Calls {
    fn record(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
    fn count(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

struct FakeProvider {
    calls: Calls,
    response: Result<ProviderReplyPart, ProviderError>,
}

impl Default for FakeProvider {
    fn default() -> Self {
        Self {
            calls: Calls::default(),
            response: Ok(ProviderReplyPart::Text("Hello".into())),
        }
    }
}

impl FakeProvider {
    fn requesting_tool() -> Self {
        Self {
            calls: Calls::default(),
            response: Ok(ProviderReplyPart::ToolRequest {
                external_id: None,
                name: "count_items".into(),
                arguments: Default::default(),
            }),
        }
    }
}

#[async_trait::async_trait]

impl Provider for FakeProvider {
    async fn complete(&mut self, _: &[Message]) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        self.calls.record();
        self.response.clone().map(|part| vec![part])
    }
}

struct CountingTool(Calls);

fn counting_turn() -> (TurnInput, Calls) {
    let calls = Calls::default();
    let mut turn = input("Count the items.");
    turn.tools = ToolGrant::new(Box::new(CountingTool(calls.clone())), 1);
    (turn, calls)
}

impl ToolExecutor for CountingTool {
    fn execute(&mut self, _: &ToolRequest, _: &dyn Fn() -> bool) -> ToolExecution {
        self.0.record();
        ToolOutcome::Succeeded("2".into()).into()
    }
}

struct RecordingHistory<BeforeWrite> {
    before_write: BeforeWrite,
    saved: Vec<HistoryEntry>,
}

impl<BeforeWrite> Journal for RecordingHistory<BeforeWrite>
where
    BeforeWrite: FnMut(&HistoryEntry) -> Result<(), HistoryWriteError> + Send,
{
    fn persistent(&self) -> bool {
        false
    }

    async fn append(&mut self, record: &HistoryRecord) -> Result<(), HistoryWriteError> {
        (self.before_write)(record.entry())?;
        self.saved.push(record.entry().clone());
        Ok(())
    }
}

fn is_prompt(entry: &HistoryEntry) -> bool {
    matches!(
        entry,
        HistoryEntry::Conversation {
            message: Message::User(_),
            ..
        }
    )
}

fn cancellation_requested(run_id: RunId, session_id: SessionId) -> HistoryEntry {
    HistoryEntry::Lifecycle(RunEvent::new(
        run_id,
        session_id,
        RunEventKind::CancellationRequested,
    ))
}

fn failed(run_id: RunId, session_id: SessionId) -> HistoryEntry {
    HistoryEntry::Lifecycle(RunEvent::new(run_id, session_id, RunEventKind::Failed))
}

#[tokio::test]
async fn a_failed_prompt_write_stops_before_the_provider_and_releases_the_session() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let provider = FakeProvider::default();
    let calls = provider.calls.clone();
    let history = RecordingHistory {
        before_write: |entry: &HistoryEntry| {
            if is_prompt(entry) {
                return Err(HistoryWriteError::Unavailable);
            }
            Ok(())
        },
        saved: Vec::new(),
    };
    let mut chat = Conversation::new(session_id, history, Default::default());
    let result = chat
        .send(&coordinator, run_id, input("Hello"), connect_to(provider))
        .await;

    assert!(matches!(
        result,
        Err(ConversationError::History {
            stage: HistoryStage::Prompt,
            error: HistoryWriteError::Unavailable,
            ..
        })
    ));
    assert_eq!(calls.count(), 0);
    assert_eq!(chat.storage.saved, [admitted(run_id, session_id)]);
    let blocked = chat
        .send(&coordinator, RunId::new(10), input("Retry"), async |_| {
            panic!("must reopen before connecting")
        })
        .await;
    assert!(matches!(blocked, Err(ConversationError::Closed)));
    let mut reopened = Conversation::new(session_id, chat.storage, Default::default());
    let retry = reopened
        .send(
            &coordinator,
            RunId::new(10),
            input("New turn"),
            connect_to(FakeProvider::default()),
        )
        .await;
    assert!(matches!(
        retry,
        Err(ConversationError::History {
            stage: HistoryStage::Prompt,
            ..
        })
    ));
}

#[tokio::test]
async fn cancellation_before_the_provider_is_saved_and_skips_the_request() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let provider = FakeProvider::default();
    let calls = provider.calls.clone();
    let history = RecordingHistory {
        before_write: |entry: &HistoryEntry| {
            if is_prompt(entry) {
                assert!(coordinator.request_cancel(run_id).unwrap());
            }
            Ok(())
        },
        saved: Vec::new(),
    };

    let mut chat = Conversation::new(session_id, history, Default::default());
    let outcome = chat
        .send(&coordinator, run_id, input("Hello"), connect_to(provider))
        .await;

    assert!(matches!(outcome, Err(ConversationError::Cancelled)));
    assert_eq!(calls.count(), 0);
    assert_eq!(
        chat.storage.saved[2..],
        [
            cancellation_requested(run_id, session_id),
            finished(run_id, session_id, RunOutcome::Cancelled),
        ]
    );
}

#[tokio::test]
async fn a_failed_final_write_never_announces_completion() {
    let (send, events) = std::sync::mpsc::channel();
    let coordinator = RunCoordinator::default().with_event_sink(move |event| {
        send.send(event.kind()).unwrap();
    });
    let session = SessionId::new(8);
    let run = RunId::new(9);
    let history = RecordingHistory {
        before_write: |entry: &HistoryEntry| {
            if entry == &finished(run, session, RunOutcome::Completed) {
                assert!(coordinator.status(run).unwrap().is_some());
                return Err(HistoryWriteError::DurabilityUnknown);
            }
            Ok(())
        },
        saved: Vec::new(),
    };
    let mut chat = Conversation::new(session, history, Default::default());
    let result = chat
        .send(
            &coordinator,
            run,
            input("Hello"),
            connect_to(FakeProvider::default()),
        )
        .await;

    assert!(matches!(
        result,
        Err(ConversationError::History {
            stage: HistoryStage::FinalOutcome,
            error: HistoryWriteError::DurabilityUnknown,
        })
    ));
    assert_eq!(
        events.try_iter().collect::<Vec<_>>(),
        [
            RunEventKind::Admitted,
            RunEventKind::CleanupStarted,
            RunEventKind::Failed,
        ]
    );
}

#[tokio::test]
async fn a_failed_final_write_preserves_the_original_provider_error() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let provider = FakeProvider {
        response: Err(ProviderError::Rejected),
        ..FakeProvider::default()
    };
    let history = RecordingHistory {
        before_write: |entry: &HistoryEntry| {
            if matches!(entry, HistoryEntry::Lifecycle(event) if event.kind() == RunEventKind::Failed)
            {
                return Err(HistoryWriteError::DurabilityUnknown);
            }
            Ok(())
        },
        saved: Vec::new(),
    };

    let mut chat = Conversation::new(session_id, history, Default::default());
    let result = chat
        .send(&coordinator, run_id, input("Hello"), connect_to(provider))
        .await;

    assert!(matches!(
        result,
        Err(ConversationError::ProviderAndHistory {
            provider_error: ProviderError::Rejected,
            stage: HistoryStage::FinalOutcome,
            error: HistoryWriteError::DurabilityUnknown,
        })
    ));
}

#[tokio::test]
async fn a_text_only_turn_reports_a_provider_request_for_a_tool_as_failure() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let provider = FakeProvider::requesting_tool();
    let history = RecordingHistory {
        before_write: |_: &HistoryEntry| Ok(()),
        saved: Vec::new(),
    };

    let mut chat = Conversation::new(session_id, history, Default::default());
    let result = chat
        .send(&coordinator, run_id, input("Hello"), connect_to(provider))
        .await;

    assert!(matches!(
        result,
        Err(ConversationError::Provider(
            ProviderError::UnexpectedToolRequest
        ))
    ));
    assert_eq!(chat.storage.saved.last(), Some(&failed(run_id, session_id)));
}

#[tokio::test]
async fn a_rejected_tool_write_preserves_the_storage_cause_and_blocks_execution() {
    use std::error::Error;
    use std::io;

    let history = RecordingHistory {
        before_write: |entry: &HistoryEntry| {
            if matches!(
                entry,
                HistoryEntry::Conversation {
                    message: Message::Assistant(_),
                    ..
                }
            ) {
                return Err(HistoryWriteError::Write(Box::new(io::Error::from(
                    io::ErrorKind::StorageFull,
                ))));
            }
            Ok(())
        },
        saved: Vec::new(),
    };
    let mut chat = Conversation::new(SessionId::new(8), history, Default::default());
    let (turn, tool_calls) = counting_turn();
    let error = chat
        .send(
            &RunCoordinator::default(),
            RunId::new(9),
            turn,
            connect_to(FakeProvider::requesting_tool()),
        )
        .await
        .unwrap_err();

    assert_eq!(tool_calls.count(), 0);
    assert_eq!(
        error.to_string(),
        "could not confirm saving the tool request: the write may be incomplete"
    );
    let cause = error
        .source()
        .unwrap()
        .source()
        .unwrap()
        .downcast_ref::<io::Error>()
        .unwrap();
    assert_eq!(cause.kind(), io::ErrorKind::StorageFull);
}

#[tokio::test]
async fn failing_to_save_the_tool_request_prevents_tool_execution() {
    assert_tool_history_failure(
        HistoryStage::ToolRequest,
        |entry| {
            matches!(
                entry,
                HistoryEntry::Conversation {
                    message: Message::Assistant(parts),
                    ..
                } if parts.iter().any(|part| matches!(part, AssistantPart::ToolRequest(_)))
            )
        },
        0,
    )
    .await;
}

#[tokio::test]
async fn failing_to_save_the_tool_result_prevents_the_final_provider_call() {
    assert_tool_history_failure(
        HistoryStage::ToolResult,
        |entry| {
            matches!(
                entry,
                HistoryEntry::Conversation {
                    message: Message::ToolResult(_),
                    ..
                }
            )
        },
        1,
    )
    .await;
}

async fn assert_tool_history_failure(
    stage: HistoryStage,
    reject_entry: impl Fn(&HistoryEntry) -> bool + Sync,
    expected_tool_calls: usize,
) {
    let coordinator = RunCoordinator::default();
    let provider = FakeProvider::requesting_tool();
    let provider_calls = provider.calls.clone();
    let (turn, tool_calls) = counting_turn();
    let mut write_failed = false;
    let history = RecordingHistory {
        before_write: |entry: &HistoryEntry| {
            assert!(
                !write_failed,
                "history was written again after {stage:?} failed"
            );
            if reject_entry(entry) {
                write_failed = true;
                return Err(HistoryWriteError::DurabilityUnknown);
            }
            Ok(())
        },
        saved: Vec::new(),
    };

    let mut chat = Conversation::new(SessionId::new(8), history, Default::default());
    let outcome = chat
        .send(&coordinator, RunId::new(9), turn, connect_to(provider))
        .await;

    assert!(matches!(outcome, Err(ConversationError::History {
            stage: actual,
            error: HistoryWriteError::DurabilityUnknown,
        }) if actual == stage
    ));
    assert!(write_failed, "{stage:?} was never written");
    assert_eq!(tool_calls.count(), expected_tool_calls);
    assert_eq!(provider_calls.count(), 1);
    assert!(coordinator.live_runs().unwrap().is_empty());
}

#[tokio::test]
async fn cancellation_after_authorization_reports_one_failed_completion_without_execution() {
    use crate::engine::ports::tools::AuthorizationError;
    struct CancelOnApproval(Arc<RunCoordinator>, Calls);
    #[async_trait::async_trait]
    impl ToolExecutor for CancelOnApproval {
        async fn authorize(&mut self, _: &ToolRequest) -> Result<(), AuthorizationError> {
            assert!(self.0.request_cancel(RunId::new(9)).unwrap());
            Ok(())
        }
        async fn completed(&mut self, _: ToolCallId, summary: ToolSummary) {
            assert!(matches!(summary, ToolSummary::Failed(_)));
            self.1.record();
        }
        fn execute(&mut self, _: &ToolRequest, _: &dyn Fn() -> bool) -> ToolExecution {
            panic!("cancelled action ran")
        }
    }
    let runs = Arc::new(RunCoordinator::default());
    let completions = Calls::default();
    let mut turn = input("Count");
    turn.tools = ToolGrant::new(
        Box::new(CancelOnApproval(runs.clone(), completions.clone())),
        1,
    );
    let mut chat = Conversation::new(
        SessionId::new(8),
        crate::tests::history::Records::default(),
        Default::default(),
    );
    let result = chat
        .send(
            &runs,
            RunId::new(9),
            turn,
            connect_to(FakeProvider::requesting_tool()),
        )
        .await;
    assert!(matches!(result, Err(ConversationError::Cancelled)));
    assert_eq!(completions.count(), 1);
    assert!(chat.storage.0.iter().any(|record| matches!(record, HistoryEntry::Conversation {message: Message::ToolResult(result), ..} if matches!(result.outcome(), ToolOutcome::Failed(_)))));
}

#[tokio::test]
async fn cancellation_after_the_tool_result_is_saved_skips_the_final_provider_call() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let provider = FakeProvider::requesting_tool();
    let provider_calls = provider.calls.clone();
    let (turn, tool_calls) = counting_turn();
    let history = RecordingHistory {
        before_write: |entry: &HistoryEntry| {
            if matches!(
                entry,
                HistoryEntry::Conversation {
                    message: Message::ToolResult(_),
                    ..
                }
            ) {
                assert!(coordinator.request_cancel(run_id).unwrap());
            }
            Ok(())
        },
        saved: Vec::new(),
    };

    let mut chat = Conversation::new(session_id, history, Default::default());
    let outcome = chat
        .send(&coordinator, run_id, turn, connect_to(provider))
        .await;

    assert!(matches!(outcome, Err(ConversationError::Cancelled)));
    assert_eq!(tool_calls.count(), 1);
    assert_eq!(provider_calls.count(), 1);
    assert!(chat.storage.saved.ends_with(&[
        cancellation_requested(run_id, session_id),
        finished(run_id, session_id, RunOutcome::Cancelled),
    ]));
}

#[tokio::test]
async fn a_second_tool_request_is_rejected_without_running_it() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let provider = FakeProvider::requesting_tool();
    let (turn, tool_calls) = counting_turn();
    let history = RecordingHistory {
        before_write: |_: &HistoryEntry| Ok(()),
        saved: Vec::new(),
    };

    let mut chat = Conversation::new(session_id, history, Default::default());
    let outcome = chat
        .send(&coordinator, run_id, turn, connect_to(provider))
        .await;

    assert!(matches!(
        outcome,
        Err(ConversationError::Provider(
            ProviderError::UnexpectedToolRequest
        ))
    ));
    assert_eq!(tool_calls.count(), 1);
    assert_eq!(chat.storage.saved.last(), Some(&failed(run_id, session_id)));
}
