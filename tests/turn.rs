use furiai::conversation::{Message, ToolCallId, ToolOutcome, ToolRequest};
use furiai::provider::{Provider, ProviderError, ProviderReplyPart};
use furiai::tools::ToolExecutor;
use furiai::{Turn, TurnError};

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
            |message| match message {
                Message::User(_) => Ok(()),
                Message::Assistant(_) => Err("offline"),
                Message::ToolResult(_) => panic!("unexpected result"),
            },
        );
    assert!(matches!(result, Err(TurnError::Record("offline"))));
}
