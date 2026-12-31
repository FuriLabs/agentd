//! Exercise agentd on a private bus with a local HTTP provider.

use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
use serde_json::json;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;
use tokio::net::TcpListener;

use futures_util::StreamExt;
use zbus::{Fd, OwnedObjectPath, Proxy, connection::Builder, fdo};

use crate::adapters::dbus::Agent;
use crate::adapters::providers::openai_compatible::OpenAiCompatibleProvider;
use crate::tests::{chat_server, workspace::TestWorkspace};

use crate::configs::dbus::{PATH, SERVICE};
const SESSION: &str = "8";

type SignalFields = std::collections::HashMap<String, zbus::OwnedVariant>;
type ToolRequestSignal = (String, u64, String, SignalFields, u64);
type ToolCompletionSignal = (String, u64, String, bool, SignalFields);

fn decode_tool_completion(event: &zbus::Message) -> (String, u64, String, bool) {
    let (run, call, name, ok, _) = event.body().deserialize::<ToolCompletionSignal>().unwrap();
    (run, call, name, ok)
}

type WorkspaceArgs<'a> = (
    &'a str,
    bool,
    Vec<(&'a str, &'a str, &'a str)>,
    u32,
    std::collections::HashMap<&'a str, zbus::Variant<'a>>,
);

fn workspace_options<'a>(
    dir: &'a File,
    access: &'a str,
) -> std::collections::HashMap<&'a str, zbus::Variant<'a>> {
    std::collections::HashMap::from([
        ("workspace", zbus::Variant::from(vec![Fd::from(dir)])),
        ("access", zbus::Variant::from(access)),
    ])
}

fn workspace_args<'a>(
    prompt: &'a str,
    dir: &'a File,
    access: &'a str,
    limit: u32,
) -> WorkspaceArgs<'a> {
    (
        prompt,
        false,
        Vec::new(),
        limit,
        workspace_options(dir, access),
    )
}

struct Bus(Child);

#[test]
fn a_truncated_stream_fails_without_saving_a_partial_reply() {
    with_agent(async |client| {
        client.open(None).await;
        let (port, server) = chat_server::serve_chat(
            "/chat",
            None,
            "200 OK",
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        );
        let chat = client.chat_with_provider(port).await;
        let mut failed = chat.receive_signal("RunFailed").await.unwrap();
        let run: String = chat
            .call("Ask", &("hello", false, Vec::<(&str, &str, &str)>::new()))
            .await
            .unwrap();
        let signal = failed.next().await.unwrap();
        let (id, reason) = signal.body().deserialize::<(String, String)>().unwrap();
        assert_eq!(id, run);
        assert!(!reason.contains("partial"));
        assert!(
            chat.call::<_, _, String>("GetResult", &(id,))
                .await
                .is_err()
        );
        assert!(
            !String::from_utf8(client.export().await.unwrap())
                .unwrap()
                .contains("partial")
        );
        server.join().unwrap();
    });
}

#[test]
fn an_amendment_supersedes_the_draft_and_survives_reopen() {
    with_agent(async |client| {
        let storage = TestWorkspace::new();
        client.open(Some(&storage)).await;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let chat = client
            .chat_with_provider(listener.local_addr().unwrap().port())
            .await;
        let mut done = chat.receive_signal("RunCompleted").await.unwrap();
        let run: String = chat
            .call("Ask", &("Draft", false, Vec::<(&str, &str, &str)>::new()))
            .await
            .unwrap();
        assert!(
            chat.call::<_, _, bool>("AmendPrompt", &("In French",))
                .await
                .unwrap()
        );
        assert!(
            !chat
                .call::<_, _, bool>("AmendPrompt", &("In Spanish",))
                .await
                .unwrap()
        );
        let server = std::thread::spawn(move || {
            ["First draft", "Bonjour"].map(|content| {
                let (mut socket, _) = listener.accept().unwrap();
                let body = json!({"choices":[{"message":{"role":"assistant","content":content}}]});
                chat_server::respond(&mut socket, "/chat", None, "200 OK", &body.to_string())
            })
        });
        assert_eq!(Client::answer(&chat, &run, &mut done).await, "Bonjour");
        let [_, second] = server.join().unwrap();
        assert_eq!(second["messages"][1]["content"], "In French");
        client.close().await;
        client.open(Some(&storage)).await;
        let messages = client.draft(true, &[]).await;
        assert!(messages.contains("In French"));
        assert!(messages.contains("Bonjour"));
        assert!(!messages.contains("First draft"));
    });
}

#[test]
fn streaming_reports_progress_and_the_final_reply_to_the_owner() {
    with_agent(async |client| {
        client.open(None).await;
        let (port, server) = chat_server::serve_chat(
            "/chat",
            None,
            "200 OK",
            concat!(
                "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"Hi\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"!\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            ),
        );
        let chat = client.chat_with_provider(port).await;
        let mut deltas = chat.receive_signal("MessageDelta").await.unwrap();
        let mut done = chat.receive_signal("RunCompleted").await.unwrap();
        let run: String = chat
            .call("Ask", &("hello", false, Vec::<(&str, &str, &str)>::new()))
            .await
            .unwrap();
        for expected in ["Hi", "!"] {
            let signal = deltas.next().await.unwrap();
            assert_eq!(
                signal.header().destination().unwrap().as_str(),
                chat.connection().unique_name().unwrap().as_str()
            );
            assert_eq!(
                signal.body().deserialize::<(String, String)>().unwrap(),
                (run.clone(), expected.to_owned())
            );
        }
        assert_eq!(Client::answer(&chat, &run, &mut done).await, "Hi!");
        assert_eq!(server.join().unwrap()["stream"], true);
        assert_eq!(
            client
                .chat()
                .await
                .get_property::<String>("RunStatus")
                .await
                .unwrap(),
            "completed"
        );
    });
}

#[test]
fn cancel_interrupts_a_provider_waiting_for_headers() {
    assert_cancel_interrupts_http(Stall::BeforeHeaders);
}

#[test]
fn cancel_interrupts_a_stalled_stream() {
    assert_cancel_interrupts_http(Stall::AfterDelta);
}

#[test]
fn cancel_interrupts_a_non_streaming_summary() {
    assert_cancel_interrupts_http(Stall::Summary);
}

#[derive(Clone, Copy)]
enum Stall {
    BeforeHeaders,
    AfterDelta,
    Summary,
}

impl Stall {
    async fn start_run(self, chat: &Proxy<'_>) -> String {
        match self {
            Self::Summary => chat.call("Compact", &(true,)).await.unwrap(),
            Self::BeforeHeaders | Self::AfterDelta => chat
                .call("Ask", &("hello", false, Vec::<(&str, &str, &str)>::new()))
                .await
                .unwrap(),
        }
    }

    async fn accept_request(self, server: TcpListener) -> std::net::TcpStream {
        let (socket, _) = server.accept().await.unwrap();
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            let mut socket = socket.into_std().unwrap();
            socket.set_nonblocking(false).unwrap();
            let request = chat_server::read_request(&mut socket, "/chat", None);
            let response = match self {
                Self::BeforeHeaders => return socket,
                Self::AfterDelta => concat!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"draft\"}}]}\n\n",
                ),
                Self::Summary => {
                    assert_ne!(request["stream"], true);
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{"
                }
            };
            socket.write_all(response.as_bytes()).unwrap();
            socket
        }).await.unwrap()
    }
}

