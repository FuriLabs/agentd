//! Recording and cancellation barriers independent of transcript storage.

use agentd::agent::{HistoryStage, RecordedTurnError, TurnRequest};
use agentd::conversation::{AssistantPart, Message, ToolCallId, ToolOutcome, ToolRequest};
use agentd::history::{HistoryEntry, HistoryWriteError, HistoryWriter};
use agentd::provider::{Provider, ProviderError, ProviderReplyPart};
use agentd::runs::{RunCoordinator, RunEvent, RunEventKind, RunId, RunOutcome, SessionId};
use agentd::tools::ToolExecutor;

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

impl<BeforeWrite> HistoryWriter for RecordingHistory<BeforeWrite>
where
    BeforeWrite: FnMut(&HistoryEntry) -> Result<(), HistoryWriteError>,
{
    fn append(&mut self, _: u64, entry: HistoryEntry) -> Result<(), HistoryWriteError> {
        (self.before_write)(&entry)?;
        self.saved.push(entry);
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

fn admitted(run_id: RunId, session_id: SessionId) -> HistoryEntry {
    HistoryEntry::Lifecycle(RunEvent::new(run_id, session_id, RunEventKind::Admitted))
}

fn cancellation_requested(run_id: RunId, session_id: SessionId) -> HistoryEntry {
    HistoryEntry::Lifecycle(RunEvent::new(
        run_id,
        session_id,
        RunEventKind::CancellationRequested,
    ))
}

fn finished(run_id: RunId, session_id: SessionId, outcome: RunOutcome) -> HistoryEntry {
    HistoryEntry::Lifecycle(RunEvent::new(
        run_id,
        session_id,
        RunEventKind::Finished(outcome),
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
    let mut history = RecordingHistory {
        before_write: |entry: &HistoryEntry| {
            if is_prompt(entry) {
                return Err(HistoryWriteError::Unavailable);
            }
            Ok(())
        },
        saved: Vec::new(),
    };
    let result = TurnRequest::new(session_id, run_id, "Hello").run(
        &coordinator,
        &mut provider,
        &mut history,
        || 42,
    );

    assert!(matches!(
        result,
        Err(RecordedTurnError::History {
            stage: HistoryStage::Prompt,
            error: HistoryWriteError::Unavailable,
            ..
        })
    ));
    assert_eq!(provider.calls, 0);
    assert_eq!(history.saved, [admitted(run_id, session_id)]);

    let retry = TurnRequest::new(session_id, RunId::new(10), "New turn").run(
        &coordinator,
        &mut provider,
        &mut history,
        || 43,
    );
    assert!(matches!(
        retry,
        Err(RecordedTurnError::History {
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
    let mut history = RecordingHistory {
        before_write: |entry: &HistoryEntry| {
            if is_prompt(entry) {
                assert!(coordinator.request_cancel(run_id).unwrap());
            }
            Ok(())
        },
        saved: Vec::new(),
    };

    let outcome = TurnRequest::new(session_id, run_id, "Hello").run(
        &coordinator,
        &mut provider,
        &mut history,
        || 42,
    );

    assert_eq!(outcome, Ok(RunOutcome::Cancelled));
    assert_eq!(provider.calls, 0);
    assert_eq!(
        history.saved[2..],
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
    let mut history = RecordingHistory {
        before_write: |entry: &HistoryEntry| {
            if entry == &finished(run, session, RunOutcome::Completed) {
                assert!(coordinator.status(run).unwrap().is_some());
                return Err(HistoryWriteError::DurabilityUnknown);
            }
            Ok(())
        },
        saved: Vec::new(),
    };
    let result = TurnRequest::new(session, run, "Hello").run(
        &coordinator,
        &mut FakeProvider::default(),
        &mut history,
        || 42,
    );

    assert_eq!(
        result,
        Err(RecordedTurnError::History {
            stage: HistoryStage::FinalOutcome,
            error: HistoryWriteError::DurabilityUnknown,
        })
    );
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
    let mut history = RecordingHistory {
        before_write: |entry: &HistoryEntry| {
            if matches!(entry, HistoryEntry::Lifecycle(event) if event.kind() == RunEventKind::Failed)
            {
                return Err(HistoryWriteError::DurabilityUnknown);
            }
            Ok(())
        },
        saved: Vec::new(),
    };

    let result = TurnRequest::new(session_id, run_id, "Hello").run(
        &coordinator,
        &mut provider,
        &mut history,
        || 42,
    );

    assert_eq!(
        result,
        Err(RecordedTurnError::ProviderAndHistory {
            provider_error: ProviderError::Rejected,
            stage: HistoryStage::FinalOutcome,
            error: HistoryWriteError::DurabilityUnknown,
        })
    );
}

#[test]
fn a_text_only_turn_reports_a_provider_request_for_a_tool_as_failure() {
    let coordinator = RunCoordinator::default();
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let mut provider = FakeProvider::requesting_tool();
    let mut history = RecordingHistory {
        before_write: |_: &HistoryEntry| Ok(()),
        saved: Vec::new(),
    };

    let result = TurnRequest::new(session_id, run_id, "Hello").run(
        &coordinator,
        &mut provider,
        &mut history,
        || 42,
    );

    assert_eq!(
        result,
        Err(RecordedTurnError::Provider(
            ProviderError::UnexpectedToolRequest
        ))
    );
    assert_eq!(history.saved.last(), Some(&failed(run_id, session_id)));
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
    reject_entry: impl Fn(&HistoryEntry) -> bool,
    expected_tool_calls: usize,
) {
    let coordinator = RunCoordinator::default();
    let mut provider = FakeProvider::requesting_tool();
    let mut tool = CountingTool::default();
    let mut write_failed = false;
    let mut history = RecordingHistory {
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

    let request = TurnRequest::new(SessionId::new(8), RunId::new(9), "Count the items.");
    let outcome = request.run_with_tool(
        &coordinator,
        &mut provider,
        &mut history,
        &mut tool,
        ToolCallId::new(72),
        || 42,
    );

    assert_eq!(
        outcome,
        Err(RecordedTurnError::History {
            stage,
            error: HistoryWriteError::DurabilityUnknown,
        })
    );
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
    let mut history = RecordingHistory {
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

    let outcome = TurnRequest::new(session_id, run_id, "Count the items.").run_with_tool(
        &coordinator,
        &mut provider,
        &mut history,
        &mut tool,
        ToolCallId::new(72),
        || 42,
    );

    assert_eq!(outcome, Ok(RunOutcome::Cancelled));
    assert_eq!(tool.calls, 1);
    assert_eq!(provider.calls, 1);
    assert!(history.saved.ends_with(&[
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
    let mut history = RecordingHistory {
        before_write: |_: &HistoryEntry| Ok(()),
        saved: Vec::new(),
    };

    let outcome = TurnRequest::new(session_id, run_id, "Count the items.").run_with_tool(
        &coordinator,
        &mut provider,
        &mut history,
        &mut tool,
        ToolCallId::new(72),
        || 42,
    );

    assert_eq!(
        outcome,
        Err(RecordedTurnError::Provider(
            ProviderError::UnexpectedToolRequest
        ))
    );
    assert_eq!(tool.calls, 1);
    assert_eq!(history.saved.last(), Some(&failed(run_id, session_id)));
}
