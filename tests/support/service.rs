//! Exercise the real service and HTTP transport on an isolated session bus.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use agentd::providers::openai_compatible::OpenAiCompatibleProvider;
use serde_json::json;
use zbus::connection::Builder;
use zbus::fdo::Error;

use super::Agent;

mod chat_server;

struct Bus(Child);

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        self.0.wait().unwrap();
    }
}

#[derive(Default, Clone)]
struct History(Arc<Mutex<Vec<(String, String)>>>);

#[zbus::interface(name = "io.furios.Agent.History1")]
impl History {
    fn append(&self, kind: String, text: String) -> zbus::fdo::Result<()> {
        self.0.lock().unwrap().push((kind, text));
        Ok(())
    }
}

#[test]
fn chat_records_the_turn_on_the_calling_connection() {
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
    let (port, server) = chat_server::serve_chat(
        "/chat",
        None,
        "200 OK",
        r#"{"choices":[{"message":{"role":"assistant","content":"Done."}}]}"#,
    );
    let history = History::default();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let agent = Agent {
            runs: Arc::default(),
            connect: |port| {
                OpenAiCompatibleProvider::try_new(
                    &format!("http://127.0.0.1:{port}/chat"),
                    "model",
                    None,
                )
                .map_err(|error| Error::Failed(error.to_string()))
            },
        };
        let _service = Builder::address(address.as_str())
            .unwrap()
            .serve_at("/io/furios/Agent", agent)
            .unwrap()
            .name("io.furios.Agent")
            .unwrap()
            .build()
            .await
            .unwrap();
        let caller = Builder::address(address.as_str())
            .unwrap()
            .serve_at("/io/furios/Agent/History", history.clone())
            .unwrap()
            .build()
            .await
            .unwrap();
        let request = ("8", port.to_string(), "Again", vec![("Hello", "Hi")]);
        caller
            .call_method(
                Some("io.furios.Agent"),
                "/io/furios/Agent",
                Some("io.furios.Agent1"),
                "Chat",
                &request,
            )
            .await
            .unwrap();
    });
    assert_eq!(
        server.join().unwrap()["messages"],
        json!([
            {"role":"user","content":"Hello"},
            {"role":"assistant","content":"Hi"},
            {"role":"user","content":"Again"}
        ])
    );
    assert_eq!(
        *history.0.lock().unwrap(),
        [
            ("admitted".into(), String::new()),
            ("prompt".into(), String::new()),
            ("reply".into(), "Done.".into()),
            ("completed".into(), String::new()),
        ]
    );
}