async fn assert_disconnected(mut socket: std::net::TcpStream) {
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        assert_eq!(
            socket.read(&mut [0]).unwrap(),
            0,
            "expected client disconnect"
        );
    })
    .await
    .unwrap();
}

fn assert_cancel_interrupts_http(stall: Stall) {
    with_agent(async |client| {
        client.open(None).await;
        if matches!(stall, Stall::Summary) {
            let (port, seed) = provider();
            client.send(port, false, &[]).await.unwrap();
            seed.join().unwrap();
        }
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chat = client
            .chat_with_provider(server.local_addr().unwrap().port())
            .await;
        let mut cancelled = chat.receive_signal("RunCancelled").await.unwrap();
        let mut deltas = chat.receive_signal("MessageDelta").await.unwrap();
        let run = stall.start_run(&chat).await;
        let socket = stall.accept_request(server).await;
        if matches!(stall, Stall::AfterDelta) {
            let delta = deltas.next().await.unwrap();
            assert_eq!(
                delta.body().deserialize::<(String, String)>().unwrap(),
                (run.clone(), "draft".into())
            );
        }
        assert!(
            client
                .chat()
                .await
                .get_property::<bool>("InUse")
                .await
                .unwrap()
        );
        assert!(chat.set_property("AgentModel", "other").await.is_err());
        assert!(chat.call::<_, _, bool>("Cancel", &()).await.unwrap());
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(2), cancelled.next())
                .await
                .expect("cancellation waited for the provider")
                .unwrap()
                .body()
                .deserialize::<String>()
                .unwrap(),
            run
        );
        assert_disconnected(socket).await;
        assert!(
            !String::from_utf8(client.export().await.unwrap())
                .unwrap()
                .contains("draft")
        );
        assert!(!chat.get_property::<bool>("InUse").await.unwrap());
        assert!(
            chat.call::<_, _, String>("GetResult", &(run,))
                .await
                .is_err()
        );
        assert!(!chat.call::<_, _, bool>("Cancel", &()).await.unwrap());
    });
}

#[test]
fn only_the_owner_can_list_or_configure_a_chat() {
    with_agent(async |client| {
        let path: OwnedObjectPath = client
            .proxy
            .call("CreateChat", &(Vec::<Fd>::new(),))
            .await
            .unwrap();
        let other = Client::connect(&client.address).await;
        let chats: Vec<OwnedObjectPath> = other.proxy.call("ListChats", &()).await.unwrap();
        assert!(chats.is_empty());
        let owned: Vec<OwnedObjectPath> = client.proxy.call("ListChats", &()).await.unwrap();
        assert_eq!(owned.as_slice(), std::slice::from_ref(&path));
        let chat = other.chat_at(&path).await;
        assert!(chat.get_property::<String>("AgentModel").await.is_err());
        assert!(chat.set_property("AgentModel", "wrong").await.is_err());
        let owner = client.chat_at(&path).await;
        let properties = Proxy::new(
            owner.connection(),
            SERVICE,
            path.as_str(),
            "org.freedesktop.DBus.Properties",
        )
        .await
        .unwrap();
        let mut changed = properties
            .receive_signal("PropertiesChanged")
            .await
            .unwrap();
        assert_eq!(
            owner.get_property::<String>("AgentModel").await.unwrap(),
            ""
        );
        assert!(!owner.get_property::<bool>("InUse").await.unwrap());
        assert_eq!(
            owner.get_property::<String>("RunStatus").await.unwrap(),
            "idle"
        );
        owner
            .set_property("AgentModel", "private-model")
            .await
            .unwrap();
        let signal = changed.next().await.unwrap();
        assert_eq!(
            signal.header().destination().unwrap().as_str(),
            owner.connection().unique_name().unwrap().as_str()
        );
        assert!(
            other
                .proxy
                .call::<_, _, bool>("CloseChat", &(&path,))
                .await
                .is_err()
        );
        let unauthorized = Proxy::new(
            other.proxy.connection(),
            SERVICE,
            path.as_str(),
            "org.freedesktop.DBus.Properties",
        )
        .await
        .unwrap();
        let values = unauthorized
            .call::<_, _, std::collections::HashMap<String, zbus::OwnedVariant>>(
                "GetAll",
                &("io.furios.Agentd.Chat",),
            )
            .await;
        assert!(values.is_err() || values.unwrap().is_empty());
    });
}

fn dbus_error(error: zbus::Error) -> fdo::Error {
    let zbus::Error::FDO(error) = error else {
        panic!("expected a standard D-Bus error, got {error}");
    };
    *error
}

#[test]
fn invalid_workspace_reports_the_grant_that_failed() {
    with_agent(async |client| {
        client.open(None).await;
        let file = File::open("/dev/null").unwrap();
        let error = client
            .chat()
            .await
            .call::<_, _, String>(
                "AskWithTools",
                &workspace_args("Read notes", &file, "read", 1),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(dbus_error(error), fdo::Error::InvalidArgs(message) if message.contains("workspace"))
        );
    });
}

#[test]
fn an_approved_edit_replaces_only_the_match() {
    with_agent(async |client| {
        client.open(None).await;
        let workspace = TestWorkspace::new();
        let path = workspace.0.join("note.txt");
        std::fs::write(&path, "one café\n").unwrap();
        let args = json!({"path":"note.txt","old":"café","new":"tea"});
        let (port, server) = chat_server::serve_tool_turn(
            "/chat",
            [
                tool_proposal("edit", args),
                json!({"choices":[{"message":{"role":"assistant","content":"Done."}}]}),
            ],
        );
        let chat = client.chat_with_provider(port).await;
        let mut done = chat.receive_signal("RunCompleted").await.unwrap();
        let (run, call) = request_change(
            &chat,
            &workspace,
            "Change café to tea",
            "edit",
            &[("old", "café"), ("new", "tea")],
        )
        .await;
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one café\n");
        assert!(
            chat.call::<_, _, bool>("RespondToTool", &(&run, call, true))
                .await
                .unwrap()
        );
        assert_eq!(Client::answer(&chat, &run, &mut done).await, "Done.");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "one tea\n");
        let requests = server.join().unwrap();
        assert!(requests[1].get("tools").is_none());
        assert_eq!(
            requests[1]["messages"][2]["content"],
            "Edited (1 replacement)"
        );
    });
}

