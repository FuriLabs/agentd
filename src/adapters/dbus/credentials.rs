//! Credential provisioning for saved provider accounts.
use super::AgentError;
use crate::adapters::{
    keyring::{Keyring, KeyringError},
    providers::ProviderAccount,
};
use crate::configs::credentials::MAX_KEY_BYTES;
use rustix::fs::{SealFlags, fcntl_get_seals};
use std::fs::File;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

#[derive(Default)]
pub(super) struct Credentials {
    // A lookup must not report a missing key halfway through another client's save.
    provisioning: Mutex<()>,
}

impl Credentials {
    pub(super) async fn lookup(
        &self,
        endpoint: &str,
        profile: &str,
    ) -> Result<Option<ProviderAccount>, AgentError> {
        let account = ProviderAccount::new(endpoint, profile)?;
        let _guard = self.provisioning.lock().await;
        let present = Keyring::connect().await?.contains(&account).await?;
        Ok(present.then_some(account))
    }

    pub(super) async fn store_new_key(
        &self,
        endpoint: &str,
        profile: &str,
        fd: OwnedFd,
    ) -> Result<bool, AgentError> {
        let token = Self::read_sealed_api_key(fd).await?;
        let account = ProviderAccount::new(endpoint, profile)?;
        // Serialize the keyring's existence check and creation across clients.
        let _guard = self.provisioning.lock().await;
        match Keyring::connect().await?.store(&account, token).await {
            Ok(()) => Ok(true),
            Err(KeyringError::AlreadyStored) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn change_key(
        &self,
        endpoint: &str,
        profile: &str,
        current: OwnedFd,
        replacement: Option<OwnedFd>,
    ) -> Result<bool, AgentError> {
        let current = Self::read_sealed_api_key(current).await?;
        let replacement = match replacement {
            Some(fd) => Some(Self::read_sealed_api_key(fd).await?),
            None => None,
        };
        let account = ProviderAccount::new(endpoint, profile)?;
        let _guard = self.provisioning.lock().await;
        match Keyring::connect()
            .await?
            .change_key(&account, current, replacement)
            .await
        {
            Ok(()) => Ok(true),
            Err(KeyringError::Missing | KeyringError::WrongKey) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    async fn read_sealed_api_key(fd: OwnedFd) -> Result<Zeroizing<Vec<u8>>, AgentError> {
        tokio::task::spawn_blocking(move || Self::read_key_file(File::from(fd))).await?
    }

    fn read_key_file(file: File) -> Result<Zeroizing<Vec<u8>>, AgentError> {
        let seals = fcntl_get_seals(&file).map_err(|_| AgentError::InvalidCredential)?;
        if !seals.contains(SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK) {
            return Err(AgentError::InvalidCredential);
        }
        let metadata = file.metadata().map_err(|_| AgentError::InvalidCredential)?;
        if !metadata.is_file() || !(1..=MAX_KEY_BYTES as u64).contains(&metadata.len()) {
            return Err(AgentError::InvalidCredential);
        }
        let mut bytes = Zeroizing::new(vec![0; metadata.len() as usize]);
        file.read_exact_at(&mut bytes, 0)
            .map_err(|_| AgentError::InvalidCredential)?;
        if !bytes.iter().all(u8::is_ascii_graphic) {
            return Err(AgentError::InvalidCredential);
        }
        Ok(bytes)
    }
}
