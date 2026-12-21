mod credentials;
mod errors;
mod registry;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;

use futures_util::StreamExt;
use zbus::message::Header;
use zbus::{Connection, OwnedFd, OwnedVariant};

use crate::adapters::execution::{WorkspaceAccess, files::Workspace};
use crate::adapters::keyring::{Keyring, KeyringError};
use crate::adapters::logging::TracedError;
use crate::adapters::providers::ProviderAccount;
use crate::core::context::{ContextField, ContextLifetime};
use crate::engine::conversation::TurnInput;
use crate::engine::ports::provider::{ConnectionError, Provider};
use crate::engine::runs::{RunCoordinator, RunId, SessionId};
use crate::utils::random_u128;
use credentials::Credentials;
use errors::AgentError;
use registry::SessionRegistry;

type Connect = fn(Option<&ProviderAccount>, &str) -> Result<Box<dyn Provider>, ConnectionError>;

pub(crate) struct Agent {
    credentials: Arc<Credentials>,
    registry: Arc<SessionRegistry>,
    runs: Arc<RunCoordinator>,
    connect: Connect,
}

impl Agent {
    fn new_run_id() -> Result<RunId, AgentError> {
        random_u128()
            .map(RunId::new)
            .map_err(|error| AgentError::RunId(error.into()))
    }

    pub(crate) fn new(connect: Connect) -> Self {
        Self {
            credentials: Arc::default(),
            registry: Arc::default(),
            runs: Arc::default(),
            connect,
        }
    }

    pub(crate) async fn serve(self) -> Result<(), TracedError> {
        let service = zbus::connection::Builder::session()
            .serve_at(crate::configs::dbus::PATH, self)
            .name(crate::configs::dbus::SERVICE)
            .build()
            .await?;
        let mut messages = zbus::MessageStream::from(&service);
        while let Some(message) = messages.next().await {
            if matches!(&message, Err(zbus::Error::InputOutput(error)) if error.kind() == std::io::ErrorKind::BrokenPipe)
            {
                break;
            }
            message?;
        }
        Ok(())
    }

    async fn send_turn(
        &self,
        id: SessionId,
        mut input: TurnInput,
        directory: Option<OwnedFd>,
        header: &Header<'_>,
    ) -> zbus::fdo::Result<String> {
        if !input.is_valid() {
            return Err(AgentError::InvalidInput.into());
        }
        let runs = self.runs.clone();
        let connect = self.connect;
        self.registry
            .access(id, header, move |state| {
                if let Some(directory) = directory {
                    let workspace = Workspace::new(directory.into(), WorkspaceAccess::ReadOnly)
                        .map_err(AgentError::InvalidWorkspace)?;
                    input.tools = Some(Box::new(workspace));
                }
                state
                    .conversation
                    .send(&runs, Self::new_run_id()?, input, |model| {
                        connect(state.account.as_ref(), model)
                    })
                    .map_err(AgentError::Conversation)
            })
            .await
    }
}

#[zbus::interface(name = "io.furios.Agent1")]
impl Agent {
    async fn ping_provider(
        &self,
        endpoint: String,
        profile: String,
    ) -> zbus::fdo::Result<HashMap<String, OwnedVariant>> {
        let ping =
            tokio::task::spawn_blocking(move || ProviderAccount::new(&endpoint, &profile)?.ping())
                .await
                .map_err(AgentError::from)?
                .map_err(AgentError::Connection)?;
        Ok(HashMap::from([
            ("reachable".into(), OwnedVariant::from(ping.reachable)),
            ("latency_ms".into(), OwnedVariant::from(ping.latency_ms)),
        ]))
    }

    /// List saved (endpoint, profile) pairs without returning secrets.
    async fn list_providers(&self) -> zbus::fdo::Result<Vec<(String, String)>> {
        let accounts = tokio::task::spawn_blocking(|| Keyring::connect()?.accounts())
            .await
            .map_err(AgentError::from)?;
        Ok(accounts.map_err(AgentError::from)?)
    }

    /// Select an enrolled account for this open session only.
    async fn switch_provider(
        &self,
        session: &str,
        endpoint: String,
        profile: String,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let credentials = self.credentials.clone();
        self.registry
            .access(session.parse()?, &header, move |state| {
                let selected = credentials
                    .lookup(&endpoint, &profile)?
                    .ok_or(KeyringError::Missing)?;
                state.account = Some(selected);
                Ok(())
            })
            .await
    }