#[test]
fn write_creates_only_the_file_approved_by_the_owner() {
    with_agent(async |client| {
        let workspace = TestWorkspace::new();
        let output = complete_write(&client, &workspace, true).await;
        assert_eq!(output, "Created (6 bytes)");
        assert_eq!(
            std::fs::read_to_string(workspace.0.join("note.txt")).unwrap(),
            "café\n"
        );
    });
}

#[test]
fn denying_a_write_leaves_the_directory_empty() {
    with_agent(async |client| {
        let workspace = TestWorkspace::new();
        let output = complete_write(&client, &workspace, false).await;
        assert_eq!(output, "Error: write denied");
        assert_eq!(workspace.0.read_dir().unwrap().count(), 0);
    });
}

fn write_proposal() -> serde_json::Value {
    tool_proposal("write", json!({"path":"note.txt","content":"café\n"}))
}

fn tool_proposal(tool: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({"choices":[{"message":{"role":"assistant","tool_calls":[{
        "id":"call_1","type":"function",
        "function":{"name":tool,"arguments":arguments.to_string()}
    }]}}]})
}

async fn request_write(chat: &Proxy<'_>, workspace: &TestWorkspace) -> (String, u64) {
    let run = request_change(
        chat,
        workspace,
        "Create a note",
        "write",
        &[("content", "café\n")],
    )
    .await;
    assert!(!workspace.0.join("note.txt").exists());
    run
}

async fn request_change(
    chat: &Proxy<'_>,
    workspace: &TestWorkspace,
    prompt: &str,
    tool: &str,
    preview: &[(&str, &str)],
) -> (String, u64) {
    let dir = File::open(&workspace.0).unwrap();
    let mut requests = chat.receive_signal("ToolRequested").await.unwrap();
    let run: String = chat
        .call("AskWithTools", &workspace_args(prompt, &dir, "write", 1))
        .await
        .unwrap();
    let event = requests.next().await.unwrap();
    assert_eq!(
        event.header().destination().unwrap().as_str(),
        chat.connection().unique_name().unwrap().as_str()
    );
    let (id, call, name, args, timeout) = event.body().deserialize::<ToolRequestSignal>().unwrap();
    assert_eq!(timeout, 120);
    assert_eq!(id, run);
    assert_eq!(name, tool);
    assert_eq!(args["path"].downcast_ref::<&str>().unwrap(), "note.txt");
    for &(key, expected) in preview {
        assert_eq!(args[key].downcast_ref::<&str>().unwrap(), expected);
    }
    (run, call)
}

async fn complete_write(client: &Client, workspace: &TestWorkspace, approve: bool) -> String {
    client.open(None).await;
    let (port, server) = chat_server::serve_tool_turn(
        "/chat",
        [
            write_proposal(),
            json!({"choices":[{"message":{"role":"assistant","content":"Done."}}]}),
        ],
    );
    let chat = client.chat_with_provider(port).await;
    let mut done = chat.receive_signal("RunCompleted").await.unwrap();
    let mut completed = chat.receive_signal("ToolCompleted").await.unwrap();
    let (run, call) = request_write(&chat, workspace).await;
    assert!(
        !chat
            .call::<_, _, bool>("RespondToTool", &(&run, call + 1, true))
            .await
            .unwrap()
    );
    assert!(
        chat.call::<_, _, bool>("RespondToTool", &(&run, call, approve))
            .await
            .unwrap()
    );
    assert!(
        !chat
            .call::<_, _, bool>("RespondToTool", &(&run, call, true))
            .await
            .unwrap()
    );
    let event = completed.next().await.unwrap();
    assert_eq!(
        decode_tool_completion(&event),
        (run.clone(), call, "write".into(), approve)
    );
    assert_eq!(Client::answer(&chat, &run, &mut done).await, "Done.");
    let requests = server.join().unwrap();
    let mut tools: Vec<_> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    tools.sort_unstable();
    assert_eq!(tools, ["edit", "glob", "grep", "list", "read", "write"]);
    assert!(requests[1].get("tools").is_none());
    requests[1]["messages"][2]["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn a_write_requires_the_owner_and_current_run_id() {
    with_agent(async |client| {
        client.open(None).await;
        let workspace = TestWorkspace::new();
        let (port, server) =
            chat_server::serve_chat("/chat", None, "200 OK", write_proposal().to_string());
        let chat = client.chat_with_provider(port).await;
        let (run, call) = request_write(&chat, &workspace).await;
        let other = Client::connect(&client.address).await;
        let path = client.path.borrow().clone().unwrap();
        let stranger = other.chat_at(&path).await;
        let error = stranger
            .call::<_, _, bool>("RespondToTool", &(&run, call, true))
            .await
            .unwrap_err();
        assert!(matches!(dbus_error(error), fdo::Error::AccessDenied(_)));
        assert!(
            !chat
                .call::<_, _, bool>("RespondToTool", &("wrong", call, true))
                .await
                .unwrap()
        );
        assert_eq!(
            chat.get_property::<String>("AgentStatus").await.unwrap(),
            "awaiting-approval"
        );
        assert!(chat.call::<_, _, bool>("Cancel", &()).await.unwrap());
        server.join().unwrap();
    });
}

#[test]
fn cancellation_or_disconnect_after_search_never_approves_an_edit() {
    with_agent(async |client| {
        for disconnect in [false, true] {
            let owner = Client::connect(&client.address).await;
            let storage = TestWorkspace::new();
            let workspace = TestWorkspace::new();
            let note = workspace.0.join("note.txt");
            std::fs::write(&note, "tea").unwrap();
            owner.open(Some(&storage)).await;
            let (port, server) = chat_server::serve_tool_turn(
                "/chat",
                [
                    tool_proposal("grep", json!({"path":".","pattern":"tea"})),
                    tool_proposal(
                        "edit",
                        json!({"path":"note.txt","old":"tea","new":"coffee"}),
                    ),
                ],
            );
            let chat = owner.chat_with_provider(port).await;
            let mut requests = chat.receive_signal("ToolRequested").await.unwrap();
            let mut cancelled = chat.receive_signal("RunCancelled").await.unwrap();
            let dir = File::open(&workspace.0).unwrap();
            let _: String = chat
                .call(
                    "AskWithTools",
                    &workspace_args("Change tea", &dir, "write", 2),
                )
                .await
                .unwrap();
            for name in ["grep", "edit"] {
                let signal = requests.next().await.unwrap();
                let (_, _, tool, _, timeout) =
                    signal.body().deserialize::<ToolRequestSignal>().unwrap();
                assert_eq!(timeout, if name == "edit" { 120 } else { 0 });
                assert_eq!(tool, name);
            }
            assert_eq!(
                chat.get_property::<String>("AgentStatus").await.unwrap(),
                "awaiting-approval"
            );
            if disconnect {
                chat.connection().clone().close().await.unwrap();
            } else {
                assert!(chat.call::<_, _, bool>("Cancel", &()).await.unwrap());
                cancelled.next().await.unwrap();
                owner.close().await;
            }
            server.join().unwrap();
            // The transcript lock is released only after the worker has finished.
            let history = File::open(storage.0.join("history.jsonl")).unwrap();
            loop {
                match rustix::fs::flock(
                    &history,
                    rustix::fs::FlockOperation::NonBlockingLockExclusive,
                ) {
                    Ok(()) => break,
                    Err(rustix::io::Errno::WOULDBLOCK) => tokio::task::yield_now().await,
                    Err(error) => panic!("{error}"),
                }
            }
            assert_eq!(std::fs::read_to_string(&note).unwrap(), "tea");
            drop(history);
            client.open(Some(&storage)).await;
            assert_eq!(
                client.draft(true, &[]).await,
                r#"[{"content":"Draft","role":"user"}]"#
            );
            client.close().await;
        }
    });
}

#[test]
fn cancelling_a_pending_write_revokes_approval() {
    with_agent(async |client| {
        client.open(None).await;
        let workspace = TestWorkspace::new();
        let (port, server) =
            chat_server::serve_chat("/chat", None, "200 OK", write_proposal().to_string());
        let chat = client.chat_with_provider(port).await;
        let mut cancelled = chat.receive_signal("RunCancelled").await.unwrap();
        let mut completed = chat.receive_signal("ToolCompleted").await.unwrap();
        let (run, call) = request_write(&chat, &workspace).await;
        assert!(chat.call::<_, _, bool>("Cancel", &()).await.unwrap());
        cancelled.next().await.unwrap();
        let event = completed.next().await.unwrap();
        assert_eq!(
            decode_tool_completion(&event),
            (run.clone(), call, "write".into(), false)
        );
        assert!(
            !chat
                .call::<_, _, bool>("RespondToTool", &(&run, call, true))
                .await
                .unwrap()
        );
        assert_eq!(workspace.0.read_dir().unwrap().count(), 0);
        server.join().unwrap();
    });
}

#[test]
fn a_workspace_run_can_inspect_edit_and_verify_a_file() {
    with_agent(async |client| {
        client.open(None).await;
        let workspace = TestWorkspace::new();
        let path = workspace.0.join("note.txt");
        std::fs::write(&path, "coffee\n").unwrap();
        let dir = File::open(&workspace.0).unwrap();
        let read = tool_proposal("read", json!({"path":"note.txt"}));
        let (port, server) = chat_server::serve_tool_turn(
            "/chat",
            [
                tool_proposal("list", json!({"path":"."})),
                read.clone(),
                tool_proposal(
                    "edit",
                    json!({"path":"note.txt","old":"coffee","new":"tea"}),
                ),
                read,
                json!({"choices":[{"message":{"role":"assistant","content":"Verified."}}]}),
            ],
        );
        let chat = client.chat_with_provider(port).await;
        let mut done = chat.receive_signal("RunCompleted").await.unwrap();
        let mut requests = chat.receive_signal("ToolRequested").await.unwrap();
        let mut completed = chat.receive_signal("ToolCompleted").await.unwrap();
        let run: String = chat
            .call(
                "AskWithTools",
                &workspace_args("Inspect and update", &dir, "write", 4),
            )
            .await
            .unwrap();
        for name in ["list", "read", "edit", "read"] {
            let event = requests.next().await.unwrap();
            let (id, call, tool, _, _) = event.body().deserialize::<ToolRequestSignal>().unwrap();
            assert_eq!(id, run);
            assert_eq!(tool, name);
            if name == "edit" {
                assert!(
                    chat.call::<_, _, bool>("RespondToTool", &(&run, call, true))
                        .await
                        .unwrap()
                );
            }
            let event = completed.next().await.unwrap();
            assert_eq!(decode_tool_completion(&event), (id, call, tool, true));
        }
        assert_eq!(Client::answer(&chat, &run, &mut done).await, "Verified.");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "tea\n");
        let bodies = server.join().unwrap();
        assert!(bodies[4].get("tools").is_none());
        assert_eq!(bodies[4]["messages"][4]["content"], "1: coffee\n");
        assert_eq!(bodies[4]["messages"][8]["content"], "1: tea\n");
    });
}

