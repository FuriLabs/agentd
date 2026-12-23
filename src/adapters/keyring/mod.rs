//! Read and write API credentials through Linux Secret Service.

use std::str;

use secrecy::SecretString;
use secret_service::{EncryptionType, Item, SecretService};
use zeroize::Zeroizing;

use crate::adapters::providers::{ProviderAccount, ProviderProtocol};
use crate::engine::ports::provider::ConnectionError;

mod errors;

pub use errors::KeyringError;

use crate::configs::credentials::{APPLICATION, CONTENT_TYPE};

impl ProviderAccount {
    // The keyring must use exactly the identity validated for the HTTP request.
    fn keyring_attributes(&self) -> [(&str, &str); 4] {
        [
            ("application", APPLICATION),
            ("adapter", self.protocol().as_str()),
            ("endpoint", self.endpoint()),
            ("profile", self.profile()),
        ]
    }
}

/// An encrypted session with Linux Secret Service.
pub struct Keyring {
    service: SecretService<'static>,
}

impl Keyring {
    /// Opens an encrypted session with the system keyring.
    pub async fn connect() -> Result<Self, KeyringError> {
        let service = SecretService::connect(EncryptionType::Dh)
            .await
            .map_err(KeyringError::Unavailable)?;
        Ok(Self { service })
    }

    /// Loads a credential without requesting that the keyring be unlocked.
    pub(crate) async fn load(
        &self,
        account: &ProviderAccount,
    ) -> Result<SecretString, KeyringError> {
        let item = self
            .find_item(account)
            .await?
            .ok_or(KeyringError::Missing)?;
        let bytes = Zeroizing::new(item.get_secret().await?);
        let token = str::from_utf8(&bytes).map_err(|_| KeyringError::InvalidCredential)?;
        if token.trim().is_empty() {
            return Err(KeyringError::InvalidCredential);
        }
        Ok(SecretString::from(token))
    }

    /// Check for one unlocked item without reading its secret.
    pub(crate) async fn contains(&self, account: &ProviderAccount) -> Result<bool, KeyringError> {
        Ok(self.find_item(account).await?.is_some())
    }

    /// Create a credential without allowing a bus client to replace an existing key.
    pub(crate) async fn store(
        &self,
        account: &ProviderAccount,
        token: Zeroizing<Vec<u8>>,
    ) -> Result<(), KeyringError> {
        if token.is_empty() || !token.iter().all(u8::is_ascii_graphic) {
            return Err(KeyringError::InvalidCredential);
        }
        if self.contains(account).await? {
            return Err(KeyringError::AlreadyStored);
        }

        let collection = self
            .service
            .get_default_collection()
            .await
            .map_err(KeyringError::from_default_collection)?;
        collection.ensure_unlocked().await?;
        collection
            .create_item(
                &format!("agentd {} ({})", account.profile(), account.endpoint()),
                account.keyring_attributes().into(),
                &token,
                false,
                CONTENT_TYPE,
            )
            .await?;
        Ok(())
    }

    /// Enumerate public account identities without fetching any tokens.
    pub(crate) async fn accounts(&self) -> Result<Vec<(String, String)>, ConnectionError> {
        let matches = self
            .service
            .search_items(
                [
                    ("application", APPLICATION),
                    ("adapter", ProviderProtocol::OpenAiCompatible.as_str()),
                ]
                .into(),
            )
            .await
            .map_err(KeyringError::from)?;
        if !matches.locked.is_empty() {
            return Err(KeyringError::Locked.into());
        }
        let mut accounts = Vec::new();
        for item in matches.unlocked {
            let mut attributes = item.get_attributes().await.map_err(KeyringError::from)?;
            let endpoint = attributes
                .remove("endpoint")
                .ok_or(ConnectionError::InvalidEndpoint)?;
            let profile = attributes
                .remove("profile")
                .ok_or(ConnectionError::InvalidProfile)?;
            let account = ProviderAccount::new(&endpoint, &profile)?;
            accounts.push((account.endpoint().to_owned(), profile));
        }
        accounts.sort();
        if accounts.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(KeyringError::Ambiguous.into());
        }
        Ok(accounts)
    }

    /// Require proof of the current key before mutating this exact item.
    pub(crate) async fn change_key(
        &self,
        account: &ProviderAccount,
        current: Zeroizing<Vec<u8>>,
        replacement: Option<Zeroizing<Vec<u8>>>,
    ) -> Result<(), KeyringError> {
        let item = self
            .find_item(account)
            .await?
            .ok_or(KeyringError::Missing)?;
        let saved = Zeroizing::new(item.get_secret().await?);
        if saved.as_slice() != current.as_slice() {
            return Err(KeyringError::WrongKey);
        }
        drop(saved);
        drop(current);
        match replacement {
            Some(key) => item.set_secret(&key, CONTENT_TYPE).await?,
            None => item.delete().await?,
        }
        Ok(())
    }

    async fn find_item(&self, account: &ProviderAccount) -> Result<Option<Item<'_>>, KeyringError> {
        let mut matches = self
            .service
            .search_items(account.keyring_attributes().into())
            .await?;
        match (matches.unlocked.len(), matches.locked.len()) {
            (0, 0) | (1, 0) => Ok(matches.unlocked.pop()),
            (0, 1) => Err(KeyringError::Locked),
            _ => Err(KeyringError::Ambiguous),
        }
    }
}

#[cfg(test)]
mod tests;
