//! Recording and cancellation barriers independent of transcript storage.

use crate::core::conversation::{AssistantPart, Message, ToolCallId, ToolOutcome, ToolRequest};
use crate::core::history::{HistoryEntry, HistoryRecord};
use crate::engine::conversation::{Conversation, ConversationError, HistoryStage, Turn};
use crate::engine::ports::history::{HistoryWriteError, Journal};
use crate::engine::ports::provider::{Provider, ProviderError, ProviderReplyPart};
use crate::engine::ports::tools::ToolExecutor;
use crate::engine::runs::{RunCoordinator, RunEvent, RunEventKind, RunId, RunOutcome, SessionId};
use crate::tests::history::{admitted, finished};

struct FakeProvider {
    calls: usize,
    response: Result<ProviderReplyPart, ProviderError>,
}

impl Default for FakeProvider {
    fn default() -> Self {
        Self {
            calls: 0,
            response: Ok(ProviderReplyPart::Text("Hello".into())),
        }
    }
}

impl FakeProvider {
    fn requesting_tool() -> Self {
        Self {
            calls: 0,
            response: Ok(ProviderReplyPart::ToolRequest {
                name: "count_items".into(),
                arguments: Default::default(),
            }),
        }
    }
}

impl Provider for FakeProvider {
    fn complete(&mut self, _: &[Message]) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        self.calls += 1;
        self.response.clone().map(|part| vec![part])
    }
}

#[derive(Default)]
struct CountingTool {
    calls: usize,
}

impl ToolExecutor for CountingTool {
    fn execute(&mut self, _: &ToolRequest) -> ToolOutcome {
        self.calls += 1;
        ToolOutcome::Succeeded("2".into())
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

    fn append(&mut self, record: &HistoryRecord) -> Result<(), HistoryWriteError> {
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

#[test]
fn a_failed_prompt_write_stops_before_the_provider_and_releases_the_session() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let mut provider = FakeProvider::default();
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
    let result = Turn::new(&mut chat, run_id, &mut provider).run_test_turn(&coordinator, "Hello");

    assert!(matches!(
        result,
        Err(ConversationError::History {
            stage: HistoryStage::Prompt,
            error: HistoryWriteError::Unavailable,
            ..
        })
    ));
    assert_eq!(provider.calls, 0);
    assert_eq!(chat.storage.saved, [admitted(run_id, session_id)]);
    assert!(chat.requires_reopen);
    let mut reopened = Conversation::new(session_id, chat.storage, Default::default());
    let retry = Turn::new(&mut reopened, RunId::new(10), &mut provider)
        .run_test_turn(&coordinator, "New turn");
    assert!(matches!(
        retry,
        Err(ConversationError::History {
            stage: HistoryStage::Prompt,
            ..
        })
    ));
}

#[test]
fn cancellation_before_the_provider_is_saved_and_skips_the_request() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let mut provider = FakeProvider::default();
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
    let outcome = Turn::new(&mut chat, run_id, &mut provider).run_test_turn(&coordinator, "Hello");

    assert_eq!(outcome.unwrap(), RunOutcome::Cancelled);
    assert_eq!(provider.calls, 0);
    assert_eq!(
        chat.storage.saved[2..],
        [
            cancellation_requested(run_id, session_id),
            finished(run_id, session_id, RunOutcome::Cancelled),
        ]
    );
}

#[test]
fn a_failed_final_write_never_announces_completion() {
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
    let result = Turn::new(&mut chat, run, &mut FakeProvider::default())
        .run_test_turn(&coordinator, "Hello");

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

#[test]
fn a_failed_final_write_preserves_the_original_provider_error() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let mut provider = FakeProvider {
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
    let result = Turn::new(&mut chat, run_id, &mut provider).run_test_turn(&coordinator, "Hello");

    assert!(matches!(
        result,
        Err(ConversationError::ProviderAndHistory {
            provider_error: ProviderError::Rejected,
            stage: HistoryStage::FinalOutcome,
            error: HistoryWriteError::DurabilityUnknown,
        })
    ));
}

#[test]
fn a_text_only_turn_reports_a_provider_request_for_a_tool_as_failure() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let mut provider = FakeProvider::requesting_tool();
    let history = RecordingHistory {
        before_write: |_: &HistoryEntry| Ok(()),
        saved: Vec::new(),
    };

    let mut chat = Conversation::new(session_id, history, Default::default());
    let result = Turn::new(&mut chat, run_id, &mut provider).run_test_turn(&coordinator, "Hello");

    assert!(matches!(
        result,
        Err(ConversationError::Provider(
            ProviderError::UnexpectedToolRequest
        ))
    ));
    assert_eq!(chat.storage.saved.last(), Some(&failed(run_id, session_id)));
}

#[test]
fn a_rejected_tool_write_preserves_the_storage_cause_and_blocks_execution() {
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
    let mut tool = CountingTool::default();
    let error = Turn::new(
        &mut chat,
        RunId::new(9),
        &mut FakeProvider::requesting_tool(),
    )
    .with_tool(ToolCallId::new(72), &mut tool)
    .run_test_turn(&RunCoordinator::default(), "Count")
    .unwrap_err();

    assert_eq!(tool.calls, 0);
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

#[test]
fn failing_to_save_the_tool_request_prevents_tool_execution() {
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
    );
}

#[test]
fn failing_to_save_the_tool_result_prevents_the_final_provider_call() {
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
    );
}