#[test]
fn denying_the_second_change_keeps_the_first_and_stops_tools() {
    with_agent(async |client| {
        client.open(None).await;
        let workspace = TestWorkspace::new();
        let dir = File::open(&workspace.0).unwrap();
        let (port, server) = chat_server::serve_tool_turn(
            "/chat",
            [
                write_proposal(),
                tool_proposal("edit", json!({"path":"note.txt","old":"café","new":"tea"})),
                json!({"choices":[{"message":{"role":"assistant","content":"Created only."}}]}),
            ],
        );
        let chat = client.chat_with_provider(port).await;
        for access in ["read", "write"] {
            for limit in [0, 11, u32::MAX] {
                let error = chat
                    .call::<_, _, String>(
                        "AskWithTools",
                        &workspace_args("invalid", &dir, access, limit),
                    )
                    .await
                    .unwrap_err();
                assert!(error.to_string().contains("InvalidArgs"), "{error}");
            }
        }
        let mut done = chat.receive_signal("RunCompleted").await.unwrap();
        let mut requests = chat.receive_signal("ToolRequested").await.unwrap();
        let run: String = chat
            .call(
                "AskWithTools",
                &workspace_args("Create then edit", &dir, "write", 10),
            )
            .await
            .unwrap();
        let mut previous = None;
        for name in ["write", "edit"] {
            let event = requests.next().await.unwrap();
            let (id, call, tool, _, timeout) =
                event.body().deserialize::<ToolRequestSignal>().unwrap();
            assert_eq!(timeout, 120);
            assert_eq!(id, run);
            assert_eq!(tool, name);
            if let Some(stale) = previous {
                assert_ne!(call, stale);
                assert!(
                    !chat
                        .call::<_, _, bool>("RespondToTool", &(&run, stale, true))
                        .await
                        .unwrap()
                );
            }
            assert!(
                chat.call::<_, _, bool>("RespondToTool", &(&run, call, previous.is_none()))
                    .await
                    .unwrap()
            );
            previous = Some(call);
        }
        assert_eq!(
            Client::answer(&chat, &run, &mut done).await,
            "Created only."
        );
        assert_eq!(
            std::fs::read_to_string(workspace.0.join("note.txt")).unwrap(),
            "café\n"
        );
        let bodies = server.join().unwrap();
        assert!(bodies[1]["tools"].is_array());
        assert!(bodies[2].get("tools").is_none());
        assert_eq!(bodies[2]["messages"][4]["content"], "Error: edit denied");
    });
}

#[test]
fn tool_catalog_matches_the_workspace_search_schemas() {
    use crate::core::tools::Tool;
    with_agent(async |client| {
        let tools = Proxy::new(
            client.proxy.connection(),
            SERVICE,
            crate::configs::dbus::TOOL_PATH,
            "io.furios.Agentd.Tool",
        )
        .await
        .unwrap();
        let rows: Vec<(String, String)> = tools.call("ListTools", &()).await.unwrap();
        let names: Vec<_> = rows.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            ["read", "list", "glob", "grep", "write", "edit", "which"]
        );
        for tool in [Tool::Glob, Tool::Grep] {
            assert!(rows.iter().any(
                |(name, description)| name == tool.name() && description == tool.description()
            ));
        }
    });
}

