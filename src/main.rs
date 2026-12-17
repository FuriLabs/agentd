//! Session-bus service. Blocking HTTP and Secret Service calls run off the bus executor.

use std::sync::Arc;
use std::time::Duration;

use agentd::agent::TurnRequest;
use agentd::conversation::{AssistantPart, Message, UserPart};
use agentd::history::{HistoryEntry, HistoryWriteError, HistoryWriter};
use agentd::keyring::{CredentialId, Keyring};
use agentd::providers::SupportedProviders;
use agentd::providers::openai_compatible::{OPENROUTER_ENDPOINT, OpenAiCompatibleProvider};
use agentd::runs::{RunCoordinator, RunEventKind, RunId, RunOutcome, SessionId};
use futures_util::StreamExt;
use tokio::runtime::Handle;
use zbus::Connection;
use zbus::fdo::{Error, Result};
use zbus::message::Header;
use zbus::names::OwnedUniqueName;

struct Agent {
    runs: Arc<RunCoordinator>,
    connect: fn(String) -> Result<OpenAiCompatibleProvider>,
}

#[zbus::interface(name = "io.furios.Agent1")]
impl Agent {
    async fn chat(
        &self,
        session: &str,
        model: String,
        prompt: String,
        previous: Vec<(String, String)>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<()> {
        let session = SessionId::new(
            session
                .parse()
                .map_err(|_| Error::InvalidArgs("invalid session ID".into()))?,
        );
        if prompt.trim().is_empty() || model.trim().is_empty() || model.len() > 1024 {
            return Err(Error::InvalidArgs("invalid model or prompt".into()));
        }
        let prior = prior_messages(previous, prompt.len())?;
        let caller = header
            .sender()
            .ok_or_else(|| Error::AccessDenied("missing caller".into()))?;
        let mut history = ClientHistory {
            connection: connection.clone(),
            caller: caller.to_owned().into(),
        };
        let runs = self.runs.clone();
        let connect = self.connect;
        tokio::task::spawn_blocking(move || {
            let mut provider = connect(model)?;
            let run = RunId::new(random_id()?);
            // The client assigns sequence numbers and timestamps when it persists each record.
            TurnRequest::new(session, run, &prompt)
                .with_prior_messages(&prior)
                .run(&runs, &mut provider, &mut history, || 0)
                .map_err(|error| Error::Failed(error.to_string()))?;
            Ok(())
        })
        .await
        .map_err(|_| Error::Failed("chat worker stopped".into()))?
    }
}

fn random_id() -> Result<u128> {
    use std::io::Read;
    let mut bytes = [0; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|_| Error::Failed("cannot generate run ID".into()))?;
    Ok(u128::from_ne_bytes(bytes))
}

fn prior_messages(
    mut previous: Vec<(String, String)>,
    prompt_bytes: usize,
) -> Result<Vec<Message>> {
    let bytes = previous
        .iter()
        .map(|(user, reply)| user.len() + reply.len())
        .sum::<usize>();
    if previous.len() > 1 || bytes + prompt_bytes > 32 * 1024 {
        return Err(Error::InvalidArgs(
            "expected at most one exchange and 32 KiB of text".into(),
        ));
    }
    let Some((user, reply)) = previous.pop() else {
        return Ok(Vec::new());
    };
    Ok(vec![
        Message::User(vec![UserPart::Text(user)]),
        Message::Assistant(vec![AssistantPart::Text(reply)]),
    ])
}

fn openrouter(model: String) -> Result<OpenAiCompatibleProvider> {
    let id = CredentialId::try_new(
        SupportedProviders::OpenAiCompatible,
        OPENROUTER_ENDPOINT,
        "default",
    )
    .map_err(|error| Error::Failed(error.to_string()))?;
    let token = Keyring::connect()
        .and_then(|ring| ring.load(&id))
        .map_err(|error| Error::Failed(error.to_string()))?;
    OpenAiCompatibleProvider::for_openrouter(model, token)
        .map_err(|error| Error::Failed(error.to_string()))
}

/// Only the connection that requested this turn can acknowledge its records.
struct ClientHistory {
    connection: Connection,
    caller: OwnedUniqueName,
}

impl HistoryWriter for ClientHistory {
    fn append(
        &mut self,
        _: u64,
        entry: HistoryEntry,
    ) -> std::result::Result<(), HistoryWriteError> {
        let (kind, text) = match entry {
            HistoryEntry::Lifecycle(event) => {
                let kind = match event.kind() {
                    RunEventKind::Admitted => "admitted",
                    RunEventKind::Finished(RunOutcome::Completed) => "completed",
                    RunEventKind::Failed => "failed",
                    _ => return Err(HistoryWriteError::UnsupportedEntry),
                };
                (kind, String::new())
            }
            HistoryEntry::Conversation {
                message: Message::User(_),
                ..
            } => ("prompt", String::new()),
            HistoryEntry::Conversation {
                message: Message::Assistant(parts),
                ..
            } => {
                let mut reply = String::new();
                for part in parts {
                    let AssistantPart::Text(text) = part else {
                        return Err(HistoryWriteError::UnsupportedEntry);
                    };
                    reply.push_str(&text);
                }
                ("reply", reply)
            }
            _ => return Err(HistoryWriteError::UnsupportedEntry),
        };
        Handle::current().block_on(async {
            let body = (kind, text);
            let call = self.connection.call_method(
                Some(&self.caller),
                "/io/furios/Agent/History",
                Some("io.furios.Agent.History1"),
                "Append",
                &body,
            );
            tokio::time::timeout(Duration::from_secs(15), call)
                .await
                .map_err(|_| HistoryWriteError::DurabilityUnknown)?
                .and_then(|reply| reply.body().deserialize::<()>())
                .map_err(|_| HistoryWriteError::DurabilityUnknown)
        })
    }
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    tokio::runtime::Runtime::new()?.block_on(async {
        let agent = Agent {
            runs: Arc::default(),
            connect: openrouter,
        };
        let service = zbus::connection::Builder::session()?
            .serve_at("/io/furios/Agent", agent)?
            .name("io.furios.Agent")?
            .build()
            .await?;
        // End the daemon when the user bus goes away.
        let mut messages = zbus::MessageStream::from(&service);
        while let Some(message) = messages.next().await {
            if matches!(&message, Err(zbus::Error::InputOutput(error)) if error.kind() == std::io::ErrorKind::BrokenPipe) {
                break;
            }
            message?;
        }
        Ok::<_,zbus::Error>(())
    })?;
    Ok(())
}

#[cfg(test)]
#[path = "../tests/support/service.rs"]
mod tests;
