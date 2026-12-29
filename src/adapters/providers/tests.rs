mod ollama;
mod openai_compatible;

use super::chat::AssistantReply;
use super::{
    ProviderAccount, ProviderProtocol, ollama::OllamaProvider,
    openai_compatible::OpenAiCompatibleProvider,
};
use crate::adapters::execution::{WorkspaceAccess, files::Workspace};
use crate::core::conversation::{AssistantPart, Message, UserPart};
use crate::core::tools::Tool;
use crate::engine::conversation::Conversation;
use crate::engine::ports::provider::{ConnectionError, Provider, ProviderError};
use crate::engine::runs::{RunCoordinator, RunId, RunOutcome, SessionId};
use crate::tests::history::{admitted, connect_to, conversation, finished, input};
use crate::tests::{chat_server::serve_tool_turn, history::Records, workspace::TestWorkspace};
use serde_json::json;
use std::fs::{self, File};

#[tokio::test]
async fn ping_checks_the_exact_endpoint_without_sending_credentials() {
    use super::chat_client::ChatClient;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/custom/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(&socket).lines().map(Result::unwrap);
        assert_eq!(
            lines.next().unwrap(),
            "HEAD /custom/v1/chat/completions HTTP/1.1"
        );
        for line in lines.take_while(|s| !s.is_empty()) {
            assert!(!line.to_ascii_lowercase().starts_with("authorization:"));
        }
        socket.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    let client = ChatClient::try_new().unwrap();
    assert!(client.ping(&url).await.unwrap().reachable);
    server.join().unwrap();
    assert!(!client.ping(&url).await.unwrap().reachable);
}

#[test]
fn openai_pairs_results_by_local_id_even_when_wire_ids_repeat() {
    use crate::core::conversation::ToolCallId;
    use crate::engine::ports::provider::CallIds;
    let protocol = ProviderProtocol::OpenAiCompatible;
    let mut messages = crate::tests::history::tool_exchange(&[1, 42]);
    messages.pop();
    assert!(
        protocol
            .chat_request("model", &messages, &[], &CallIds::new())
            .is_err()
    );
    for second in ["call_0", "call_1"] {
        let ids = CallIds::from([
            (ToolCallId::new(1), "call_0".into()),
            (ToolCallId::new(42), second.into()),
        ]);
        let body = protocol
            .chat_request("model", &messages, &[], &ids)
            .unwrap();
        for (index, id) in [(2, "call_0"), (4, second)] {
            assert_eq!(body["messages"][index]["tool_calls"][0]["id"], id);
            assert_eq!(body["messages"][index + 1]["tool_call_id"], id);
        }
        let mut invalid = messages.clone();
        invalid.insert(3, messages[0].clone());
        assert!(protocol.chat_request("model", &invalid, &[], &ids).is_err());
    }
}

#[test]
fn ollama_encodes_each_tool_result_next_to_its_request() {
    let mut messages = crate::tests::history::tool_exchange(&[1, 42]);
    messages.pop();
    let body = ProviderProtocol::Ollama
        .chat_request("model", &messages, &[], &Default::default())
        .unwrap();
    for index in [2, 4] {
        assert_eq!(
            body["messages"][index]["tool_calls"][0]["function"]["arguments"]["path"],
            "private.txt"
        );
        assert_eq!(body["messages"][index + 1]["tool_name"], "read");
    }
}

#[test]
fn planned_tools_cannot_be_advertised_even_by_a_misconfigured_grant() {
    for tool in [Tool::Patch, Tool::Question, Tool::Skill, Tool::Shell] {
        for protocol in [ProviderProtocol::Ollama, ProviderProtocol::OpenAiCompatible] {
            assert!(
                matches!(
                    protocol.chat_request("model", &[], &[tool], &Default::default()),
                    Err(ProviderError::UnsupportedInput)
                ),
                "{}",
                tool.name()
            );
        }
    }
}

#[test]
fn both_protocols_advertise_bounded_discovery() {
    for protocol in [ProviderProtocol::Ollama, ProviderProtocol::OpenAiCompatible] {
        let body = protocol
            .chat_request("model", &[], &[Tool::Which], &Default::default())
            .unwrap();
        let schema = &body["tools"][0]["function"]["parameters"];
        assert_eq!(schema["properties"]["programs"]["maxItems"], 8);
        assert_eq!(schema["additionalProperties"], false);
    }
}