#[test]
fn tool_grants_reject_unknown_options_and_unpaired_directories() {
    with_agent(async |client| {
        client.open(None).await;
        let chat = client.chat().await;
        let root = TestWorkspace::new();
        let dir = File::open(&root.0).unwrap();
        for options in [
            std::collections::HashMap::new(),
            std::collections::HashMap::from([("host", zbus::Variant::from(true))]),
            std::collections::HashMap::from([("access", zbus::Variant::from("read"))]),
            std::collections::HashMap::from([(
                "workspace",
                zbus::Variant::from(vec![Fd::from(&dir)]),
            )]),
            std::collections::HashMap::from([
                ("sandbox", zbus::Variant::from(true)),
                ("workspace_roots", zbus::Variant::from(vec!["bin"])),
            ]),
        ] {
            let error = chat
                .call::<_, _, String>(
                    "AskWithTools",
                    &(
                        "test",
                        false,
                        Vec::<(&str, &str, &str)>::new(),
                        1u32,
                        options,
                    ),
                )
                .await
                .unwrap_err();
            assert!(matches!(dbus_error(error), fdo::Error::InvalidArgs(_)));
        }
    });
}

#[test]
fn workspace_turn_rejects_unknown_access_and_context_before_admission() {
    with_agent(async |client| {
        client.open(None).await;
        let chat = client.chat().await;
        let workspace = TestWorkspace::new();
        let dir = File::open(&workspace.0).unwrap();
        for (scope, access, steps) in [
            ("turn", "admin", 1u32),
            ("unknown", "read", 1),
            ("turn", "write", 0),
        ] {
            let error = chat
                .call::<_, _, String>(
                    "AskWithTools",
                    &(
                        "test",
                        false,
                        vec![(scope, "hint", "private")],
                        steps,
                        workspace_options(&dir, access),
                    ),
                )
                .await
                .unwrap_err();
            assert!(matches!(dbus_error(error), fdo::Error::InvalidArgs(_)));
        }
        assert!(client.export().await.unwrap().is_empty());
    });
}

#[test]
fn read_failures_keep_os_diagnostics_out_of_signals_provider_and_history() {
    with_agent(async |client| {
        client.open(None).await;
        let workspace = TestWorkspace::new();
        let dir = File::open(&workspace.0).unwrap();
        let (port, server) = chat_server::serve_tool_turn(
            "/chat",
            [
                tool_proposal("read", json!({"path":"missing"})),
                json!({"choices":[{"message":{"role":"assistant","content":"Unavailable."}}]}),
            ],
        );
        let chat = client.chat_with_provider(port).await;
        let mut completed = chat.receive_signal("ToolCompleted").await.unwrap();
        let mut done = chat.receive_signal("RunCompleted").await.unwrap();
        let run: String = chat
            .call("AskWithTools", &workspace_args("Read", &dir, "read", 1))
            .await
            .unwrap();
        let event = completed.next().await.unwrap();
        let (_, _, _, success, fields) =
            event.body().deserialize::<ToolCompletionSignal>().unwrap();
        assert!(!success);
        assert_eq!(
            fields,
            SignalFields::from([("error".into(), zbus::Str::from("tool failed").into())])
        );
        assert_eq!(Client::answer(&chat, &run, &mut done).await, "Unavailable.");
        let requests = server.join().unwrap();
        let history = String::from_utf8(client.export().await.unwrap()).unwrap();
        for text in [requests[1].to_string(), history] {
            assert!(text.contains("file or directory not found"));
            assert!(!text.contains("os error"));
        }
    });
}

#[test]
#[ignore = "requires Bubblewrap and systemd user scopes"]
fn discovery_uses_the_first_matching_workspace_root() {
    crate::adapters::execution::sandbox::discovery::fixture::probe_path();
    with_agent(async |client| {
        client.open(None).await;
        let root = TestWorkspace::new();
        for name in ["a", "b"] {
            let directory = root.0.join(name);
            std::fs::create_dir(&directory).unwrap();
            std::os::unix::fs::symlink("/usr/bin/true", directory.join("test-tool")).unwrap();
        }
        let dir = File::open(&root.0).unwrap();
        let mut options = workspace_options(&dir, "read");
        options.insert("workspace_roots", zbus::Variant::from(vec!["b", "a"]));
        let (port, server) = chat_server::serve_tool_turn(
            "/chat",
            [
                tool_proposal("which", json!({"programs":["test-tool"]})),
                json!({"choices":[{"message":{"role":"assistant","content":"Found."}}]}),
            ],
        );
        let chat = client.chat_with_provider(port).await;
        let mut done = chat.receive_signal("RunCompleted").await.unwrap();
        let run: String = chat
            .call(
                "AskWithTools",
                &(
                    "find",
                    false,
                    Vec::<(&str, &str, &str)>::new(),
                    1u32,
                    options,
                ),
            )
            .await
            .unwrap();
        assert_eq!(Client::answer(&chat, &run, &mut done).await, "Found.");
        let reply = server.join().unwrap()[1].to_string();
        assert!(reply.contains("/workspace/b/test-tool"));
        assert!(!reply.contains("/workspace/a/test-tool"));
    });
}

