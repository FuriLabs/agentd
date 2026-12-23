use super::*;
use crate::adapters::storage::{StorageError, TranscriptError};
use crate::engine::ports::history::HistoryWriteError;

#[test]
fn provider_errors_keep_the_http_cause_and_hide_status_details() {
    let error = ProviderError::from(HttpError::Read(io::Error::other("private message")));
    assert!(error.source().unwrap().is::<HttpError>());
    assert_eq!(error.to_string(), ProviderError::Unavailable.to_string());
    for status in [400, 499] {
        assert_eq!(
            ProviderError::HttpStatus(status).to_string(),
            ProviderError::Rejected.to_string()
        );
    }
    assert_eq!(
        ProviderError::HttpStatus(500).to_string(),
        error.to_string()
    );
}

#[tokio::test]
async fn provider_connection_errors_keep_the_cause_but_hide_the_endpoint() {
    use crate::adapters::providers::openai_compatible::OpenAiCompatibleProvider;
    use crate::engine::ports::provider::Provider;

    let mut provider = OpenAiCompatibleProvider::try_new(
        "http://127.0.0.1:0/private-path",
        "test",
        Some("private-token".into()),
    )
    .unwrap();
    let error = provider.complete(&[]).await.unwrap_err();
    let report = ErrorReport::from_error("Send", &error.to_string(), &error).message;
    assert!(report.contains("connection"), "{report}");
    assert!(
        error
            .source()
            .unwrap()
            .source()
            .unwrap()
            .is::<reqwest::Error>()
    );
    for private in ["private-path", "private-token", "127.0.0.1"] {
        assert!(!report.contains(private));
        assert!(!error.to_string().contains(private));
    }
}

#[tokio::test]
async fn provider_status_is_local_and_excludes_the_response_body() {
    use crate::adapters::providers::ollama::OllamaProvider;
    use crate::engine::ports::provider::Provider;
    let (port, server) = crate::tests::chat_server::serve_chat(
        "/api/chat",
        None,
        "503 Service Unavailable",
        "private-content",
    );
    let error = OllamaProvider::try_new("test", port)
        .unwrap()
        .complete(&[])
        .await
        .unwrap_err();
    server.join().unwrap();
    let report = ErrorReport::from_error("Send", &error.to_string(), &error).message;
    assert!(report.contains("HTTP status 503"), "{report}");
    assert!(!error.to_string().contains("503"));
    assert!(!report.contains("private-content"));
}

#[tokio::test]
async fn invalid_provider_json_keeps_the_parser_error_out_of_logs() {
    use crate::adapters::providers::ollama::OllamaProvider;
    use crate::engine::ports::provider::Provider;
    let (port, server) = crate::tests::chat_server::serve_chat(
        "/api/chat",
        None,
        "200 OK",
        r#"{"done":"private-content"}"#,
    );
    let error = OllamaProvider::try_new("test", port)
        .unwrap()
        .complete(&[])
        .await
        .unwrap_err();
    server.join().unwrap();
    let report = ErrorReport::from_error("Send", &error.to_string(), &error).message;
    assert!(
        error
            .source()
            .unwrap()
            .source()
            .unwrap()
            .is::<serde_json::Error>()
    );
    assert!(report.contains("JSON"), "{report}");
    assert!(!report.contains("private-content"));
    assert!(!format!("{error:?}").contains("private-content"));
}

#[test]
fn nested_writes_keep_the_os_cause_without_repeating_the_summary() {
    let cause = io::Error::from_raw_os_error(28);
    let storage = StorageError::from(TranscriptError::Write(cause.into()));
    let error = HistoryWriteError::Write(Box::new(storage));
    let report = ErrorReport::from_error("request", &error.to_string(), &error).message;
    assert_eq!(report.matches("write may be incomplete").count(), 1);
    assert!(report.contains("os error 28"), "{report}");
    assert!(!error.to_string().contains("os error"));
}

#[test]
fn malformed_input_is_not_copied_into_diagnostics() {
    let source = serde_json::from_str::<u64>(r#""private message""#).unwrap_err();
    assert!(source.to_string().contains("private message"));
    let error = TranscriptError::InvalidRecord(source);
    let report = ErrorReport::from_error("request", &error.to_string(), &error).message;
    assert!(report.contains("invalid format"));
    assert!(!report.contains("private message"));
    assert!(!report.contains("backtrace"));
}

#[test]
fn custom_io_messages_are_not_logged() {
    let error = StorageError::from(io::Error::other("private message"));
    let report = ErrorReport::from_error("request", &error.to_string(), &error).message;
    assert!(!report.contains("private message"));
}
