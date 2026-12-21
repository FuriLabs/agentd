use std::collections::HashMap;
use std::sync::{Arc, Mutex, TryLockError};

use futures_util::StreamExt;
use tokio::task::JoinHandle;
use zbus::fdo::{DBusProxy, NameOwnerChangedStream};
use zbus::message::Header;
use zbus::names::OwnedUniqueName;
use zbus::{Connection, OwnedFd};

use super::AgentError;
use crate::adapters::logging::ErrorReport;
use crate::adapters::providers::ProviderAccount;
use crate::adapters::storage::Transcript;

use crate::core::runs::SessionId;
use crate::engine::conversation::Conversation;

#[derive(Default)]
pub(super) struct SessionRegistry {
    entries: Mutex<HashMap<SessionId, Registration>>,
}

/// An open conversation and its connection-local provider choice.
/// Only the transcript survives closing and reopening the session.
pub(super) struct SessionState {
    pub(super) conversation: Conversation<Transcript>,
    pub(super) account: Option<ProviderAccount>,
}

struct Registration {
    owner: OwnedUniqueName,
    state: Arc<Mutex<SessionState>>,
    disconnect: JoinHandle<()>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.disconnect.abort();
    }
}

impl SessionRegistry {
    pub(super) async fn open(
        self: &Arc<Self>,
        id: SessionId,
        mut directories: Vec<OwnedFd>,
        header: &Header<'_>,
        connection: &Connection,
    ) -> zbus::fdo::Result<()> {
        if directories.len() > 1 {
            return Err(AgentError::InvalidDirectory.into());
        }
        let caller = header.sender().ok_or(AgentError::MissingCaller)?;
        let owner: OwnedUniqueName = caller.to_owned().into();
        let lost = Self::watch_owner(connection, &owner).await?;
        let directory = directories.pop().map(Into::into);
        let conversation = tokio::task::spawn_blocking(move || Transcript::open(id, directory))
            .await
            .map_err(AgentError::from)?
            .map_err(AgentError::Storage)?;
        self.register(id, owner, conversation, lost)
    }

    async fn watch_owner(
        connection: &Connection,
        caller: &OwnedUniqueName,
    ) -> zbus::fdo::Result<NameOwnerChangedStream> {
        let proxy = DBusProxy::new(connection).await.inspect_err(|_| {
            ErrorReport::log_here("OpenSession", "could not connect to the bus proxy");
        })?;
        let lost = proxy
            .receive_name_owner_changed_with_args(&[(0, caller.as_str()), (2, "")])
            .await
            .inspect_err(|_| {
                ErrorReport::log_here("OpenSession", "could not monitor the caller");
            })?;
        if !proxy
            .name_has_owner(caller.inner().clone().into())
            .await
            .inspect_err(|_| {
                ErrorReport::log_here("OpenSession", "could not verify the caller");
            })?
        {
            return Err(AgentError::MissingCaller.into());
        }
        Ok(lost)
    }

    fn register(
        self: &Arc<Self>,
        id: SessionId,
        owner: OwnedUniqueName,
        conversation: Conversation<Transcript>,
        lost: NameOwnerChangedStream,
    ) -> zbus::fdo::Result<()> {
        let mut entries = self.entries.lock().map_err(AgentError::from)?;
        if entries.len() >= crate::configs::dbus::MAX_SESSIONS || entries.contains_key(&id) {
            return Err(AgentError::Busy.into());
        }
        let state = Arc::new(Mutex::new(SessionState {
            conversation,
            account: None,
        }));
        let disconnect = self.remove_on_disconnect(id, &state, lost);
        entries.insert(
            id,
            Registration {
                owner,
                state,
                disconnect,
            },
        );
        Ok(())
    }

    fn remove_on_disconnect(
        self: &Arc<Self>,
        id: SessionId,
        state: &Arc<Mutex<SessionState>>,
        mut lost: NameOwnerChangedStream,
    ) -> JoinHandle<()> {
        let registry = Arc::downgrade(self);
        let original = Arc::downgrade(state);
        tokio::spawn(async move {
            lost.next().await;
            let Some(registry) = registry.upgrade() else {
                return;
            };
            let Ok(mut entries) = registry.entries.lock() else {
                ErrorReport::log_here("disconnect", "could not access session state");
                return;
            };
            // The caller may have closed and reopened the same ID before this ran.
            if entries
                .get(&id)
                .is_some_and(|entry| original.ptr_eq(&Arc::downgrade(&entry.state)))
            {
                entries.remove(&id);
            }
        })
    }

    pub(super) async fn access<T: Send + 'static>(
        &self,
        id: SessionId,
        header: &Header<'_>,
        work: impl FnOnce(&mut SessionState) -> Result<T, AgentError> + Send + 'static,
    ) -> zbus::fdo::Result<T> {
        let state = {
            let entries = self.entries.lock().map_err(AgentError::from)?;
            Arc::clone(&Self::owned(&entries, id, header)?.state)
        };
        tokio::task::spawn_blocking(move || {
            let mut guard = state.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => AgentError::Busy,
                TryLockError::Poisoned(error) => error.into(),
            })?;
            work(&mut guard)
        })
        .await
        .map_err(AgentError::from)?
        .map_err(Into::into)
    }

    pub(super) fn close(&self, id: SessionId, header: &Header<'_>) -> Result<(), AgentError> {
        let mut entries = self.entries.lock()?;
        Self::owned(&entries, id, header)?;
        entries.remove(&id);
        Ok(())
    }

    fn owned<'a>(
        entries: &'a HashMap<SessionId, Registration>,
        id: SessionId,
        header: &Header<'_>,
    ) -> Result<&'a Registration, AgentError> {
        let entry = entries
            .get(&id)
            .filter(|entry| header.sender() == Some(&*entry.owner))
            .ok_or(AgentError::NotOwner)?;
        // A worker holds the only extra strong reference while a request is in flight.
        if Arc::strong_count(&entry.state) != 1 {
            return Err(AgentError::Busy);
        }
        Ok(entry)
    }
}
