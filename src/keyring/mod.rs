//! Read and write API credentials through Linux Secret Service.

use std::str;

use secrecy::{ExposeSecret, SecretString};
use secret_service::{
    EncryptionType,
    blocking::{Item, SecretService},
};
use zeroize::Zeroizing;

use crate::providers::SupportedProviders;

mod errors;

pub use errors::KeyringError;

const CONTENT_TYPE: &str = "text/plain; charset=utf-8";

/// Identifies a credential by its adapter, endpoint, and connection profile.
pub struct CredentialId<'a> {
    provider: SupportedProviders,
    endpoint: String,
    profile: &'a str,
}

impl<'a> CredentialId<'a> {
    /// Validates the profile ID and normalizes the non-secret endpoint URL.
    pub fn try_new(
        provider: SupportedProviders,
        endpoint: &str,
        profile: &'a str,
    ) -> Result<Self, KeyringError> {
        let endpoint = SupportedProviders::normalize_endpoint(endpoint)
            .ok_or(KeyringError::InvalidEndpoint)?;
        if profile.is_empty() || profile.trim() != profile || profile.chars().any(char::is_control)
        {
            return Err(KeyringError::InvalidProfile);
        }
        Ok(Self {
            provider,
            endpoint,
            profile,
        })
    }

    fn attributes(&self) -> [(&str, &str); 4] {
        // Keep the original namespace so existing credentials remain usable.
        [
            ("application", "io.furios.Studio"),
            ("adapter", self.provider.as_str()),
            ("endpoint", self.endpoint.as_str()),
            ("profile", self.profile),
        ]
    }
}

/// An encrypted session with Linux Secret Service.
pub struct Keyring {
    service: SecretService<'static>,
}

impl Keyring {
    /// Opens an encrypted session with the system keyring.
    pub fn connect() -> Result<Self, KeyringError> {
        let service =
            SecretService::connect(EncryptionType::Dh).map_err(KeyringError::Unavailable)?;
        Ok(Self { service })
    }

    /// Loads a credential without requesting that the keyring be unlocked.
    pub fn load(&self, id: &CredentialId<'_>) -> Result<SecretString, KeyringError> {
        let item = self.find_item(id)?.ok_or(KeyringError::Missing)?;
        let bytes = Zeroizing::new(item.get_secret()?);
        let token = str::from_utf8(&bytes).map_err(|_| KeyringError::InvalidCredential)?;
        if token.trim().is_empty() {
            return Err(KeyringError::InvalidCredential);
        }
        Ok(SecretString::from(token))
    }

    /// Updates a matching item or creates one in the default collection.
    pub fn store(&self, id: &CredentialId<'_>, token: &SecretString) -> Result<(), KeyringError> {
        let token = token.expose_secret();
        if token.trim().is_empty() {
            return Err(KeyringError::InvalidCredential);
        }
        if let Some(item) = self.find_item(id)? {
            item.set_secret(token.as_bytes(), CONTENT_TYPE)?;
            return Ok(());
        }

        let collection = self
            .service
            .get_default_collection()
            .map_err(KeyringError::from_default_collection)?;
        collection.ensure_unlocked()?;
        collection.create_item(
            &format!("Studio {} ({})", id.profile, id.endpoint),
            id.attributes().into(),
            token.as_bytes(),
            true,
            CONTENT_TYPE,
        )?;
        Ok(())
    }

    fn find_item(&self, id: &CredentialId<'_>) -> Result<Option<Item<'_>>, KeyringError> {
        let mut matches = self.service.search_items(id.attributes().into())?;
        match (matches.unlocked.len(), matches.locked.len()) {
            (0, 0) | (1, 0) => Ok(matches.unlocked.pop()),
            (0, 1) => Err(KeyringError::Locked),
            _ => Err(KeyringError::Ambiguous),
        }
    }
}

#[cfg(test)]
mod tests;
