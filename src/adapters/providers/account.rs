use super::ChatClient;
use super::{ProviderProtocol, openai_compatible::OpenAiCompatibleProvider};
use crate::adapters::keyring::Keyring;
use crate::configs::provider;
use crate::engine::ports::provider::{ConnectionError, Provider};

/// Validated account identity. The key stays in Secret Service between requests.
pub(crate) struct ProviderAccount {
    protocol: ProviderProtocol,
    endpoint: reqwest::Url,
    profile: String,
}

impl ProviderAccount {
    pub(crate) fn new(endpoint: &str, profile: &str) -> Result<Self, ConnectionError> {
        if endpoint.len() > provider::MAX_ENDPOINT_BYTES
            || endpoint.trim() != endpoint
            || endpoint.chars().any(char::is_control)
        {
            return Err(ConnectionError::InvalidEndpoint);
        }
        let endpoint = OpenAiCompatibleProvider::parse_endpoint(endpoint)
            .map_err(|_| ConnectionError::InvalidEndpoint)?;
        if endpoint.as_str().len() > provider::MAX_ENDPOINT_BYTES {
            return Err(ConnectionError::InvalidEndpoint);
        }
        if profile.is_empty()
            || profile.len() > provider::MAX_PROFILE_BYTES
            || profile.trim() != profile
            || profile.chars().any(char::is_control)
        {
            return Err(ConnectionError::InvalidProfile);
        }
        Ok(Self {
            protocol: ProviderProtocol::OpenAiCompatible,
            endpoint,
            profile: profile.into(),
        })
    }

    pub(crate) fn protocol(&self) -> ProviderProtocol {
        self.protocol
    }

    pub(crate) fn endpoint(&self) -> &str {
        self.endpoint.as_str()
    }

    pub(crate) fn profile(&self) -> &str {
        &self.profile
    }

    /// Open credentials only after run admission.
    pub(crate) async fn connect(
        &self,
        client: ChatClient,
        model: &str,
    ) -> Result<Box<dyn Provider>, ConnectionError> {
        let token = Keyring::connect().await?.load(self).await?;
        Ok(Box::new(OpenAiCompatibleProvider::build(
            client,
            self.endpoint.clone(),
            model.to_owned(),
            Some(token),
        )?))
    }
}
