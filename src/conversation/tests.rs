use serde_json::{Map, Value, json};

use super::{AssistantPart, Message, ToolCallId, ToolOutcome, ToolRequest, ToolResult};

#[test]
fn interleaved_reply_keeps_same_tool_calls_distinct() {
    let reply = Message::Assistant(vec![
        AssistantPart::ToolRequest(ToolRequest::new(
            ToolCallId::new(1),
            "list_files".into(),
            Map::new(),
        )),
        AssistantPart::Text("I'll check the data directory too.".into()),
        AssistantPart::ToolRequest(ToolRequest::new(
            ToolCallId::new(2),
            "list_files".into(),
            Map::new(),
        )),
    ]);
    let result = Message::ToolResult(ToolResult::new(
        ToolCallId::new(2),
        ToolOutcome::Succeeded("data".into()),
    ));

    let Message::Assistant(parts) = reply else {
        panic!("expected an assistant reply");
    };
    let [
        AssistantPart::ToolRequest(first),
        AssistantPart::Text(text),
        AssistantPart::ToolRequest(second),
    ] = parts.as_slice()
    else {
        panic!("expected text between the two requests");
    };
    let Message::ToolResult(result) = result else {
        panic!("expected a tool result");
    };

    assert_eq!(text, "I'll check the data directory too.");
    assert_eq!(result.id(), second.id());
    assert_ne!(result.id(), first.id());
    assert_eq!(result.outcome(), &ToolOutcome::Succeeded("data".into()));
}

#[test]
fn request_preserves_structured_arguments() {
    let arguments = Map::from_iter([("paths".to_owned(), json!(["src", "data"]))]);
    let request = ToolRequest::new(ToolCallId::new(1), "list_files".into(), arguments);

    assert_eq!(request.name(), "list_files");
    assert_eq!(
        request.arguments().get("paths"),
        Some(&Value::Array(vec![json!("src"), json!("data")]))
    );
}

#[test]
fn unsuccessful_tool_output_is_marked_as_failed() {
    let result = ToolResult::new(ToolCallId::new(1), ToolOutcome::Failed("not found".into()));

    assert_eq!(result.outcome(), &ToolOutcome::Failed("not found".into()));
}
