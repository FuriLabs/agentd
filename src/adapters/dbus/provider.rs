use super::{AgentError, Credentials, ProviderAccount};
use crate::adapters::keyring::Keyring;
use std::{collections::HashMap, sync::Arc};
use tokio::task::spawn_blocking;
use zbus::{OwnedFd, OwnedVariant, fdo};

pub(super) struct Accounts {
    pub(super) credentials: Arc<Credentials>,
}

impl Accounts {
    async fn with_credentials(
        &self,
        operation: impl FnOnce(&Credentials) -> Result<bool, AgentError> + Send + 'static,
    ) -> fdo::Result<bool> {
        let credentials = self.credentials.clone();
        spawn_blocking(move || operation(&credentials))
            .await
            .map_err(AgentError::from)?
            .map_err(Into::into)
    }
}

#[zbus::interface(name = "io.furios.Agentd.Provider")]
impl Accounts {
    #[zbus(out_args("result"))]
    async fn ping_provider(
        &self,
        endpoint: String,
        profile: String,
    ) -> fdo::Result<HashMap<String, OwnedVariant>> {
        let ping = spawn_blocking(move || ProviderAccount::new(&endpoint, &profile)?.ping())
            .await
            .map_err(AgentError::from)?
            .map_err(AgentError::Connection)?;
        Ok(HashMap::from([
            ("reachable".into(), OwnedVariant::from(ping.reachable)),
            ("latency_ms".into(), OwnedVariant::from(ping.latency_ms)),
        ]))
    }

    #[zbus(out_args("providers"))]
    async fn list_providers(&self) -> fdo::Result<Vec<(String, String)>> {
        let accounts = spawn_blocking(|| Keyring::connect()?.accounts())
            .await
            .map_err(AgentError::from)?;
        Ok(accounts.map_err(AgentError::from)?)
    }

    #[zbus(out_args("exists"))]
    async fn has_credential(&self, endpoint: String, profile: String) -> fdo::Result<bool> {
        self.with_credentials(move |credentials| {
            Ok(credentials.lookup(&endpoint, &profile)?.is_some())
        })
        .await
    }

    #[zbus(out_args("success"))]
    async fn store_credential(
        &self,
        endpoint: String,
        profile: String,
        key: OwnedFd,
    ) -> fdo::Result<bool> {
        self.with_credentials(move |credentials| {
            credentials.store_new_key(&endpoint, &profile, key.into())
        })
        .await
    }

    #[zbus(out_args("success"))]
    async fn update_credential(
        &self,
        endpoint: String,
        profile: String,
        current: OwnedFd,
        replacement: OwnedFd,
    ) -> fdo::Result<bool> {
        self.with_credentials(move |credentials| {
            credentials.change_key(
                &endpoint,
                &profile,
                current.into(),
                Some(replacement.into()),
            )
        })
        .await
    }

    #[zbus(out_args("success"))]
    async fn remove_credential(
        &self,
        endpoint: String,
        profile: String,
        current: OwnedFd,
    ) -> fdo::Result<bool> {
        self.with_credentials(move |credentials| {
            credentials.change_key(&endpoint, &profile, current.into(), None)
        })
        .await
    }
}