#[test]
#[ignore = "requires Bubblewrap and systemd user scopes"]
fn discovery_is_private_and_costs_one_step() {
    // Build before the mock provider starts its response deadline.
    crate::adapters::execution::sandbox::discovery::fixture::probe_path();
    with_agent(async |client| {
        let storage = TestWorkspace::new();
        client.open(Some(&storage)).await;
        let (port, server) = chat_server::serve_tool_turn(
            "/chat",
            [
                tool_proposal("which", json!({"programs":["true","absent-1234"]})),
                json!({"choices":[{"message":{"role":"assistant","content":"Found one."}}]}),
            ],
        );
        let chat = client.chat_with_provider(port).await;
        let mut requested = chat.receive_signal("ToolRequested").await.unwrap();
        let mut completed = chat.receive_signal("ToolCompleted").await.unwrap();
        let mut done = chat.receive_signal("RunCompleted").await.unwrap();
        let options = std::collections::HashMap::from([("sandbox", zbus::Variant::from(true))]);
        let run: String = chat
            .call(
                "AskWithTools",
                &(
                    "find",
                    false,
                    Vec::<(&str, &str, &str)>::new(),
                    1u32,
                    options,
                ),
            )
            .await
            .unwrap();
        let event = requested.next().await.unwrap();
        assert_eq!(
            event.header().destination().unwrap().as_str(),
            chat.connection().unique_name().unwrap().as_str()
        );
        let (id, call, name, mut args, timeout) =
            event.body().deserialize::<ToolRequestSignal>().unwrap();
        assert_eq!(timeout, 0);
        assert_eq!(id, run);
        assert_eq!(
            Vec::<String>::try_from(args.remove("programs").unwrap()).unwrap(),
            ["true", "absent-1234"]
        );
        let summary = completed.next().await.unwrap();
        assert_eq!(summary.header().destination(), event.header().destination());
        let (rid, cid, tool, ok, fields) = summary
            .body()
            .deserialize::<ToolCompletionSignal>()
            .unwrap();
        assert_eq!((rid, cid, tool, ok), (id, call, name, true));
        assert_eq!(
            fields,
            SignalFields::from([
                ("count".into(), 1u32.into()),
                ("requested".into(), 2u32.into()),
                ("complete".into(), true.into())
            ])
        );
        assert_eq!(Client::answer(&chat, &run, &mut done).await, "Found one.");
        let requests = server.join().unwrap();
        assert_eq!(requests[0]["tools"].as_array().unwrap().len(), 1);
        assert!(requests[1].get("tools").is_none());
        assert!(requests[1].to_string().contains("/usr/bin/true"));
        let snapshot = client.export_file().await.unwrap();
        assert!(
            String::from_utf8(client.export().await.unwrap())
                .unwrap()
                .contains("/usr/bin/true")
        );
        client.close().await;
        for saved in [Some(&storage), None] {
            client.open(saved).await;
            if saved.is_none() {
                assert!(client.import(&snapshot).await.unwrap());
            }
            client.assert_consent_required().await;
            let replay = client.draft(true, &[]).await;
            assert!(replay.contains("Found one."));
            assert!(!replay.contains("absent-1234") && !replay.contains("/usr/bin/true"));
            client.close().await;
        }
    });
}

#[test]
fn search_results_stay_out_of_replay_after_reopen_and_import() {
    with_agent(async |client| {
        let storage = TestWorkspace::new();
        let workspace = TestWorkspace::new();
        std::fs::write(workspace.0.join("notes.txt"), "private-sentinel").unwrap();
        client.open(Some(&storage)).await;
        let dir = File::open(&workspace.0).unwrap();
        let grep = |limit: i64| {
            tool_proposal(
                "grep",
                json!({"path":".","pattern":"sentinel","limit":limit}),
            )
        };
        let (port, server) = chat_server::serve_tool_turn(
            "/chat",
            [
                tool_proposal("glob", json!({"path":".","pattern":"**/*.txt"})),
                grep(-1),
                grep(200),
                grep(1),
                tool_proposal("read", json!({"path":"notes.txt"})),
                json!({"choices":[{"message":{"role":"assistant","content":"Found it."}}]}),
            ],
        );
        let chat = client.chat_with_provider(port).await;
        let mut done = chat.receive_signal("RunCompleted").await.unwrap();
        let mut requested = chat.receive_signal("ToolRequested").await.unwrap();
        let mut completed = chat.receive_signal("ToolCompleted").await.unwrap();
        let run: String = chat
            .call(
                "AskWithTools",
                &(
                    "Find text",
                    false,
                    vec![("turn", "hint", "context-sentinel")],
                    5u32,
                    workspace_options(&dir, "read"),
                ),
            )
            .await
            .unwrap();
        for (name, ok) in [
            ("glob", true),
            ("grep", false),
            ("grep", false),
            ("grep", true),
            ("read", true),
        ] {
            let event = requested.next().await.unwrap();
            assert_eq!(
                event.header().destination().unwrap().as_str(),
                chat.connection().unique_name().unwrap().as_str()
            );
            let (id, call, tool, _, timeout) =
                event.body().deserialize::<ToolRequestSignal>().unwrap();
            assert_eq!(timeout, 0);
            assert_eq!(id, run);
            assert_eq!(tool, name);
            let summary = completed.next().await.unwrap();
            assert_eq!(summary.header().destination(), event.header().destination());
            let (rid, cid, label, success, fields) = summary
                .body()
                .deserialize::<ToolCompletionSignal>()
                .unwrap();
            assert_eq!((rid, cid, label, success), (id, call, tool, ok));
            assert_search_turn_summary(name, ok, &fields);
        }
        assert_eq!(Client::answer(&chat, &run, &mut done).await, "Found it.");
        let requests = server.join().unwrap();
        let results: Vec<_> = requests[5]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "tool")
            .map(|message| message["content"].as_str().unwrap())
            .collect();
        assert!(requests[0].to_string().contains("context-sentinel"));
        assert_eq!(requests[0]["tools"].as_array().unwrap().len(), 4);
        assert!(requests[5].get("tools").is_none());
        assert_eq!(results.len(), 5);
        assert!(results[0].contains("notes.txt"));
        assert_eq!(results[1], "Error: use a limit from 1 to 100");
        assert_eq!(results[2], results[1]);
        assert!(results[3].contains("private-sentinel"));
        assert_eq!(results[4], "1: private-sentinel\n");
        assert!(
            String::from_utf8(client.export().await.unwrap())
                .unwrap()
                .contains("private-sentinel")
        );
        let snapshot = client.export_file().await.unwrap();
        client.close().await;
        for saved in [Some(&storage), None] {
            client.open(saved).await;
            if saved.is_none() {
                assert!(client.import(&snapshot).await.unwrap());
            }
            client.assert_consent_required().await;
            let replay = client.draft(true, &[]).await;
            assert!(replay.contains("Found it."));
            assert!(!replay.contains("sentinel"));
            client.close().await;
        }
    });
}

fn assert_search_turn_summary(tool: &str, success: bool, fields: &SignalFields) {
    let expected: SignalFields = match (tool, success) {
        ("read", true) => SignalFields::new(),
        ("glob", true) => SignalFields::from([
            ("count".into(), 1u32.into()),
            ("complete".into(), true.into()),
        ]),
        ("grep", true) => SignalFields::from([
            ("count".into(), 1u32.into()),
            ("complete".into(), false.into()),
            ("reason".into(), zbus::Str::from("limit").into()),
        ]),
        ("grep", false) => SignalFields::from([(
            "error".into(),
            zbus::Str::from("use a limit from 1 to 100").into(),
        )]),
        _ => panic!("unexpected tool result: {tool}, success={success}"),
    };
    assert_eq!(*fields, expected);
}