#[test]
fn invalid_or_ungranted_calls_fail_before_execution() {
    let read = json!({"function":{"name":"read","arguments":{"path":"notes"}}});
    for (calls, error) in [
        (json!([read, read]), ProviderError::UnexpectedToolRequest),
        (
            json!([{"function":{"name":"write","arguments":{"path":"notes","content":"x"}}}]),
            ProviderError::UnexpectedToolRequest,
        ),
        (
            json!([{"function":{"name":"read","arguments":{"path":"../secret"}}}]),
            ProviderError::InvalidReply,
        ),
        (
            json!([{"function":{"name":"read","arguments":{"path":"notes","offset":0}}}]),
            ProviderError::InvalidReply,
        ),
        (
            json!([{"function":{"name":"read","arguments":[]}}]),
            ProviderError::InvalidReply,
        ),
    ] {
        let reply: AssistantReply =
            serde_json::from_value(json!({"role":"assistant","tool_calls":calls})).unwrap();
        let failure = reply
            .into_parts(ProviderProtocol::Ollama, &[Tool::Read])
            .unwrap_err();
        assert_eq!(
            std::mem::discriminant(&failure),
            std::mem::discriminant(&error),
            "{calls}"
        );
    }
}

#[test]
fn openai_requires_a_call_id_and_json_object_arguments() {
    for (id, arguments) in [
        ("", r#"{"path":"notes"}"#),
        ("call_1", "{"),
        ("call_1", "[]"),
    ] {
        let reply: AssistantReply = serde_json::from_value(json!({
            "role":"assistant","tool_calls":[{"type":"function","id":id,
            "function":{"name":"read","arguments":arguments}}]
        }))
        .unwrap();
        assert!(matches!(
            reply.into_parts(ProviderProtocol::OpenAiCompatible, &[Tool::Read]),
            Err(ProviderError::InvalidReply)
        ));
    }
}

#[test]
fn search_schemas_share_descriptions_and_reject_ungranted_calls() {
    for protocol in [ProviderProtocol::Ollama, ProviderProtocol::OpenAiCompatible] {
        for tool in [Tool::Glob, Tool::Grep] {
            let body = protocol
                .chat_request("model", &[], Tool::READ_ONLY, &Default::default())
                .unwrap();
            let function = body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["function"]["name"] == tool.name())
                .expect("missing search tool");
            let schema = &function["function"]["parameters"];
            assert_eq!(function["function"]["description"], tool.description());
            assert_eq!(schema["properties"]["limit"]["maximum"], 100);
            assert_eq!(schema["properties"]["limit"]["default"], 30);
            assert_eq!(
                schema["properties"].get("include").is_some(),
                tool == Tool::Grep
            );
            let reply:AssistantReply=serde_json::from_value(json!({"role":"assistant","tool_calls":[{"id":"one","type":"function","function":{"name":tool.name(),"arguments":{}}}]})).unwrap();
            assert!(matches!(
                reply.into_parts(protocol, &[Tool::Read]),
                Err(ProviderError::UnexpectedToolRequest)
            ));
        }
    }
}

#[test]
fn writable_grant_advertises_strict_schemas_and_no_deferred_tools() {
    let root = TestWorkspace::new();
    let workspace = Workspace::new(
        File::open(&root.0).unwrap().into(),
        WorkspaceAccess::ReadWrite,
    )
    .unwrap();
    use crate::engine::ports::tools::ToolExecutor;
    let request = ProviderProtocol::Ollama
        .chat_request("model", &[], workspace.tools(), &Default::default())
        .unwrap();
    let tools = request["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 6);
    for (name, required) in [
        ("read", json!(["path"])),
        ("list", json!(["path"])),
        ("glob", json!(["path", "pattern"])),
        ("grep", json!(["path", "pattern"])),
        ("write", json!(["path", "content"])),
        ("edit", json!(["path", "old", "new"])),
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool["function"]["name"] == name)
            .unwrap();
        let schema = &tool["function"]["parameters"];
        assert_eq!(schema["required"], required);
        assert_eq!(schema["additionalProperties"], false);
    }
}

#[tokio::test]
async fn openai_returns_the_result_with_the_original_call_id() {
    let call = json!({"id":"call_abc","type":"function","function":{"name":"read","arguments":r#"{"path":"notes"}"#}});
    let requests = read_notes(
        ProviderProtocol::OpenAiCompatible,
        [
            json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[call]}}]}),
            json!({"choices":[{"message":{"role":"assistant","content":"Found it"}}]}),
        ],
    ).await;
    assert_eq!(requests[0]["parallel_tool_calls"], false);
    assert_eq!(requests[1]["messages"][1]["tool_calls"][0], call);
    assert_eq!(requests[1]["messages"][2]["tool_call_id"], "call_abc");
}

