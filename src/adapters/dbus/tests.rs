//! Exercise Agent1 on a private bus with a local HTTP provider.

use serde_json::json;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;

use zbus::{Fd, Proxy, connection::Builder, fdo};

use crate::adapters::dbus::Agent;
use crate::adapters::providers::openai_compatible::OpenAiCompatibleProvider;
use crate::tests::{chat_server, workspace::TestWorkspace};

use crate::configs::dbus::{INTERFACE, PATH, SERVICE};
const SESSION: &str = "8";

struct Bus(Child);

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
            .proxy
            .call::<_, _, String>(
                "SendWithReadOnlyWorkspace",
                &(SESSION, "model", "Read notes", false, Fd::from(&file)),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(dbus_error(error), fdo::Error::InvalidArgs(message) if message.contains("workspace"))
        );
    });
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
        let answer: String = client
            .proxy
            .call(
                "SendWithReadOnlyWorkspace",
                &(
                    SESSION,
                    port.to_string(),
                    "Read notes.txt",
                    false,
                    Fd::from(&dir),
                ),
            )
            .await
            .unwrap();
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
            .proxy
            .call::<_, _, ()>(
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
    let agent = Agent::new(|_, port| {
        Ok(Box::new(OpenAiCompatibleProvider::try_new(
            &format!("http://127.0.0.1:{port}/chat"),
            "model",
            None,
        )?))
    });
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let _service = Builder::address(address.as_str())
                .serve_at(PATH, agent)
                .name(SERVICE)
                .build()
                .await
                .unwrap();
            test(Client::connect(&address).await).await;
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
}

impl Client {
    async fn connect(address: &str) -> Self {
        let connection = Builder::address(address).build().await.unwrap();
        let proxy = Proxy::new_owned(connection, SERVICE, PATH, INTERFACE)
            .await
            .unwrap();
        Self {
            address: address.to_owned(),
            proxy,
        }
    }

    async fn open(&self, workspace: Option<&TestWorkspace>) {
        let directory = workspace.map(|workspace| File::open(&workspace.0).unwrap());
        let grants: Vec<_> = directory.iter().map(Fd::from).collect();
        self.proxy
            .call::<_, _, ()>("OpenSession", &(SESSION, grants))
            .await
            .unwrap();
    }

    async fn close(&self) {
        self.proxy
            .call::<_, _, ()>("CloseSession", &SESSION)
            .await
            .unwrap();
    }

    async fn export(&self) -> zbus::Result<Vec<u8>> {
        self.proxy.call("ExportSession", &SESSION).await
    }

    async fn import(&self, bytes: &[u8]) -> zbus::Result<()> {
        self.proxy.call("ImportSession", &(SESSION, bytes)).await
    }

    async fn send(
        &self,
        port: u16,
        share: bool,
        fields: &[(&str, &str, &str)],
    ) -> zbus::Result<String> {
        self.proxy
            .call("Send", &(SESSION, port.to_string(), "Draft", share, fields))
            .await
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
                .proxy
                .call::<_, _, ()>("CompactSession", &("8", "0", false))
                .await
                .is_err()
        );
        let (port, server) = provider();
        client
            .proxy
            .call::<_, _, ()>("CompactSession", &("8", port.to_string(), true))
            .await
            .unwrap();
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
            .call::<_, _, ()>("OpenSession", &("42", grants))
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
        let error = other
            .proxy
            .call::<_, _, ()>(
                "SwitchProvider",
                &(SESSION, "https://example.org/chat", "work"),
            )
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

#[test]
fn import_requires_complete_records_and_an_empty_session() {
    with_agent(async |client| {
        client.open(None).await;
        client.draft(false, &[]).await;
        let export = client.export().await.unwrap();
        client.close().await;
        client.open(None).await;

        let truncated = export.strip_suffix(b"\n").unwrap();
        let error = client.import(truncated).await.unwrap_err();
        assert!(
            error.to_string().contains("last record is incomplete"),
            "{error}"
        );
        assert!(client.export().await.unwrap().is_empty());

        client.import(&export).await.unwrap();
        let error = client.import(&export).await.unwrap_err();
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
            .call::<_, _, ()>("OpenSession", &request)
            .await
            .unwrap_err();
        assert!(matches!(dbus_error(error), fdo::Error::InvalidArgs(_)));
    });
}