#[test]
fn read_only_grant_lasts_one_turn_and_replays_the_answer() {
    use crate::tests::chat_server::serve_tool_turn;
    with_agent(async |client| {
        let storage = TestWorkspace::new();
        let workspace = TestWorkspace::new();
        std::fs::write(workspace.0.join("notes.txt"), "FERN-123").unwrap();
        client.open(Some(&storage)).await;
        let dir = File::open(&workspace.0).unwrap();
        let (port, server) = serve_tool_turn(
            "/chat",
            [
                json!({"choices":[{"message":{"role":"assistant","tool_calls":[{"id":"call_a","type":"function","function":{"name":"read","arguments":"{\"path\":\"notes.txt\"}"}}]}}]}),
                json!({"choices":[{"message":{"role":"assistant","content":"FERN-123"}}]}),
            ],
        );
        let chat = client.chat_with_provider(port).await;
        let mut done = chat.receive_signal("RunCompleted").await.unwrap();
        let run: String = chat
            .call(
                "AskWithTools",
                &workspace_args("Read notes.txt", &dir, "read", 1),
            )
            .await
            .unwrap();
        let answer = Client::answer(&chat, &run, &mut done).await;
        assert_eq!(answer, "FERN-123");
        let requests = server.join().unwrap();
        assert!(!requests[0].to_string().contains("FERN-123"));
        assert_eq!(requests[1]["messages"][2]["content"], "1: FERN-123\n");
        client.close().await;
        client.open(Some(&storage)).await;
        client.assert_consent_required().await;
        let (port, server) = provider();
        client.send(port, true, &[]).await.unwrap();
        let followup = server.join().unwrap();
        assert!(followup.get("tools").is_none());
        assert_eq!(followup["messages"][1]["content"], "FERN-123");
        assert_eq!(followup["messages"].as_array().unwrap().len(), 3);
    });
}

#[test]
fn storing_a_credential_rejects_unsealed_input_before_keyring_access() {
    with_agent(async |client| {
        let file = File::open("/dev/null").unwrap();
        let error = client
            .provider()
            .await
            .call::<_, _, bool>(
                "StoreCredential",
                &("https://example.org/chat", "default", Fd::from(&file)),
            )
            .await
            .unwrap_err();
        assert!(matches!(dbus_error(error), fdo::Error::InvalidArgs(_)));
    });
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        self.0.wait().unwrap();
    }
}

fn with_agent(test: impl AsyncFnOnce(Client)) {
    let mut bus = Bus(Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap());
    let address = BufReader::new(bus.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let agent = Agent::try_new(|client, _, port| {
        Box::pin(async move {
            Ok(Box::new(OpenAiCompatibleProvider::build(
                client,
                format!("http://127.0.0.1:{port}/chat").parse().unwrap(),
                "model".into(),
                None,
            )?)
                as Box<dyn crate::engine::ports::provider::Provider>)
        })
    })
    .unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let _service = agent
                .register_interfaces(Builder::address(address.as_str()))
                .build()
                .await
                .unwrap();
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                test(Client::connect(&address).await),
            )
            .await
            .unwrap();
        });
}

fn provider() -> (u16, JoinHandle<serde_json::Value>) {
    chat_server::serve_chat(
        "/chat",
        None,
        "200 OK",
        r#"{"choices":[{"message":{"role":"assistant","content":"Done."}}]}"#,
    )
}

struct Client {
    address: String,
    proxy: Proxy<'static>,
    path: std::cell::RefCell<Option<OwnedObjectPath>>,
}

impl Client {
    async fn connect(address: &str) -> Self {
        let connection = Builder::address(address).build().await.unwrap();
        let proxy = Proxy::new_owned(connection, SERVICE, PATH, SERVICE)
            .await
            .unwrap();
        Self {
            address: address.to_owned(),
            proxy,
            path: Default::default(),
        }
    }

    async fn open(&self, workspace: Option<&TestWorkspace>) {
        let directory = workspace.map(|workspace| File::open(&workspace.0).unwrap());
        let grants: Vec<_> = directory.iter().map(Fd::from).collect();
        let path = self
            .proxy
            .call::<_, _, OwnedObjectPath>("OpenChat", &(SESSION, grants))
            .await
            .unwrap();
        self.path.replace(Some(path));
    }

    async fn chat_at(&self, path: &OwnedObjectPath) -> Proxy<'static> {
        Proxy::new_owned(
            self.proxy.connection().clone(),
            SERVICE,
            path.clone(),
            "io.furios.Agentd.Chat",
        )
        .await
        .unwrap()
    }

    async fn provider(&self) -> Proxy<'static> {
        Proxy::new_owned(
            self.proxy.connection().clone(),
            SERVICE,
            "/io/furios/Agentd/Provider",
            "io.furios.Agentd.Provider",
        )
        .await
        .unwrap()
    }

    async fn chat(&self) -> Proxy<'static> {
        let path = self.path.borrow().clone().unwrap();
        self.chat_at(&path).await
    }

    // The test connector uses AgentModel to select the local provider's port.
    async fn chat_with_provider(&self, port: u16) -> Proxy<'static> {
        let chat = self.chat().await;
        chat.set_property("AgentModel", port.to_string().as_str())
            .await
            .unwrap();
        chat
    }

    async fn answer(
        chat: &Proxy<'_>,
        run: &str,
        done: &mut zbus::proxy::SignalStream<'_>,
    ) -> String {
        let signal = done.next().await.unwrap();
        assert_eq!(signal.body().deserialize::<String>().unwrap(), run);
        chat.call("GetResult", &(run,)).await.unwrap()
    }

    async fn close(&self) {
        let path = self.path.take().unwrap();
        assert!(
            self.proxy
                .call::<_, _, bool>("CloseChat", &(path,))
                .await
                .unwrap()
        );
    }

    async fn export_file(&self) -> zbus::Result<File> {
        let fd: zbus::OwnedFd = self.chat().await.call("Export", &()).await?;
        Ok(File::from(std::os::fd::OwnedFd::from(fd)))
    }

    async fn export(&self) -> zbus::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.export_file().await?.read_to_end(&mut bytes).unwrap();
        Ok(bytes)
    }

    async fn import(&self, file: &File) -> zbus::Result<bool> {
        self.chat().await.call("Import", &(Fd::from(file),)).await
    }

    async fn send(
        &self,
        port: u16,
        share: bool,
        fields: &[(&str, &str, &str)],
    ) -> zbus::Result<String> {
        let chat = self.chat_with_provider(port).await;
        let mut done = chat.receive_signal("RunCompleted").await?;
        let run: String = chat.call("Ask", &("Draft", share, fields)).await?;
        Ok(Self::answer(&chat, &run, &mut done).await)
    }

    async fn assert_consent_required(&self) {
        let error = self.send(0, false, &[]).await.unwrap_err();
        assert!(matches!(
            dbus_error(error),
            fdo::Error::InteractiveAuthorizationRequired(_)
        ));
    }

    async fn draft(&self, share: bool, fields: &[(&str, &str, &str)]) -> String {
        let (port, server) = provider();
        assert_eq!(self.send(port, share, fields).await.unwrap(), "Done.");
        server.join().unwrap()["messages"].to_string()
    }
}

