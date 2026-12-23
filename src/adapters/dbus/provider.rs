use super::{AgentError, ChatClient, Credentials};
use crate::adapters::keyring::{Keyring, KeyringError};
use crate::engine::ports::provider::ConnectionError;
use std::{collections::HashMap, sync::Arc};
use zbus::{OwnedFd, OwnedVariant, fdo};

pub(super) struct Accounts {
    pub(super) client: ChatClient,
    pub(super) credentials: Arc<Credentials>,
}

#[zbus::interface(name = "io.furios.Agentd.Provider")]
impl Accounts {
    #[zbus(out_args("result"))]
    async fn ping_provider(
        &self,
        endpoint: String,
        profile: String,
    ) -> fdo::Result<HashMap<String, OwnedVariant>> {
        let account = self
            .credentials
            .lookup(&endpoint, &profile)
            .await?
            .ok_or_else(|| AgentError::from(KeyringError::Missing))?;
        let ping = self
            .client
            .ping(account.endpoint())
            .await
            .map_err(ConnectionError::from)
            .map_err(AgentError::from)?;
        Ok(HashMap::from([
            ("reachable".into(), OwnedVariant::from(ping.reachable)),
            ("latency_ms".into(), OwnedVariant::from(ping.latency_ms)),
        ]))
    }

    #[zbus(out_args("providers"))]
    async fn list_providers(&self) -> fdo::Result<Vec<(String, String)>> {
        let keyring = Keyring::connect().await.map_err(AgentError::from)?;
        Ok(keyring.accounts().await.map_err(AgentError::from)?)
    }

    #[zbus(out_args("exists"))]
    async fn has_credential(&self, endpoint: String, profile: String) -> fdo::Result<bool> {
        Ok(self
            .credentials
            .lookup(&endpoint, &profile)
            .await?
            .is_some())
    }

    #[zbus(out_args("success"))]
    async fn store_credential(
        &self,
        endpoint: String,
        profile: String,
        key: OwnedFd,
    ) -> fdo::Result<bool> {
        Ok(self
            .credentials
            .store_new_key(&endpoint, &profile, key.into())
            .await?)
    }

    #[zbus(out_args("success"))]
    async fn update_credential(
        &self,
        endpoint: String,
        profile: String,
        current: OwnedFd,
        replacement: OwnedFd,
    ) -> fdo::Result<bool> {
        Ok(self
            .credentials
            .change_key(
                &endpoint,
                &profile,
                current.into(),
                Some(replacement.into()),
            )
            .await?)
    }

    #[zbus(out_args("success"))]
    async fn remove_credential(
        &self,
        endpoint: String,
        profile: String,
        current: OwnedFd,
    ) -> fdo::Result<bool> {
        Ok(self
            .credentials
            .change_key(&endpoint, &profile, current.into(), None)
            .await?)
    }
}
