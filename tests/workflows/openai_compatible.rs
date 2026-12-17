use agentd::agent::TurnRequest;
use agentd::conversation::{AssistantPart, Message, UserPart};
use agentd::provider::{Provider, ProviderError, ProviderReplyPart};
use agentd::providers::openai_compatible::OpenAiCompatibleProvider;
use agentd::runs::{RunCoordinator, RunId, RunOutcome, SessionId};
use serde_json::json;

use super::{Records, admitted, chat_server::serve_chat, conversation, finished};

#[test]
fn openai_compatible_reply_is_saved_in_order() {
    let (port, server) = serve_chat(
        "/api/v1/chat/completions",
        Some("Bearer test-token"),
        "200 OK",
        r#"{"choices":[{"message":{"role":"assistant","content":"A short menu."}}]}"#,
    );
    let endpoint = format!("http://127.0.0.1:{port}/api/v1/chat/completions");
    let mut provider =
        OpenAiCompatibleProvider::try_new(&endpoint, "vendor/model", Some("test-token".into()))
            .unwrap();

    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let prompt = "Build a café menu.";
    let mut history = Records::default();

    let outcome = TurnRequest::new(session_id, run_id, prompt).run(
        &RunCoordinator::default(),
        &mut provider,
        &mut history,
        || 42,
    );

    assert_eq!(outcome, Ok(RunOutcome::Completed));
    server.join().unwrap();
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
    assert!(records.iter().map(|record| record.entry()).eq(&expected));
}

#[test]
fn openai_compatible_posts_ordered_text_messages_with_bearer_auth() {
    let (port, server) = serve_chat(
        "/api/v1/chat/completions",
        Some("Bearer test-token"),
        "200 OK",
        r#"{"choices":[{"message":{"role":"assistant","content":"Hello again."},"finish_reason":"stop"}]}"#,
    );
    let endpoint = format!("http://127.0.0.1:{port}/api/v1/chat/completions");
    let mut provider =
        OpenAiCompatibleProvider::try_new(&endpoint, "vendor/model", Some("test-token".into()))
            .unwrap();
    let messages = [
        Message::User(vec![UserPart::Text("Hello.".into())]),
        Message::Assistant(vec![AssistantPart::Text("Hi.".into())]),
        Message::User(vec![UserPart::Text("Again?".into())]),
    ];

    assert_eq!(
        provider.complete(&messages),
        Ok(vec![ProviderReplyPart::Text("Hello again.".into())])
    );
    assert_eq!(
        server.join().unwrap(),
        json!({
            "model": "vendor/model",
            "stream": false,
            "messages": [
                {"role": "user", "content": "Hello."},
                {"role": "assistant", "content": "Hi."},
                {"role": "user", "content": "Again?"}
            ]
        })
    );
}

#[test]
fn openai_compatible_does_not_treat_error_envelopes_or_tools_as_text() {
    for (status, body, expected) in [
        ("401 Unauthorized", "{}", ProviderError::Rejected),
        (
            "200 OK",
            r#"{"error":{"code":502,"message":"upstream failed"}}"#,
            ProviderError::Unavailable,
        ),
        (
            "200 OK",
            r#"{"choices":[{"error":{"code":502},"message":{"role":"assistant","content":"partial"}}]}"#,
            ProviderError::Unavailable,
        ),
        (
            "200 OK",
            r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{}]}}]}"#,
            ProviderError::UnexpectedToolRequest,
        ),
        ("200 OK", r#"{"choices":[]}"#, ProviderError::InvalidReply),
    ] {
        let (port, server) = serve_chat("/v1/chat/completions", None, status, body);
        let endpoint = format!("http://127.0.0.1:{port}/v1/chat/completions");
        let mut provider =
            OpenAiCompatibleProvider::try_new(&endpoint, "vendor/model", None).unwrap();
        let prompt = Message::User(vec![UserPart::Text("Hello.".into())]);

        assert_eq!(provider.complete(&[prompt]), Err(expected), "{body}");
        server.join().unwrap();
    }
}

#[test]
fn openai_compatible_rejects_remote_plaintext_endpoints() {
    let result = OpenAiCompatibleProvider::try_new(
        "http://example.com/v1/chat/completions",
        "vendor/model",
        Some("test-token".into()),
    );
    assert!(matches!(result, Err(ProviderError::InvalidConfiguration)));
}
