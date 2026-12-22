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
use std::sync::Mutex;
use zeroize::Zeroizing;

#[derive(Default)]
pub(super) struct Credentials {
    // A lookup must not report a missing key halfway through another client's save.
    provisioning: Mutex<()>,
}

impl Credentials {
    pub(super) fn lookup(
        &self,
        endpoint: &str,
        profile: &str,
    ) -> Result<Option<ProviderAccount>, AgentError> {
        let account = ProviderAccount::new(endpoint, profile)?;
        let _guard = self.provisioning.lock()?;
        let present = Keyring::connect()?.contains(&account)?;
        Ok(present.then_some(account))
    }

    pub(super) fn store_new_key(
        &self,
        endpoint: &str,
        profile: &str,
        fd: OwnedFd,
    ) -> Result<bool, AgentError> {
        let token = Self::read_sealed_api_key(fd)?;
        let account = ProviderAccount::new(endpoint, profile)?;
        // Serialize the keyring's existence check and creation across clients.
        let _guard = self.provisioning.lock()?;
        match Keyring::connect()?.store(&account, token) {
            Ok(()) => Ok(true),
            Err(KeyringError::AlreadyStored) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn change_key(
        &self,
        endpoint: &str,
        profile: &str,
        current: OwnedFd,
        replacement: Option<OwnedFd>,
    ) -> Result<bool, AgentError> {
        let current = Self::read_sealed_api_key(current)?;
        let replacement = replacement.map(Self::read_sealed_api_key).transpose()?;
        let account = ProviderAccount::new(endpoint, profile)?;
        let _guard = self.provisioning.lock()?;
        match Keyring::connect()?.change_key(&account, current, replacement) {
            Ok(()) => Ok(true),
            Err(KeyringError::Missing | KeyringError::WrongKey) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn read_sealed_api_key(fd: OwnedFd) -> Result<Zeroizing<Vec<u8>>, AgentError> {
        let file = File::from(fd);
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
