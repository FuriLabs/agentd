mod recording;
mod workflows;

use super::{RecordedTurnError, Turn, TurnError, TurnRequest};
use crate::core::conversation::{Message, ToolCallId, ToolOutcome, ToolRequest};
use crate::engine::ports::history::HistoryWriter;
use crate::engine::ports::provider::{Provider, ProviderError, ProviderReplyPart};
use crate::engine::ports::tools::ToolExecutor;
use crate::engine::runs::{RunCoordinator, RunOutcome};

impl TurnRequest<'_> {
    pub(crate) fn run(
        self,
        coordinator: &RunCoordinator,
        provider: &mut impl Provider,
        history: &mut impl HistoryWriter,
    ) -> Result<RunOutcome, RecordedTurnError> {
        self.coordinate(coordinator, |cancellation| {
            self.record(Turn::new(provider), history, cancellation)
        })
    }

    pub(crate) fn run_with_tool(
        self,
        coordinator: &RunCoordinator,
        provider: &mut impl Provider,
        history: &mut impl HistoryWriter,
        tool: &mut impl ToolExecutor,
        call_id: ToolCallId,
    ) -> Result<RunOutcome, RecordedTurnError> {
        self.coordinate(coordinator, |cancellation| {
            let turn = Turn::new(provider).with_tool(call_id, tool);
            self.record(turn, history, cancellation)
        })
    }
}

struct RequestsTool;

impl Provider for RequestsTool {
    fn complete(&mut self, _: &[Message]) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        Ok(vec![ProviderReplyPart::ToolRequest {
            name: "count".into(),
            arguments: Default::default(),
        }])
    }
}

struct UnexpectedExecution;

impl ToolExecutor for UnexpectedExecution {
    fn execute(&mut self, _: &ToolRequest) -> ToolOutcome {
        panic!("an unacknowledged request must not execute")
    }
}

#[test]
fn recording_failure_stops_execution_and_preserves_the_callers_error() {
    let result = Turn::new(&mut RequestsTool)
        .with_tool(ToolCallId::new(1), &mut UnexpectedExecution)
        .run(
            &[],
            "Count",
            || false,
            |_, message| match message {
                Message::User(_) => Ok(()),
                Message::Assistant(_) => Err("offline"),
                Message::ToolResult(_) => panic!("unexpected result"),
            },
        );
    assert!(matches!(result, Err(TurnError::Record("offline"))));
}
