//! Session bus entry point. Chat objects are private to their opening connection.
mod chat;
mod credentials;
mod errors;
mod grant;
mod provider;
mod registry;
mod run;
#[cfg(test)]
mod tests;
mod tool;

use crate::adapters::{
    logging::TracedError,
    providers::{ChatClient, ProviderAccount},
};
use crate::configs::{
    dbus::{MAX_SESSIONS, PATH, PROVIDER_PATH, SERVICE, TOOL_PATH},
    runs::DEFAULT_MAX_ACTIVE_RUNS,
};
use crate::engine::ports::provider::{ConnectionError, Provider, ProviderError};
use crate::engine::runs::{RunCoordinator, SessionId};
use crate::utils::random_u128;
use credentials::Credentials;
use errors::AgentError;
use futures_util::StreamExt;
use registry::ChatRegistry;
use std::sync::Arc;
use zbus::{Connection, OwnedFd, OwnedObjectPath, connection::Builder, fdo, message::Header};

type Connect =
    for<'a> fn(
        ChatClient,
        Option<&'a ProviderAccount>,
        &'a str,
    )
        -> futures_util::future::BoxFuture<'a, Result<Box<dyn Provider>, ConnectionError>>;

pub(crate) struct Agent {
    registry: Arc<ChatRegistry>,
    credentials: Arc<Credentials>,
    runs: Arc<RunCoordinator>,
    client: ChatClient,
    connect: Connect,
}

impl Agent {
    pub(crate) fn try_new(connect: Connect) -> Result<Self, ProviderError> {
        Ok(Self {
            client: ChatClient::try_new()?,
            registry: Arc::default(),
            credentials: Arc::default(),
            runs: Arc::default(),
            connect,
        })
    }

    fn register_interfaces(self, builder: Builder<'_>) -> Builder<'_> {
        let accounts = provider::Accounts {
            client: self.client.clone(),
            credentials: self.credentials.clone(),
        };
        builder
            .serve_at(PROVIDER_PATH, accounts)
            .serve_at(TOOL_PATH, tool::Tools)
            .serve_at(PATH, self)
            .name(SERVICE)
    }

    pub(crate) async fn serve(self) -> Result<(), TracedError> {
        let service = self.register_interfaces(Builder::session()).build().await?;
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
}

#[zbus::interface(name = "io.furios.Agentd")]
impl Agent {
    #[zbus(out_args("chat"))]
    async fn create_chat(
        &self,
        directories: Vec<OwnedFd>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<OwnedObjectPath> {
        let id = SessionId::new(random_u128().map_err(|e| AgentError::RunId(e.into()))?);
        self.register_chat(id, directories, &header, connection)
            .await
    }

    #[zbus(out_args("chat"))]
    async fn open_chat(
        &self,
        id: &str,
        directories: Vec<OwnedFd>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<OwnedObjectPath> {
        self.register_chat(id.parse()?, directories, &header, connection)
            .await
    }

    #[zbus(out_args("chats"))]
    fn list_chats(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<Vec<OwnedObjectPath>> {
        self.registry.list(&header)
    }

    #[zbus(out_args("success"))]
    async fn close_chat(
        &self,
        chat: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<bool> {
        self.registry.close(chat, &header, connection).await
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn max_chats(&self) -> u32 {
        MAX_SESSIONS as u32
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn max_active_runs(&self) -> u32 {
        DEFAULT_MAX_ACTIVE_RUNS.get() as u32
    }
}
