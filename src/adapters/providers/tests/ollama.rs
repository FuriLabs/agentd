use std::thread::JoinHandle;

use crate::adapters::providers::ollama::OllamaProvider;
use crate::core::conversation::{ImageReference, Message, UserPart};
use crate::engine::ports::provider::{Provider, ProviderError};
use serde_json::{Value, json};

use crate::tests::chat_server::serve_chat;

fn serve_one_chat(status: &'static str, body: impl Into<String>) -> (u16, JoinHandle<Value>) {
    serve_chat("/api/chat", None, status, body)
}

#[tokio::test]
async fn an_ollama_reply_crosses_http_and_is_saved_in_history() {
    let (port, server) = serve_one_chat(
        "200 OK",
        r#"{"done":true,"message":{"role":"assistant","content":"A short menu."}}"#,
    );

    let prompt = "Build a café menu.";
    let provider = OllamaProvider::try_new("test-model", port).unwrap();
    super::assert_recorded_reply(provider, prompt).await;
    assert_eq!(
        server.join().unwrap(),
        json!({
            "model": "test-model",
            "messages": [{"role": "user", "content": prompt}],
            "stream": false
        })
    );
}

#[tokio::test]
async fn ollama_distinguishes_rejection_from_unavailability_and_invalid_replies() {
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
            r#"{"done":true,"error":"failed","message":{"role":"assistant","content":"partial"}}"#,
            ProviderError::InvalidReply,
        ),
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
        let result = provider
            .complete(&[Message::User(vec![UserPart::Text("Hello".into())])])
            .await;

        assert_eq!(
            result.unwrap_err().to_string(),
            expected.to_string(),
            "{status}: {body}"
        );
        server.join().unwrap();
    }
}

#[tokio::test]
async fn ollama_rejects_an_image_before_sending_the_request() {
    let mut provider = OllamaProvider::try_new("test-model", 0).unwrap();
    let message = Message::User(vec![
        UserPart::Text("Look at this.".into()),
        UserPart::Image(ImageReference::new(1)),
    ]);

    assert!(matches!(
        provider.complete(&[message]).await,
        Err(ProviderError::UnsupportedInput)
    ));
}

#[tokio::test]
async fn ollama_rejects_a_response_over_ten_mib_even_if_the_json_is_valid() {
    let mut body =
        String::from(r#"{"done":true,"message":{"role":"assistant","content":"Hello"}}"#);
    let oversized_length = 10 * 1024 * 1024 + 1;
    body.extend(std::iter::repeat_n(' ', oversized_length - body.len()));
    let (port, server) = serve_one_chat("200 OK", body);
    let mut provider = OllamaProvider::try_new("test-model", port).unwrap();

    let result = provider
        .complete(&[Message::User(vec![UserPart::Text("Hello".into())])])
        .await;

    assert!(matches!(result, Err(ProviderError::Unavailable)));
    server.join().unwrap();
}
