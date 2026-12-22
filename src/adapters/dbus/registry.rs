use super::{Agent, AgentError, chat::Chat};
use crate::{
    adapters::{logging::ErrorReport, storage::Transcript},
    configs::dbus::{MAX_SESSIONS, PATH},
    core::runs::SessionId,
};
use futures_util::StreamExt;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::task::JoinHandle;
use zbus::{
    Connection, OwnedFd, OwnedObjectPath,
    fdo::{self, DBusProxy},
    message::Header,
    names::OwnedUniqueName,
};

#[derive(Default)]
pub(super) struct ChatRegistry {
    next_chat_number: AtomicU64,
    entries: Mutex<HashMap<OwnedObjectPath, Registration>>,
}

struct Registration {
    chat: Chat,
    disconnect_watcher: JoinHandle<()>,
}

impl Agent {
    pub(super) async fn register_chat(
        &self,
        id: SessionId,
        mut directories: Vec<OwnedFd>,
        header: &Header<'_>,
        connection: &Connection,
    ) -> fdo::Result<OwnedObjectPath> {
        if directories.len() > 1 {
            return Err(AgentError::InvalidDirectory.into());
        }
        let sender = header.sender().ok_or(AgentError::MissingCaller)?;
        let owner: OwnedUniqueName = sender.to_owned().into();
        let bus = DBusProxy::new(connection).await?;
        // Subscribe first so a disconnect during setup cannot go unnoticed.
        let mut owner_disconnected = bus
            .receive_name_owner_changed_with_args(&[(0, owner.as_str()), (2, "")])
            .await?;
        if !bus.name_has_owner(owner.inner().clone().into()).await? {
            return Err(AgentError::MissingCaller.into());
        }

        let directory = directories.pop().map(Into::into);
        let conversation = tokio::task::spawn_blocking(move || Transcript::open(id, directory))
            .await
            .map_err(AgentError::from)?
            .map_err(AgentError::Storage)?;
        let path = self.registry.new_chat_path()?;
        let chat = Chat::new(self, owner, conversation);
        let server = connection.object_server().clone();
        server.at(path.clone(), chat.clone()).await?;
        let registry = Arc::downgrade(&self.registry);
        let watched_path = path.clone();
        let watch_owner = async move {
            owner_disconnected.next().await;
            let Some(registry) = registry.upgrade() else {
                return;
            };
            if let Err(error) = registry.disconnect(&watched_path) {
                ErrorReport::log("disconnect", "could not close chat", &error);
            }
            if let Err(error) = server.remove::<Chat, _>(watched_path).await {
                ErrorReport::log("disconnect", "could not remove chat object", &error);
            }
        };

        if let Err(error) = self.registry.register(path.clone(), chat, watch_owner) {
            connection.object_server().remove::<Chat, _>(path).await?;
            return Err(error.into());
        }
        Ok(path)
    }
}

impl ChatRegistry {
    // Reopening the same transcript must give it a fresh D-Bus path.
    fn new_chat_path(&self) -> fdo::Result<OwnedObjectPath> {
        let number = self.next_chat_number.fetch_add(1, Ordering::Relaxed) + 1;
        Ok(OwnedObjectPath::try_from(format!(
            "{PATH}/Chat/chat{number}"
        ))?)
    }

    fn register(
        &self,
        path: OwnedObjectPath,
        chat: Chat,
        watch_owner: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), AgentError> {
        let mut entries = self.entries.lock()?;
        if entries.len() >= MAX_SESSIONS || entries.values().any(|entry| entry.chat.id == chat.id) {
            return Err(AgentError::Busy);
        }
        chat.activate()?;
        entries.insert(
            path,
            Registration {
                chat,
                disconnect_watcher: tokio::spawn(watch_owner),
            },
        );
        Ok(())
    }

    fn disconnect(&self, path: &OwnedObjectPath) -> Result<(), AgentError> {
        if let Some(entry) = self.entries.lock()?.remove(path) {
            entry.chat.disconnect()?;
        }
        Ok(())
    }

    pub(super) fn list(&self, header: &Header<'_>) -> fdo::Result<Vec<OwnedObjectPath>> {
        let entries = self.entries.lock().map_err(AgentError::from)?;
        Ok(entries
            .iter()
            .filter(|(_, entry)| entry.chat.is_owner(header))
            .map(|(path, _)| path.clone())
            .collect())
    }

    pub(super) async fn close(
        &self,
        path: OwnedObjectPath,
        header: &Header<'_>,
        connection: &Connection,
    ) -> fdo::Result<bool> {
        {
            let mut entries = self.entries.lock().map_err(AgentError::from)?;
            let entry = entries.get(&path).ok_or(AgentError::NotOwner)?;
            entry.chat.close(header)?;
            entry.disconnect_watcher.abort();
            entries.remove(&path);
        }
        connection.object_server().remove::<Chat, _>(path).await?;
        Ok(true)
    }
}