    /// Rotate a key without changing the endpoint it is allowed to reach.
    async fn update_credential(
        &self,
        endpoint: String,
        profile: String,
        current: OwnedFd,
        replacement: OwnedFd,
    ) -> zbus::fdo::Result<()> {
        let credentials = self.credentials.clone();
        tokio::task::spawn_blocking(move || {
            credentials.change_key(
                &endpoint,
                &profile,
                current.into(),
                Some(replacement.into()),
            )
        })
        .await
        .map_err(AgentError::from)??;
        Ok(())
    }

    /// Delete the account and its key. Subsequent runs must find a valid key.
    async fn remove_credential(
        &self,
        endpoint: String,
        profile: String,
        current: OwnedFd,
    ) -> zbus::fdo::Result<()> {
        let credentials = self.credentials.clone();
        tokio::task::spawn_blocking(move || {
            credentials.change_key(&endpoint, &profile, current.into(), None)
        })
        .await
        .map_err(AgentError::from)??;
        Ok(())
    }

    /// Check whether the given account is enrolled.
    async fn has_credential(&self, endpoint: String, profile: String) -> zbus::fdo::Result<bool> {
        let credentials = self.credentials.clone();
        let result = tokio::task::spawn_blocking(move || credentials.lookup(&endpoint, &profile))
            .await
            .map_err(AgentError::from)?;
        Ok(result?.is_some())
    }

    /// Accept a sealed Linux memfd, never a token in the serialized message.
    async fn store_credential(
        &self,
        endpoint: String,
        profile: String,
        key: OwnedFd,
    ) -> zbus::fdo::Result<()> {
        let credentials = self.credentials.clone();
        tokio::task::spawn_blocking(move || {
            credentials.store_new_key(&endpoint, &profile, key.into())
        })
        .await
        .map_err(AgentError::from)??;
        Ok(())
    }

    async fn open_session(
        &self,
        session: &str,
        directories: Vec<OwnedFd>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> zbus::fdo::Result<()> {
        self.registry
            .open(session.parse()?, directories, &header, connection)
            .await
    }

    fn close_session(
        &self,
        session: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        Ok(self.registry.close(session.parse()?, &header)?)
    }

    async fn export_session(
        &self,
        session: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<Vec<u8>> {
        self.registry
            .access(session.parse()?, &header, |state| {
                state
                    .conversation
                    .storage
                    .export()
                    .map_err(AgentError::Storage)
            })
            .await
    }

    async fn import_session(
        &self,
        session: &str,
        data: Vec<u8>,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let id = session.parse()?;
        self.registry
            .access(id, &header, move |state| {
                state
                    .conversation
                    .import_history(&data)
                    .map_err(AgentError::Storage)
            })
            .await
    }

    /// Summarize completed exchanges using the selected model and fresh consent.
    async fn compact_session(
        &self,
        session: &str,
        model: String,
        share_history: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let id = session.parse()?;
        if !TurnInput::is_valid_model(&model) {
            return Err(AgentError::InvalidInput.into());
        }
        let runs = self.runs.clone();
        let connect = self.connect;
        self.registry
            .access(id, &header, move |state| {
                let run = Self::new_run_id()?;
                state
                    .conversation
                    .compact(&runs, run, &model, share_history, |model| {
                        connect(state.account.as_ref(), model)
                    })
                    .map_err(AgentError::Conversation)
            })
            .await
    }

    /// Grant read/list for this turn only. Tool results are shared and journaled.
    async fn send_with_read_only_workspace(
        &self,
        session: &str,
        model: String,
        prompt: String,
        share_history: bool,
        directory: OwnedFd,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<String> {
        let id = session.parse()?;
        let input = TurnInput {
            model,
            prompt,
            share_history,
            context: Vec::new(),
            tools: None,
        };
        self.send_turn(id, input, Some(directory), &header).await
    }

    async fn send(
        &self,
        session: &str,
        model: String,
        prompt: String,
        share_history: bool,
        context: Vec<(String, String, String)>,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<String> {
        let id = session.parse()?;
        let mut fields = Vec::new();
        for (scope, label, text) in context {
            let lifetime = match scope.as_str() {
                "turn" => ContextLifetime::Turn,
                "session" => ContextLifetime::Session,
                "persistent" => ContextLifetime::Persistent,
                _ => return Err(AgentError::InvalidContext.into()),
            };
            fields.push(
                ContextField::try_new(lifetime, label, text)
                    .map_err(|_| AgentError::InvalidContext)?,
            );
        }
        let input = TurnInput {
            model,
            prompt,
            share_history,
            context: fields,
            tools: None,
        };
        self.send_turn(id, input, None, &header).await
    }
}