#[test]
fn compacted_history_survives_reopen_without_copying_private_fields() {
    with_agent(async |client| {
        let workspace = TestWorkspace::new();
        client.open(Some(&workspace)).await;
        client
            .draft(false, &[("session", "secret", "private-data")])
            .await;
        let original = client.export().await.unwrap();
        assert!(
            client
                .chat()
                .await
                .call::<_, _, String>("Compact", &(false,))
                .await
                .is_err()
        );
        let (port, server) = provider();
        let chat = client.chat_with_provider(port).await;
        let mut done = chat.receive_signal("RunCompleted").await.unwrap();
        let run: String = chat.call("Compact", &(true,)).await.unwrap();
        Client::answer(&chat, &run, &mut done).await;
        let request = server.join().unwrap()["messages"].to_string();
        assert!(request.contains("Draft"));
        assert!(!request.contains("private-data"));
        let saved = client.export().await.unwrap();
        assert!(saved.starts_with(&original));
        client.close().await;
        client.open(Some(&workspace)).await;
        client.assert_consent_required().await;
        let messages = client.draft(true, &[]).await;
        assert!(messages.contains("Untrusted conversation summary"));
        assert_eq!(messages.matches("Draft").count(), 2);
    });
}

#[test]
fn storage_backtraces_stay_in_the_daemon() {
    with_agent(async |client| {
        let file = std::fs::File::open("/dev/null").unwrap();
        let grants = vec![Fd::from(&file)];
        let error = client
            .proxy
            .call::<_, _, OwnedObjectPath>("OpenChat", &("42", grants))
            .await
            .unwrap_err();
        let fdo::Error::Failed(message) = dbus_error(error) else {
            panic!("expected a D-Bus error with a storage diagnostic");
        };
        assert!(message.starts_with("session storage failed:"), "{message}");
        assert!(!message.contains('\n'));
        assert!(!message.contains("backtrace"));
    });
}

#[test]
fn another_connection_cannot_redirect_a_session() {
    with_agent(async |client| {
        client.open(None).await;
        let other = Client::connect(&client.address).await;
        other.path.replace(client.path.borrow().clone());
        let error = other
            .chat()
            .await
            .call::<_, _, bool>("SwitchProvider", &("https://example.org/chat", "work"))
            .await
            .unwrap_err();
        assert!(matches!(dbus_error(error), fdo::Error::AccessDenied(_)));
        client.draft(false, &[]).await;
    });
}

#[test]
fn only_the_opening_connection_can_export_a_session() {
    with_agent(async |client| {
        client.open(None).await;
        let other = Client::connect(&client.address).await;
        other.path.replace(client.path.borrow().clone());
        let error = other.export().await.unwrap_err();
        assert!(matches!(dbus_error(error), fdo::Error::AccessDenied(_)));
        assert!(client.export().await.unwrap().is_empty());
    });
}

#[test]
fn sharing_requires_fresh_consent_even_after_reopening() {
    with_agent(async |client| {
        let workspace = TestWorkspace::new();
        client.open(Some(&workspace)).await;
        client.draft(false, &[]).await;
        let original = client.export().await.unwrap();

        client.assert_consent_required().await;
        client.close().await;
        client.open(Some(&workspace)).await;
        client.assert_consent_required().await;
        assert_eq!(client.export().await.unwrap(), original);
    });
}

#[test]
fn only_persistent_context_survives_export_and_reopening() {
    with_agent(async |client| {
        let workspace = TestWorkspace::new();
        client.open(Some(&workspace)).await;
        let fields = [
            ("turn", "thread", "mail-body"),
            ("session", "recipient", "person-A"),
            ("persistent", "style", "formal"),
        ];

        let first = client.draft(false, &fields).await;
        assert!(first.contains("mail-body"));
        assert!(first.contains("person-A"));
        assert!(first.contains("formal"));
        assert!(!first.contains("Done."));

        let follow_up = client.draft(true, &[]).await;
        assert!(!follow_up.contains("mail-body"));
        assert!(follow_up.contains("person-A"));
        assert!(follow_up.contains("formal"));
        assert!(follow_up.contains("Done."));

        client.close().await;
        client.open(Some(&workspace)).await;
        let reopened = client.draft(true, &[]).await;
        assert!(!reopened.contains("mail-body"));
        assert!(!reopened.contains("person-A"));
        assert!(reopened.contains("formal"));
        assert!(reopened.contains("Done."));

        let export = client.export().await.unwrap();
        assert_eq!(
            std::fs::read(workspace.0.join("history.jsonl")).unwrap(),
            export
        );
        let text = std::str::from_utf8(&export).unwrap();
        assert_eq!(text.lines().count(), 12);
        assert!(!text.contains("mail-body"));
        assert!(!text.contains("person-A"));
        assert!(text.contains("formal"));
    });
}

fn history_file() -> File {
    memfd_create(
        "test-history",
        MemfdFlags::ALLOW_SEALING | MemfdFlags::CLOEXEC,
    )
    .unwrap()
    .into()
}

fn seal_history(file: &File) {
    fcntl_add_seals(file, SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK).unwrap();
}

#[test]
fn import_rejects_unsealed_and_oversized_history() {
    with_agent(async |client| {
        client.open(None).await;
        let file = history_file();
        let error = client.import(&file).await.unwrap_err();
        assert!(
            matches!(dbus_error(error), fdo::Error::InvalidArgs(message) if message.contains("sealed"))
        );
        file.set_len(crate::configs::storage::TRANSFER_LIMIT as u64 + 1)
            .unwrap();
        seal_history(&file);
        let error = client.import(&file).await.unwrap_err();
        assert!(error.to_string().contains("8 MiB"), "{error}");
        assert!(client.export().await.unwrap().is_empty());
    });
}

#[test]
fn import_requires_complete_records_and_an_empty_session() {
    with_agent(async |client| {
        client.open(None).await;
        client.draft(false, &[]).await;
        let mut snapshot = client.export_file().await.unwrap();
        let mut export = Vec::new();
        snapshot.read_to_end(&mut export).unwrap();
        assert!(!export.is_empty());
        assert!(snapshot.write_all(b"change").is_err());
        client.close().await;
        client.open(None).await;

        let mut truncated = history_file();
        truncated
            .write_all(export.strip_suffix(b"\n").unwrap())
            .unwrap();
        seal_history(&truncated);
        let error = client.import(&truncated).await.unwrap_err();
        assert!(
            error.to_string().contains("last record is incomplete"),
            "{error}"
        );
        assert!(client.export().await.unwrap().is_empty());

        // The caller has already read the descriptor to EOF.
        assert!(client.import(&snapshot).await.unwrap());
        let error = client.import(&snapshot).await.unwrap_err();
        assert!(
            error.to_string().contains("requires an empty session"),
            "{error}"
        );
        assert_eq!(client.export().await.unwrap(), export);
    });
}

#[test]
fn open_session_rejects_signed_session_ids() {
    with_agent(async |client| {
        let request = ("+8", Vec::<Fd>::new());
        let error = client
            .proxy
            .call::<_, _, OwnedObjectPath>("OpenChat", &request)
            .await
            .unwrap_err();
        assert!(matches!(dbus_error(error), fdo::Error::InvalidArgs(_)));
    });
}