fn assert_tool_history_failure(
    stage: HistoryStage,
    reject_entry: impl Fn(&HistoryEntry) -> bool + Sync,
    expected_tool_calls: usize,
) {
    let coordinator = RunCoordinator::default();
    let mut provider = FakeProvider::requesting_tool();
    let mut tool = CountingTool::default();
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
    let outcome = Turn::new(&mut chat, RunId::new(9), &mut provider)
        .with_tool(ToolCallId::new(72), &mut tool)
        .run_test_turn(&coordinator, "Count the items.");

    assert!(matches!(outcome, Err(ConversationError::History {
            stage: actual,
            error: HistoryWriteError::DurabilityUnknown,
        }) if actual == stage
    ));
    assert!(write_failed, "{stage:?} was never written");
    assert_eq!(tool.calls, expected_tool_calls);
    assert_eq!(provider.calls, 1);
    assert!(coordinator.live_runs().unwrap().is_empty());
}

#[test]
fn cancellation_after_the_tool_result_is_saved_skips_the_final_provider_call() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let mut provider = FakeProvider::requesting_tool();
    let mut tool = CountingTool::default();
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
    let outcome = Turn::new(&mut chat, run_id, &mut provider)
        .with_tool(ToolCallId::new(72), &mut tool)
        .run_test_turn(&coordinator, "Count the items.");

    assert_eq!(outcome.unwrap(), RunOutcome::Cancelled);
    assert_eq!(tool.calls, 1);
    assert_eq!(provider.calls, 1);
    assert!(chat.storage.saved.ends_with(&[
        cancellation_requested(run_id, session_id),
        finished(run_id, session_id, RunOutcome::Cancelled),
    ]));
}

#[test]
fn a_second_tool_request_is_rejected_without_running_it() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let mut provider = FakeProvider::requesting_tool();
    let mut tool = CountingTool::default();
    let history = RecordingHistory {
        before_write: |_: &HistoryEntry| Ok(()),
        saved: Vec::new(),
    };

    let mut chat = Conversation::new(session_id, history, Default::default());
    let outcome = Turn::new(&mut chat, run_id, &mut provider)
        .with_tool(ToolCallId::new(72), &mut tool)
        .run_test_turn(&coordinator, "Count the items.");

    assert!(matches!(
        outcome,
        Err(ConversationError::Provider(
            ProviderError::UnexpectedToolRequest
        ))
    ));
    assert_eq!(tool.calls, 1);
    assert_eq!(chat.storage.saved.last(), Some(&failed(run_id, session_id)));
}
