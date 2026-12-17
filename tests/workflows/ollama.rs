use std::thread::JoinHandle;

use agentd::agent::TurnRequest;
use agentd::conversation::{AssistantPart, ImageReference, Message, UserPart};
use agentd::provider::{Provider, ProviderError};
use agentd::providers::ollama::OllamaProvider;
use agentd::runs::{RunCoordinator, RunId, RunOutcome, SessionId};
use serde_json::{Value, json};

use super::{Records, admitted, chat_server::serve_chat, conversation, finished};

fn serve_one_chat(status: &'static str, body: impl Into<String>) -> (u16, JoinHandle<Value>) {
    serve_chat("/api/chat", None, status, body)
}

#[test]
fn an_ollama_reply_crosses_http_and_is_saved_in_history() {
    let (port, server) = serve_one_chat(
        "200 OK",
        r#"{"done":true,"message":{"role":"assistant","content":"A short menu."}}"#,
    );

    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let prompt = "Build a café menu.";
    let mut provider = OllamaProvider::try_new("test-model", port).unwrap();
    let mut history = Records::default();

    let outcome = TurnRequest::new(session_id, run_id, prompt).run(
        &RunCoordinator::default(),
        &mut provider,
        &mut history,
        || 42,
    );

    assert_eq!(outcome, Ok(RunOutcome::Completed));
    assert_eq!(
        server.join().unwrap(),
        json!({
            "model": "test-model",
            "messages": [{"role": "user", "content": prompt}],
            "stream": false
        })
    );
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
fn ollama_distinguishes_rejection_from_unavailability_and_invalid_replies() {
    for (status, body, expected) in [
        (
            "404 Not Found",
            r#"{"error":"model not found"}"#,
            ProviderError::Rejected,
        ),
        ("503 Service Unavailable", "{}", ProviderError::Unavailable),
        ("200 OK", "{broken", ProviderError::InvalidReply),
        (
            "200 OK",
            r#"{"done":false,"message":{"role":"assistant","content":"partial"}}"#,
            ProviderError::InvalidReply,
        ),
        (
            "200 OK",
            r#"{"done":true,"message":{"role":"assistant","content":"","tool_calls":[{}]}}"#,
            ProviderError::UnexpectedToolRequest,
        ),
    ] {
        let (port, server) = serve_one_chat(status, body);
        let mut provider = OllamaProvider::try_new("test-model", port).unwrap();
        let result = provider.complete(&[Message::User(vec![UserPart::Text("Hello".into())])]);

        assert_eq!(result, Err(expected), "{status}: {body}");
        server.join().unwrap();
    }
}

#[test]
fn ollama_rejects_an_image_before_sending_the_request() {
    let mut provider = OllamaProvider::try_new("test-model", 0).unwrap();
    let message = Message::User(vec![
        UserPart::Text("Look at this.".into()),
        UserPart::Image(ImageReference::new(1)),
    ]);

    assert_eq!(
        provider.complete(&[message]),
        Err(ProviderError::UnsupportedInput)
    );
}

#[test]
fn ollama_rejects_a_response_over_ten_mib_even_if_the_json_is_valid() {
    let mut body =
        String::from(r#"{"done":true,"message":{"role":"assistant","content":"Hello"}}"#);
    let oversized_length = 10 * 1024 * 1024 + 1;
    body.extend(std::iter::repeat_n(' ', oversized_length - body.len()));
    let (port, server) = serve_one_chat("200 OK", body);
    let mut provider = OllamaProvider::try_new("test-model", port).unwrap();

    let result = provider.complete(&[Message::User(vec![UserPart::Text("Hello".into())])]);

    assert_eq!(result, Err(ProviderError::Unavailable));
    server.join().unwrap();
}