#[tokio::test]
async fn ollama_returns_the_result_with_the_tool_name_and_object_arguments() {
    let call = json!({"function":{"name":"read","arguments":{"path":"notes"}}});
    let requests = read_notes(
        ProviderProtocol::Ollama,
        [
            json!({"done":true,"message":{"role":"assistant","content":"Checking","tool_calls":[call]}}),
            json!({"done":true,"message":{"role":"assistant","content":"Found it"}}),
        ],
    ).await;
    assert_eq!(requests[1]["messages"][1]["content"], "Checking");
    assert_eq!(
        requests[1]["messages"][1]["tool_calls"][0]["function"],
        call["function"]
    );
    assert_eq!(requests[1]["messages"][2]["tool_name"], "read");
}

#[tokio::test]
async fn ollama_can_correct_search_limits_before_the_final_answer() {
    let search = |limit: i64| json!({"done":true,"message":{"role":"assistant","tool_calls":[{"function":{"name":"grep","arguments":{"path":".","pattern":"tea","limit":limit}}}]}});
    let requests = notes_turn(
        ProviderProtocol::Ollama,
        [
            search(-1),
            search(200),
            search(5),
            json!({"done":true,"message":{"role":"assistant","content":"Found it"}}),
        ],
    )
    .await;
    let messages = &requests[3]["messages"];
    for index in [2, 4] {
        assert_eq!(
            messages[index]["content"],
            "Error: use a limit from 1 to 100"
        );
    }
    assert!(messages[6]["content"].as_str().unwrap().contains("tea"));
    assert!(requests[3].get("tools").is_none());
}

async fn read_notes(
    protocol: ProviderProtocol,
    replies: [serde_json::Value; 2],
) -> Vec<serde_json::Value> {
    let requests = notes_turn(protocol, replies).await;
    assert_eq!(requests[1]["messages"][2]["role"], "tool");
    assert_eq!(requests[1]["messages"][2]["content"], "1: tea\n");
    assert!(requests[1].get("tools").is_none());
    requests
}

async fn notes_turn<const N: usize>(
    protocol: ProviderProtocol,
    replies: [serde_json::Value; N],
) -> Vec<serde_json::Value> {
    let root = TestWorkspace::new();
    fs::write(root.0.join("notes"), "tea").unwrap();
    let workspace = Workspace::new(
        File::open(&root.0).unwrap().into(),
        WorkspaceAccess::ReadOnly,
    )
    .unwrap();
    let (port, server) = serve_tool_turn("/api/chat", replies);
    let provider: Box<dyn Provider> = match protocol {
        ProviderProtocol::OpenAiCompatible => Box::new(
            OpenAiCompatibleProvider::try_new(
                &format!("http://127.0.0.1:{port}/api/chat"),
                "model",
                None,
            )
            .unwrap(),
        ),
        ProviderProtocol::Ollama => Box::new(OllamaProvider::try_new("model", port).unwrap()),
    };
    let mut chat = Conversation::new(SessionId::new(1), Records::default(), Default::default());
    let mut turn = input("Read notes");
    turn.tools = crate::engine::conversation::ToolGrant::new(
        Box::new(workspace),
        u32::try_from(N - 1).unwrap(),
    );
    let reply = chat
        .send(
            &RunCoordinator::default(),
            RunId::new(2),
            turn,
            async |_| Ok(provider),
        )
        .await
        .unwrap();
    assert_eq!(reply, "Found it");
    let requests = server.join().unwrap();
    let tools = requests[0]["tools"].as_array().unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["read", "list", "glob", "grep"]
    );
    requests
}

async fn assert_recorded_reply(provider: impl Provider + 'static, prompt: &str) {
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let mut chat = Conversation::new(session_id, Records::default(), Default::default());

    let reply = chat
        .send(
            &RunCoordinator::default(),
            run_id,
            input(prompt),
            connect_to(provider),
        )
        .await
        .unwrap();
    assert_eq!(reply, "A short menu.");
    let records = chat.storage.0;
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
    assert_eq!(records, expected);
}

#[test]
fn account_endpoints_require_safe_urls_but_allow_local_http() {
    assert!(ProviderAccount::new("http://127.0.0.1:1234/chat", "work").is_ok());
    for endpoint in [
        "https://user:password@example.com/chat",
        "https://example.com/chat?token=placeholder",
        "https://example.com/chat#fragment",
        "file:///chat",
        "http://example.org/chat",
        "https://example.org/chat\n",
    ] {
        assert!(matches!(
            ProviderAccount::new(endpoint, "default"),
            Err(ConnectionError::InvalidEndpoint)
        ));
    }
}

#[test]
fn invalid_profile_ids_are_rejected() {
    for profile in ["", " ", "work ", "work\0other"] {
        assert!(matches!(
            ProviderAccount::new("https://example.com/chat", profile,),
            Err(ConnectionError::InvalidProfile)
        ));
    }
}
